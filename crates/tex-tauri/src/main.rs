#![forbid(unsafe_code)]
//! Thin Tauri v2 desktop wrapper delegating 1-1 to `tex_server::rpc::RpcService`.
//!
//! Zero compiler logic lives in this crate; all parsing, caching, slicing,
//! diagnostics, and `SyncTeX` operations are shared identically with `tex-server`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use tauri::Emitter;
use tex_engine::{BuildMode, BuildOrchestrator, CompileBackend, MockBackend, SystemTexBackend};
use tex_server::rpc::RpcService;

struct AppState {
    rpc: RpcService,
}

fn create_backend() -> Box<dyn CompileBackend> {
    #[cfg(feature = "bundled-tectonic")]
    if let Some(cfg) = tex_backend_tectonic::OfflineBundleConfig::discover_macos() {
        return Box::new(tex_backend_tectonic::TectonicBackend::new(cfg));
    }
    if let Some(sys) = SystemTexBackend::detect() {
        return Box::new(sys);
    }
    Box::new(MockBackend::new())
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn get_project(state: tauri::State<'_, AppState>) -> Result<String, String> {
    state
        .rpc
        .project_json()
        .map(|val| val.to_json())
        .map_err(|(_, msg)| msg)
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn read_file(state: tauri::State<'_, AppState>, path: String) -> Result<String, String> {
    state
        .rpc
        .read_file_json(&path)
        .map(|val| val.to_json())
        .map_err(|(_, msg)| msg)
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn save_file(
    state: tauri::State<'_, AppState>,
    path: String,
    content: String,
) -> Result<String, String> {
    state
        .rpc
        .save_file_json(&path, &content)
        .map(|val| val.to_json())
        .map_err(|(_, msg)| msg)
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn build_project(
    app: tauri::AppHandle,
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
    let (response, event) = state
        .rpc
        .build_with_overrides(parsed_mode, &map)
        .map_err(|(_, msg)| msg)?;
    let _ = app.emit("build-completed", event.to_json());
    Ok(response.to_json())
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn get_pdf_base64(state: tauri::State<'_, AppState>) -> Option<String> {
    state.rpc.latest_pdf_base64()
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn synctex_forward(state: tauri::State<'_, AppState>, file: String, line: u32) -> String {
    state.rpc.synctex_forward_json(&file, line).to_json()
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn synctex_inverse(state: tauri::State<'_, AppState>, page: u32, x_pt: f64, y_pt: f64) -> String {
    state.rpc.synctex_inverse_json(page, x_pt, y_pt).to_json()
}

fn main() {
    let root_dir = std::env::args().nth(1).map_or_else(
        || std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        PathBuf::from,
    );
    let backend = create_backend();
    let orchestrator = BuildOrchestrator::new(&root_dir, backend, true)
        .expect("failed to initialize lrc cache directory");
    let rpc =
        RpcService::new(root_dir, orchestrator).expect("failed to initialize lrc RPC service");

    tauri::Builder::default()
        .manage(AppState { rpc })
        .invoke_handler(tauri::generate_handler![
            get_project,
            read_file,
            save_file,
            build_project,
            get_pdf_base64,
            synctex_forward,
            synctex_inverse
        ])
        .run(tauri::generate_context!())
        .expect("error while running lrc desktop application");
}
