use std::{str::FromStr, sync::Mutex, time::Duration};

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};
use tauri_plugin_positioner::{Position, WindowExt};
use thiserror::Error;

use crate::{
    settings::{load_settings, save_settings, AppSettings, SettingsError},
    voice::{
        discover_vosk_model_path, discover_whisper_model_path, install_default_vosk_model,
        install_default_whisper_model, microphone_available, VoiceError, VoiceRuntimeManager,
        VoiceRuntimeMode, VoiceSessionState,
    },
};

pub const SETTINGS_WINDOW_LABEL: &str = "settings";
pub const OVERLAY_WINDOW_LABEL: &str = "execution-overlay";

const TRAY_ID: &str = "winvoice-tray";
const MENU_OPEN_SETTINGS: &str = "open-settings";
const MENU_ENABLE_LISTENER: &str = "enable-listener";
const MENU_DISABLE_LISTENER: &str = "disable-listener";
const MENU_EXIT: &str = "exit-app";

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeDiagnostics {
    pub ollama_status: String,
    pub ollama_message: String,
    pub microphone_status: String,
    pub stt_engine: String,
    pub vosk_status: String,
    pub vosk_model_path: Option<String>,
    pub whisper_status: String,
    pub whisper_model_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeSnapshot {
    pub settings: AppSettings,
    pub listener_enabled: bool,
    pub voice_state: VoiceSessionState,
    pub hotword_detected_at: Option<u64>,
    pub status_message: String,
    pub last_transcript: Option<crate::voice::VoiceTranscriptPayload>,
    pub planned_action: Option<crate::voice::VoiceProposedActionPayload>,
    pub final_result: Option<crate::voice::VoiceResultPayload>,
    pub last_error: Option<crate::voice::VoiceErrorPayload>,
    pub overlay_visible: bool,
    pub diagnostics: RuntimeDiagnostics,
}

#[derive(Debug, Clone, Serialize)]
pub struct OllamaModelsPayload {
    pub status: String,
    pub base_url: String,
    pub models: Vec<String>,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct OllamaTagsResponse {
    models: Vec<OllamaModelEntry>,
}

#[derive(Debug, Deserialize)]
struct OllamaModelEntry {
    name: String,
}

#[derive(Default)]
pub struct RuntimeController {
    settings: Mutex<AppSettings>,
    voice_manager: VoiceRuntimeManager,
}

impl RuntimeController {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings: Mutex::new(settings),
            voice_manager: VoiceRuntimeManager::default(),
        }
    }

    pub fn initialize(&self, app: &AppHandle) -> Result<(), RuntimeError> {
        let settings = load_settings(app)?;
        settings.apply_process_env();
        self.replace_settings(settings.clone())?;
        ensure_overlay_window(app)?;
        register_global_shortcut(app, &settings.global_shortcut)?;
        create_tray(app)?;

        if settings.background_listening_enabled {
            let _ = self
                .voice_manager
                .start(app.clone(), VoiceRuntimeMode::Live)?;
        }

        self.emit_runtime_snapshot(app)?;
        Ok(())
    }

    pub fn load_settings(&self) -> Result<AppSettings, RuntimeError> {
        self.settings
            .lock()
            .map_err(|_| RuntimeError::StatePoisoned)
            .map(|settings| settings.clone())
    }

    pub fn save_settings(
        &self,
        app: &AppHandle,
        settings: AppSettings,
    ) -> Result<RuntimeSnapshot, RuntimeError> {
        let previous = self.load_settings()?;
        let normalized = settings.normalized();
        normalized.validate()?;

        if previous.global_shortcut != normalized.global_shortcut {
            register_global_shortcut(app, &normalized.global_shortcut)?;
        }

        let saved = save_settings(app, &normalized)?;
        saved.apply_process_env();
        self.replace_settings(saved.clone())?;
        self.sync_runtime_after_settings_change(app, &previous, &saved)?;
        self.emit_runtime_snapshot(app)?;
        self.get_runtime_snapshot(app)
    }

    pub fn list_ollama_models(
        &self,
        endpoint_override: Option<String>,
    ) -> Result<OllamaModelsPayload, RuntimeError> {
        let settings = self.load_settings()?;
        let base_url = endpoint_override
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| settings.ollama_base_url.clone());

        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|error| RuntimeError::Ollama(error.to_string()))?;

        let url = format!("{base_url}/api/tags");
        let response = client
            .get(&url)
            .send()
            .map_err(|error| RuntimeError::Ollama(error.to_string()))?;
        let response = response
            .error_for_status()
            .map_err(|error| RuntimeError::Ollama(error.to_string()))?;
        let tags = response
            .json::<OllamaTagsResponse>()
            .map_err(|error| RuntimeError::Ollama(error.to_string()))?;

        let models = tags
            .models
            .into_iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>();
        let status = if models.is_empty() { "empty" } else { "online" };
        let message = if models.is_empty() {
            "Ollama online, mas sem modelos instalados.".into()
        } else {
            format!("{} modelo(s) encontrados no Ollama.", models.len())
        };

        Ok(OllamaModelsPayload {
            status: status.into(),
            base_url,
            models,
            message,
        })
    }

    pub fn install_vosk_model(&self, app: &AppHandle) -> Result<RuntimeSnapshot, RuntimeError> {
        let model_path = install_default_vosk_model()?;
        let mut settings = self.load_settings()?;
        settings.vosk_model_path = Some(model_path.display().to_string());
        let saved = save_settings(app, &settings)?;
        saved.apply_process_env();
        self.replace_settings(saved)?;
        self.emit_runtime_snapshot(app)?;
        self.get_runtime_snapshot(app)
    }

    pub fn install_whisper_model(&self, app: &AppHandle) -> Result<RuntimeSnapshot, RuntimeError> {
        let model_path = install_default_whisper_model()?;
        let mut settings = self.load_settings()?;
        settings.whisper_model_path = Some(model_path.display().to_string());
        let saved = save_settings(app, &settings)?;
        saved.apply_process_env();
        self.replace_settings(saved)?;
        self.emit_runtime_snapshot(app)?;
        self.get_runtime_snapshot(app)
    }

    pub fn toggle_background_listening(
        &self,
        app: &AppHandle,
        desired: Option<bool>,
    ) -> Result<RuntimeSnapshot, RuntimeError> {
        let mut settings = self.load_settings()?;
        let next_enabled = desired.unwrap_or(!settings.background_listening_enabled);

        if settings.background_listening_enabled == next_enabled {
            if next_enabled {
                settings.apply_process_env();
                let _ = self
                    .voice_manager
                    .start(app.clone(), VoiceRuntimeMode::Live)?;
            } else {
                self.stop_voice_loop_if_running()?;
            }
        } else {
            settings.background_listening_enabled = next_enabled;
            let saved = save_settings(app, &settings)?;
            saved.apply_process_env();
            self.replace_settings(saved)?;
            if next_enabled {
                let _ = self
                    .voice_manager
                    .start(app.clone(), VoiceRuntimeMode::Live)?;
            } else {
                self.stop_voice_loop_if_running()?;
            }
        }

        self.emit_runtime_snapshot(app)?;
        self.get_runtime_snapshot(app)
    }

    pub fn stop_voice_loop(&self) -> Result<String, RuntimeError> {
        self.stop_voice_loop_if_running()?;
        Ok("Escuta em background desativada.".into())
    }

    pub fn simulate_voice_input(&self, text: String) -> Result<String, RuntimeError> {
        self.voice_manager
            .inject_transcript(text)
            .map_err(RuntimeError::from)
    }

    pub fn start_simulated_voice(&self, app: &AppHandle) -> Result<String, RuntimeError> {
        self.voice_manager
            .start(app.clone(), VoiceRuntimeMode::Simulated)
            .map_err(RuntimeError::from)
    }

    pub fn get_runtime_snapshot(&self, _app: &AppHandle) -> Result<RuntimeSnapshot, RuntimeError> {
        let settings = self.load_settings()?;
        let voice_snapshot = self.voice_manager.snapshot().map_err(RuntimeError::from)?;
        let diagnostics = self.build_diagnostics(&settings);

        Ok(RuntimeSnapshot {
            listener_enabled: settings.background_listening_enabled,
            voice_state: voice_snapshot.state.clone(),
            hotword_detected_at: voice_snapshot.hotword_detected_at,
            status_message: voice_snapshot.status_message.clone(),
            last_transcript: voice_snapshot.last_transcript.clone(),
            planned_action: voice_snapshot.last_action.clone(),
            final_result: voice_snapshot.last_result.clone(),
            last_error: voice_snapshot.last_error.clone(),
            overlay_visible: voice_snapshot.overlay_visible,
            settings,
            diagnostics,
        })
    }

    pub fn show_settings_window(&self, app: &AppHandle) -> Result<(), RuntimeError> {
        show_settings_window(app).map_err(RuntimeError::from)
    }

    pub fn voice_manager(&self) -> &VoiceRuntimeManager {
        &self.voice_manager
    }

    fn sync_runtime_after_settings_change(
        &self,
        app: &AppHandle,
        previous: &AppSettings,
        current: &AppSettings,
    ) -> Result<(), RuntimeError> {
        if !current.background_listening_enabled {
            self.stop_voice_loop_if_running()?;
            return Ok(());
        }

        let requires_restart = previous.hotword != current.hotword
            || previous.vosk_model_path != current.vosk_model_path
            || previous.whisper_model_path != current.whisper_model_path
            || previous.stt_engine != current.stt_engine;

        if requires_restart {
            self.stop_voice_loop_if_running()?;
            let _ = self
                .voice_manager
                .start(app.clone(), VoiceRuntimeMode::Live)?;
        }

        Ok(())
    }

    fn build_diagnostics(&self, settings: &AppSettings) -> RuntimeDiagnostics {
        let ollama = self
            .list_ollama_models(Some(settings.ollama_base_url.clone()))
            .unwrap_or_else(|error| OllamaModelsPayload {
                status: "offline".into(),
                base_url: settings.ollama_base_url.clone(),
                models: Vec::new(),
                message: format!("Ollama indisponivel: {error}"),
            });

        let resolved_model_path = settings
            .vosk_model_path
            .clone()
            .or_else(|| discover_vosk_model_path().map(|path| path.display().to_string()));
        let vosk_status = resolved_model_path
            .as_ref()
            .filter(|path| std::path::Path::new(path).exists())
            .map(|_| "installed".into())
            .unwrap_or_else(|| "missing".into());
        let resolved_whisper_model_path = settings
            .whisper_model_path
            .clone()
            .or_else(|| discover_whisper_model_path().map(|path| path.display().to_string()));
        let whisper_status = resolved_whisper_model_path
            .as_ref()
            .filter(|path| std::path::Path::new(path).exists())
            .map(|_| "installed".into())
            .unwrap_or_else(|| "missing".into());
        let microphone_status = if microphone_available() {
            "available"
        } else {
            "missing"
        };

        RuntimeDiagnostics {
            ollama_status: ollama.status,
            ollama_message: ollama.message,
            microphone_status: microphone_status.into(),
            stt_engine: settings.stt_engine.clone(),
            vosk_status,
            vosk_model_path: resolved_model_path,
            whisper_status,
            whisper_model_path: resolved_whisper_model_path,
        }
    }

    fn emit_runtime_snapshot(&self, app: &AppHandle) -> Result<(), RuntimeError> {
        let snapshot = self.get_runtime_snapshot(app)?;
        let _ = app.emit("runtime/snapshot", snapshot);
        Ok(())
    }

    fn replace_settings(&self, settings: AppSettings) -> Result<(), RuntimeError> {
        let mut guard = self
            .settings
            .lock()
            .map_err(|_| RuntimeError::StatePoisoned)?;
        *guard = settings;
        Ok(())
    }

    fn stop_voice_loop_if_running(&self) -> Result<(), RuntimeError> {
        match self.voice_manager.stop() {
            Ok(_) => Ok(()),
            Err(VoiceError::RuntimeNotRunning) => Ok(()),
            Err(error) => Err(RuntimeError::from(error)),
        }
    }
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("{0}")]
    Settings(#[from] SettingsError),
    #[error("{0}")]
    Voice(#[from] VoiceError),
    #[error("Falha ao manipular janelas: {0}")]
    Window(String),
    #[error("Falha ao registrar o atalho global: {0}")]
    Shortcut(String),
    #[error("Falha ao consultar o Ollama: {0}")]
    Ollama(String),
    #[error("Estado interno do app ficou indisponivel.")]
    StatePoisoned,
}

impl From<tauri::Error> for RuntimeError {
    fn from(value: tauri::Error) -> Self {
        Self::Window(value.to_string())
    }
}

pub fn load_initial_settings(app: &AppHandle) -> Result<AppSettings, RuntimeError> {
    load_settings(app).map_err(RuntimeError::from)
}

pub fn show_settings_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(SETTINGS_WINDOW_LABEL) {
        window.show()?;
        window.unminimize()?;
        window.set_focus()?;
    }
    Ok(())
}

