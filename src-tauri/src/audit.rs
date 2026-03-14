use std::{
    fs::{create_dir_all, OpenOptions},
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AuditEvent<'a> {
    pub ts_unix_ms: u128,
    pub level: &'a str,
    pub event: &'a str,
    pub raw_input: Option<&'a str>,
    pub normalized_input: Option<&'a str>,
    pub action_kind: Option<&'a str>,
    pub status: &'a str,
    pub details: &'a str,
}

pub fn log_event(event: AuditEvent<'_>) {
    if let Some(path) = log_path() {
        if let Some(parent) = path.parent() {
            let _ = create_dir_all(parent);
        }

        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            if let Ok(line) = serde_json::to_string(&event) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

fn log_path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = test_log_path() {
        return Some(path);
    }

    let explicit = std::env::var("WINVOICE_LOG_PATH").ok().map(PathBuf::from);
    if explicit.is_some() {
        return explicit;
    }

    let cwd = std::env::current_dir().ok()?;
    Some(cwd.join("logs").join("winvoice.log"))
}

pub fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

#[cfg(test)]
use std::cell::RefCell;

#[cfg(test)]
thread_local! {
    static TEST_LOG_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn test_log_path() -> Option<PathBuf> {
    TEST_LOG_PATH.with(|path| path.borrow().clone())
}

#[cfg(test)]
pub fn set_thread_log_path(path: PathBuf) {
    TEST_LOG_PATH.with(|slot| {
        *slot.borrow_mut() = Some(path);
    });
}

#[cfg(test)]
pub fn clear_thread_log_path() {
    TEST_LOG_PATH.with(|slot| {
        *slot.borrow_mut() = None;
    });
}
