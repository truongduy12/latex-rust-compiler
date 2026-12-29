//! Self-contained HTTP/1.1 + SSE server embedding the Swiss Minimalist Web UI.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tex_diagnostics::Diagnostic;
use tex_engine::{BuildMode, BuildOrchestrator, BuildResult, BuildTelemetry, PagePreview};
use tex_graph::{ProjectGraph, normalize_rel};

use crate::json::{self, Value, obj};

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const SWISS_CSS: &str = include_str!("../../../web/styles/swiss.css");
const BRIDGE_JS: &str = include_str!("../../../web/src/bridge.js");
const EDITOR_JS: &str = include_str!("../../../web/src/editor.js");
const PREVIEW_JS: &str = include_str!("../../../web/src/preview.js");
const APP_JS: &str = include_str!("../../../web/src/app.js");

/// Shared server state protected by mutexes.
pub struct AppState {
    project_root: PathBuf,
    canon_root: PathBuf,
    web_dir: Option<PathBuf>,
    orchestrator: Mutex<BuildOrchestrator>,
    last_build: Mutex<Option<BuildResult>>,
    subscribers: Mutex<Vec<Sender<String>>>,
}

impl AppState {
    /// Creates a new shared [`AppState`].
    ///
    /// # Errors
    /// Returns an `io::Error` if `project_root` cannot be canonicalized.
    pub fn new(
        project_root: PathBuf,
        web_dir: Option<PathBuf>,
        orchestrator: BuildOrchestrator,
    ) -> std::io::Result<Arc<Self>> {
        let canon_root = fs::canonicalize(&project_root)?;
        Ok(Arc::new(Self {
            project_root,
            canon_root,
            web_dir,
            orchestrator: Mutex::new(orchestrator),
            last_build: Mutex::new(None),
            subscribers: Mutex::new(Vec::new()),
        }))
    }

    fn resolve_safe_path(&self, raw: &str) -> Result<PathBuf, (u16, String)> {
        if raw.is_empty() || raw.contains('\0') {
            return Err((400, "invalid empty file path".to_string()));
        }
        let candidate_rel = Path::new(raw);
        if candidate_rel.is_absolute() {
            return Err((403, "absolute paths are forbidden".to_string()));
        }
        for comp in candidate_rel.components() {
            if matches!(comp, std::path::Component::ParentDir) {
                return Err((403, "path traversal is forbidden".to_string()));
            }
        }
        let joined = self.canon_root.join(normalize_rel(candidate_rel));
        let resolved = if joined.exists() {
            fs::canonicalize(&joined).map_err(|e| (400, e.to_string()))?
        } else if let Some(parent) = joined.parent()
            && parent.exists()
        {
            let canon_parent = fs::canonicalize(parent).map_err(|e| (400, e.to_string()))?;
            if !canon_parent.starts_with(&self.canon_root) {
                return Err((403, "path escapes project root".to_string()));
            }
            joined
        } else {
            return Err((404, format!("file not found: {raw}")));
        };

        if !resolved.starts_with(&self.canon_root) {
            return Err((403, "path escapes project root".to_string()));
        }
        Ok(resolved)
    }

    fn broadcast(&self, event_json: &str) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.retain(|tx| tx.send(event_json.to_string()).is_ok());
        }
    }
}

/// Binds a `TcpListener` on `host:port` and returns the listener alongside its bound address.
///
/// # Errors
/// Returns an `io::Error` if binding fails.
pub fn bind(host: &str, port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind((host, port))
}

/// Runs the HTTP/1.1 + SSE accept loop until the listener errors.
pub fn serve(listener: &TcpListener, state: &Arc<AppState>) {
    for stream in listener.incoming().flatten() {
        let shared = Arc::clone(state);
        thread::spawn(move || {
            let _ = handle_connection(stream, &shared);
        });
    }
}

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<HttpRequest>> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(None);
    }
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return Ok(None);
    };
    let Some(target) = parts.next() else {
        return Ok(None);
    };

    let mut content_len: usize = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_len = val.trim().parse::<usize>().unwrap_or(0);
        }
    }

    let capped_len = content_len.min(16 * 1024 * 1024);
    let mut body = vec![0u8; capped_len];
    if capped_len > 0 {
        reader.read_exact(&mut body)?;
    }

    let (path, query) = target.split_once('?').map_or_else(
        || (target.to_string(), String::new()),
        |(p, q)| (p.to_string(), q.to_string()),
    );

    Ok(Some(HttpRequest {
        method: method.to_string(),
        path,
        query,
        body,
    }))
}

