use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;
use thiserror::Error;

const SETTINGS_STORE_PATH: &str = "winvoice-settings.json";
const SETTINGS_STORE_KEY: &str = "app_settings";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppSettings {
    pub llm_provider: String,
    pub ollama_base_url: String,
    pub ollama_model: String,
    pub stt_engine: String,
    pub hotword: String,
    pub global_shortcut: String,
    pub background_listening_enabled: bool,
    pub close_to_tray: bool,
    pub vosk_model_path: Option<String>,
    pub whisper_model_path: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            llm_provider: "ollama".into(),
            ollama_base_url: "http://127.0.0.1:11434".into(),
            ollama_model: String::new(),
            stt_engine: "vosk".into(),
            hotword: "computador".into(),
            global_shortcut: "ctrl+super+i".into(),
            background_listening_enabled: false,
            close_to_tray: true,
            vosk_model_path: None,
            whisper_model_path: None,
        }
    }
}

impl AppSettings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if self.llm_provider.trim().is_empty() {
            return Err(SettingsError::Invalid(
                "O provedor de LLM nao pode ficar vazio.".into(),
            ));
        }

        if self.hotword.trim().is_empty() {
            return Err(SettingsError::Invalid(
                "A palavra gatilho nao pode ficar vazia.".into(),
            ));
        }

        if self.global_shortcut.trim().is_empty() {
            return Err(SettingsError::Invalid(
                "O atalho global nao pode ficar vazio.".into(),
            ));
        }

        if self.ollama_base_url.trim().is_empty() {
            return Err(SettingsError::Invalid(
                "A URL base do Ollama nao pode ficar vazia.".into(),
            ));
        }

        if !matches!(
            self.stt_engine.trim().to_lowercase().as_str(),
            "vosk" | "whisper"
        ) {
            return Err(SettingsError::Invalid(
                "A engine de reconhecimento deve ser 'vosk' ou 'whisper'.".into(),
            ));
        }

        Ok(())
    }

    pub fn normalized(mut self) -> Self {
        self.llm_provider = self.llm_provider.trim().to_lowercase();
        self.ollama_base_url = self
            .ollama_base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        self.ollama_model = self.ollama_model.trim().to_string();
        self.stt_engine = self.stt_engine.trim().to_lowercase();
        self.hotword = self.hotword.trim().to_lowercase();
        self.global_shortcut = self.global_shortcut.trim().to_lowercase();
        self.vosk_model_path = self
            .vosk_model_path
            .as_ref()
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty());
        self.whisper_model_path = self
            .whisper_model_path
            .as_ref()
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty());
        self
    }

    pub fn apply_process_env(&self) {
        std::env::set_var("WINVOICE_HOTWORD", &self.hotword);
        std::env::set_var("WINVOICE_LANGUAGE", "pt-BR");
        std::env::set_var("WINVOICE_STT_ENGINE", &self.stt_engine);
        if let Some(model_path) = &self.vosk_model_path {
            std::env::set_var("WINVOICE_VOSK_MODEL_PATH", model_path);
        } else {
            std::env::remove_var("WINVOICE_VOSK_MODEL_PATH");
        }
        if let Some(model_path) = &self.whisper_model_path {
            std::env::set_var("WINVOICE_WHISPER_MODEL_PATH", model_path);
        } else {
            std::env::remove_var("WINVOICE_WHISPER_MODEL_PATH");
        }
    }
}

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("Configuracao invalida: {0}")]
    Invalid(String),
    #[error("Falha ao acessar o store de configuracao: {0}")]
    Store(String),
    #[error("Falha ao serializar configuracao: {0}")]
    Serialization(String),
}

pub fn load_settings<R: Runtime>(app: &AppHandle<R>) -> Result<AppSettings, SettingsError> {
    let store = app
        .store(SETTINGS_STORE_PATH)
        .map_err(|error| SettingsError::Store(error.to_string()))?;

    let settings = store
        .get(SETTINGS_STORE_KEY)
        .map(|value| {
            serde_json::from_value::<AppSettings>(value)
                .map_err(|error| SettingsError::Serialization(error.to_string()))
        })
        .transpose()?
        .unwrap_or_default()
        .normalized();

    Ok(settings)
}

pub fn save_settings<R: Runtime>(
    app: &AppHandle<R>,
    settings: &AppSettings,
) -> Result<AppSettings, SettingsError> {
    let settings = settings.clone().normalized();
    settings.validate()?;

    let store = app
        .store(SETTINGS_STORE_PATH)
        .map_err(|error| SettingsError::Store(error.to_string()))?;
    let value = serde_json::to_value(&settings)
        .map_err(|error| SettingsError::Serialization(error.to_string()))?;
    store.set(SETTINGS_STORE_KEY, value);
    store
        .save()
        .map_err(|error| SettingsError::Store(error.to_string()))?;

    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe_and_background_off() {
        let settings = AppSettings::default();
        assert_eq!(settings.llm_provider, "ollama");
        assert_eq!(settings.stt_engine, "vosk");
        assert_eq!(settings.hotword, "computador");
        assert_eq!(settings.global_shortcut, "ctrl+super+i");
        assert!(!settings.background_listening_enabled);
        assert!(settings.close_to_tray);
    }

    #[test]
    fn normalized_settings_trim_and_lowercase_runtime_values() {
        let settings = AppSettings {
            llm_provider: " OLLAMA ".into(),
            ollama_base_url: " http://127.0.0.1:11434/ ".into(),
            ollama_model: " llama3.2 ".into(),
            stt_engine: " Whisper ".into(),
            hotword: " Computador ".into(),
            global_shortcut: " CTRL+SUPER+I ".into(),
            background_listening_enabled: true,
            close_to_tray: false,
            vosk_model_path: Some("  C:\\model  ".into()),
            whisper_model_path: Some("  C:\\whisper\\ggml-base.bin  ".into()),
        }
        .normalized();

        assert_eq!(settings.llm_provider, "ollama");
        assert_eq!(settings.ollama_base_url, "http://127.0.0.1:11434");
        assert_eq!(settings.ollama_model, "llama3.2");
        assert_eq!(settings.stt_engine, "whisper");
        assert_eq!(settings.hotword, "computador");
        assert_eq!(settings.global_shortcut, "ctrl+super+i");
        assert_eq!(settings.vosk_model_path.as_deref(), Some("C:\\model"));
        assert_eq!(
            settings.whisper_model_path.as_deref(),
            Some("C:\\whisper\\ggml-base.bin")
        );
    }

    #[test]
    fn empty_hotword_is_rejected() {
        let settings = AppSettings {
            hotword: "   ".into(),
            ..AppSettings::default()
        };

        assert!(matches!(
            settings.validate(),
            Err(SettingsError::Invalid(message)) if message.contains("palavra gatilho")
        ));
    }
}
