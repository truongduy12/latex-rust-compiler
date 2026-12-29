//! Self-contained HTTP/1.1 + SSE server embedding the Swiss Minimalist Web UI.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tex_engine::BuildOrchestrator;

use crate::json::{self, Value, obj};
use crate::rpc::RpcService;

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const SWISS_CSS: &str = include_str!("../../../web/styles/swiss.css");
const BRIDGE_JS: &str = include_str!("../../../web/src/bridge.js");
const EDITOR_JS: &str = include_str!("../../../web/src/editor.js");
const PREVIEW_JS: &str = include_str!("../../../web/src/preview.js");
const APP_JS: &str = include_str!("../../../web/src/app.js");

/// Shared server state delegating all API logic to [`RpcService`].
pub struct AppState {
    rpc: Arc<RpcService>,
    web_dir: Option<PathBuf>,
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
        let rpc = Arc::new(RpcService::new(project_root, orchestrator)?);
        Ok(Arc::new(Self {
            rpc,
            web_dir,
            subscribers: Mutex::new(Vec::new()),
        }))
    }

    fn broadcast(&self, event_json: &str) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.retain(|tx| tx.send(event_json.to_string()).is_ok());
        }
    }
}

/// Binds a `TcpListener` on `host:port` and returns the listener.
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
        ("GET", "/api/project") => write_result(&mut stream, state.rpc.project_json()),
        ("GET", "/api/file") => match query_param(&req.query, "path") {
            Some(path) => write_result(&mut stream, state.rpc.read_file_json(&path)),
            None => write_json_error(&mut stream, 400, "missing `path` query parameter"),
        },
        ("PUT", "/api/file") => handle_put_file(&mut stream, state, &req.body),
        ("POST", "/api/build") => handle_build(&mut stream, state, &req.body),
        ("POST", "/api/synctex/forward") => handle_synctex_forward(&mut stream, state, &req.body),
        ("POST", "/api/synctex/inverse") => handle_synctex_inverse(&mut stream, state, &req.body),
        ("GET", p) if p.starts_with("/api/pdf/") => {
            let bytes = state.rpc.latest_pdf_bytes();
            if bytes.is_empty() {
                write_json_error(&mut stream, 404, "no PDF built yet")
            } else {
                write_response(&mut stream, 200, "application/pdf", &bytes)
            }
        }
        ("GET", p) if p.starts_with("/api/preview/") => {
            write_result(&mut stream, state.rpc.preview_json())
        }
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
    write_result(stream, state.rpc.save_file_json(rel_path, content))
}

fn handle_build(stream: &mut TcpStream, state: &Arc<AppState>, body: &[u8]) -> std::io::Result<()> {
    let body_str = String::from_utf8_lossy(body);
    match state.rpc.build_json(&body_str) {
        Ok((response, event)) => {
            state.broadcast(&event.to_json());
            write_json(stream, 200, &response)
        }
        Err((status, msg)) => write_json_error(stream, status, &msg),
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
    write_json(stream, 200, &state.rpc.synctex_forward_json(file, line))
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
    write_json(
        stream,
        200,
        &state.rpc.synctex_inverse_json(page, x_pt, y_pt),
    )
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

fn write_result(stream: &mut TcpStream, res: Result<Value, (u16, String)>) -> std::io::Result<()> {
    match res {
        Ok(val) => write_json(stream, 200, &val),
        Err((status, msg)) => write_json_error(stream, status, &msg),
    }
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
