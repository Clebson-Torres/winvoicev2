use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    SampleFormat, Stream,
};
use dasp::{sample::ToSample, Sample};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_positioner::{Position, WindowExt};
use thiserror::Error;
use vosk::{CompleteResult, DecodingState, Model, Recognizer};
use whisper_rs::{
    convert_integer_to_float_audio, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters,
};

use crate::{
    audit::{log_event, now_unix_ms, AuditEvent},
    browser::{
        can_preview_browser_action, execute_browser_action, preview_browser_action, BrowserAction,
        BrowserActionError, BrowserLauncher, SystemBrowserLauncher,
    },
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(12);
const CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(6);
const AUDIO_GUARD_AFTER_TTS: Duration = Duration::from_millis(850);
const OVERLAY_HIDE_DELAY: Duration = Duration::from_secs(4);
const COMMAND_MIN_SPEECH_MS: u64 = 650;
const COMMAND_END_SILENCE_MS: u64 = 900;
const CONFIRMATION_MIN_SPEECH_MS: u64 = 240;
const CONFIRMATION_END_SILENCE_MS: u64 = 420;
const SPEECH_ACTIVITY_THRESHOLD: i16 = 280;
const OVERLAY_WINDOW_LABEL: &str = "execution-overlay";
pub const DEFAULT_VOSK_MODEL_NAME: &str = "vosk-model-small-pt-0.3";
const DEFAULT_VOSK_MODEL_URL: &str =
    "https://alphacephei.com/vosk/models/vosk-model-small-pt-0.3.zip";
pub const DEFAULT_WHISPER_MODEL_NAME: &str = "ggml-base.bin";
const DEFAULT_WHISPER_MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin";
const WHISPER_SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceSessionState {
    IdleHotword,
    ListeningCommand,
    ReviewingAction,
    AwaitingConfirmation,
    Executing,
    SpeakingResult,
    ErrorRecovery,
    Stopped,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceStatusPayload {
    pub state: VoiceSessionState,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceTranscriptPayload {
    pub stage: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceProposedActionPayload {
    pub raw_input: String,
    pub action: BrowserAction,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceResultPayload {
    pub state: VoiceSessionState,
    pub message: String,
    pub action: Option<BrowserAction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceErrorPayload {
    pub state: VoiceSessionState,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceUiSnapshot {
    pub state: VoiceSessionState,
    pub status_message: String,
    pub hotword_detected_at: Option<u64>,
    pub last_transcript: Option<VoiceTranscriptPayload>,
    pub last_action: Option<VoiceProposedActionPayload>,
    pub last_result: Option<VoiceResultPayload>,
    pub last_error: Option<VoiceErrorPayload>,
    pub overlay_visible: bool,
}

impl Default for VoiceUiSnapshot {
    fn default() -> Self {
        Self {
            state: VoiceSessionState::Stopped,
            status_message: "Loop de voz parado.".into(),
            hotword_detected_at: None,
            last_transcript: None,
            last_action: None,
            last_result: None,
            last_error: None,
            overlay_visible: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VoiceConfig {
    pub hotword: String,
    pub language: String,
    pub stt_engine: SttEngineKind,
    pub vosk_model_path: PathBuf,
    pub whisper_model_path: Option<PathBuf>,
}

impl VoiceConfig {
    pub fn from_env() -> Result<Self, VoiceError> {
        let hotword = std::env::var("WINVOICE_HOTWORD").unwrap_or_else(|_| "computador".into());
        let language = std::env::var("WINVOICE_LANGUAGE").unwrap_or_else(|_| "pt-BR".into());
        let stt_engine = SttEngineKind::from_env();
        let vosk_model_path = std::env::var("WINVOICE_VOSK_MODEL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| discover_vosk_model_path().unwrap_or_else(default_vosk_model_path));
        let whisper_model_path = std::env::var("WINVOICE_WHISPER_MODEL_PATH")
            .map(PathBuf::from)
            .ok()
            .or_else(discover_whisper_model_path);

        if !vosk_model_path.exists() {
            return Err(VoiceError::VoskModelNotFound(vosk_model_path));
        }

        if stt_engine == SttEngineKind::Whisper {
            let whisper_path = whisper_model_path
                .clone()
                .ok_or_else(|| VoiceError::WhisperModelNotFound(default_whisper_model_path()))?;
            if !whisper_path.exists() {
                return Err(VoiceError::WhisperModelNotFound(whisper_path));
            }
        }

        Ok(Self {
            hotword,
            language,
            stt_engine,
            vosk_model_path,
            whisper_model_path,
        })
    }
}

fn default_vosk_model_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("assets")
        .join(DEFAULT_VOSK_MODEL_NAME)
}

pub fn discover_vosk_model_path() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let mut candidates = vec![
        cwd.join("assets").join(DEFAULT_VOSK_MODEL_NAME),
        cwd.join("assets")
            .join("vosk-model-pt-fb-v0.1.1-20220516_2113"),
        cwd.join("models").join(DEFAULT_VOSK_MODEL_NAME),
        cwd.join("models")
            .join("vosk-model-pt-fb-v0.1.1-20220516_2113"),
        cwd.join("src-tauri")
            .join("assets")
            .join(DEFAULT_VOSK_MODEL_NAME),
    ];

    if let Some(local_model_root) = default_local_model_root() {
        candidates.insert(0, local_model_root.join(DEFAULT_VOSK_MODEL_NAME));
    }

    candidates.into_iter().find(|path| path.exists())
}

fn default_whisper_model_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("assets")
        .join(DEFAULT_WHISPER_MODEL_NAME)
}

pub fn discover_whisper_model_path() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let mut candidates = vec![
        cwd.join("assets").join(DEFAULT_WHISPER_MODEL_NAME),
        cwd.join("models").join(DEFAULT_WHISPER_MODEL_NAME),
        cwd.join("src-tauri")
            .join("assets")
            .join(DEFAULT_WHISPER_MODEL_NAME),
    ];

    if let Some(local_model_root) = default_local_model_root() {
        candidates.insert(
            0,
            local_model_root
                .join("whisper")
                .join(DEFAULT_WHISPER_MODEL_NAME),
        );
    }

    candidates.into_iter().find(|path| path.exists())
}

pub fn default_local_model_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|root| root.join("WinVoice").join("models"))
}

pub fn microphone_available() -> bool {
    cpal::default_host().default_input_device().is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmationDecision {
    Accept,
    Reject,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttEngineKind {
    Vosk,
    Whisper,
}

impl SttEngineKind {
    fn from_env() -> Self {
        match std::env::var("WINVOICE_STT_ENGINE")
            .unwrap_or_else(|_| "vosk".into())
            .trim()
            .to_lowercase()
            .as_str()
        {
            "whisper" => Self::Whisper,
            _ => Self::Vosk,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Vosk => "vosk",
            Self::Whisper => "whisper",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceRuntimeMode {
    Live,
    Simulated,
}

enum VoiceWorkerCommand {
    Stop,
    InjectTranscript(String),
}

pub struct VoiceRuntimeHandle {
    tx: Sender<VoiceWorkerCommand>,
    worker: Option<JoinHandle<()>>,
}

impl VoiceRuntimeHandle {
    fn start(
        app_handle: AppHandle,
        mode: VoiceRuntimeMode,
        snapshot: Arc<Mutex<VoiceUiSnapshot>>,
    ) -> Result<Self, VoiceError> {
        let (tx, rx) = mpsc::channel();
        let (init_tx, init_rx) = mpsc::channel();

        let worker = thread::spawn(move || {
            let init_result = VoiceWorker::build(app_handle, mode, snapshot);
            match init_result {
                Ok(mut worker) => {
                    let _ = init_tx.send(Ok(()));
                    worker.run(rx);
                }
                Err(error) => {
                    let _ = init_tx.send(Err(error.to_string()));
                }
            }
        });

        match init_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Self {
                tx,
                worker: Some(worker),
            }),
            Ok(Err(message)) => {
                let _ = worker.join();
                Err(VoiceError::RuntimeStartFailed(message))
            }
            Err(_) => {
                let _ = worker.join();
                Err(VoiceError::RuntimeStartFailed(
                    "Timeout ao iniciar o loop de voz.".into(),
                ))
            }
        }
    }

    fn stop(mut self) -> Result<(), VoiceError> {
        self.tx
            .send(VoiceWorkerCommand::Stop)
            .map_err(|_| VoiceError::RuntimeChannelClosed)?;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        Ok(())
    }

    fn inject_transcript(&self, text: String) -> Result<(), VoiceError> {
        self.tx
            .send(VoiceWorkerCommand::InjectTranscript(text))
            .map_err(|_| VoiceError::RuntimeChannelClosed)
    }
}

#[derive(Default)]
pub struct VoiceRuntimeManager {
    runtime: Mutex<Option<VoiceRuntimeHandle>>,
    snapshot: Arc<Mutex<VoiceUiSnapshot>>,
}

impl VoiceRuntimeManager {
    pub fn start(
        &self,
        app_handle: AppHandle,
        mode: VoiceRuntimeMode,
    ) -> Result<String, VoiceError> {
        let mut runtime = self
            .runtime
            .lock()
            .map_err(|_| VoiceError::RuntimePoisoned)?;
        if runtime.is_some() {
            return Ok("Loop de voz ja esta em execucao.".into());
        }

        if let Ok(mut snapshot) = self.snapshot.lock() {
            *snapshot = VoiceUiSnapshot::default();
        }

        let handle = VoiceRuntimeHandle::start(app_handle, mode, self.snapshot.clone())?;
        *runtime = Some(handle);

        Ok(match mode {
            VoiceRuntimeMode::Live => "Loop de voz iniciado.".into(),
            VoiceRuntimeMode::Simulated => "Loop de voz simulado iniciado.".into(),
        })
    }

    pub fn stop(&self) -> Result<String, VoiceError> {
        let mut runtime = self
            .runtime
            .lock()
            .map_err(|_| VoiceError::RuntimePoisoned)?;
        let handle = runtime.take().ok_or(VoiceError::RuntimeNotRunning)?;
        handle.stop()?;
        if let Ok(mut snapshot) = self.snapshot.lock() {
            snapshot.state = VoiceSessionState::Stopped;
            snapshot.status_message = "Loop de voz parado.".into();
        }
        Ok("Loop de voz encerrado.".into())
    }

    pub fn inject_transcript(&self, text: String) -> Result<String, VoiceError> {
        let runtime = self
            .runtime
            .lock()
            .map_err(|_| VoiceError::RuntimePoisoned)?;
        let handle = runtime.as_ref().ok_or(VoiceError::RuntimeNotRunning)?;
        handle.inject_transcript(text)?;
        Ok("Texto injetado no pipeline de voz.".into())
    }

    pub fn snapshot(&self) -> Result<VoiceUiSnapshot, VoiceError> {
        self.snapshot
            .lock()
            .map_err(|_| VoiceError::RuntimePoisoned)
            .map(|snapshot| snapshot.clone())
    }
}

pub fn install_default_vosk_model() -> Result<PathBuf, VoiceError> {
    let install_root = default_local_model_root().ok_or_else(|| {
        VoiceError::ModelInstallFailed(
            "Nao foi possivel resolver o diretorio LOCALAPPDATA para instalar o modelo.".into(),
        )
    })?;
    let model_path = install_root.join(DEFAULT_VOSK_MODEL_NAME);

    if model_path.exists() {
        return Ok(model_path);
    }

    fs::create_dir_all(&install_root)
        .map_err(|error| VoiceError::ModelInstallFailed(error.to_string()))?;

    let archive_path = std::env::temp_dir().join(format!("{DEFAULT_VOSK_MODEL_NAME}.zip"));

    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "voice.model.install.started",
        raw_input: Some(DEFAULT_VOSK_MODEL_URL),
        normalized_input: Some(DEFAULT_VOSK_MODEL_NAME),
        action_kind: Some("vosk_model"),
        status: "started",
        details: "Download do modelo Vosk iniciado.",
    });

    let command = format!(
        "$ProgressPreference='SilentlyContinue'; Invoke-WebRequest -Uri '{url}' -OutFile '{archive}'; Expand-Archive -Path '{archive}' -DestinationPath '{destination}' -Force; Remove-Item '{archive}' -Force",
        url = DEFAULT_VOSK_MODEL_URL,
        archive = archive_path.display(),
        destination = install_root.display(),
    );

    let status = Command::new("powershell")
        .args(["-NoProfile", "-Command", &command])
        .status()
        .map_err(|error| VoiceError::ModelInstallFailed(error.to_string()))?;

    if !status.success() {
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "error",
            event: "voice.model.install.failed",
            raw_input: Some(DEFAULT_VOSK_MODEL_URL),
            normalized_input: Some(DEFAULT_VOSK_MODEL_NAME),
            action_kind: Some("vosk_model"),
            status: "failed",
            details: "PowerShell falhou ao baixar ou extrair o modelo.",
        });
        return Err(VoiceError::ModelInstallFailed(
            "PowerShell falhou ao baixar ou extrair o modelo Vosk.".into(),
        ));
    }

    if !model_path.exists() {
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "error",
            event: "voice.model.install.failed",
            raw_input: Some(DEFAULT_VOSK_MODEL_URL),
            normalized_input: Some(DEFAULT_VOSK_MODEL_NAME),
            action_kind: Some("vosk_model"),
            status: "failed",
            details: "Modelo Vosk nao encontrado apos a extracao.",
        });
        return Err(VoiceError::ModelInstallFailed(
            "Modelo Vosk nao encontrado apos a extracao.".into(),
        ));
    }

    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "voice.model.install.succeeded",
        raw_input: Some(DEFAULT_VOSK_MODEL_URL),
        normalized_input: Some(DEFAULT_VOSK_MODEL_NAME),
        action_kind: Some("vosk_model"),
        status: "succeeded",
        details: "Modelo Vosk instalado com sucesso.",
    });

    Ok(model_path)
}