fn handle_connection(mut stream: TcpStream, state: &Arc<AppState>) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let Some(req) = read_request(&mut stream)? else {
        return Ok(());
    };

    if req.method == "GET" && req.path == "/api/events" {
        return handle_sse(stream, state);
    }

    if let Some((content_type, body)) = serve_static_asset(&req.path, state.web_dir.as_deref()) {
        return write_response(&mut stream, 200, content_type, body.as_bytes());
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/project") => handle_get_project(&mut stream, state),
        ("GET", "/api/file") => handle_get_file(&mut stream, state, &req.query),
        ("PUT", "/api/file") => handle_put_file(&mut stream, state, &req.body),
        ("POST", "/api/build") => handle_build(&mut stream, state, &req.body),
        ("POST", "/api/synctex/forward") => handle_synctex_forward(&mut stream, state, &req.body),
        ("POST", "/api/synctex/inverse") => handle_synctex_inverse(&mut stream, state, &req.body),
        ("GET", p) if p.starts_with("/api/pdf/") => handle_get_pdf(&mut stream, state),
        ("GET", p) if p.starts_with("/api/preview/") => handle_get_preview(&mut stream, state),
        _ => write_json_error(&mut stream, 404, "route not found"),
    }
}

fn serve_static_asset(path: &str, web_dir: Option<&Path>) -> Option<(&'static str, String)> {
    let (rel, content_type, embedded) = match path {
        "/" | "/index.html" => ("index.html", "text/html; charset=utf-8", INDEX_HTML),
        "/styles/swiss.css" => ("styles/swiss.css", "text/css; charset=utf-8", SWISS_CSS),
        "/src/bridge.js" => ("src/bridge.js", "text/javascript; charset=utf-8", BRIDGE_JS),
        "/src/editor.js" => ("src/editor.js", "text/javascript; charset=utf-8", EDITOR_JS),
        "/src/preview.js" => (
            "src/preview.js",
            "text/javascript; charset=utf-8",
            PREVIEW_JS,
        ),
        "/src/app.js" => ("src/app.js", "text/javascript; charset=utf-8", APP_JS),
        _ => return None,
    };
    if let Some(dir) = web_dir
        && let Ok(text) = fs::read_to_string(dir.join(rel))
    {
        return Some((content_type, text));
    }
    Some((content_type, embedded.to_string()))
}

fn handle_get_project(stream: &mut TcpStream, state: &Arc<AppState>) -> std::io::Result<()> {
    let graph = match ProjectGraph::scan(&state.project_root, &BTreeMap::new()) {
        Ok(g) => g,
        Err(err) => return write_json_error(stream, 500, &err.to_string()),
    };

    let (backend, offline) = state.orchestrator.lock().map_or_else(
        |_| ("unknown", true),
        |orch| (orch.backend_name(), orch.is_offline()),
    );

    let name = state
        .project_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");
    let files: Vec<Value> = graph
        .all_files()
        .into_iter()
        .map(|p| Value::String(p.to_string_lossy().into_owned()))
        .collect();
    let outline: Vec<Value> = graph
        .outline
        .iter()
        .map(|item| {
            obj([
                ("level", Value::String(item.level.as_str().to_string())),
                ("depth", Value::Number(f64::from(item.level.depth()))),
                ("title", Value::String(item.title.clone())),
                (
                    "file",
                    Value::String(item.file.to_string_lossy().into_owned()),
                ),
                ("line", Value::Number(f64::from(item.line))),
            ])
        })
        .collect();
    let labels: Vec<Value> = graph
        .labels
        .iter()
        .map(|(k, (file, line))| {
            obj([
                ("key", Value::String(k.clone())),
                ("file", Value::String(file.to_string_lossy().into_owned())),
                ("line", Value::Number(f64::from(*line))),
            ])
        })
        .collect();
    let bib: Vec<Value> = graph
        .bib
        .entries
        .values()
        .map(|e| {
            obj([
                ("key", Value::String(e.key.clone())),
                ("type", Value::String(e.entry_type.clone())),
                ("title", Value::String(e.title().to_string())),
                ("year", Value::String(e.year().to_string())),
                (
                    "authors",
                    Value::Array(e.authors.iter().cloned().map(Value::String).collect()),
                ),
            ])
        })
        .collect();

    let payload = obj([
        ("name", Value::String(name.to_string())),
        (
            "root_file",
            Value::String(graph.root_file.to_string_lossy().into_owned()),
        ),
        ("backend", Value::String(backend.to_string())),
        ("offline", Value::Bool(offline)),
        ("files", Value::Array(files)),
        ("outline", Value::Array(outline)),
        ("labels", Value::Array(labels)),
        ("bib", Value::Array(bib)),
    ]);
    write_json(stream, 200, &payload)
}

