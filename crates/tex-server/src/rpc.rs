//! Transport-agnostic RPC service shared by `tex-server` (HTTP/SSE) and `tex-tauri` (IPC).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use tex_diagnostics::Diagnostic;
use tex_engine::{BuildMode, BuildOrchestrator, BuildResult, BuildTelemetry, PagePreview};
use tex_graph::{ProjectGraph, normalize_rel};

use crate::json::{self, Value, obj};

/// Shared application core operations returning JSON [`Value`] payloads or `(status, message)` errors.
pub struct RpcService {
    project_root: PathBuf,
    canon_root: PathBuf,
    orchestrator: Mutex<BuildOrchestrator>,
    last_build: Mutex<Option<BuildResult>>,
}

impl RpcService {
    /// Creates a new [`RpcService`] rooted at `project_root`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `project_root` cannot be canonicalized.
    pub fn new(project_root: PathBuf, orchestrator: BuildOrchestrator) -> std::io::Result<Self> {
        let canon_root = fs::canonicalize(&project_root)?;
        Ok(Self {
            project_root,
            canon_root,
            orchestrator: Mutex::new(orchestrator),
            last_build: Mutex::new(None),
        })
    }

    /// Returns the project root path.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Validates that `raw` stays inside the canonicalized project root directory.
    ///
    /// # Errors
    /// Returns `(http_status, message)` when the path is empty, absolute, traverses `..`,
    /// escapes the root, or does not exist (for reads).
    pub fn resolve_safe_path(&self, raw: &str) -> Result<PathBuf, (u16, String)> {
        if raw.is_empty() || raw.contains('\0') {
            return Err((400, "invalid empty file path".to_string()));
        }
        let candidate_rel = Path::new(raw);
        if candidate_rel.is_absolute() {
            return Err((403, "absolute paths are forbidden".to_string()));
        }
        for comp in candidate_rel.components() {
            if matches!(comp, Component::ParentDir) {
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

    /// Returns project metadata, file list, outline, labels, and `.bib` entries as JSON.
    ///
    /// # Errors
    /// Returns `(500, message)` if scanning the project graph fails.
    pub fn project_json(&self) -> Result<Value, (u16, String)> {
        let graph = ProjectGraph::scan(&self.project_root, &BTreeMap::new())
            .map_err(|e| (500, e.to_string()))?;

        let (backend, offline) = self.orchestrator.lock().map_or_else(
            |_| ("unknown", true),
            |orch| (orch.backend_name(), orch.is_offline()),
        );

        let name = self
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

        Ok(obj([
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
        ]))
    }

    /// Reads a project file safely and returns `{ path, content }`.
    ///
    /// # Errors
    /// Returns `(status, message)` if path validation or reading fails.
    pub fn read_file_json(&self, raw_path: &str) -> Result<Value, (u16, String)> {
        let full = self.resolve_safe_path(raw_path)?;
        let content = fs::read_to_string(&full).map_err(|e| (404, e.to_string()))?;
        Ok(obj([
            ("path", Value::String(raw_path.to_string())),
            ("content", Value::String(content)),
        ]))
    }

    /// Writes a project file safely and returns `{ ok: true, path }`.
    ///
    /// # Errors
    /// Returns `(status, message)` if path validation or writing fails.
    pub fn save_file_json(&self, rel_path: &str, content: &str) -> Result<Value, (u16, String)> {
        let full = self.resolve_safe_path(rel_path)?;
        fs::write(&full, content).map_err(|e| (500, e.to_string()))?;
        Ok(obj([
            ("ok", Value::Bool(true)),
            ("path", Value::String(rel_path.to_string())),
        ]))
    }

    /// Triggers an incremental build and returns `(response_json, event_json)`.
    ///
    /// # Errors
    /// Returns `(status, message)` if the JSON body is invalid or compilation fails fatally.
    pub fn build_json(&self, body_str: &str) -> Result<(Value, Value), (u16, String)> {
        let parsed = if body_str.trim().is_empty() {
            obj([])
        } else {
            json::parse(body_str).map_err(|e| (400, e))?
        };
        let mode = match parsed.get("mode").and_then(Value::as_str).unwrap_or("auto") {
            "fast" => BuildMode::Fast,
            "full" => BuildMode::Full,
            _ => BuildMode::Auto,
        };
        let mut overrides = BTreeMap::new();
        if let Some(map) = parsed.get("overrides").and_then(Value::as_object) {
            for (k, v) in map {
                if let Some(text) = v.as_str()
                    && self.resolve_safe_path(k).is_ok()
                {
                    overrides.insert(normalize_rel(Path::new(k)), text.to_string());
                }
            }
        }
        self.build_with_overrides(mode, &overrides)
    }

    /// Runs a build using typed arguments (ergonomic for Tauri IPC commands).
    ///
    /// # Errors
    /// Returns `(500, message)` if the orchestrator lock is poisoned or compilation fails.
    pub fn build_with_overrides(
        &self,
        mode: BuildMode,
        overrides: &BTreeMap<PathBuf, String>,
    ) -> Result<(Value, Value), (u16, String)> {
        let safe_overrides: BTreeMap<PathBuf, String> = overrides
            .iter()
            .filter_map(|(k, v)| {
                let raw = k.to_string_lossy();
                self.resolve_safe_path(&raw)
                    .ok()
                    .map(|_| (normalize_rel(k), v.clone()))
            })
            .collect();

        let result = {
            let mut orch = self
                .orchestrator
                .lock()
                .map_err(|_| (500, "orchestrator lock poisoned".to_string()))?;
            orch.build(mode, &safe_overrides).map_err(|e| (500, e))?
        };

        if let Ok(mut guard) = self.last_build.lock() {
            *guard = Some(result.clone());
        }

        let tel_json = telemetry_to_json(&result.telemetry);
        let event = obj([
            ("type", Value::String("build-completed".to_string())),
            ("telemetry", tel_json.clone()),
        ]);
        let response = obj([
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
        Ok((response, event))
    }

    /// Returns the latest compiled PDF bytes.
    #[must_use]
    pub fn latest_pdf_bytes(&self) -> Vec<u8> {
        self.orchestrator
            .lock()
            .map(|orch| orch.latest_pdf().to_vec())
            .unwrap_or_default()
    }

    /// Returns the latest compiled PDF encoded as RFC 4648 Base64 for IPC transports.
    #[must_use]
    pub fn latest_pdf_base64(&self) -> Option<String> {
        let bytes = self.latest_pdf_bytes();
        (!bytes.is_empty()).then(|| base64_encode(&bytes))
    }

    /// Returns the latest structured preview pages as JSON.
    ///
    /// # Errors
    /// Returns `(404, message)` if no build has run yet.
    pub fn preview_json(&self) -> Result<Value, (u16, String)> {
        let pages = self.last_build.lock().ok().and_then(|g| {
            g.as_ref()
                .map(|r| Value::Array(r.preview_pages.iter().map(page_to_json).collect()))
        });
        pages
            .map(|arr| obj([("preview_pages", arr)]))
            .ok_or_else(|| (404, "no preview built yet".to_string()))
    }

    /// Runs bidirectional `SyncTeX` forward search returning `{ rects: [...] }`.
    #[must_use]
    pub fn synctex_forward_json(&self, file: &str, line: u32) -> Value {
        let rects = self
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
        obj([("rects", Value::Array(arr))])
    }

    /// Runs bidirectional `SyncTeX` inverse search returning `{ location: ... | null }`.
    #[must_use]
    pub fn synctex_inverse_json(&self, page: u32, x_pt: f64, y_pt: f64) -> Value {
        let location = self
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
        obj([("location", location)])
    }
}

/// Pure-Rust RFC 4648 standard Base64 encoder (used for IPC PDF transfer in Tauri).
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use tex_engine::MockBackend;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        let cases = [
            (b"".as_slice(), ""),
            (b"f".as_slice(), "Zg=="),
            (b"fo".as_slice(), "Zm8="),
            (b"foo".as_slice(), "Zm9v"),
            (b"foob".as_slice(), "Zm9vYg=="),
            (b"fooba".as_slice(), "Zm9vYmE="),
            (b"foobar".as_slice(), "Zm9vYmFy"),
        ];
        for (raw, expected) in cases {
            assert_eq!(base64_encode(raw), expected);
        }
    }

    #[test]
    fn rpc_service_handles_project_build_pdf_base64_and_path_guards() {
        let dir = std::env::temp_dir().join(format!("lrc_rpc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(
            dir.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nXin chào.\n\\end{document}\n",
        );

        let orch = BuildOrchestrator::new(&dir, Box::new(MockBackend::new()), true);
        assert!(orch.is_ok());
        let Ok(orch) = orch else { return };
        let svc = RpcService::new(dir.clone(), orch);
        assert!(svc.is_ok());
        let Ok(svc) = svc else { return };

        assert!(svc.latest_pdf_base64().is_none());
        assert_eq!(
            svc.resolve_safe_path("../nope").map_err(|(c, _)| c),
            Err(403)
        );
        assert_eq!(
            svc.resolve_safe_path("/etc/passwd").map_err(|(c, _)| c),
            Err(403)
        );
        assert!(svc.project_json().is_ok());
        assert!(svc.save_file_json("extra.tex", "Lưu UTF-8").is_ok());
        assert!(
            svc.read_file_json("extra.tex")
                .is_ok_and(|v| v.get("content").and_then(Value::as_str) == Some("Lưu UTF-8"))
        );
        let built = svc.build_json(r#"{"mode":"full","overrides":{}}"#);
        assert!(built.is_ok());
        if let Some(b64) = svc.latest_pdf_base64() {
            assert!(b64.starts_with("JVBERi0xLjQK")); // "%PDF-1.4\n"
        } else {
            panic!("expected base64 PDF after build");
        }
        assert!(svc.preview_json().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