pub fn install_default_whisper_model() -> Result<PathBuf, VoiceError> {
    let install_root = default_local_model_root()
        .ok_or_else(|| {
            VoiceError::ModelInstallFailed(
                "Nao foi possivel resolver o diretorio LOCALAPPDATA para instalar o modelo.".into(),
            )
        })?
        .join("whisper");
    let model_path = install_root.join(DEFAULT_WHISPER_MODEL_NAME);

    if model_path.exists() {
        return Ok(model_path);
    }

    fs::create_dir_all(&install_root)
        .map_err(|error| VoiceError::ModelInstallFailed(error.to_string()))?;

    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "voice.model.install.started",
        raw_input: Some(DEFAULT_WHISPER_MODEL_URL),
        normalized_input: Some(DEFAULT_WHISPER_MODEL_NAME),
        action_kind: Some("whisper_model"),
        status: "started",
        details: "Download do modelo Whisper iniciado.",
    });

    let response = reqwest::blocking::get(DEFAULT_WHISPER_MODEL_URL)
        .and_then(|response| response.error_for_status())
        .map_err(|error| VoiceError::ModelInstallFailed(error.to_string()))?;
    let bytes = response
        .bytes()
        .map_err(|error| VoiceError::ModelInstallFailed(error.to_string()))?;

    fs::write(&model_path, &bytes)
        .map_err(|error| VoiceError::ModelInstallFailed(error.to_string()))?;

    if !model_path.exists() {
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "error",
            event: "voice.model.install.failed",
            raw_input: Some(DEFAULT_WHISPER_MODEL_URL),
            normalized_input: Some(DEFAULT_WHISPER_MODEL_NAME),
            action_kind: Some("whisper_model"),
            status: "failed",
            details: "Modelo Whisper nao encontrado apos o download.",
        });
        return Err(VoiceError::ModelInstallFailed(
            "Modelo Whisper nao encontrado apos o download.".into(),
        ));
    }

    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "voice.model.install.succeeded",
        raw_input: Some(DEFAULT_WHISPER_MODEL_URL),
        normalized_input: Some(DEFAULT_WHISPER_MODEL_NAME),
        action_kind: Some("whisper_model"),
        status: "succeeded",
        details: "Modelo Whisper instalado com sucesso.",
    });

    Ok(model_path)
}

pub trait HotwordDetector: Send {
    fn accept_audio(&mut self, data: &[i16]) -> Result<Option<String>, VoiceError>;
    fn reset(&mut self);
}

pub trait SttEngine: Send {
    fn accept_audio(&mut self, data: &[i16]) -> Result<Option<String>, VoiceError>;
    fn flush_text(&mut self) -> Result<Option<String>, VoiceError>;
}

pub trait TtsEngine: Send + Sync {
    fn speak(&self, text: &str) -> Result<(), VoiceError>;
}

pub trait VoiceEventSink: Send + Sync {
    fn emit_status(&self, payload: VoiceStatusPayload);
    fn emit_transcript(&self, payload: VoiceTranscriptPayload);
    fn emit_proposed_action(&self, payload: VoiceProposedActionPayload);
    fn emit_result(&self, payload: VoiceResultPayload);
    fn emit_error(&self, payload: VoiceErrorPayload);
}

#[derive(Clone)]
struct TauriVoiceEventSink {
    app_handle: AppHandle,
    snapshot: Arc<Mutex<VoiceUiSnapshot>>,
    overlay_generation: Arc<AtomicU64>,
}

impl TauriVoiceEventSink {
    fn new(app_handle: AppHandle, snapshot: Arc<Mutex<VoiceUiSnapshot>>) -> Self {
        Self {
            app_handle,
            snapshot,
            overlay_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn update_snapshot(&self, mut update: impl FnMut(&mut VoiceUiSnapshot)) {
        if let Ok(mut snapshot) = self.snapshot.lock() {
            update(&mut snapshot);
        }
    }

    fn show_overlay(&self) {
        self.overlay_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(window) = self.app_handle.get_webview_window(OVERLAY_WINDOW_LABEL) {
            let _ = window.move_window(Position::BottomRight);
            let _ = window.show();
        }
        self.update_snapshot(|snapshot| {
            snapshot.overlay_visible = true;
        });
    }

    fn hide_overlay_now(&self) {
        self.overlay_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(window) = self.app_handle.get_webview_window(OVERLAY_WINDOW_LABEL) {
            let _ = window.hide();
        }
        self.update_snapshot(|snapshot| {
            snapshot.overlay_visible = false;
        });
    }

    fn schedule_overlay_hide(&self) {
        let next_generation = self.overlay_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let generation = self.overlay_generation.clone();
        let snapshot = self.snapshot.clone();
        let app_handle = self.app_handle.clone();

        thread::spawn(move || {
            thread::sleep(OVERLAY_HIDE_DELAY);
            if generation.load(Ordering::SeqCst) != next_generation {
                return;
            }

            if let Some(window) = app_handle.get_webview_window(OVERLAY_WINDOW_LABEL) {
                let _ = window.hide();
            }

            if let Ok(mut snapshot) = snapshot.lock() {
                snapshot.overlay_visible = false;
            }
        });
    }
}

impl VoiceEventSink for TauriVoiceEventSink {
    fn emit_status(&self, payload: VoiceStatusPayload) {
        self.update_snapshot(|snapshot| {
            snapshot.state = payload.state.clone();
            snapshot.status_message = payload.message.clone();
            if payload.state == VoiceSessionState::ListeningCommand {
                snapshot.hotword_detected_at = Some(now_unix_ms() as u64);
            }
        });

        match payload.state {
            VoiceSessionState::ListeningCommand
            | VoiceSessionState::ReviewingAction
            | VoiceSessionState::AwaitingConfirmation
            | VoiceSessionState::Executing
            | VoiceSessionState::SpeakingResult
            | VoiceSessionState::ErrorRecovery => self.show_overlay(),
            VoiceSessionState::Stopped => self.hide_overlay_now(),
            VoiceSessionState::IdleHotword => {}
        }

        let _ = self.app_handle.emit("voice/status", payload);
    }

    fn emit_transcript(&self, payload: VoiceTranscriptPayload) {
        self.update_snapshot(|snapshot| {
            snapshot.last_transcript = Some(payload.clone());
        });
        let _ = self.app_handle.emit("voice/transcript", payload);
    }

    fn emit_proposed_action(&self, payload: VoiceProposedActionPayload) {
        self.update_snapshot(|snapshot| {
            snapshot.last_action = Some(payload.clone());
        });
        let _ = self.app_handle.emit("voice/proposed_action", payload);
    }

    fn emit_result(&self, payload: VoiceResultPayload) {
        self.update_snapshot(|snapshot| {
            snapshot.last_result = Some(payload.clone());
        });
        self.schedule_overlay_hide();
        let _ = self.app_handle.emit("voice/result", payload);
    }

    fn emit_error(&self, payload: VoiceErrorPayload) {
        self.update_snapshot(|snapshot| {
            snapshot.last_error = Some(payload.clone());
        });
        let _ = self.app_handle.emit("voice/error", payload);
    }
}

pub struct WindowsTtsEngine;

impl TtsEngine for WindowsTtsEngine {
    fn speak(&self, text: &str) -> Result<(), VoiceError> {
        let escaped = text.replace('\'', "''");
        Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; $s.Speak('{escaped}')"
                ),
            ])
            .status()
            .map_err(|error| VoiceError::TtsFailed(error.to_string()))
            .and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(VoiceError::TtsFailed(
                        "PowerShell retornou erro ao falar o texto.".into(),
                    ))
                }
            })
    }
}