fn handle_get_file(
    stream: &mut TcpStream,
    state: &Arc<AppState>,
    query: &str,
) -> std::io::Result<()> {
    let Some(raw_path) = query_param(query, "path") else {
        return write_json_error(stream, 400, "missing `path` query parameter");
    };
    let full = match state.resolve_safe_path(&raw_path) {
        Ok(p) => p,
        Err((status, msg)) => return write_json_error(stream, status, &msg),
    };
    let content = match fs::read_to_string(&full) {
        Ok(c) => c,
        Err(err) => return write_json_error(stream, 404, &err.to_string()),
    };
    write_json(
        stream,
        200,
        &obj([
            ("path", Value::String(raw_path)),
            ("content", Value::String(content)),
        ]),
    )
}

fn handle_put_file(
    stream: &mut TcpStream,
    state: &Arc<AppState>,
    body: &[u8],
) -> std::io::Result<()> {
    let body_str = String::from_utf8_lossy(body);
    let parsed = match json::parse(&body_str) {
        Ok(v) => v,
        Err(err) => return write_json_error(stream, 400, &err),
    };
    let Some(rel_path) = parsed.get("path").and_then(Value::as_str) else {
        return write_json_error(stream, 400, "missing `path` field");
    };
    let Some(content) = parsed.get("content").and_then(Value::as_str) else {
        return write_json_error(stream, 400, "missing `content` field");
    };
    let full = match state.resolve_safe_path(rel_path) {
        Ok(p) => p,
        Err((status, msg)) => return write_json_error(stream, status, &msg),
    };
    if let Err(err) = fs::write(&full, content) {
        return write_json_error(stream, 500, &err.to_string());
    }
    write_json(
        stream,
        200,
        &obj([
            ("ok", Value::Bool(true)),
            ("path", Value::String(rel_path.to_string())),
        ]),
    )
}

fn handle_build(stream: &mut TcpStream, state: &Arc<AppState>, body: &[u8]) -> std::io::Result<()> {
    let body_str = String::from_utf8_lossy(body);
    let parsed = if body_str.trim().is_empty() {
        obj([])
    } else {
        match json::parse(&body_str) {
            Ok(v) => v,
            Err(err) => return write_json_error(stream, 400, &err),
        }
    };

    let mode = match parsed.get("mode").and_then(Value::as_str).unwrap_or("auto") {
        "fast" => BuildMode::Fast,
        "full" => BuildMode::Full,
        _ => BuildMode::Auto,
    };

    let mut overrides = BTreeMap::new();
    if let Some(map) = parsed.get("overrides").and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(text) = v.as_str() {
                if state.resolve_safe_path(k).is_ok() {
                    overrides.insert(normalize_rel(Path::new(k)), text.to_string());
                }
            }
        }
    }

    let result = {
        let Ok(mut orch) = state.orchestrator.lock() else {
            return write_json_error(stream, 500, "orchestrator lock poisoned");
        };
        match orch.build(mode, &overrides) {
            Ok(res) => res,
            Err(err) => return write_json_error(stream, 500, &err),
        }
    };

    if let Ok(mut guard) = state.last_build.lock() {
        *guard = Some(result.clone());
    }

    let tel_json = telemetry_to_json(&result.telemetry);
    state.broadcast(
        &obj([
            ("type", Value::String("build-completed".to_string())),
            ("telemetry", tel_json.clone()),
        ])
        .to_json(),
    );

    let payload = obj([
        ("success", Value::Bool(result.success)),
        ("telemetry", tel_json),
        (
            "diagnostics",
            Value::Array(result.diagnostics.iter().map(diagnostic_to_json).collect()),
        ),
        (
            "preview_pages",
            Value::Array(result.preview_pages.iter().map(page_to_json).collect()),
        ),
        ("raw_log", Value::String(result.raw_log)),
    ]);
    write_json(stream, 200, &payload)
}

