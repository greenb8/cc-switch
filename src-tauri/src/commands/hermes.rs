use crate::app_config::AppType;
use crate::error::AppError;
use std::collections::BTreeMap;
use std::time::Duration;
use tauri::{AppHandle, State};

use super::run_db_task;
use crate::hermes_config;
use crate::hermes_targets::{self, HermesTarget};
use crate::store::AppState;

/// Error string returned when `open_hermes_web_ui` cannot reach the Hermes
/// FastAPI server. Kept in sync with the `HERMES_WEB_OFFLINE_ERROR` constant
/// in `src/hooks/useHermes.ts` so the frontend can branch on it.
const HERMES_WEB_OFFLINE_ERROR: &str = "hermes_web_offline";

/// Run `task` off the main thread: it may wait for a config lock or a slow drive.
async fn run_blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| error.to_string())?
        .map_err(Into::into)
}

// ============================================================================
// Hermes Provider Commands
// ============================================================================

/// Import providers from Hermes live config to database.
///
/// Hermes uses additive mode — users may already have providers
/// configured in config.yaml.
#[tauri::command]
pub async fn import_hermes_providers_from_live(
    state: State<'_, AppState>,
) -> Result<usize, String> {
    run_db_task(&state, |state| {
        crate::services::provider::import_hermes_providers_from_live(state)
    })
    .await
}

/// Get provider names in the Hermes live config.
#[tauri::command]
pub fn get_hermes_live_provider_ids() -> Result<Vec<String>, AppError> {
    hermes_config::get_providers().map(|providers| providers.keys().cloned().collect())
}

// ============================================================================
// Write Target Commands
// ============================================================================

/// Hermes homes a provider can be written to. With `providerId`, each one says whether it
/// is ticked for that provider and what its config holds now.
#[tauri::command]
pub async fn list_hermes_targets(
    state: State<'_, AppState>,
    #[allow(non_snake_case)] providerId: Option<String>,
) -> Result<Vec<HermesTarget>, String> {
    run_db_task(&state, move |state| {
        let provider = match providerId {
            Some(id) => state.db.get_provider_by_id(&id, &AppType::Hermes)?,
            None => None,
        };
        Ok::<_, AppError>(hermes_targets::list_targets(provider.as_ref()))
    })
    .await
}

/// Names of the extra targets of each provider that has some.
#[tauri::command]
pub async fn get_hermes_provider_targets() -> Result<BTreeMap<String, Vec<String>>, String> {
    run_blocking(|| Ok(hermes_targets::provider_target_names())).await
}

#[tauri::command]
pub async fn add_hermes_custom_target(name: String, path: String) -> Result<(), String> {
    run_blocking(move || hermes_targets::add_custom_target(&name, &path)).await
}

/// Forget a custom target. The config in that folder is left as it is.
#[tauri::command]
pub async fn remove_hermes_custom_target(path: String) -> Result<(), String> {
    run_blocking(move || hermes_targets::remove_custom_target(&path)).await
}

// ============================================================================
// Model Configuration Commands
// ============================================================================

/// Get Hermes model config (model section of config.yaml). Read-only — writes
/// happen implicitly through `apply_switch_defaults` when switching providers.
#[tauri::command]
pub fn get_hermes_model_config() -> Result<Option<hermes_config::HermesModelConfig>, AppError> {
    hermes_config::get_model_config()
}

// ============================================================================
// Memory Files Commands
// ============================================================================

#[tauri::command]
pub fn get_hermes_memory(kind: hermes_config::MemoryKind) -> Result<String, AppError> {
    hermes_config::read_memory(kind)
}

#[tauri::command]
pub fn set_hermes_memory(kind: hermes_config::MemoryKind, content: String) -> Result<(), AppError> {
    hermes_config::write_memory(kind, &content)
}

#[tauri::command]
pub fn get_hermes_memory_limits() -> Result<hermes_config::HermesMemoryLimits, AppError> {
    hermes_config::read_memory_limits()
}

#[tauri::command]
pub async fn set_hermes_memory_enabled(
    kind: hermes_config::MemoryKind,
    enabled: bool,
) -> Result<hermes_config::HermesWriteOutcome, String> {
    run_blocking(move || hermes_config::set_memory_enabled(kind, enabled)).await
}

// ============================================================================
// Hermes Web UI launcher
// ============================================================================

/// Probe the local Hermes Web UI (FastAPI) and open it in the system browser.
///
/// Port discovery priority:
///   1. `HERMES_WEB_PORT` environment variable
///   2. Default 9119
///
/// Hermes wraps all `/api/*` routes in a Bearer-token middleware, so a GET
/// against `/api/status` returning **either 200 or 401** confirms the server
/// is live. The session token lives only in the Hermes process memory and is
/// injected into the returned HTML via `window.__HERMES_SESSION_TOKEN__`, so
/// there is no need (and no way) for CC Switch to inject it — we just open
/// the URL and let Hermes handle auth.
#[tauri::command]
pub async fn open_hermes_web_ui(app: AppHandle, path: Option<String>) -> Result<(), String> {
    let port = std::env::var("HERMES_WEB_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .unwrap_or(9119);

    let base = format!("http://127.0.0.1:{port}");

    // Probe /api/status with a short timeout. Hermes returns 200 when open or
    // 401 when the session token is required — either way the server is live.
    // Only a connection error / timeout means the server isn't running.
    let probe_url = format!("{base}/api/status");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1200))
        .no_proxy()
        .build()
        .map_err(|e| format!("failed to build probe client: {e}"))?;

    match client.get(&probe_url).send().await {
        Ok(_) => {}
        Err(_) => return Err(HERMES_WEB_OFFLINE_ERROR.to_string()),
    }

    let target = match path.as_deref() {
        Some(p) if p.starts_with('/') => format!("{base}{p}"),
        Some(p) if !p.is_empty() => format!("{base}/{p}"),
        _ => format!("{base}/"),
    };

    crate::host_open::open_url(&app, &target)
        .map_err(|e| format!("failed to open Hermes Web UI: {e}"))
}

/// Open the preferred terminal and run `hermes dashboard`. Non-blocking —
/// callers should reinvoke `open_hermes_web_ui` once the server is ready,
/// since Hermes startup can take several seconds and may fail outright if
/// the `hermes-agent[web]` extras are missing.
#[tauri::command]
pub async fn launch_hermes_dashboard() -> Result<(), String> {
    tokio::task::spawn_blocking(|| {
        let command_line = crate::commands::terminal_launch::hermes_dashboard_command_line()?;
        crate::commands::terminal_launch::launch_terminal_running(&command_line, "hermes_dashboard")
    })
    .await
    .map_err(|e| format!("launch task join error: {e}"))?
}
