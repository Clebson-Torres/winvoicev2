use std::{collections::BTreeMap, path::PathBuf, process::Command};

use serde::Serialize;
use thiserror::Error;
use url::Url;

use crate::audit::{log_event, now_unix_ms, AuditEvent};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserAction {
    AbrirSite { site_key: String, url: String },
    PesquisarWeb { query: String, url: String },
    AbrirUrlAllowlisted { url: String, domain: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecutionResult {
    pub message: String,
    pub action: BrowserAction,
}

#[derive(Debug, Error)]
pub enum BrowserActionError {
    #[error("Comando vazio ou nao suportado.")]
    UnsupportedCommand,
    #[error("Comando ambiguo para politica atual.")]
    AmbiguousCommand,
    #[error("URL invalida.")]
    InvalidUrl,
    #[error("Esquema de URL nao permitido.")]
    InvalidScheme,
    #[error("Dominio fora da allowlist.")]
    DomainNotAllowed,
    #[error("Falha ao abrir navegador.")]
    BrowserLaunchFailed,
}

pub trait BrowserLauncher: Send + Sync {
    fn open(&self, url: &str) -> Result<(), BrowserActionError>;
}

#[derive(Debug, Clone)]
pub struct SystemBrowserLauncher {
    preferred_browser_path: Option<PathBuf>,
}

impl SystemBrowserLauncher {
    pub fn from_env() -> Self {
        let preferred_browser_path = std::env::var("WINVOICE_BROWSER_PATH")
            .ok()
            .map(PathBuf::from)
            .filter(|path| path.exists());

        Self {
            preferred_browser_path,
        }
    }
}

impl BrowserLauncher for SystemBrowserLauncher {
    fn open(&self, url: &str) -> Result<(), BrowserActionError> {
        if let Some(path) = &self.preferred_browser_path {
            Command::new(path)
                .arg(url)
                .spawn()
                .map(|_| ())
                .map_err(|_| BrowserActionError::BrowserLaunchFailed)?;
            return Ok(());
        }

        open::that_detached(url).map_err(|_| BrowserActionError::BrowserLaunchFailed)
    }
}

pub fn preview_browser_action(raw_input: &str) -> Result<BrowserAction, BrowserActionError> {
    resolve_browser_action(raw_input, true)
}

pub fn can_preview_browser_action(raw_input: &str) -> bool {
    resolve_browser_action(raw_input, false).is_ok()
}

fn resolve_browser_action(
    raw_input: &str,
    should_log: bool,
) -> Result<BrowserAction, BrowserActionError> {
    let normalized = normalize_input(raw_input);
    if should_log {
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "info",
            event: "browser.preview.started",
            raw_input: Some(raw_input),
            normalized_input: Some(&normalized),
            action_kind: None,
            status: "started",
            details: "Recebido comando para analise.",
        });
    }

    if normalized.is_empty() {
        if should_log {
            log_preview_reject(
                raw_input,
                &normalized,
                BrowserActionError::UnsupportedCommand.as_ref(),
            );
        }
        return Err(BrowserActionError::UnsupportedCommand);
    }

    match try_open_allowlisted_url(&normalized) {
        Ok(Some(action)) => {
            if should_log {
                log_preview_accept(raw_input, &normalized, &action);
            }
            return Ok(action);
        }
        Ok(None) => {}
        Err(error) => {
            if should_log {
                log_preview_reject(raw_input, &normalized, error.as_ref());
            }
            return Err(error);
        }
    }

    if let Some(action) = try_open_allowlisted_site(&normalized) {
        if should_log {
            log_preview_accept(raw_input, &normalized, &action);
        }
        return Ok(action);
    }

    if let Some(action) = try_search_web(&normalized) {
        if should_log {
            log_preview_accept(raw_input, &normalized, &action);
        }
        return Ok(action);
    }

    if should_log {
        log_preview_reject(
            raw_input,
            &normalized,
            BrowserActionError::AmbiguousCommand.as_ref(),
        );
    }
    Err(BrowserActionError::AmbiguousCommand)
}