fn handle_get_pdf(stream: &mut TcpStream, state: &Arc<AppState>) -> std::io::Result<()> {
    let bytes = state
        .orchestrator
        .lock()
        .map(|orch| orch.latest_pdf().to_vec())
        .unwrap_or_default();
    if bytes.is_empty() {
        return write_json_error(stream, 404, "no PDF built yet");
    }
    write_response(stream, 200, "application/pdf", &bytes)
}

fn handle_get_preview(stream: &mut TcpStream, state: &Arc<AppState>) -> std::io::Result<()> {
    let pages = state.last_build.lock().ok().and_then(|g| {
        g.as_ref()
            .map(|r| Value::Array(r.preview_pages.iter().map(page_to_json).collect()))
    });
    match pages {
        Some(arr) => write_json(stream, 200, &obj([("preview_pages", arr)])),
        None => write_json_error(stream, 404, "no preview built yet"),
    }
}

fn handle_synctex_forward(
    stream: &mut TcpStream,
    state: &Arc<AppState>,
    body: &[u8],
) -> std::io::Result<()> {
    let body_str = String::from_utf8_lossy(body);
    let parsed = match json::parse(&body_str) {
        Ok(v) => v,
        Err(err) => return write_json_error(stream, 400, &err),
    };
    let Some(file) = parsed.get("file").and_then(Value::as_str) else {
        return write_json_error(stream, 400, "missing `file`");
    };
    let line = parsed.get("line").and_then(Value::as_u32).unwrap_or(1);

    let rects = state
        .orchestrator
        .lock()
        .map(|orch| orch.forward_search(Path::new(file), line))
        .unwrap_or_default();
    let arr: Vec<Value> = rects
        .into_iter()
        .map(|r| {
            obj([
                ("page", Value::Number(f64::from(r.page))),
                ("x_pt", Value::Number(r.x_pt)),
                ("y_pt", Value::Number(r.y_pt)),
                ("width_pt", Value::Number(r.width_pt)),
                ("height_pt", Value::Number(r.height_pt)),
            ])
        })
        .collect();
    write_json(stream, 200, &obj([("rects", Value::Array(arr))]))
}

fn handle_synctex_inverse(
    stream: &mut TcpStream,
    state: &Arc<AppState>,
    body: &[u8],
) -> std::io::Result<()> {
    let body_str = String::from_utf8_lossy(body);
    let parsed = match json::parse(&body_str) {
        Ok(v) => v,
        Err(err) => return write_json_error(stream, 400, &err),
    };
    let page = parsed.get("page").and_then(Value::as_u32).unwrap_or(1);
    let x_pt = parsed.get("x_pt").and_then(Value::as_f64).unwrap_or(0.0);
    let y_pt = parsed.get("y_pt").and_then(Value::as_f64).unwrap_or(0.0);

    let location = state
        .orchestrator
        .lock()
        .ok()
        .and_then(|orch| orch.inverse_search(page, x_pt, y_pt))
        .map_or(Value::Null, |loc| {
            obj([
                (
                    "file",
                    Value::String(loc.file.to_string_lossy().into_owned()),
                ),
                ("line", Value::Number(f64::from(loc.line))),
                ("column", Value::Number(f64::from(loc.column))),
            ])
        });
    write_json(stream, 200, &obj([("location", location)]))
}

