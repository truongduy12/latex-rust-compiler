#![forbid(unsafe_code)]
//! `tex-server` library backing the `lrc` CLI and local Swiss Minimalist Web UI.

pub mod http;
pub mod json;
pub mod rpc;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use tex_engine::{BuildMode, BuildOrchestrator, CompileBackend, MockBackend, SystemTexBackend};
use tex_graph::ProjectGraph;

/// Backend selection flag shared across `lrc` subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendChoice {
    /// Prefer system `tectonic`/`xelatex` when available, otherwise `mock-pure-rust`.
    Auto,
    /// Always use the zero-dependency `MockBackend`.
    Mock,
    /// Require a local `tectonic` or `xelatex` binary on `$PATH`.
    System,
}

/// Resolves a [`CompileBackend`] implementation for `choice`.
///
/// # Errors
/// Returns an error string when `System` is requested but no TeX engine is installed.
pub fn select_backend(choice: BackendChoice) -> Result<Box<dyn CompileBackend>, String> {
    match choice {
        BackendChoice::Mock => Ok(Box::new(MockBackend::new())),
        BackendChoice::System => SystemTexBackend::detect()
            .map(|b| Box::new(b) as Box<dyn CompileBackend>)
            .ok_or_else(|| "no system `tectonic` or `xelatex` binary found on PATH".to_string()),
        BackendChoice::Auto => Ok(SystemTexBackend::detect().map_or_else(
            || Box::new(MockBackend::new()) as Box<dyn CompileBackend>,
            |b| Box::new(b),
        )),
    }
}

/// Runs static project inspection (`lrc check`).
///
/// # Errors
/// Returns an error string if scanning fails.
pub fn run_check_cli(project_dir: &Path) -> Result<usize, String> {
    let graph = ProjectGraph::scan(project_dir, &BTreeMap::new()).map_err(|e| e.to_string())?;
    let syntax_errors: usize = graph
        .files
        .values()
        .map(|n| n.ast.syntax_issues.len())
        .sum();
    let missing = graph.missing_citations();
    let unused = graph.unused_citations();

    println!("lrc check: {}", project_dir.display());
    println!("  root file     : {}", graph.root_file.display());
    println!("  tex files     : {}", graph.files.len());
    println!("  chapters      : {}", graph.chapters.len());
    println!("  bib entries   : {}", graph.bib.entries.len());
    println!("  tikz cacheable: {}", graph.tikz_hashes.len());
    println!("  include cycles: {}", graph.cycles.len());
    println!("  syntax issues : {syntax_errors}");
    println!("  missing cites : {}", missing.len());
    println!("  unused cites  : {}", unused.len());

    for cycle in &graph.cycles {
        println!("  [error] {cycle}");
    }
    for (file, node) in &graph.files {
        for issue in &node.ast.syntax_issues {
            println!(
                "  [error] {}:{}: {}",
                file.display(),
                issue.span.line,
                issue.message
            );
        }
    }
    for key in &missing {
        println!("  [warn]  undefined citation `{key}`");
    }

    Ok(graph.cycles.len() + syntax_errors)
}

/// Runs a single CLI build (`lrc build`).
///
/// # Errors
/// Returns an error string if initialization, compilation, or writing `out_pdf` fails.
pub fn run_build_cli(
    project_dir: &Path,
    mode: BuildMode,
    offline: bool,
    choice: BackendChoice,
    out_pdf: Option<&Path>,
) -> Result<(), String> {
    let backend = select_backend(choice)?;
    let mut orch =
        BuildOrchestrator::new(project_dir, backend, offline).map_err(|e| e.to_string())?;
    let res = orch.build(mode, &BTreeMap::new())?;
    if let Some(path) = out_pdf {
        fs::write(path, &res.pdf_bytes).map_err(|e| e.to_string())?;
    }
    let t = &res.telemetry;
    println!(
        "lrc build [{} | {} | {}]: {} ms · {}% cache · {} pages · {} pass(es) · {} bytes",
        t.backend,
        t.strategy,
        if t.offline { "offline" } else { "online" },
        t.total_ms,
        t.cache.hit_rate_percent(),
        t.page_count,
        t.passes_run,
        res.pdf_bytes.len()
    );
    if !res.success {
        return Err(format!("build reported {} error(s)", res.diagnostics.len()));
    }
    Ok(())
}