pub fn execute_browser_action(
    raw_input: &str,
    launcher: &dyn BrowserLauncher,
) -> Result<ExecutionResult, BrowserActionError> {
    let action = preview_browser_action(raw_input)?;
    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "browser.execute.started",
        raw_input: Some(raw_input),
        normalized_input: None,
        action_kind: Some(action_kind(&action)),
        status: "started",
        details: "Acao aprovada e pronta para abrir no navegador.",
    });

    let url = match &action {
        BrowserAction::AbrirSite { url, .. }
        | BrowserAction::PesquisarWeb { url, .. }
        | BrowserAction::AbrirUrlAllowlisted { url, .. } => url.as_str(),
    };

    if let Err(error) = launcher.open(url) {
        log_event(AuditEvent {
            ts_unix_ms: now_unix_ms(),
            level: "error",
            event: "browser.execute.failed",
            raw_input: Some(raw_input),
            normalized_input: None,
            action_kind: Some(action_kind(&action)),
            status: "failed",
            details: error.as_ref(),
        });
        return Err(error);
    }

    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "browser.execute.succeeded",
        raw_input: Some(raw_input),
        normalized_input: None,
        action_kind: Some(action_kind(&action)),
        status: "succeeded",
        details: url,
    });

    Ok(ExecutionResult {
        message: "Acao web executada com sucesso.".into(),
        action,
    })
}

fn normalize_input(input: &str) -> String {
    input.trim().to_lowercase()
}

fn action_kind(action: &BrowserAction) -> &'static str {
    match action {
        BrowserAction::AbrirSite { .. } => "abrir_site",
        BrowserAction::PesquisarWeb { .. } => "pesquisar_web",
        BrowserAction::AbrirUrlAllowlisted { .. } => "abrir_url_allowlisted",
    }
}

fn site_allowlist() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("facebook", "https://www.facebook.com"),
        ("g1", "https://g1.globo.com"),
        ("google", "https://www.google.com"),
        ("instagram", "https://www.instagram.com"),
        ("whatsapp", "https://web.whatsapp.com"),
        ("whatsapp web", "https://web.whatsapp.com"),
        ("youtube", "https://www.youtube.com"),
    ])
}

fn domain_allowlist() -> &'static [&'static str] {
    &[
        "facebook.com",
        "g1.globo.com",
        "google.com",
        "instagram.com",
        "web.whatsapp.com",
        "www.facebook.com",
        "www.google.com",
        "www.instagram.com",
        "www.youtube.com",
        "youtube.com",
    ]
}

fn try_open_allowlisted_site(input: &str) -> Option<BrowserAction> {
    let intent_markers = [
        "abrir ",
        "abrir o ",
        "abrir site ",
        "abrir o site ",
        "acessar ",
    ];
    if !intent_markers
        .iter()
        .any(|marker| input.starts_with(marker))
    {
        return None;
    }

    if input.contains("http://") || input.contains("https://") || input.contains("www.") {
        return None;
    }

    let target = extract_site_target(input)?;
    let sites = site_allowlist();
    let url = sites.get(target.as_str())?;

    Some(BrowserAction::AbrirSite {
        site_key: target,
        url: (*url).to_string(),
    })
}

fn try_search_web(input: &str) -> Option<BrowserAction> {
    let search_keywords = [
        "pesquisar por ",
        "procurar por ",
        "buscar por ",
        "pesquisar ",
        "procurar ",
        "buscar ",
    ];

    for keyword in search_keywords {
        if let Some(query) = input.strip_prefix(keyword) {
            let query = query.trim();
            if query.is_empty() {
                return None;
            }

            let encoded_query = url::form_urlencoded::byte_serialize(query.as_bytes())
                .collect::<String>()
                .replace("%20", "+");

            return Some(BrowserAction::PesquisarWeb {
                query: query.to_string(),
                url: format!("https://www.google.com/search?q={encoded_query}"),
            });
        }
    }

    None
}