struct SilentTtsEngine;

impl TtsEngine for SilentTtsEngine {
    fn speak(&self, _text: &str) -> Result<(), VoiceError> {
        Ok(())
    }
}

fn create_tts_engine() -> Arc<dyn TtsEngine> {
    match std::env::var("WINVOICE_TTS_MODE")
        .unwrap_or_else(|_| "windows".into())
        .to_lowercase()
        .as_str()
    {
        "off" | "silent" | "disabled" => Arc::new(SilentTtsEngine),
        _ => Arc::new(WindowsTtsEngine),
    }
}

struct VoskHotwordDetector {
    recognizer: Recognizer,
    hotword: String,
}

impl VoskHotwordDetector {
    fn new(model: &Model, sample_rate: f32, hotword: &str) -> Result<Self, VoiceError> {
        let recognizer = Recognizer::new_with_grammar(model, sample_rate, &[hotword, "[unk]"])
            .ok_or_else(|| {
                VoiceError::VoskInitFailed("Nao foi possivel criar recognizer da hotword.".into())
            })?;
        Ok(Self {
            recognizer,
            hotword: hotword.to_lowercase(),
        })
    }
}

impl HotwordDetector for VoskHotwordDetector {
    fn accept_audio(&mut self, data: &[i16]) -> Result<Option<String>, VoiceError> {
        let state = self
            .recognizer
            .accept_waveform(data)
            .map_err(|error| VoiceError::RecognitionFailed(error.to_string()))?;

        let partial = self.recognizer.partial_result().partial.to_lowercase();
        if partial.contains(&self.hotword) {
            self.recognizer.reset();
            return Ok(Some(self.hotword.clone()));
        }

        if matches!(state, DecodingState::Finalized) {
            let text = extract_complete_text(self.recognizer.result());
            self.recognizer.reset();
            if text.contains(&self.hotword) {
                return Ok(Some(self.hotword.clone()));
            }
        }

        Ok(None)
    }

    fn reset(&mut self) {
        self.recognizer.reset();
    }
}

struct VoskRecognizerEngine {
    recognizer: Recognizer,
    last_partial: Option<String>,
    last_logged_partial: Option<String>,
    purpose: TranscriptPurpose,
}

#[derive(Debug, Clone, Copy)]
enum TranscriptPurpose {
    Command,
    Confirmation,
}

impl VoskRecognizerEngine {
    fn new(model: &Model, sample_rate: f32) -> Result<Self, VoiceError> {
        let mut recognizer = Recognizer::new(model, sample_rate).ok_or_else(|| {
            VoiceError::VoskInitFailed("Nao foi possivel criar recognizer do comando.".into())
        })?;
        recognizer.set_max_alternatives(5);
        recognizer.set_words(true);
        recognizer.set_partial_words(true);
        Ok(Self {
            recognizer,
            last_partial: None,
            last_logged_partial: None,
            purpose: TranscriptPurpose::Command,
        })
    }

    fn new_with_grammar(
        model: &Model,
        sample_rate: f32,
        grammar: &[&str],
        context: &str,
    ) -> Result<Self, VoiceError> {
        let mut recognizer =
            Recognizer::new_with_grammar(model, sample_rate, grammar).ok_or_else(|| {
                VoiceError::VoskInitFailed(format!(
                    "Nao foi possivel criar recognizer de {context}."
                ))
            })?;
        recognizer.set_max_alternatives(5);
        recognizer.set_words(true);
        recognizer.set_partial_words(true);
        Ok(Self {
            recognizer,
            last_partial: None,
            last_logged_partial: None,
            purpose: TranscriptPurpose::Confirmation,
        })
    }
}

impl SttEngine for VoskRecognizerEngine {
    fn accept_audio(&mut self, data: &[i16]) -> Result<Option<String>, VoiceError> {
        let state = self
            .recognizer
            .accept_waveform(data)
            .map_err(|error| VoiceError::RecognitionFailed(error.to_string()))?;

        let partial = normalize_phrase(&self.recognizer.partial_result().partial);
        if !partial.is_empty() {
            if self.last_logged_partial.as_deref() != Some(partial.as_str()) {
                log_stt_recognition(
                    "vosk",
                    self.purpose,
                    "partial",
                    &partial,
                    "Parcial do Vosk.",
                );
                self.last_logged_partial = Some(partial.clone());
            }
            self.last_partial = Some(partial);
        }

        if matches!(state, DecodingState::Finalized) {
            let text = select_transcript_candidate(self.recognizer.result(), self.purpose);
            let recognized = text.or_else(|| self.last_partial.take());
            if let Some(text) = recognized.as_deref() {
                log_stt_recognition(
                    "vosk",
                    self.purpose,
                    "final",
                    text,
                    "Resultado final do Vosk.",
                );
            }
            self.recognizer.reset();
            self.last_partial = None;
            self.last_logged_partial = None;
            return Ok(recognized);
        }

        Ok(None)
    }

    fn flush_text(&mut self) -> Result<Option<String>, VoiceError> {
        let text = select_transcript_candidate(self.recognizer.final_result(), self.purpose);
        let recognized = text.or_else(|| self.last_partial.take());
        if let Some(text) = recognized.as_deref() {
            log_stt_recognition(
                "vosk",
                self.purpose,
                "flush",
                text,
                "Resultado forçado por timeout no Vosk.",
            );
        }
        self.recognizer.reset();
        self.last_partial = None;
        self.last_logged_partial = None;
        Ok(recognized)
    }
}

struct WhisperRecognizerEngine {
    context: Arc<WhisperContext>,
    sample_rate: f32,
    language: String,
    purpose: TranscriptPurpose,
    buffered_audio: Vec<i16>,
}

impl WhisperRecognizerEngine {
    fn new(
        context: Arc<WhisperContext>,
        sample_rate: f32,
        language: &str,
        purpose: TranscriptPurpose,
    ) -> Self {
        Self {
            context,
            sample_rate,
            language: whisper_language_code(language),
            purpose,
            buffered_audio: Vec::new(),
        }
    }

    fn transcribe_buffer(&mut self) -> Result<Option<String>, VoiceError> {
        if self.buffered_audio.is_empty() {
            return Ok(None);
        }

        let audio = resample_to_whisper_mono(&self.buffered_audio, self.sample_rate);
        self.buffered_audio.clear();

        if audio.is_empty() {
            return Ok(None);
        }

        let mut state = self
            .context
            .create_state()
            .map_err(|error| VoiceError::WhisperInitFailed(error.to_string()))?;
        let mut params = match self.purpose {
            TranscriptPurpose::Command => FullParams::new(SamplingStrategy::BeamSearch {
                beam_size: 3,
                patience: -1.0,
            }),
            TranscriptPurpose::Confirmation => {
                FullParams::new(SamplingStrategy::Greedy { best_of: 2 })
            }
        };
        params.set_language(Some(&self.language));
        params.set_translate(false);
        params.set_n_threads(available_threads());
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_no_context(true);
        params.set_single_segment(true);
        params.set_suppress_blank(true);
        params.set_initial_prompt(match self.purpose {
            TranscriptPurpose::Command => {
                "Comandos curtos em portugues do Brasil para abrir sites permitidos, pesquisar na web ou abrir URL validada."
            }
            TranscriptPurpose::Confirmation => "Responda apenas: sim, nao, cancelar ou sair.",
        });

        state
            .full(params, &audio)
            .map_err(|error| VoiceError::RecognitionFailed(error.to_string()))?;

        let transcript = normalize_phrase(
            &state
                .as_iter()
                .map(|segment| segment.to_string())
                .collect::<Vec<_>>()
                .join(" "),
        );

        if transcript.is_empty() {
            log_stt_recognition(
                "whisper",
                self.purpose,
                "empty",
                "",
                "Whisper nao retornou texto util.",
            );
            return Ok(None);
        }

        let repaired = match self.purpose {
            TranscriptPurpose::Command => {
                let transcript = repair_whisper_command(&transcript);
                if can_preview_browser_action(&transcript) || looks_like_action_command(&transcript)
                {
                    transcript
                } else {
                    repair_whisper_command(&transcript)
                }
            }
            TranscriptPurpose::Confirmation => repair_whisper_confirmation(&transcript),
        };

        log_stt_recognition(
            "whisper",
            self.purpose,
            "final",
            &repaired,
            "Resultado final do Whisper.",
        );

        Ok(Some(repaired))
    }
}

impl SttEngine for WhisperRecognizerEngine {
    fn accept_audio(&mut self, data: &[i16]) -> Result<Option<String>, VoiceError> {
        self.buffered_audio.extend_from_slice(data);
        Ok(None)
    }

    fn flush_text(&mut self) -> Result<Option<String>, VoiceError> {
        self.transcribe_buffer()
    }
}

pub struct VoiceSessionCoordinator {
    state: VoiceSessionState,
    hotword: String,
    sink: Arc<dyn VoiceEventSink>,
    tts: Arc<dyn TtsEngine>,
    browser: Arc<dyn BrowserLauncher>,
    pending_command: Option<String>,
    pending_action: Option<BrowserAction>,
    command_retry_count: u8,
    confirmation_retry_count: u8,
}

impl VoiceSessionCoordinator {
    pub fn new(
        hotword: impl Into<String>,
        sink: Arc<dyn VoiceEventSink>,
        tts: Arc<dyn TtsEngine>,
        browser: Arc<dyn BrowserLauncher>,
    ) -> Self {
        Self {
            state: VoiceSessionState::Stopped,
            hotword: hotword.into(),
            sink,
            tts,
            browser,
            pending_command: None,
            pending_action: None,
            command_retry_count: 0,
            confirmation_retry_count: 0,
        }
    }

    pub fn current_state(&self) -> VoiceSessionState {
        self.state.clone()
    }

    pub fn start_loop(&mut self) {
        self.reset_session();
        self.state = VoiceSessionState::IdleHotword;
        self.emit_status(format!("Diga '{}' para ativar.", self.hotword));
    }