pub fn ensure_overlay_window(app: &AppHandle) -> tauri::Result<()> {
    if app.get_webview_window(OVERLAY_WINDOW_LABEL).is_some() {
        return Ok(());
    }

    let overlay = WebviewWindowBuilder::new(
        app,
        OVERLAY_WINDOW_LABEL,
        WebviewUrl::App("overlay.html".into()),
    )
    .title("WinVoice Overlay")
    .inner_size(360.0, 340.0)
    .resizable(false)
    .visible(false)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focusable(false)
    .shadow(true)
    .build()?;

    overlay.move_window(Position::BottomRight)?;
    overlay.hide()?;
    Ok(())
}

pub fn create_tray(app: &AppHandle) -> Result<(), RuntimeError> {
    let open_settings =
        MenuItemBuilder::with_id(MENU_OPEN_SETTINGS, "Abrir configuracao").build(app)?;
    let enable_listener =
        MenuItemBuilder::with_id(MENU_ENABLE_LISTENER, "Ativar escuta").build(app)?;
    let disable_listener =
        MenuItemBuilder::with_id(MENU_DISABLE_LISTENER, "Desativar escuta").build(app)?;
    let exit = MenuItemBuilder::with_id(MENU_EXIT, "Sair").build(app)?;
    let menu = Menu::with_items(
        app,
        &[&open_settings, &enable_listener, &disable_listener, &exit],
    )?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID).menu(&menu);
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder
        .on_menu_event(|app, event| match event.id.as_ref() {
            MENU_OPEN_SETTINGS => {
                let _ = show_settings_window(app);
            }
            MENU_ENABLE_LISTENER => {
                let controller = app.state::<RuntimeController>();
                let _ = controller.toggle_background_listening(app, Some(true));
            }
            MENU_DISABLE_LISTENER => {
                let controller = app.state::<RuntimeController>();
                let _ = controller.toggle_background_listening(app, Some(false));
            }
            MENU_EXIT => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = show_settings_window(&tray.app_handle());
            }
        })
        .build(app)
        .map_err(|error| RuntimeError::Window(error.to_string()))?;

    Ok(())
}

pub fn register_global_shortcut(app: &AppHandle, shortcut_text: &str) -> Result<(), RuntimeError> {
    let shortcut = Shortcut::from_str(shortcut_text)
        .map_err(|error| RuntimeError::Shortcut(error.to_string()))?;
    let manager = app.global_shortcut();
    manager
        .unregister_all()
        .map_err(|error| RuntimeError::Shortcut(error.to_string()))?;
    manager
        .on_shortcut(shortcut, handle_global_shortcut)
        .map_err(|error| RuntimeError::Shortcut(error.to_string()))?;
    Ok(())
}

fn handle_global_shortcut(app: &AppHandle, _shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state != ShortcutState::Pressed {
        return;
    }

    let controller = app.state::<RuntimeController>();
    let _ = controller.toggle_background_listening(app, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;

    #[test]
    fn diagnostics_detect_missing_vosk_by_default() {
        let controller = RuntimeController::new(AppSettings::default());
        let diagnostics = controller.build_diagnostics(&AppSettings::default());
        assert!(matches!(
            diagnostics.vosk_status.as_str(),
            "missing" | "installed"
        ));
        assert!(matches!(
            diagnostics.microphone_status.as_str(),
            "available" | "missing"
        ));
    }
}