fn try_open_allowlisted_url(input: &str) -> Result<Option<BrowserAction>, BrowserActionError> {
    let prefixes = ["abrir o site ", "abrir site ", "acessar ", "abrir "];
    let candidate = prefixes
        .iter()
        .find_map(|prefix| input.strip_prefix(prefix))
        .map(str::trim);

    let Some(candidate) = candidate else {
        return Ok(None);
    };

    if !candidate.contains('.') {
        return Ok(None);
    }

    let candidate = if candidate.starts_with("http://") || candidate.starts_with("https://") {
        candidate.to_string()
    } else {
        format!("https://{candidate}")
    };

    let parsed = Url::parse(&candidate).map_err(|_| BrowserActionError::InvalidUrl)?;
    if parsed.scheme() != "https" {
        return Err(BrowserActionError::InvalidScheme);
    }

    let domain = parsed
        .domain()
        .ok_or(BrowserActionError::InvalidUrl)?
        .to_string();

    if !domain_allowlist().contains(&domain.as_str()) {
        return Err(BrowserActionError::DomainNotAllowed);
    }

    Ok(Some(BrowserAction::AbrirUrlAllowlisted {
        url: parsed.to_string(),
        domain,
    }))
}

fn extract_site_target(input: &str) -> Option<String> {
    let prefixes = [
        "abrir o site ",
        "abrir site ",
        "acessar ",
        "abrir o ",
        "abrir ",
    ];
    let target = prefixes
        .iter()
        .find_map(|prefix| input.strip_prefix(prefix))
        .map(str::trim)?;

    let target = target
        .trim_end_matches(|char: char| ['.', '!', '?', ',', ';', ':'].contains(&char))
        .trim();

    if target.is_empty() || target.split_whitespace().count() > 2 {
        return None;
    }

    Some(target.to_string())
}

fn log_preview_accept<'a>(raw_input: &'a str, normalized: &'a str, action: &'a BrowserAction) {
    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "info",
        event: "browser.preview.accepted",
        raw_input: Some(raw_input),
        normalized_input: Some(normalized),
        action_kind: Some(action_kind(action)),
        status: "accepted",
        details: preview_details(action),
    });
}

fn log_preview_reject<'a>(raw_input: &'a str, normalized: &'a str, reason: &'a str) {
    log_event(AuditEvent {
        ts_unix_ms: now_unix_ms(),
        level: "warn",
        event: "browser.preview.rejected",
        raw_input: Some(raw_input),
        normalized_input: Some(normalized),
        action_kind: None,
        status: "rejected",
        details: reason,
    });
}

fn preview_details(action: &BrowserAction) -> &str {
    match action {
        BrowserAction::AbrirSite { .. } => "Site allowlisted reconhecido.",
        BrowserAction::PesquisarWeb { .. } => "Pesquisa web segura reconhecida.",
        BrowserAction::AbrirUrlAllowlisted { .. } => "URL explicita validada contra allowlist.",
    }
}

trait ErrorDetails {
    fn as_ref(&self) -> &str;
}

impl ErrorDetails for BrowserActionError {
    fn as_ref(&self) -> &str {
        match self {
            BrowserActionError::UnsupportedCommand => "Comando vazio ou nao suportado.",
            BrowserActionError::AmbiguousCommand => "Comando ambiguo para politica atual.",
            BrowserActionError::InvalidUrl => "URL invalida.",
            BrowserActionError::InvalidScheme => "Esquema de URL nao permitido.",
            BrowserActionError::DomainNotAllowed => "Dominio fora da allowlist.",
            BrowserActionError::BrowserLaunchFailed => "Falha ao abrir navegador.",
        }
    }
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