    pub fn stop_loop(&mut self) {
        self.reset_session();
        self.state = VoiceSessionState::Stopped;
        self.emit_status("Loop de voz parado.".into());
    }

    pub fn on_hotword_detected(&mut self) -> Result<(), VoiceError> {
        if self.state != VoiceSessionState::IdleHotword {
            return Ok(());
        }

        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "voice.hotword.detected",
            raw_input: Some(&self.hotword),
            normalized_input: Some(&self.hotword),
            action_kind: None,
            status: "detected",
            details: "Hotword detectada pelo pipeline de voz.",
        });

        self.state = VoiceSessionState::ListeningCommand;
        self.command_retry_count = 0;
        self.emit_status("Hotword detectada. O que voce deseja que eu faca?".into());
        self.speak_logged("O que voce deseja que eu faca?")
    }

    pub fn on_command_transcribed(&mut self, transcript: String) -> Result<(), VoiceError> {
        if self.state != VoiceSessionState::ListeningCommand {
            return Ok(());
        }

        let normalized = normalize_phrase(&transcript);
        self.emit_transcript("command", transcript.clone());
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "voice.command.transcribed",
            raw_input: Some(&transcript),
            normalized_input: Some(&normalized),
            action_kind: None,
            status: "transcribed",
            details: "Comando principal reconhecido pelo STT.",
        });

        if normalized == "sair" {
            return self.cancel_and_return_to_idle("Comando cancelado.");
        }

        if normalized.is_empty() {
            return self.retry_or_abort_command("Nao entendi o comando principal.");
        }

        match preview_browser_action(&normalized) {
            Ok(action) => {
                self.pending_command = Some(normalized.clone());
                self.pending_action = Some(action.clone());
                self.state = VoiceSessionState::ReviewingAction;
                self.sink.emit_proposed_action(VoiceProposedActionPayload {
                    raw_input: normalized,
                    action,
                });
                self.state = VoiceSessionState::AwaitingConfirmation;
                self.confirmation_retry_count = 0;
                self.emit_status("Deseja que eu execute esse comando?".into());
                self.speak_logged("Deseja que eu execute esse comando?")
            }
            Err(BrowserActionError::AmbiguousCommand | BrowserActionError::UnsupportedCommand) => {
                self.retry_or_abort_command("Comando ambiguo para a policy atual.")
            }
            Err(error) => self.reject_command(error.to_string()),
        }
    }

    pub fn on_confirmation_transcribed(&mut self, transcript: String) -> Result<(), VoiceError> {
        if self.state != VoiceSessionState::AwaitingConfirmation {
            return Ok(());
        }

        let normalized = normalize_phrase(&transcript);
        self.emit_transcript("confirmation", transcript.clone());

        match parse_confirmation(&normalized) {
            ConfirmationDecision::Accept => {
                log_event(AuditEvent {
                    ts_unix_ms: now_unix_ms(),
                    level: "info",
                    event: "voice.confirmation.accepted",
                    raw_input: Some(&transcript),
                    normalized_input: Some(&normalized),
                    action_kind: self.pending_action.as_ref().map(browser_action_kind),
                    status: "accepted",
                    details: "Confirmacao positiva reconhecida.",
                });
                self.execute_pending_action()
            }
            ConfirmationDecision::Reject => {
                log_event(AuditEvent {
                    ts_unix_ms: now_unix_ms(),
                    level: "info",
                    event: "voice.confirmation.rejected",
                    raw_input: Some(&transcript),
                    normalized_input: Some(&normalized),
                    action_kind: self.pending_action.as_ref().map(browser_action_kind),
                    status: "rejected",
                    details: "Confirmacao negativa reconhecida.",
                });
                self.cancel_and_return_to_idle("Comando cancelado.")
            }
            ConfirmationDecision::Unknown => {
                log_event(AuditEvent {
                    ts_unix_ms: now_unix_ms(),
                    level: "warn",
                    event: "voice.confirmation.unrecognized",
                    raw_input: Some(&transcript),
                    normalized_input: Some(&normalized),
                    action_kind: self.pending_action.as_ref().map(browser_action_kind),
                    status: "rejected",
                    details: "Confirmacao nao reconhecida.",
                });
                self.confirmation_retry_count += 1;
                if self.confirmation_retry_count <= 2 {
                    self.state = VoiceSessionState::ErrorRecovery;
                    self.emit_error("Nao entendi a confirmacao. Diga sim ou nao.".into());
                    self.speak_logged("Nao entendi a confirmacao. Diga sim ou nao.")?;
                    self.state = VoiceSessionState::AwaitingConfirmation;
                    self.emit_status("Aguardando confirmacao por voz.".into());
                    Ok(())
                } else {
                    self.cancel_and_return_to_idle(
                        "Confirmacao cancelada por falta de entendimento.",
                    )
                }
            }
        }
    }

    pub fn on_runtime_error(&mut self, message: &str) {
        self.state = VoiceSessionState::ErrorRecovery;
        self.emit_error(message.into());
        self.sink.emit_result(VoiceResultPayload {
            state: self.state.clone(),
            message: message.into(),
            action: self.pending_action.clone(),
        });
        self.return_to_idle("Diga 'computador' para ativar novamente.");
    }

    fn execute_pending_action(&mut self) -> Result<(), VoiceError> {
        let raw_input = self
            .pending_command
            .clone()
            .ok_or_else(|| VoiceError::BrowserPolicy("Comando pendente indisponivel.".into()))?;
        let pending_action = self.pending_action.clone();

        self.state = VoiceSessionState::Executing;
        self.emit_status("Executando comando aprovado...".into());

        let result = execute_browser_action(&raw_input, self.browser.as_ref())
            .map_err(|error| VoiceError::BrowserPolicy(error.to_string()))?;

        self.state = VoiceSessionState::SpeakingResult;
        self.sink.emit_result(VoiceResultPayload {
            state: self.state.clone(),
            message: result.message.clone(),
            action: pending_action,
        });

        let speak_result = self.speak_logged(&result.message);
        self.return_to_idle("Diga 'computador' para ativar novamente.");
        speak_result
    }

    fn reject_command(&mut self, message: String) -> Result<(), VoiceError> {
        self.state = VoiceSessionState::ErrorRecovery;
        self.emit_error(message.clone());
        self.sink.emit_result(VoiceResultPayload {
            state: self.state.clone(),
            message: message.clone(),
            action: self.pending_action.clone(),
        });
        let speak_result = self.speak_logged(&message);
        self.return_to_idle("Diga 'computador' para ativar novamente.");
        speak_result
    }

    fn retry_or_abort_command(&mut self, message: &str) -> Result<(), VoiceError> {
        self.command_retry_count += 1;
        if self.command_retry_count <= 1 {
            self.state = VoiceSessionState::ErrorRecovery;
            self.emit_error(message.into());
            self.speak_logged("Repita o comando por voz.")?;
            self.state = VoiceSessionState::ListeningCommand;
            self.emit_status("Repita o comando por voz.".into());
            Ok(())
        } else {
            self.state = VoiceSessionState::ErrorRecovery;
            self.emit_error("Nao consegui entender o comando. Voltando ao modo de espera.".into());
            let speak_result =
                self.speak_logged("Nao consegui entender o comando. Voltando ao modo de espera.");
            self.return_to_idle("Diga 'computador' para ativar novamente.");
            speak_result
        }
    }

    fn cancel_and_return_to_idle(&mut self, message: &str) -> Result<(), VoiceError> {
        self.state = VoiceSessionState::SpeakingResult;
        self.sink.emit_result(VoiceResultPayload {
            state: self.state.clone(),
            message: message.into(),
            action: self.pending_action.clone(),
        });
        let speak_result = self.speak_logged(message);
        self.return_to_idle("Diga 'computador' para ativar novamente.");
        speak_result
    }

    fn return_to_idle(&mut self, message: &str) {
        self.reset_session();
        self.state = VoiceSessionState::IdleHotword;
        self.emit_status(message.into());
    }

    fn emit_status(&self, message: String) {
        self.sink.emit_status(VoiceStatusPayload {
            state: self.state.clone(),
            message,
        });
    }

    fn emit_transcript(&self, stage: &str, text: String) {
        self.sink.emit_transcript(VoiceTranscriptPayload {
            stage: stage.into(),
            text,
        });
    }

    fn emit_error(&self, message: String) {
        self.sink.emit_error(VoiceErrorPayload {
            state: self.state.clone(),
            message,
        });
    }

    fn speak_logged(&self, message: &str) -> Result<(), VoiceError> {
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "voice.tts.started",
            raw_input: Some(message),
            normalized_input: Some(message),
            action_kind: None,
            status: "started",
            details: "TTS iniciado para o fluxo de voz.",
        });

        self.tts.speak(message)?;

        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "voice.tts.finished",
            raw_input: Some(message),
            normalized_input: Some(message),
            action_kind: None,
            status: "finished",
            details: "TTS finalizado para o fluxo de voz.",
        });

        Ok(())
    }

    fn reset_session(&mut self) {
        self.pending_command = None;
        self.pending_action = None;
        self.command_retry_count = 0;
        self.confirmation_retry_count = 0;
    }
}

struct VoiceWorker {
    coordinator: Arc<Mutex<VoiceSessionCoordinator>>,
    hotword_detector: Option<Box<dyn HotwordDetector>>,
    command_engine: Option<Box<dyn SttEngine>>,
    confirmation_engine: Option<Box<dyn SttEngine>>,
    command_deadline: Option<Instant>,
    confirmation_deadline: Option<Instant>,
    ignore_audio_until: Option<Instant>,
    audio_rx: Option<Receiver<Vec<i16>>>,
    _audio_stream: Option<Stream>,
    vosk_model: Option<Arc<Model>>,
    whisper_context: Option<Arc<WhisperContext>>,
    stt_engine: SttEngineKind,
    sample_rate: Option<f32>,
    language: String,
    command_speech_started_at: Option<Instant>,
    command_last_voice_at: Option<Instant>,
    confirmation_speech_started_at: Option<Instant>,
    confirmation_last_voice_at: Option<Instant>,
}

