mod audit;
mod browser;
mod runtime;
mod settings;
mod system;
mod voice;

use browser::{
    execute_browser_action as execute_browser_action_impl,
    preview_browser_action as preview_browser_action_impl, ExecutionResult, SystemBrowserLauncher,
};
use runtime::{load_initial_settings, OllamaModelsPayload, RuntimeController, RuntimeSnapshot};
use settings::AppSettings;
use tauri::{Manager, State};
use voice::{VoiceRuntimeMode, VoiceUiSnapshot};

#[tauri::command]
fn preview_browser_action(raw_input: &str) -> Result<browser::BrowserAction, String> {
    preview_browser_action_impl(raw_input).map_err(|error| error.to_string())
}

#[tauri::command]
fn execute_browser_action(raw_input: &str) -> Result<ExecutionResult, String> {
    let launcher = SystemBrowserLauncher::from_env();
    execute_browser_action_impl(raw_input, &launcher).map_err(|error| error.to_string())
}

#[tauri::command]
fn load_settings(runtime: State<'_, RuntimeController>) -> Result<AppSettings, String> {
    runtime.load_settings().map_err(|error| error.to_string())
}

#[tauri::command]
fn save_settings(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
    settings: AppSettings,
) -> Result<RuntimeSnapshot, String> {
    runtime
        .save_settings(&app_handle, settings)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn list_ollama_models(
    runtime: State<'_, RuntimeController>,
    endpoint_override: Option<String>,
) -> Result<OllamaModelsPayload, String> {
    runtime
        .list_ollama_models(endpoint_override)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn install_vosk_model(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
) -> Result<RuntimeSnapshot, String> {
    runtime
        .install_vosk_model(&app_handle)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn install_whisper_model(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
) -> Result<RuntimeSnapshot, String> {
    runtime
        .install_whisper_model(&app_handle)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn toggle_background_listening(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
    enabled: Option<bool>,
) -> Result<RuntimeSnapshot, String> {
    runtime
        .toggle_background_listening(&app_handle, enabled)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn show_settings_window(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
) -> Result<String, String> {
    runtime
        .show_settings_window(&app_handle)
        .map(|_| "Janela de configuracao exibida.".into())
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_runtime_snapshot(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
) -> Result<RuntimeSnapshot, String> {
    runtime
        .get_runtime_snapshot(&app_handle)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn start_voice_loop(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
) -> Result<String, String> {
    let settings = runtime.load_settings().map_err(|error| error.to_string())?;
    settings.apply_process_env();
    runtime
        .voice_manager()
        .start(app_handle, VoiceRuntimeMode::Live)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn start_voice_loop_simulated(
    app_handle: tauri::AppHandle,
    runtime: State<'_, RuntimeController>,
) -> Result<String, String> {
    runtime
        .start_simulated_voice(&app_handle)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn stop_voice_loop(runtime: State<'_, RuntimeController>) -> Result<String, String> {
    runtime.stop_voice_loop().map_err(|error| error.to_string())
}

#[tauri::command]
fn simulate_voice_input(
    text: &str,
    runtime: State<'_, RuntimeController>,
) -> Result<String, String> {
    runtime
        .simulate_voice_input(text.to_string())
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_voice_snapshot(runtime: State<'_, RuntimeController>) -> Result<VoiceUiSnapshot, String> {
    runtime
        .voice_manager()
        .snapshot()
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_runtime_status() -> String {
    "WinVoice residente pronto. A janela principal agora serve apenas para configuracao; a escuta roda em background por atalho global e mostra um overlay de execucao apos a hotword.".into()
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            let _ = runtime::show_settings_window(app);
        }))
        .setup(|app| {
            let settings = load_initial_settings(&app.handle())?;
            app.manage(RuntimeController::new(settings));
            let runtime = app.state::<RuntimeController>();
            runtime.initialize(&app.handle())?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            preview_browser_action,
            execute_browser_action,
            load_settings,
            save_settings,
            list_ollama_models,
            install_vosk_model,
            install_whisper_model,
            toggle_background_listening,
            show_settings_window,
            get_runtime_snapshot,
            start_voice_loop,
            start_voice_loop_simulated,
            stop_voice_loop,
            simulate_voice_input,
            get_voice_snapshot,
            get_runtime_status
        ])
        .run(tauri::generate_context!())
        .expect("error while running WinVoice");
}
