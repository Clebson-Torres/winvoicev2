#![allow(dead_code)]

use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SystemPlatform {
    Windows,
    Linux,
    Macos,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SystemCommandIntent {
    OpenApplication { application_id: String },
    OpenPath { path: String },
    AdjustVolume { direction: String, step: u8 },
}

#[derive(Debug, Error)]
pub enum SystemCommandError {
    #[error("Executor de sistema ainda nao implementado para esta plataforma.")]
    NotImplemented,
}

pub trait SystemCommandExecutor: Send + Sync {
    fn platform(&self) -> SystemPlatform;
    fn execute(&self, intent: &SystemCommandIntent) -> Result<String, SystemCommandError>;
}

#[derive(Debug, Default)]
pub struct WindowsSystemExecutor;

impl SystemCommandExecutor for WindowsSystemExecutor {
    fn platform(&self) -> SystemPlatform {
        SystemPlatform::Windows
    }

    fn execute(&self, _intent: &SystemCommandIntent) -> Result<String, SystemCommandError> {
        Err(SystemCommandError::NotImplemented)
    }
}

#[derive(Debug, Default)]
pub struct LinuxSystemExecutor;

impl SystemCommandExecutor for LinuxSystemExecutor {
    fn platform(&self) -> SystemPlatform {
        SystemPlatform::Linux
    }

    fn execute(&self, _intent: &SystemCommandIntent) -> Result<String, SystemCommandError> {
        Err(SystemCommandError::NotImplemented)
    }
}

#[derive(Debug, Default)]
pub struct MacSystemExecutor;

impl SystemCommandExecutor for MacSystemExecutor {
    fn platform(&self) -> SystemPlatform {
        SystemPlatform::Macos
    }

    fn execute(&self, _intent: &SystemCommandIntent) -> Result<String, SystemCommandError> {
        Err(SystemCommandError::NotImplemented)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_executor_is_present_but_not_active_yet() {
        let executor = WindowsSystemExecutor;
        let result = executor.execute(&SystemCommandIntent::OpenApplication {
            application_id: "notepad".into(),
        });
        assert!(matches!(result, Err(SystemCommandError::NotImplemented)));
    }
}