impl VoiceWorker {
    fn build(
        app_handle: AppHandle,
        mode: VoiceRuntimeMode,
        snapshot: Arc<Mutex<VoiceUiSnapshot>>,
    ) -> Result<Self, VoiceError> {
        let sink: Arc<dyn VoiceEventSink> =
            Arc::new(TauriVoiceEventSink::new(app_handle, snapshot));
        let tts = create_tts_engine();
        let browser: Arc<dyn BrowserLauncher> = Arc::new(SystemBrowserLauncher::from_env());

        match mode {
            VoiceRuntimeMode::Simulated => {
                let mut coordinator =
                    VoiceSessionCoordinator::new("computador", sink, tts, browser);
                coordinator.start_loop();
                Ok(Self {
                    coordinator: Arc::new(Mutex::new(coordinator)),
                    hotword_detector: None,
                    command_engine: None,
                    confirmation_engine: None,
                    command_deadline: None,
                    confirmation_deadline: None,
                    ignore_audio_until: None,
                    audio_rx: None,
                    _audio_stream: None,
                    vosk_model: None,
                    whisper_context: None,
                    stt_engine: SttEngineKind::Vosk,
                    sample_rate: None,
                    language: "pt-BR".into(),
                    command_speech_started_at: None,
                    command_last_voice_at: None,
                    confirmation_speech_started_at: None,
                    confirmation_last_voice_at: None,
                })
            }
            VoiceRuntimeMode::Live => {
                let config = VoiceConfig::from_env()?;
                log_event(AuditEvent {
                    ts_unix_ms: now_unix_ms(),
                    level: "info",
                    event: "voice.runtime.configured",
                    raw_input: Some(&config.hotword),
                    normalized_input: Some(&config.language),
                    action_kind: Some(config.stt_engine.label()),
                    status: "ready",
                    details: "Pipeline de voz configurado em modo live.",
                });

                let vosk_model = Arc::new(
                    Model::new(path_as_str(&config.vosk_model_path)?).ok_or_else(|| {
                        VoiceError::VoskInitFailed(
                            "Nao foi possivel carregar o modelo do Vosk.".into(),
                        )
                    })?,
                );
                let whisper_context = if config.stt_engine == SttEngineKind::Whisper {
                    let whisper_model_path =
                        config.whisper_model_path.as_ref().ok_or_else(|| {
                            VoiceError::WhisperModelNotFound(default_whisper_model_path())
                        })?;
                    Some(Arc::new(
                        WhisperContext::new_with_params(
                            path_as_str(whisper_model_path)?,
                            WhisperContextParameters::default(),
                        )
                        .map_err(|error| VoiceError::WhisperInitFailed(error.to_string()))?,
                    ))
                } else {
                    None
                };

                let host = cpal::default_host();
                let device = host
                    .default_input_device()
                    .ok_or(VoiceError::NoInputDevice)?;
                let supported_config = device
                    .default_input_config()
                    .map_err(|error| VoiceError::InputConfig(error.to_string()))?;
                let sample_rate = supported_config.sample_rate() as f32;

                let (audio_tx, audio_rx) = mpsc::channel();
                let audio_stream = build_microphone_stream(device, supported_config, audio_tx)?;
                audio_stream
                    .play()
                    .map_err(|error| VoiceError::StreamPlay(error.to_string()))?;

                let hotword_detector = Box::new(VoskHotwordDetector::new(
                    vosk_model.as_ref(),
                    sample_rate,
                    &config.hotword,
                )?) as Box<dyn HotwordDetector>;

                let mut coordinator =
                    VoiceSessionCoordinator::new(config.hotword.clone(), sink, tts, browser);
                coordinator.start_loop();

                Ok(Self {
                    coordinator: Arc::new(Mutex::new(coordinator)),
                    hotword_detector: Some(hotword_detector),
                    command_engine: None,
                    confirmation_engine: None,
                    command_deadline: None,
                    confirmation_deadline: None,
                    ignore_audio_until: None,
                    audio_rx: Some(audio_rx),
                    _audio_stream: Some(audio_stream),
                    vosk_model: Some(vosk_model),
                    whisper_context,
                    stt_engine: config.stt_engine,
                    sample_rate: Some(sample_rate),
                    language: config.language,
                    command_speech_started_at: None,
                    command_last_voice_at: None,
                    confirmation_speech_started_at: None,
                    confirmation_last_voice_at: None,
                })
            }
        }
    }

