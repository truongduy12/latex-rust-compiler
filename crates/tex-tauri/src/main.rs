#![forbid(unsafe_code)]
//! Thin Tauri v2 desktop wrapper delegating 1-1 to `tex_server::rpc::RpcService`.
//!
//! Zero compiler logic lives in this crate; all parsing, caching, slicing,
//! diagnostics, and `SyncTeX` operations are shared identically with `tex-server`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::RwLock;

use tauri::Emitter;
use tex_engine::{BuildMode, BuildOrchestrator, CompileBackend, MockBackend, SystemTexBackend};
use tex_server::rpc::RpcService;

struct AppState {
    rpc: RwLock<RpcService>,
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

fn create_rpc(root_dir: PathBuf) -> Result<RpcService, String> {
    let orchestrator = BuildOrchestrator::new(&root_dir, create_backend(), true)
        .map_err(|e| format!("failed to initialize lrc cache directory: {e}"))?;
    RpcService::new(root_dir, orchestrator)
        .map_err(|e| format!("failed to initialize lrc RPC service: {e}"))
}

fn with_rpc<T>(
    state: &tauri::State<'_, AppState>,
    f: impl FnOnce(&RpcService) -> Result<T, String>,
) -> Result<T, String> {
    let guard = state
        .rpc
        .read()
        .map_err(|_| "project state lock poisoned".to_string())?;
    f(&guard)
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn get_project(state: tauri::State<'_, AppState>) -> Result<String, String> {
    with_rpc(&state, |rpc| {
        rpc.project_json()
            .map(|val| val.to_json())
            .map_err(|(_, msg)| msg)
    })
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn read_file(state: tauri::State<'_, AppState>, path: String) -> Result<String, String> {
    with_rpc(&state, |rpc| {
        rpc.read_file_json(&path)
            .map(|val| val.to_json())
            .map_err(|(_, msg)| msg)
    })
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn save_file(
    state: tauri::State<'_, AppState>,
    path: String,
    content: String,
) -> Result<String, String> {
    with_rpc(&state, |rpc| {
        rpc.save_file_json(&path, &content)
            .map(|val| val.to_json())
            .map_err(|(_, msg)| msg)
    })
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
    let (response, event) = with_rpc(&state, |rpc| {
        rpc.build_with_overrides(parsed_mode, &map)
            .map_err(|(_, msg)| msg)
    })?;
    let _ = app.emit("build-completed", event.to_json());
    Ok(response.to_json())
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn get_pdf_base64(state: tauri::State<'_, AppState>) -> Option<String> {
    state
        .rpc
        .read()
        .ok()
        .and_then(|rpc| rpc.latest_pdf_base64())
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn synctex_forward(state: tauri::State<'_, AppState>, file: String, line: u32) -> String {
    state
        .rpc
        .read()
        .map(|rpc| rpc.synctex_forward_json(&file, line).to_json())
        .unwrap_or_default()
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn synctex_inverse(state: tauri::State<'_, AppState>, page: u32, x_pt: f64, y_pt: f64) -> String {
    state
        .rpc
        .read()
        .map(|rpc| rpc.synctex_inverse_json(page, x_pt, y_pt).to_json())
        .unwrap_or_default()
}

/// Shows the native macOS folder chooser and returns the selected directory.
///
/// Returns `Ok(None)` when the user cancels the dialog.
#[tauri::command]
fn pick_folder() -> Result<Option<String>, String> {
    let output = Command::new("osascript")
        .args([
            "-e",
            "POSIX path of (choose folder with prompt \"Chọn thư mục dự án LaTeX\")",
        ])
        .output()
        .map_err(|e| format!("failed to open folder chooser: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!picked.is_empty()).then_some(picked))
}

/// Switches the active LaTeX project to `path` and returns its project JSON.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn open_project(state: tauri::State<'_, AppState>, path: String) -> Result<String, String> {
    let root_dir = PathBuf::from(&path);
    if !root_dir.is_dir() {
        return Err(format!("not a directory: {path}"));
    }
    let rpc = create_rpc(root_dir)?;
    let json = rpc
        .project_json()
        .map(|val| val.to_json())
        .map_err(|(_, msg)| msg)?;
    let mut guard = state
        .rpc
        .write()
        .map_err(|_| "project state lock poisoned".to_string())?;
    *guard = rpc;
    Ok(json)
}

fn main() {
    let root_dir = std::env::args().nth(1).map_or_else(
        || std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        PathBuf::from,
    );
    let rpc = create_rpc(root_dir).expect("failed to initialize lrc project");

    tauri::Builder::default()
        .manage(AppState {
            rpc: RwLock::new(rpc),
        })
        .invoke_handler(tauri::generate_handler![
            get_project,
            read_file,
            save_file,
            build_project,
            get_pdf_base64,
            synctex_forward,
            synctex_inverse,
            pick_folder,
            open_project
        ])
        .run(tauri::generate_context!())
        .expect("error while running lrc desktop application");
}