    fn unique_log_path(test_name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("winvoice-{test_name}-{unique}.jsonl"))
    }

    fn log_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    #[test]
    fn previews_allowlisted_site() {
        let action = preview_browser_action("abrir o youtube").unwrap();
        assert_eq!(
            action,
            BrowserAction::AbrirSite {
                site_key: "youtube".into(),
                url: "https://www.youtube.com".into(),
            }
        );
    }

    #[test]
    fn previews_search_action() {
        let action =
            preview_browser_action("pesquisar por previsao do tempo em sao paulo").unwrap();
        assert_eq!(
            action,
            BrowserAction::PesquisarWeb {
                query: "previsao do tempo em sao paulo".into(),
                url: "https://www.google.com/search?q=previsao+do+tempo+em+sao+paulo".into(),
            }
        );
    }

    #[test]
    fn previews_allowlisted_url() {
        let action = preview_browser_action("abrir o site https://g1.globo.com").unwrap();
        assert_eq!(
            action,
            BrowserAction::AbrirUrlAllowlisted {
                url: "https://g1.globo.com/".into(),
                domain: "g1.globo.com".into(),
            }
        );
    }

    #[test]
    fn rejects_non_allowlisted_domain() {
        let error = preview_browser_action("abrir o site https://example.com").unwrap_err();
        assert!(matches!(error, BrowserActionError::DomainNotAllowed));
    }

    #[test]
    fn rejects_invalid_scheme() {
        let error = preview_browser_action("abrir o site http://g1.globo.com").unwrap_err();
        assert!(matches!(error, BrowserActionError::InvalidScheme));
    }

    #[test]
    fn rejects_ambiguous_command() {
        let error = preview_browser_action("clique no botao de login").unwrap_err();
        assert!(matches!(error, BrowserActionError::AmbiguousCommand));
    }

    #[test]
    fn rejects_partial_site_name_match() {
        let error = preview_browser_action("abrir o google maps").unwrap_err();
        assert!(matches!(error, BrowserActionError::AmbiguousCommand));
    }

    #[test]
    fn executes_previewed_action_with_launcher() {
        let launcher = FakeBrowserLauncher::default();
        let result = execute_browser_action("abrir o youtube", &launcher).unwrap();
        assert_eq!(result.message, "Acao web executada com sucesso.");
        assert_eq!(
            launcher.opened_urls.lock().unwrap().as_slice(),
            ["https://www.youtube.com"]
        );
    }

    #[test]
    fn logs_acceptance_and_execution_for_usage_flow() {
        let _guard = log_test_guard();
        let log_path = unique_log_path("usage-flow");
        set_thread_log_path(log_path.clone());

        let launcher = FakeBrowserLauncher::default();
        let _ = execute_browser_action("pesquisar por previsao do tempo em sao paulo", &launcher)
            .unwrap();

        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("\"event\":\"browser.preview.started\""));
        assert!(content.contains("\"event\":\"browser.preview.accepted\""));
        assert!(content.contains("\"event\":\"browser.execute.started\""));
        assert!(content.contains("\"event\":\"browser.execute.succeeded\""));
        assert!(content.contains("\"action_kind\":\"pesquisar_web\""));
        clear_thread_log_path();
    }

    #[test]
    fn logs_rejection_reason_for_blocked_domain() {
        let _guard = log_test_guard();
        let log_path = unique_log_path("blocked-domain");
        set_thread_log_path(log_path.clone());

        let error = preview_browser_action("abrir o site https://example.com").unwrap_err();
        assert!(matches!(error, BrowserActionError::DomainNotAllowed));

        let content = fs::read_to_string(&log_path).unwrap();
        let entries: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        assert!(entries
            .iter()
            .any(|entry| entry["event"] == "browser.preview.started"));
        assert!(entries.iter().any(|entry| {
            entry["event"] == "browser.preview.rejected"
                && entry["details"] == "Dominio fora da allowlist."
        }));
        clear_thread_log_path();
    }

    #[test]
    fn usage_batch_log_highlights_safe_rejections() {
        let _guard = log_test_guard();
        let log_path = unique_log_path("usage-batch");
        set_thread_log_path(log_path.clone());

        let launcher = FakeBrowserLauncher::default();
        let _ = execute_browser_action("abrir o youtube", &launcher).unwrap();
        let _ = preview_browser_action("abrir o google maps").unwrap_err();
        let _ = preview_browser_action("abrir o site https://example.com").unwrap_err();

        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("\"details\":\"Comando ambiguo para politica atual.\""));
        assert!(content.contains("\"details\":\"Dominio fora da allowlist.\""));
        clear_thread_log_path();
    }
}
