#![forbid(unsafe_code)]
//! Thin Tauri v2 desktop wrapper delegating 1-1 to `tex_engine::BuildOrchestrator`.
//!
//! Zero compiler logic lives in this crate; all parsing, caching, slicing,
//! diagnostics, and `SyncTeX` operations are shared identically with `tex-server`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use tex_engine::{BuildMode, BuildOrchestrator, CompileBackend, MockBackend};

struct AppState {
    root_dir: PathBuf,
    orchestrator: Mutex<BuildOrchestrator>,
}

fn create_backend() -> Box<dyn CompileBackend> {
    #[cfg(feature = "bundled-tectonic")]
    if let Some(cfg) = tex_backend_tectonic::OfflineBundleConfig::discover_macos() {
        return Box::new(tex_backend_tectonic::TectonicBackend::new(cfg));
    }
    Box::new(MockBackend::new())
}

#[tauri::command]
fn build_project(
    state: tauri::State<'_, AppState>,
    mode: String,
    overrides: BTreeMap<String, String>,
) -> Result<String, String> {
    let parsed_mode = match mode.as_str() {
        "fast" => BuildMode::Fast,
        "full" => BuildMode::Full,
        _ => BuildMode::Auto,
    };
    let map: BTreeMap<PathBuf, String> = overrides
        .into_iter()
        .map(|(k, v)| (PathBuf::from(k), v))
        .collect();
    let mut orch = state
        .orchestrator
        .lock()
        .map_err(|_| "orchestrator mutex poisoned".to_string())?;
    let res = orch.build(parsed_mode, &map)?;
    Ok(format!(
        "{{\"success\":{},\"revision\":{},\"total_ms\":{},\"strategy\":\"{}\"}}",
        res.success, res.telemetry.revision, res.telemetry.total_ms, res.telemetry.strategy
    ))
}

#[tauri::command]
fn synctex_inverse(
    state: tauri::State<'_, AppState>,
    page: u32,
    x_pt: f64,
    y_pt: f64,
) -> Result<Option<(String, u32)>, String> {
    let orch = state
        .orchestrator
        .lock()
        .map_err(|_| "orchestrator mutex poisoned".to_string())?;
    Ok(orch
        .inverse_search(page, x_pt, y_pt)
        .map(|loc| (loc.file.to_string_lossy().into_owned(), loc.line)))
}

#[tauri::command]
fn project_root(state: tauri::State<'_, AppState>) -> String {
    state.root_dir.to_string_lossy().into_owned()
}

fn main() {
    let root_dir = std::env::args()
        .nth(1)
        .map_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")), PathBuf::from);
    let backend = create_backend();
    let orchestrator = BuildOrchestrator::new(&root_dir, backend, true)
        .expect("failed to initialize lrc cache directory");

    let state = AppState {
        root_dir,
        orchestrator: Mutex::new(orchestrator),
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            project_root,
            build_project,
            synctex_inverse
        ])
        .run(tauri::generate_context!())
        .expect("error while running lrc desktop application");
}