    fn run(&mut self, rx: Receiver<VoiceWorkerCommand>) {
        loop {
            if let Err(error) = self.pump_audio() {
                self.handle_runtime_error(error);
            }

            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(VoiceWorkerCommand::Stop) => {
                    if let Ok(mut coordinator) = self.coordinator.lock() {
                        coordinator.stop_loop();
                    }
                    break;
                }
                Ok(VoiceWorkerCommand::InjectTranscript(text)) => {
                    if let Err(error) = self.handle_simulated_input(text) {
                        self.handle_runtime_error(error);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Err(error) = self.handle_deadlines() {
                        self.handle_runtime_error(error);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn pump_audio(&mut self) -> Result<(), VoiceError> {
        loop {
            let recv_result = match self.audio_rx.as_ref() {
                Some(audio_rx) => audio_rx.try_recv(),
                None => return Ok(()),
            };

            match recv_result {
                Ok(frame) => self.handle_audio_frame(frame)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.audio_rx = None;
                    return Ok(());
                }
            }
        }
    }

    fn handle_audio_frame(&mut self, frame: Vec<i16>) -> Result<(), VoiceError> {
        if self
            .ignore_audio_until
            .map(|until| Instant::now() < until)
            .unwrap_or(false)
        {
            return Ok(());
        }

        let state = self.current_state()?;
        match state {
            VoiceSessionState::IdleHotword => {
                if let Some(detector) = self.hotword_detector.as_mut() {
                    if detector.accept_audio(&frame)?.is_some() {
                        let next_state = {
                            let mut coordinator = self
                                .coordinator
                                .lock()
                                .map_err(|_| VoiceError::RuntimePoisoned)?;
                            coordinator.on_hotword_detected()?;
                            coordinator.current_state()
                        };
                        self.refresh_after_state_change(&next_state)?;
                    }
                }
            }
            VoiceSessionState::ListeningCommand => {
                if self.command_engine.is_none() {
                    self.command_engine = Some(self.create_command_engine()?);
                }
                self.track_speech_activity(&frame, true);

                if let Some(engine) = self.command_engine.as_mut() {
                    if let Some(text) = engine.accept_audio(&frame)? {
                        let next_state = {
                            let mut coordinator = self
                                .coordinator
                                .lock()
                                .map_err(|_| VoiceError::RuntimePoisoned)?;
                            coordinator.on_command_transcribed(text)?;
                            coordinator.current_state()
                        };
                        self.command_engine = None;
                        self.refresh_after_state_change(&next_state)?;
                    }
                }
            }
            VoiceSessionState::AwaitingConfirmation => {
                if self.confirmation_engine.is_none() {
                    self.confirmation_engine = Some(self.create_confirmation_engine()?);
                }
                self.track_speech_activity(&frame, false);

                if let Some(engine) = self.confirmation_engine.as_mut() {
                    if let Some(text) = engine.accept_audio(&frame)? {
                        let next_state = {
                            let mut coordinator = self
                                .coordinator
                                .lock()
                                .map_err(|_| VoiceError::RuntimePoisoned)?;
                            coordinator.on_confirmation_transcribed(text)?;
                            coordinator.current_state()
                        };
                        self.confirmation_engine = None;
                        self.refresh_after_state_change(&next_state)?;
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn handle_simulated_input(&mut self, text: String) -> Result<(), VoiceError> {
        let normalized = normalize_phrase(&text);
        let next_state = {
            let mut coordinator = self
                .coordinator
                .lock()
                .map_err(|_| VoiceError::RuntimePoisoned)?;

            match coordinator.current_state() {
                VoiceSessionState::IdleHotword => {
                    if normalized.contains(&coordinator.hotword) {
                        coordinator.on_hotword_detected()?;
                    }
                }
                VoiceSessionState::ListeningCommand => {
                    coordinator.on_command_transcribed(normalized)?;
                }
                VoiceSessionState::AwaitingConfirmation => {
                    coordinator.on_confirmation_transcribed(normalized)?;
                }
                _ => {}
            }

            coordinator.current_state()
        };

        self.refresh_after_state_change(&next_state)
    }

    fn handle_deadlines(&mut self) -> Result<(), VoiceError> {
        let state = self.current_state()?;
        match state {
            VoiceSessionState::ListeningCommand => {
                if self.should_flush_command_early() {
                    return self.flush_command_from_activity();
                }
                if self
                    .command_deadline
                    .map(|deadline| Instant::now() >= deadline)
                    .unwrap_or(false)
                {
                    let transcript = flush_pending_transcript(&mut self.command_engine)?;
                    let next_state = {
                        let mut coordinator = self
                            .coordinator
                            .lock()
                            .map_err(|_| VoiceError::RuntimePoisoned)?;
                        coordinator.on_command_transcribed(transcript)?;
                        coordinator.current_state()
                    };
                    self.command_engine = None;
                    self.refresh_after_state_change(&next_state)?;
                }
            }
            VoiceSessionState::AwaitingConfirmation => {
                if self.should_flush_confirmation_early() {
                    return self.flush_confirmation_from_activity();
                }
                if self
                    .confirmation_deadline
                    .map(|deadline| Instant::now() >= deadline)
                    .unwrap_or(false)
                {
                    let transcript = flush_pending_transcript(&mut self.confirmation_engine)?;
                    let next_state = {
                        let mut coordinator = self
                            .coordinator
                            .lock()
                            .map_err(|_| VoiceError::RuntimePoisoned)?;
                        coordinator.on_confirmation_transcribed(transcript)?;
                        coordinator.current_state()
                    };
                    self.confirmation_engine = None;
                    self.refresh_after_state_change(&next_state)?;
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn handle_runtime_error(&mut self, error: VoiceError) {
        let next_state = match self.coordinator.lock() {
            Ok(mut coordinator) => {
                coordinator.on_runtime_error(&error.to_string());
                coordinator.current_state()
            }
            Err(_) => VoiceSessionState::Stopped,
        };
        let _ = self.refresh_after_state_change(&next_state);
    }

    fn current_state(&self) -> Result<VoiceSessionState, VoiceError> {
        self.coordinator
            .lock()
            .map_err(|_| VoiceError::RuntimePoisoned)
            .map(|coordinator| coordinator.current_state())
    }

    fn refresh_after_state_change(&mut self, state: &VoiceSessionState) -> Result<(), VoiceError> {
        self.ignore_audio_until = Some(Instant::now() + AUDIO_GUARD_AFTER_TTS);

        match state {
            VoiceSessionState::IdleHotword => {
                self.command_engine = None;
                self.confirmation_engine = None;
                self.command_deadline = None;
                self.confirmation_deadline = None;
                if let Some(detector) = self.hotword_detector.as_mut() {
                    detector.reset();
                }
                self.command_speech_started_at = None;
                self.command_last_voice_at = None;
                self.confirmation_speech_started_at = None;
                self.confirmation_last_voice_at = None;
            }
            VoiceSessionState::ListeningCommand => {
                self.command_engine = None;
                self.confirmation_engine = None;
                self.command_deadline = Some(Instant::now() + COMMAND_TIMEOUT);
                self.confirmation_deadline = None;
                if let Some(detector) = self.hotword_detector.as_mut() {
                    detector.reset();
                }
                self.command_speech_started_at = None;
                self.command_last_voice_at = None;
                self.confirmation_speech_started_at = None;
                self.confirmation_last_voice_at = None;
            }
            VoiceSessionState::AwaitingConfirmation => {
                self.confirmation_engine = None;
                self.command_deadline = None;
                self.confirmation_deadline = Some(Instant::now() + CONFIRMATION_TIMEOUT);
                self.confirmation_speech_started_at = None;
                self.confirmation_last_voice_at = None;
            }
            VoiceSessionState::Stopped => {
                self.command_engine = None;
                self.confirmation_engine = None;
                self.command_deadline = None;
                self.confirmation_deadline = None;
                self.command_speech_started_at = None;
                self.command_last_voice_at = None;
                self.confirmation_speech_started_at = None;
                self.confirmation_last_voice_at = None;
            }
            _ => {}
        }

        Ok(())
    }

    fn track_speech_activity(&mut self, frame: &[i16], is_command: bool) {
        if !frame_has_voice(frame) {
            return;
        }

        let now = Instant::now();
        if is_command {
            if self.command_speech_started_at.is_none() {
                log_event(AuditEvent {
                    ts_unix_ms: now_unix_ms(),
                    level: "info",
                    event: "voice.capture.started",
                    raw_input: None,
                    normalized_input: None,
                    action_kind: Some("command"),
                    status: "started",
                    details: "Atividade de fala detectada para o comando.",
                });
                self.command_speech_started_at = Some(now);
            }
            self.command_last_voice_at = Some(now);
        } else {
            if self.confirmation_speech_started_at.is_none() {
                log_event(AuditEvent {
                    ts_unix_ms: now_unix_ms(),
                    level: "info",
                    event: "voice.capture.started",
                    raw_input: None,
                    normalized_input: None,
                    action_kind: Some("confirmation"),
                    status: "started",
                    details: "Atividade de fala detectada para a confirmacao.",
                });
                self.confirmation_speech_started_at = Some(now);
            }
            self.confirmation_last_voice_at = Some(now);
        }
    }

    fn should_flush_command_early(&self) -> bool {
        should_flush_from_activity(
            self.command_speech_started_at,
            self.command_last_voice_at,
            COMMAND_MIN_SPEECH_MS,
            COMMAND_END_SILENCE_MS,
        )
    }

    fn should_flush_confirmation_early(&self) -> bool {
        should_flush_from_activity(
            self.confirmation_speech_started_at,
            self.confirmation_last_voice_at,
            CONFIRMATION_MIN_SPEECH_MS,
            CONFIRMATION_END_SILENCE_MS,
        )
    }

    fn flush_command_from_activity(&mut self) -> Result<(), VoiceError> {
        let transcript = flush_pending_transcript(&mut self.command_engine)?;
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "voice.capture.flushed",
            raw_input: Some(&transcript),
            normalized_input: Some(&normalize_phrase(&transcript)),
            action_kind: Some("command"),
            status: "activity_end",
            details: "Comando fechado por fim de fala detectado localmente.",
        });
        let next_state = {
            let mut coordinator = self
                .coordinator
                .lock()
                .map_err(|_| VoiceError::RuntimePoisoned)?;
            coordinator.on_command_transcribed(transcript)?;
            coordinator.current_state()
        };
        self.command_engine = None;
        self.refresh_after_state_change(&next_state)
    }

    fn flush_confirmation_from_activity(&mut self) -> Result<(), VoiceError> {
        let transcript = flush_pending_transcript(&mut self.confirmation_engine)?;
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "voice.capture.flushed",
            raw_input: Some(&transcript),
            normalized_input: Some(&normalize_phrase(&transcript)),
            action_kind: Some("confirmation"),
            status: "activity_end",
            details: "Confirmacao fechada por fim de fala detectado localmente.",
        });
        let next_state = {
            let mut coordinator = self
                .coordinator
                .lock()
                .map_err(|_| VoiceError::RuntimePoisoned)?;
            coordinator.on_confirmation_transcribed(transcript)?;
            coordinator.current_state()
        };
        self.confirmation_engine = None;
        self.refresh_after_state_change(&next_state)
    }

    fn create_command_engine(&self) -> Result<Box<dyn SttEngine>, VoiceError> {
        let sample_rate = self.sample_rate.ok_or_else(|| {
            VoiceError::RuntimeStartFailed("Sample rate indisponivel para comando.".into())
        })?;

        match self.stt_engine {
            SttEngineKind::Vosk => {
                let model = self.vosk_model.as_ref().ok_or_else(|| {
                    VoiceError::RuntimeStartFailed("Modelo Vosk indisponivel para comando.".into())
                })?;
                Ok(Box::new(VoskRecognizerEngine::new(
                    model.as_ref(),
                    sample_rate,
                )?))
            }
            SttEngineKind::Whisper => {
                let context = self.whisper_context.as_ref().ok_or_else(|| {
                    VoiceError::RuntimeStartFailed(
                        "Modelo Whisper indisponivel para comando.".into(),
                    )
                })?;
                Ok(Box::new(WhisperRecognizerEngine::new(
                    context.clone(),
                    sample_rate,
                    &self.language,
                    TranscriptPurpose::Command,
                )))
            }
        }
    }

    fn create_confirmation_engine(&self) -> Result<Box<dyn SttEngine>, VoiceError> {
        let sample_rate = self.sample_rate.ok_or_else(|| {
            VoiceError::RuntimeStartFailed("Sample rate indisponivel para confirmacao.".into())
        })?;

        match self.stt_engine {
            SttEngineKind::Vosk => {
                let model = self.vosk_model.as_ref().ok_or_else(|| {
                    VoiceError::RuntimeStartFailed(
                        "Modelo Vosk indisponivel para confirmacao.".into(),
                    )
                })?;
                Ok(Box::new(VoskRecognizerEngine::new_with_grammar(
                    model.as_ref(),
                    sample_rate,
                    &["sim", "nao", "cancelar", "sair", "[unk]"],
                    "confirmacao",
                )?))
            }
            SttEngineKind::Whisper => {
                let context = self.whisper_context.as_ref().ok_or_else(|| {
                    VoiceError::RuntimeStartFailed(
                        "Modelo Whisper indisponivel para confirmacao.".into(),
                    )
                })?;
                Ok(Box::new(WhisperRecognizerEngine::new(
                    context.clone(),
                    sample_rate,
                    &self.language,
                    TranscriptPurpose::Confirmation,
                )))
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("Loop de voz nao esta em execucao.")]
    RuntimeNotRunning,
    #[error("Nao foi possivel inicializar o loop de voz: {0}")]
    RuntimeStartFailed(String),
    #[error("Canal do loop de voz foi encerrado.")]
    RuntimeChannelClosed,
    #[error("Estado interno do loop de voz ficou indisponivel.")]
    RuntimePoisoned,
    #[error("Modelo Vosk nao encontrado em {0}. Defina WINVOICE_VOSK_MODEL_PATH ou adicione um modelo local em assets/.")]
    VoskModelNotFound(PathBuf),
    #[error("Modelo Whisper nao encontrado em {0}. Defina WINVOICE_WHISPER_MODEL_PATH ou baixe um modelo local.")]
    WhisperModelNotFound(PathBuf),
    #[error("Caminho do modelo Vosk e invalido: {0}.")]
    ModelPathInvalid(PathBuf),
    #[error("Nenhum microfone padrao foi encontrado.")]
    NoInputDevice,
    #[error("Falha ao ler a configuracao do microfone: {0}")]
    InputConfig(String),
    #[error("Falha ao criar stream de audio: {0}")]
    StreamBuild(String),
    #[error("Falha ao iniciar stream de audio: {0}")]
    StreamPlay(String),
    #[error("Falha ao inicializar o recognizer Vosk: {0}")]
    VoskInitFailed(String),
    #[error("Falha ao inicializar o Whisper local: {0}")]
    WhisperInitFailed(String),
    #[error("Falha no reconhecimento de voz: {0}")]
    RecognitionFailed(String),
    #[error("Falha no sintetizador de voz: {0}")]
    TtsFailed(String),
    #[error("Falha ao instalar o modelo Vosk: {0}")]
    ModelInstallFailed(String),
    #[error("{0}")]
    BrowserPolicy(String),
}

fn path_as_str(path: &Path) -> Result<&str, VoiceError> {
    path.to_str()
        .ok_or_else(|| VoiceError::ModelPathInvalid(path.to_path_buf()))
}

fn extract_complete_text(result: CompleteResult<'_>) -> String {
    match result {
        CompleteResult::Single(single) => single.text.to_lowercase(),
        CompleteResult::Multiple(multiple) => multiple
            .alternatives
            .first()
            .map(|item| item.text.to_lowercase())
            .unwrap_or_default(),
    }
}

fn extract_complete_candidates(result: CompleteResult<'_>) -> Vec<String> {
    match result {
        CompleteResult::Single(single) => vec![normalize_phrase(single.text)],
        CompleteResult::Multiple(multiple) => multiple
            .alternatives
            .into_iter()
            .map(|item| normalize_phrase(item.text))
            .filter(|item| !item.is_empty())
            .collect(),
    }
}

fn select_transcript_candidate(
    result: CompleteResult<'_>,
    purpose: TranscriptPurpose,
) -> Option<String> {
    let candidates = extract_complete_candidates(result);
    if candidates.is_empty() {
        return None;
    }

    match purpose {
        TranscriptPurpose::Command => candidates
            .iter()
            .find(|candidate| can_preview_browser_action(candidate))
            .cloned()
            .or_else(|| {
                candidates
                    .iter()
                    .find(|candidate| looks_like_action_command(candidate))
                    .cloned()
            })
            .or_else(|| candidates.first().cloned()),
        TranscriptPurpose::Confirmation => candidates
            .iter()
            .find(|candidate| parse_confirmation(candidate) != ConfirmationDecision::Unknown)
            .cloned()
            .or_else(|| candidates.first().cloned()),
    }
}

fn flush_pending_transcript(engine: &mut Option<Box<dyn SttEngine>>) -> Result<String, VoiceError> {
    match engine.as_mut() {
        Some(engine) => Ok(engine.flush_text()?.unwrap_or_default()),
        None => Ok(String::new()),
    }
}

fn available_threads() -> i32 {
    std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(4)
        .min(4) as i32
}

fn log_stt_recognition(
    engine: &'static str,
    purpose: TranscriptPurpose,
    status: &'static str,
    raw_text: &str,
    details: &'static str,
) {
    let normalized = normalize_phrase(raw_text);
    let action_kind = match purpose {
        TranscriptPurpose::Command => {
            if engine == "whisper" {
                "whisper_command"
            } else {
                "vosk_command"
            }
        }
        TranscriptPurpose::Confirmation => {
            if engine == "whisper" {
                "whisper_confirmation"
            } else {
                "vosk_confirmation"
            }
        }
    };

    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "voice.stt.recognized",
        raw_input: Some(raw_text),
        normalized_input: Some(&normalized),
        action_kind: Some(action_kind),
        status,
        details,
    });
}

fn frame_has_voice(frame: &[i16]) -> bool {
    frame.iter().map(|sample| sample.abs()).max().unwrap_or(0) >= SPEECH_ACTIVITY_THRESHOLD
}

fn should_flush_from_activity(
    speech_started_at: Option<Instant>,
    last_voice_at: Option<Instant>,
    min_speech_ms: u64,
    end_silence_ms: u64,
) -> bool {
    let now = Instant::now();
    match (speech_started_at, last_voice_at) {
        (Some(started_at), Some(last_voice_at)) => {
            now.duration_since(started_at) >= Duration::from_millis(min_speech_ms)
                && now.duration_since(last_voice_at) >= Duration::from_millis(end_silence_ms)
        }
        _ => false,
    }
}

fn normalize_phrase(input: &str) -> String {
    input
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn whisper_language_code(language: &str) -> String {
    let normalized = normalize_phrase(language);
    if normalized.starts_with("pt") {
        "pt".into()
    } else {
        normalized
    }
}

fn resample_to_whisper_mono(input: &[i16], input_sample_rate: f32) -> Vec<f32> {
    let prepared_input = prepare_audio_for_stt(input);
    if prepared_input.is_empty() {
        return Vec::new();
    }

    let mut float_audio = vec![0.0f32; prepared_input.len()];
    if convert_integer_to_float_audio(&prepared_input, &mut float_audio).is_err() {
        return prepared_input
            .iter()
            .map(|sample| f32::from(*sample) / f32::from(i16::MAX))
            .collect();
    }

    let input_rate = input_sample_rate.max(1.0);
    let ratio = input_rate / WHISPER_SAMPLE_RATE as f32;

    if (ratio - 1.0).abs() < f32::EPSILON {
        return float_audio;
    }

    let output_len = ((float_audio.len() as f32) / ratio).max(1.0).round() as usize;
    let mut output = Vec::with_capacity(output_len);

    for index in 0..output_len {
        let position = index as f32 * ratio;
        let left_index = position.floor() as usize;
        let right_index = (left_index + 1).min(float_audio.len().saturating_sub(1));
        let blend = position - left_index as f32;
        let left = float_audio[left_index];
        let right = float_audio[right_index];
        output.push(left + (right - left) * blend);
    }

    output
}

fn prepare_audio_for_stt(input: &[i16]) -> Vec<i16> {
    let trimmed = trim_silence(input, 240);
    normalize_audio_gain(&trimmed, 12_000)
}

fn trim_silence(input: &[i16], threshold: i16) -> Vec<i16> {
    let start = input
        .iter()
        .position(|sample| sample.abs() >= threshold)
        .unwrap_or(0);
    let end = input
        .iter()
        .rposition(|sample| sample.abs() >= threshold)
        .map(|index| index + 1)
        .unwrap_or(input.len());

    if start >= end {
        return input.to_vec();
    }

    input[start..end].to_vec()
}

fn normalize_audio_gain(input: &[i16], target_peak: i16) -> Vec<i16> {
    let peak = input.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    if peak == 0 || peak >= target_peak {
        return input.to_vec();
    }

    let gain = target_peak as f32 / peak as f32;
    input
        .iter()
        .map(|sample| {
            let amplified = (*sample as f32 * gain)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32);
            amplified as i16
        })
        .collect()
}

fn repair_whisper_command(text: &str) -> String {
    let mut repaired = normalize_phrase(text);

    let replacements = [
        ("you tube", "youtube"),
        ("youtubi", "youtube"),
        ("youtubo", "youtube"),
        ("u tube", "youtube"),
        ("g one", "g1"),
        ("whats app", "whatsapp"),
        ("google maps", "google"),
    ];

    for (from, to) in replacements {
        repaired = repaired.replace(from, to);
    }

    repaired
}

fn repair_whisper_confirmation(text: &str) -> String {
    let repaired = normalize_phrase(text)
        .replace("não", "nao")
        .replace("sei", "sim")
        .replace("seem", "sim");

    if repaired.contains("sim") {
        "sim".into()
    } else if repaired.contains("nao") || repaired.contains("cancelar") || repaired.contains("sair")
    {
        "nao".into()
    } else {
        repaired
    }
}

fn looks_like_action_command(text: &str) -> bool {
    [
        "abrir",
        "acessar",
        "pesquisar",
        "procurar",
        "buscar",
        "site",
        "youtube",
        "google",
        "g1",
        "whatsapp",
        "instagram",
        "facebook",
        "http",
        "www",
    ]
    .iter()
    .any(|candidate| text.contains(candidate))
}

fn parse_confirmation(text: &str) -> ConfirmationDecision {
    if text.is_empty() {
        return ConfirmationDecision::Unknown;
    }

    if ["sim", "ok", "confirma", "executar", "pode"]
        .iter()
        .any(|candidate| text.contains(candidate))
    {
        return ConfirmationDecision::Accept;
    }

    if ["nao", "não", "cancelar", "sair"]
        .iter()
        .any(|candidate| text.contains(candidate))
    {
        return ConfirmationDecision::Reject;
    }

    ConfirmationDecision::Unknown
}

fn browser_action_kind(action: &BrowserAction) -> &'static str {
    match action {
        BrowserAction::AbrirSite { .. } => "abrir_site",
        BrowserAction::PesquisarWeb { .. } => "pesquisar_web",
        BrowserAction::AbrirUrlAllowlisted { .. } => "abrir_url_allowlisted",
    }
}

fn build_microphone_stream(
    device: cpal::Device,
    config: cpal::SupportedStreamConfig,
    tx: Sender<Vec<i16>>,
) -> Result<Stream, VoiceError> {
    let channels = config.channels();
    let err_fn = move |error| {
        eprintln!("Erro no stream de audio: {error}");
    };

    match config.sample_format() {
        SampleFormat::I8 => build_stream_for::<i8>(device, config, tx, channels, err_fn),
        SampleFormat::I16 => build_stream_for::<i16>(device, config, tx, channels, err_fn),
        SampleFormat::I32 => build_stream_for::<i32>(device, config, tx, channels, err_fn),
        SampleFormat::U16 => build_stream_for::<u16>(device, config, tx, channels, err_fn),
        SampleFormat::F32 => build_stream_for::<f32>(device, config, tx, channels, err_fn),
        other => Err(VoiceError::StreamBuild(format!(
            "Formato de audio nao suportado: {other:?}"
        ))),
    }
}

fn build_stream_for<T>(
    device: cpal::Device,
    config: cpal::SupportedStreamConfig,
    tx: Sender<Vec<i16>>,
    channels: cpal::ChannelCount,
    err_fn: impl Fn(cpal::StreamError) + Send + 'static,
) -> Result<Stream, VoiceError>
where
    T: Sample + ToSample<i16> + cpal::SizedSample,
{
    device
        .build_input_stream(
            &config.into(),
            move |data: &[T], _| {
                let mono = convert_to_mono_i16(data, channels);
                let _ = tx.send(mono);
            },
            err_fn,
            None,
        )
        .map_err(|error| VoiceError::StreamBuild(error.to_string()))
}

fn convert_to_mono_i16<T>(input: &[T], channels: cpal::ChannelCount) -> Vec<i16>
where
    T: Sample + ToSample<i16>,
{
    let converted: Vec<i16> = input.iter().map(|sample| sample.to_sample()).collect();
    if channels <= 1 {
        return converted;
    }

    converted
        .chunks_exact(channels as usize)
        .map(|chunk| {
            let sum: i32 = chunk.iter().map(|value| i32::from(*value)).sum();
            (sum / i32::from(channels)) as i16
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{clear_thread_log_path, set_thread_log_path};
    use serde_json::Value;
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, Mutex, OnceLock},
        time::{SystemTime, UNIX_EPOCH},
    };
    use vosk::{Alternative, CompleteResultMultiple, CompleteResultSingle};

    #[derive(Clone, Default)]
    struct FakeBrowserLauncher {
        opened_urls: Arc<Mutex<Vec<String>>>,
    }

    impl BrowserLauncher for FakeBrowserLauncher {
        fn open(&self, url: &str) -> Result<(), BrowserActionError> {
            self.opened_urls.lock().unwrap().push(url.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        statuses: Mutex<Vec<VoiceStatusPayload>>,
        transcripts: Mutex<Vec<VoiceTranscriptPayload>>,
        proposals: Mutex<Vec<VoiceProposedActionPayload>>,
        results: Mutex<Vec<VoiceResultPayload>>,
        errors: Mutex<Vec<VoiceErrorPayload>>,
    }

    impl VoiceEventSink for RecordingSink {
        fn emit_status(&self, payload: VoiceStatusPayload) {
            self.statuses.lock().unwrap().push(payload);
        }

        fn emit_transcript(&self, payload: VoiceTranscriptPayload) {
            self.transcripts.lock().unwrap().push(payload);
        }

        fn emit_proposed_action(&self, payload: VoiceProposedActionPayload) {
            self.proposals.lock().unwrap().push(payload);
        }

        fn emit_result(&self, payload: VoiceResultPayload) {
            self.results.lock().unwrap().push(payload);
        }

        fn emit_error(&self, payload: VoiceErrorPayload) {
            self.errors.lock().unwrap().push(payload);
        }
    }

    struct NoopTts;

    impl TtsEngine for NoopTts {
        fn speak(&self, _text: &str) -> Result<(), VoiceError> {
            Ok(())
        }
    }

    struct FailingTts;

    impl TtsEngine for FailingTts {
        fn speak(&self, _text: &str) -> Result<(), VoiceError> {
            Err(VoiceError::TtsFailed("Falha simulada de TTS.".into()))
        }
    }

    struct FakeSttEngine {
        flushed_text: Option<String>,
    }

    impl SttEngine for FakeSttEngine {
        fn accept_audio(&mut self, _data: &[i16]) -> Result<Option<String>, VoiceError> {
            Ok(None)
        }

        fn flush_text(&mut self) -> Result<Option<String>, VoiceError> {
            Ok(self.flushed_text.take())
        }
    }

    fn make_coordinator(
        sink: Arc<RecordingSink>,
        tts: Arc<dyn TtsEngine>,
        browser: Arc<dyn BrowserLauncher>,
    ) -> VoiceSessionCoordinator {
        VoiceSessionCoordinator::new("computador", sink, tts, browser)
    }

    fn unique_log_path(test_name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("winvoice-voice-{test_name}-{unique}.jsonl"))
    }

    fn log_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    #[test]
    fn parses_confirmation_variants() {
        assert_eq!(parse_confirmation("sim"), ConfirmationDecision::Accept);
        assert_eq!(
            parse_confirmation("ok pode executar"),
            ConfirmationDecision::Accept
        );
        assert_eq!(parse_confirmation("nao"), ConfirmationDecision::Reject);
        assert_eq!(parse_confirmation("não"), ConfirmationDecision::Reject);
        assert_eq!(
            parse_confirmation("cancelar agora"),
            ConfirmationDecision::Reject
        );
        assert_eq!(parse_confirmation("talvez"), ConfirmationDecision::Unknown);
    }

    #[test]
    fn normalize_phrase_compacts_whitespace() {
        assert_eq!(
            normalize_phrase("  abrir   o   youtube  "),
            "abrir o youtube"
        );
    }

    #[test]
    fn prepare_audio_for_stt_trims_silence_and_boosts_low_volume() {
        let prepared = prepare_audio_for_stt(&[0, 0, 120, 300, 150, 0, 0]);

        assert!(!prepared.is_empty());
        assert!(prepared.first().copied().unwrap_or_default().abs() >= 240);
        assert!(prepared.iter().any(|sample| sample.abs() >= 12_000));
    }

    #[test]
    fn speech_activity_flushes_after_voice_and_silence_window() {
        let started_at = Instant::now() - Duration::from_millis(1200);
        let last_voice_at = Instant::now() - Duration::from_millis(950);

        assert!(should_flush_from_activity(
            Some(started_at),
            Some(last_voice_at),
            COMMAND_MIN_SPEECH_MS,
            COMMAND_END_SILENCE_MS
        ));
    }

    #[test]
    fn flush_pending_transcript_uses_best_effort_text() {
        let mut engine: Option<Box<dyn SttEngine>> = Some(Box::new(FakeSttEngine {
            flushed_text: Some("abrir o youtube".into()),
        }));

        let transcript = flush_pending_transcript(&mut engine).unwrap();

        assert_eq!(transcript, "abrir o youtube");
    }

    #[test]
    fn flush_pending_transcript_falls_back_to_empty_string() {
        let mut engine: Option<Box<dyn SttEngine>> =
            Some(Box::new(FakeSttEngine { flushed_text: None }));

        let transcript = flush_pending_transcript(&mut engine).unwrap();

        assert_eq!(transcript, "");
    }

    #[test]
    fn command_selection_prefers_candidate_that_matches_policy() {
        let result = CompleteResult::Multiple(CompleteResultMultiple {
            alternatives: vec![
                Alternative {
                    confidence: 0.72,
                    result: vec![],
                    text: "abrir o youtubo",
                },
                Alternative {
                    confidence: 0.63,
                    result: vec![],
                    text: "abrir o youtube",
                },
            ],
        });

        let selected = select_transcript_candidate(result, TranscriptPurpose::Command);

        assert_eq!(selected.as_deref(), Some("abrir o youtube"));
    }

    #[test]
    fn confirmation_selection_prefers_clear_yes_or_no() {
        let result = CompleteResult::Multiple(CompleteResultMultiple {
            alternatives: vec![
                Alternative {
                    confidence: 0.82,
                    result: vec![],
                    text: "se",
                },
                Alternative {
                    confidence: 0.74,
                    result: vec![],
                    text: "sim",
                },
            ],
        });

        let selected = select_transcript_candidate(result, TranscriptPurpose::Confirmation);

        assert_eq!(selected.as_deref(), Some("sim"));
    }

    #[test]
    fn single_result_candidate_is_normalized() {
        let result = CompleteResult::Single(CompleteResultSingle {
            speaker_info: None,
            result: vec![],
            text: "  Abrir   o Youtube  ",
        });

        let selected = select_transcript_candidate(result, TranscriptPurpose::Command);

        assert_eq!(selected.as_deref(), Some("abrir o youtube"));
    }

    #[test]
    fn positive_voice_flow_executes_safe_action() {
        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator = make_coordinator(
            sink.clone(),
            Arc::new(NoopTts),
            browser.clone() as Arc<dyn BrowserLauncher>,
        );

        coordinator.start_loop();
        coordinator.on_hotword_detected().unwrap();
        coordinator
            .on_command_transcribed("abrir o youtube".into())
            .unwrap();
        coordinator
            .on_confirmation_transcribed("sim".into())
            .unwrap();

        assert_eq!(coordinator.current_state(), VoiceSessionState::IdleHotword);
        assert_eq!(
            browser.opened_urls.lock().unwrap().as_slice(),
            ["https://www.youtube.com"]
        );
        assert_eq!(sink.proposals.lock().unwrap().len(), 1);
        assert_eq!(
            sink.results.lock().unwrap().last().unwrap().message,
            "Acao web executada com sucesso."
        );
    }

    #[test]
    fn negative_confirmation_cancels_action() {
        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator = make_coordinator(
            sink.clone(),
            Arc::new(NoopTts),
            browser.clone() as Arc<dyn BrowserLauncher>,
        );

        coordinator.start_loop();
        coordinator.on_hotword_detected().unwrap();
        coordinator
            .on_command_transcribed("pesquisar por previsao do tempo".into())
            .unwrap();
        coordinator
            .on_confirmation_transcribed("nao".into())
            .unwrap();

        assert_eq!(coordinator.current_state(), VoiceSessionState::IdleHotword);
        assert!(browser.opened_urls.lock().unwrap().is_empty());
        assert_eq!(
            sink.results.lock().unwrap().last().unwrap().message,
            "Comando cancelado."
        );
    }

    #[test]
    fn ambiguous_command_retries_once_then_returns_to_idle() {
        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator = make_coordinator(
            sink.clone(),
            Arc::new(NoopTts),
            browser as Arc<dyn BrowserLauncher>,
        );

        coordinator.start_loop();
        coordinator.on_hotword_detected().unwrap();
        coordinator
            .on_command_transcribed("clique no botao entrar".into())
            .unwrap();
        assert_eq!(
            coordinator.current_state(),
            VoiceSessionState::ListeningCommand
        );

        coordinator
            .on_command_transcribed("clique no botao entrar".into())
            .unwrap();
        assert_eq!(coordinator.current_state(), VoiceSessionState::IdleHotword);
        assert_eq!(
            sink.errors.lock().unwrap().last().unwrap().message,
            "Nao consegui entender o comando. Voltando ao modo de espera."
        );
    }

    #[test]
    fn sair_cancels_current_session() {
        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator = make_coordinator(
            sink.clone(),
            Arc::new(NoopTts),
            browser as Arc<dyn BrowserLauncher>,
        );

        coordinator.start_loop();
        coordinator.on_hotword_detected().unwrap();
        coordinator.on_command_transcribed("sair".into()).unwrap();

        assert_eq!(coordinator.current_state(), VoiceSessionState::IdleHotword);
        assert_eq!(
            sink.results.lock().unwrap().last().unwrap().message,
            "Comando cancelado."
        );
    }

    #[test]
    fn blocked_domain_is_rejected_by_voice_policy() {
        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator = make_coordinator(
            sink.clone(),
            Arc::new(NoopTts),
            browser as Arc<dyn BrowserLauncher>,
        );

        coordinator.start_loop();
        coordinator.on_hotword_detected().unwrap();
        coordinator
            .on_command_transcribed("abrir o site https://example.com".into())
            .unwrap();

        assert_eq!(coordinator.current_state(), VoiceSessionState::IdleHotword);
        assert_eq!(
            sink.errors.lock().unwrap().last().unwrap().message,
            "Dominio fora da allowlist."
        );
    }

    #[test]
    fn runtime_error_recovery_returns_to_idle_after_tts_failure() {
        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator = make_coordinator(
            sink.clone(),
            Arc::new(FailingTts),
            browser as Arc<dyn BrowserLauncher>,
        );

        coordinator.start_loop();
        let error = coordinator.on_hotword_detected().unwrap_err();
        coordinator.on_runtime_error(&error.to_string());

        assert_eq!(coordinator.current_state(), VoiceSessionState::IdleHotword);
        assert_eq!(
            sink.errors.lock().unwrap().last().unwrap().message,
            "Falha no sintetizador de voz: Falha simulada de TTS."
        );
    }

    #[test]
    fn logs_voice_usage_flow() {
        let _guard = log_test_guard();
        let log_path = unique_log_path("usage-flow");
        set_thread_log_path(log_path.clone());

        let sink = Arc::new(RecordingSink::default());
        let browser = Arc::new(FakeBrowserLauncher::default());
        let mut coordinator =
            make_coordinator(sink, Arc::new(NoopTts), browser as Arc<dyn BrowserLauncher>);

        coordinator.start_loop();
        coordinator.on_hotword_detected().unwrap();
        coordinator
            .on_command_transcribed("abrir o youtube".into())
            .unwrap();
        coordinator
            .on_confirmation_transcribed("sim".into())
            .unwrap();

        let content = fs::read_to_string(&log_path).unwrap();
        let entries: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();

        assert!(entries
            .iter()
            .any(|entry| entry["event"] == "voice.hotword.detected"));
        assert!(entries
            .iter()
            .any(|entry| entry["event"] == "voice.command.transcribed"));
        assert!(entries
            .iter()
            .any(|entry| entry["event"] == "voice.confirmation.accepted"));
        assert!(entries
            .iter()
            .any(|entry| entry["event"] == "voice.tts.started"));
        assert!(entries
            .iter()
            .any(|entry| entry["event"] == "voice.tts.finished"));

        clear_thread_log_path();
    }
}