/// Measures cold full build, warm no-op, and single-chapter fast build (`lrc bench`).
///
/// # Errors
/// Returns an error string if initialization or any benchmark phase fails.
pub fn run_bench_cli(
    project_dir: &Path,
    offline: bool,
    choice: BackendChoice,
) -> Result<(), String> {
    let backend = select_backend(choice)?;
    let mut orch =
        BuildOrchestrator::new(project_dir, backend, offline).map_err(|e| e.to_string())?;

    let cold = orch.build(BuildMode::Full, &BTreeMap::new())?;
    let noop = orch.build(BuildMode::Auto, &BTreeMap::new())?;

    let graph = ProjectGraph::scan(project_dir, &BTreeMap::new()).map_err(|e| e.to_string())?;
    let mut overrides = BTreeMap::new();
    if let Some(last_chapter) = graph.chapters.last() {
        let orig = fs::read_to_string(project_dir.join(&last_chapter.rel_path)).unwrap_or_default();
        overrides.insert(
            last_chapter.rel_path.clone(),
            format!("{orig}\nĐoạn thử nghiệm benchmark biên dịch tăng dần.\n"),
        );
    }
    let fast = orch.build(BuildMode::Auto, &overrides)?;

    println!(
        "lrc bench ({}, backend={})",
        project_dir.display(),
        orch.backend_name()
    );
    println!(
        "  1. cold full     : {:>4} ms | {:>3}% cache | {} tikz misses | {} pages | {} pass(es)",
        cold.telemetry.total_ms,
        cold.telemetry.cache.hit_rate_percent(),
        cold.telemetry.cache.tikz_misses,
        cold.telemetry.page_count,
        cold.telemetry.passes_run
    );
    println!(
        "  2. warm no-op    : {:>4} ms | {:>3}% cache | {} pass(es)",
        noop.telemetry.total_ms,
        noop.telemetry.cache.hit_rate_percent(),
        noop.telemetry.passes_run
    );
    println!(
        "  3. chapter fast  : {:>4} ms | {:>3}% cache | {} tikz hits | strategy={} | {} pages",
        fast.telemetry.total_ms,
        fast.telemetry.cache.hit_rate_percent(),
        fast.telemetry.cache.tikz_hits,
        fast.telemetry.strategy,
        fast.telemetry.page_count
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::thread;

    fn copy_fixture(dest: &Path) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("thesis-vi");
        let _ = fs::remove_dir_all(dest);
        let _ = fs::create_dir_all(dest.join("chapters"));
        for rel in [
            "main.tex",
            "references.bib",
            "chapters/ch01_gioi_thieu.tex",
            "chapters/ch02_co_so_ly_thuyet.tex",
            "chapters/ch03_phuong_phap.tex",
            "chapters/ch04_thuc_nghiem.tex",
        ] {
            let _ = fs::copy(src.join(rel), dest.join(rel));
        }
    }

    fn http_call(
        addr: std::net::SocketAddr,
        method: &str,
        target: &str,
        body: &str,
    ) -> (u16, Vec<u8>) {
        let Ok(mut stream) = TcpStream::connect(addr) else {
            return (0, Vec::new());
        };
        let req = format!(
            "{method} {target} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(req.as_bytes());
        let _ = stream.flush();
        let mut resp = Vec::new();
        let _ = stream.read_to_end(&mut resp);
        let Some(split) = resp.windows(4).position(|w| w == b"\r\n\r\n") else {
            return (0, Vec::new());
        };
        let header = String::from_utf8_lossy(&resp[..split]);
        let status = header
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        (status, resp[split + 4..].to_vec())
    }

    #[test]
    fn http_server_serves_ui_guards_paths_builds_pdf_and_synctex() {
        let tmp = std::env::temp_dir().join(format!("lrc_http_test_{}", std::process::id()));
        copy_fixture(&tmp);

        let orch = BuildOrchestrator::new(&tmp, Box::new(MockBackend::new()), true);
        assert!(orch.is_ok());
        let Ok(orch) = orch else { return };
        let state = http::AppState::new(tmp.clone(), None, orch);
        assert!(state.is_ok());
        let Ok(state) = state else { return };
        let listener = http::bind("127.0.0.1", 0);
        assert!(listener.is_ok());
        let Ok(listener) = listener else { return };
        let Ok(addr) = listener.local_addr() else {
            return;
        };

        thread::spawn(move || http::serve(&listener, &state));

        let (st_home, body_home) = http_call(addr, "GET", "/", "");
        assert_eq!(st_home, 200);
        assert!(String::from_utf8_lossy(&body_home).contains("Swiss Minimalist"));

        let (st_proj, body_proj) = http_call(addr, "GET", "/api/project", "");
        assert_eq!(st_proj, 200);
        assert!(String::from_utf8_lossy(&body_proj).contains("ch04_thuc_nghiem.tex"));

        let (st_file, body_file) = http_call(addr, "GET", "/api/file?path=main.tex", "");
        assert_eq!(st_file, 200);
        assert!(String::from_utf8_lossy(&body_file).contains("documentclass"));

        let (st_trav, _) = http_call(addr, "GET", "/api/file?path=../secret.txt", "");
        assert_eq!(st_trav, 403);

        let (st_build, body_build) = http_call(
            addr,
            "POST",
            "/api/build",
            r#"{"mode":"full","overrides":{}}"#,
        );
        assert_eq!(st_build, 200);
        assert!(String::from_utf8_lossy(&body_build).contains(r#""success":true"#));

        let (st_pdf, body_pdf) = http_call(addr, "GET", "/api/pdf/1", "");
        assert_eq!(st_pdf, 200);
        assert!(body_pdf.starts_with(b"%PDF-1.4\n"));
        assert!(body_pdf.ends_with(b"%%EOF\n"));

        let (st_fwd, body_fwd) = http_call(
            addr,
            "POST",
            "/api/synctex/forward",
            r#"{"file":"chapters/ch04_thuc_nghiem.tex","line":1}"#,
        );
        assert_eq!(st_fwd, 200);
        let fwd_json = json::parse(&String::from_utf8_lossy(&body_fwd));
        assert!(fwd_json.is_ok());
        if let Ok(val) = fwd_json
            && let Some(json::Value::Array(rects)) = val.get("rects")
        {
            assert_ne!(rects, &[] as &[json::Value]);
            let page = rects[0]
                .get("page")
                .and_then(json::Value::as_u32)
                .unwrap_or(1);
            let y_pt = rects[0]
                .get("y_pt")
                .and_then(json::Value::as_f64)
                .unwrap_or(72.0);
            let (st_inv, body_inv) = http_call(
                addr,
                "POST",
                "/api/synctex/inverse",
                &format!(r#"{{"page":{page},"x_pt":80,"y_pt":{}}}"#, y_pt + 4.0),
            );
            assert_eq!(st_inv, 200);
            assert!(String::from_utf8_lossy(&body_inv).contains("ch04_thuc_nghiem.tex"));
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    fn spawn_sse_listener(
        addr: std::net::SocketAddr,
    ) -> (std::sync::mpsc::Receiver<()>, thread::JoinHandle<bool>) {
        use std::io::{BufRead, BufReader};
        use std::sync::mpsc;
        use std::time::Duration;

        let (ready_tx, ready_rx) = mpsc::channel();
        let handle = thread::spawn(move || -> bool {
            let Ok(mut s) = TcpStream::connect(addr) else {
                return false;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let req = "GET /api/events HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
            if s.write_all(req.as_bytes()).is_err() || s.flush().is_err() {
                return false;
            }
            let mut reader = BufReader::new(s);
            let mut line = String::new();
            let mut saw_ct = false;
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                if line.to_ascii_lowercase().contains("text/event-stream") {
                    saw_ct = true;
                }
                if line.contains(": connected") {
                    let _ = ready_tx.send(());
                    break;
                }
                line.clear();
            }
            let mut got_event = false;
            for _ in 0..16 {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line.contains("build-completed") => {
                        got_event = true;
                        break;
                    }
                    Ok(_) => {}
                }
            }
            saw_ct && got_event
        });
        (ready_rx, handle)
    }

    #[test]
    fn http_server_static_assets_put_file_overrides_sse_and_errors() {
        use std::time::Duration;

        let tmp = std::env::temp_dir().join(format!("lrc_http_ext_{}", std::process::id()));
        copy_fixture(&tmp);

        let orch = BuildOrchestrator::new(&tmp, Box::new(MockBackend::new()), true);
        assert!(orch.is_ok());
        let Ok(orch) = orch else { return };
        let state = http::AppState::new(tmp.clone(), None, orch);
        assert!(state.is_ok());
        let Ok(state) = state else { return };
        let listener = http::bind("127.0.0.1", 0);
        assert!(listener.is_ok());
        let Ok(listener) = listener else { return };
        let Ok(addr) = listener.local_addr() else {
            return;
        };

        thread::spawn(move || http::serve(&listener, &state));

        // Static assets & 404
        for asset in [
            "/styles/swiss.css",
            "/src/app.js",
            "/src/bridge.js",
            "/src/editor.js",
            "/src/preview.js",
        ] {
            let (st, _) = http_call(addr, "GET", asset, "");
            assert_eq!(st, 200, "asset {asset} failed");
        }
        let (st_404, _) = http_call(addr, "GET", "/does-not-exist", "");
        assert_eq!(st_404, 404);

        // PUT /api/file persistence & traversal rejection
        let put_body = json::obj([
            ("path", json::Value::String("notes.tex".to_string())),
            (
                "content",
                json::Value::String("Ghi chú tiếng Việt.\n".to_string()),
            ),
        ])
        .to_json();
        let (st_put, _) = http_call(addr, "PUT", "/api/file", &put_body);
        assert_eq!(st_put, 200);
        let (st_get, body_get) = http_call(addr, "GET", "/api/file?path=notes.tex", "");
        assert_eq!(st_get, 200);
        assert!(String::from_utf8_lossy(&body_get).contains("Ghi chú tiếng Việt."));

        let (st_esc_rel, _) = http_call(
            addr,
            "PUT",
            "/api/file",
            r#"{"path":"../escape.tex","content":"x"}"#,
        );
        assert_eq!(st_esc_rel, 403);
        let (st_esc_abs, _) = http_call(
            addr,
            "PUT",
            "/api/file",
            r#"{"path":"/etc/passwd","content":"x"}"#,
        );
        assert_eq!(st_esc_abs, 403);

        // Malformed build JSON -> 400
        let (st_bad, _) = http_call(addr, "POST", "/api/build", "{bad json");
        assert_eq!(st_bad, 400);

        // Connect SSE subscriber before triggering build
        let (ready_rx, sse_handle) = spawn_sse_listener(addr);
        assert!(ready_rx.recv_timeout(Duration::from_secs(3)).is_ok());

        // Cold build + override chapter-fast + preview route
        let (st_full, _) = http_call(
            addr,
            "POST",
            "/api/build",
            r#"{"mode":"full","overrides":{}}"#,
        );
        assert_eq!(st_full, 200);
        let sse_ok = sse_handle.join().unwrap_or(false);
        assert!(sse_ok, "expected SSE build-completed event");

        let ch4_orig =
            fs::read_to_string(tmp.join("chapters/ch04_thuc_nghiem.tex")).unwrap_or_default();
        let fast_body = json::obj([
            ("mode", json::Value::String("auto".to_string())),
            (
                "overrides",
                json::obj([(
                    "chapters/ch04_thuc_nghiem.tex",
                    json::Value::String(format!("{ch4_orig}\nDòng override kiểm thử.\n")),
                )]),
            ),
        ])
        .to_json();
        let (st_fast, body_fast) = http_call(addr, "POST", "/api/build", &fast_body);
        assert_eq!(st_fast, 200);
        assert!(String::from_utf8_lossy(&body_fast).contains(r#""strategy":"chapter-fast""#));

        let (st_prev, body_prev) = http_call(addr, "GET", "/api/preview/2", "");
        assert_eq!(st_prev, 200);
        assert!(String::from_utf8_lossy(&body_prev).contains("Dòng override kiểm thử."));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_check_build_and_bench_smoke() {
        let tmp = std::env::temp_dir().join(format!("lrc_cli_smoke_{}", std::process::id()));
        copy_fixture(&tmp);
        let out_pdf = tmp.join("smoke_out.pdf");

        let errors = run_check_cli(&tmp);
        assert_eq!(errors, Ok(0));
        assert!(
            run_build_cli(
                &tmp,
                BuildMode::Full,
                true,
                BackendChoice::Mock,
                Some(&out_pdf)
            )
            .is_ok()
        );
        let bytes = fs::read(&out_pdf).unwrap_or_default();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF\n"));
        assert!(run_bench_cli(&tmp, true, BackendChoice::Mock).is_ok());

        let _ = fs::remove_dir_all(&tmp);
    }
}