fn handle_sse(mut stream: TcpStream, state: &Arc<AppState>) -> std::io::Result<()> {
    let (tx, rx) = mpsc::channel::<String>();
    if let Ok(mut subs) = state.subscribers.lock() {
        subs.push(tx);
    }
    let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n: connected\n\n";
    stream.write_all(headers.as_bytes())?;
    stream.flush()?;

    loop {
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(msg) => {
                if stream
                    .write_all(format!("data: {msg}\n\n").as_bytes())
                    .is_err()
                {
                    break;
                }
                let _ = stream.flush();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if stream.write_all(b": keep-alive\n\n").is_err() {
                    break;
                }
                let _ = stream.flush();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn telemetry_to_json(t: &BuildTelemetry) -> Value {
    obj([
        ("revision", Value::Number(t.revision as f64)),
        ("backend", Value::String(t.backend.clone())),
        ("strategy", Value::String(t.strategy.clone())),
        ("detail", Value::String(t.detail.clone())),
        ("parse_ms", Value::Number(t.parse_ms as f64)),
        ("tikz_cache_ms", Value::Number(t.tikz_cache_ms as f64)),
        ("tex_pass_ms", Value::Number(t.tex_pass_ms as f64)),
        ("stitch_ms", Value::Number(t.stitch_ms as f64)),
        ("synctex_ms", Value::Number(t.synctex_ms as f64)),
        ("total_ms", Value::Number(t.total_ms as f64)),
        ("passes_run", Value::Number(f64::from(t.passes_run))),
        ("page_count", Value::Number(t.page_count as f64)),
        ("offline", Value::Bool(t.offline)),
        (
            "cache",
            obj([
                ("tikz_hits", Value::Number(f64::from(t.cache.tikz_hits))),
                ("tikz_misses", Value::Number(f64::from(t.cache.tikz_misses))),
                (
                    "chapter_hits",
                    Value::Number(f64::from(t.cache.chapter_hits)),
                ),
                (
                    "chapter_misses",
                    Value::Number(f64::from(t.cache.chapter_misses)),
                ),
                ("aux_hits", Value::Number(f64::from(t.cache.aux_hits))),
                (
                    "saved_ms_estimate",
                    Value::Number(t.cache.saved_ms_estimate as f64),
                ),
                (
                    "hit_rate_percent",
                    Value::Number(f64::from(t.cache.hit_rate_percent())),
                ),
            ]),
        ),
    ])
}

fn diagnostic_to_json(d: &Diagnostic) -> Value {
    obj([
        ("severity", Value::String(d.severity.as_str().to_string())),
        ("file", Value::String(d.file.to_string_lossy().into_owned())),
        (
            "line",
            d.line.map_or(Value::Null, |l| Value::Number(f64::from(l))),
        ),
        (
            "column",
            d.column
                .map_or(Value::Null, |c| Value::Number(f64::from(c))),
        ),
        (
            "code",
            d.code
                .as_ref()
                .map_or(Value::Null, |c| Value::String(c.clone())),
        ),
        ("message", Value::String(d.message.clone())),
        (
            "hint",
            d.hint
                .as_ref()
                .map_or(Value::Null, |h| Value::String(h.clone())),
        ),
    ])
}

fn page_to_json(p: &PagePreview) -> Value {
    let blocks: Vec<Value> = p
        .blocks
        .iter()
        .map(|b| {
            obj([
                ("kind", Value::String(b.kind.clone())),
                ("text", Value::String(b.text.clone())),
                ("file", Value::String(b.file.to_string_lossy().into_owned())),
                ("line", Value::Number(f64::from(b.line))),
                ("y_pt", Value::Number(b.y_pt)),
                ("height_pt", Value::Number(b.height_pt)),
                ("cached", Value::Bool(b.cached)),
            ])
        })
        .collect();
    obj([
        ("page", Value::Number(f64::from(p.page))),
        ("header", Value::String(p.header.clone())),
        ("blocks", Value::Array(blocks)),
    ])
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> std::io::Result<()> {
    let body = value.to_json();
    write_response(
        stream,
        status,
        "application/json; charset=utf-8",
        body.as_bytes(),
    )
}

fn write_json_error(stream: &mut TcpStream, status: u16, message: &str) -> std::io::Result<()> {
    write_json(
        stream,
        status,
        &obj([("error", Value::String(message.to_string()))]),
    )
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
