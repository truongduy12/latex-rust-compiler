#![forbid(unsafe_code)]
//! Incremental LaTeX build orchestrator, pluggable [`CompileBackend`] trait,
//! `MockBackend`, and `SystemTexBackend`.

pub mod pdf;

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use pdf::{PdfLine, PdfPageSpec, build_pdf_document, extract_page_count, stitch_chapter_pages};
use tex_ast::{IncludeKind, parse_latex};
use tex_cache::{ArtifactCache, CacheStats, ContentHash};
use tex_diagnostics::{
    Diagnostic, Severity, from_missing_citations, from_syntax_issues, parse_tex_log,
};
use tex_graph::{BuildPlan, ChapterUnit, ProjectGraph, ProjectSnapshot};
use tex_slicer::{extract_tikz_jobs, substitute_cached_tikz, synthesize_chapter_document};
use tex_synctex::{PdfRect, SourceLocation, SyncTexIndex, decompress_maybe_gzip};

/// Capabilities advertised by a [`CompileBackend`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    /// True if backend works completely offline with bundled TeX support files.
    pub offline_capable: bool,
    /// True if backend produces real `SyncTeX` coordinates.
    pub supports_synctex: bool,
    /// True if backend handles native Unicode/Vietnamese OpenType fonts.
    pub supports_unicode_fonts: bool,
    /// True if backend supports standalone `TikZ` compilation.
    pub supports_tikz_externalization: bool,
}

/// Compile request passed to a [`CompileBackend`].
#[derive(Debug, Clone)]
pub struct CompileRequest {
    /// Project root directory on disk.
    pub project_root: PathBuf,
    /// Virtual root `.tex` source content (may include `\includeonly` and cached `TikZ` substitutions).
    pub primary_input: String,
    /// Virtual project-relative source files overridden in memory.
    pub virtual_files: BTreeMap<PathBuf, String>,
    /// Prior global `.aux` snapshot bytes, if available.
    pub seed_aux: Option<Vec<u8>>,
    /// If true, never perform network fetches for packages or tools.
    pub offline: bool,
    /// Maximum multi-pass iterations allowed for `.aux`/`.bbl` convergence.
    pub max_passes: u8,
    /// Hint indicating whether this is a chapter slice.
    pub chapter_hint: Option<String>,
    /// Original line-indexed source files used for preview & `SyncTeX` generation.
    pub source_files: BTreeMap<PathBuf, String>,
    /// Root `.tex` file path relative to project root.
    pub root_file: PathBuf,
}

/// Output returned by a [`CompileBackend`] invocation.
#[derive(Debug, Clone)]
pub struct CompileOutput {
    /// Compiled PDF bytes.
    pub pdf_bytes: Vec<u8>,
    /// Uncompressed `SyncTeX` v1 text, if emitted.
    pub synctex_text: Option<String>,
    /// Produced `.aux` bytes for future chapter-isolated builds.
    pub aux_bytes: Option<Vec<u8>>,
    /// Produced `.bbl` bytes, if bibliography ran.
    pub bbl_bytes: Option<Vec<u8>>,
    /// Raw TeX/BibTeX console log.
    pub raw_log: String,
    /// Number of TeX passes executed.
    pub passes_run: u8,
    /// Optional structured page preview blocks for crisp HTML/Canvas rendering.
    pub page_specs: Vec<PdfPageSpec>,
    /// Structured UI preview pages (preserves full Vietnamese UTF-8 text).
    pub preview_pages: Vec<PagePreview>,
}

/// Errors returned by a [`CompileBackend`].
#[derive(Debug)]
pub struct BackendError {
    /// Concise error description.
    pub message: String,
    /// Optional raw TeX log output.
    pub raw_log: String,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BackendError {}

/// Pluggable TeX compilation engine abstraction.
///
/// Implemented by [`MockBackend`], [`SystemTexBackend`], and the macOS-ready
/// `tex-backend-tectonic` crate.
pub trait CompileBackend: Send + Sync {
    /// Short identifier for telemetry and UI display.
    fn name(&self) -> &'static str;

    /// Returns static capability metadata.
    fn capabilities(&self) -> BackendCapabilities;

    /// Compiles a full or chapter-sliced LaTeX document.
    ///
    /// # Errors
    /// Returns [`BackendError`] if compilation fails fatally without producing output.
    fn compile(&self, req: &CompileRequest) -> Result<CompileOutput, BackendError>;

    /// Compiles a single standalone `TikZ`/`PGFPlots` document into a cached PDF.
    ///
    /// # Errors
    /// Returns [`BackendError`] if standalone `TikZ` compilation fails.
    fn compile_tikz(
        &self,
        standalone_tex: &str,
        project_root: &Path,
        offline: bool,
    ) -> Result<Vec<u8>, BackendError>;

    /// Replaces 0-indexed page range `replace_range` in `master_pdf` with all pages
    /// from `slice_pdf`. Binary TeX backends (e.g. `tex-backend-tectonic` with `lopdf`)
    /// override this to enable fast chapter-sliced PDF stitching.
    fn stitch_pdf(
        &self,
        _master_pdf: &[u8],
        _replace_range: Range<usize>,
        _slice_pdf: &[u8],
    ) -> Option<Vec<u8>> {
        None
    }
}

/// Requested build mode from CLI or UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildMode {
    /// Automatically choose `NoOp`, `ChapterFast`, or `Full`.
    Auto,
    /// Prefer chapter-isolated fast build whenever a prior full build exists.
    Fast,
    /// Force a complete rebuild across all chapters.
    Full,
}

impl BuildMode {
    /// Returns the lowercase wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fast => "fast",
            Self::Full => "full",
        }
    }
}

/// Timing and cache telemetry emitted after every build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildTelemetry {
    /// Monotonic revision number.
    pub revision: u64,
    /// Backend identifier used.
    pub backend: String,
    /// Executed strategy (`noop`, `chapter-fast`, `full`).
    pub strategy: String,
    /// Reason or target chapter ID.
    pub detail: String,
    /// Time spent parsing AST and diffing the project graph.
    pub parse_ms: u64,
    /// Time spent compiling/loading `TikZ` cache entries.
    pub tikz_cache_ms: u64,
    /// Time spent inside the TeX backend.
    pub tex_pass_ms: u64,
    /// Time spent stitching PDF pages.
    pub stitch_ms: u64,
    /// Time spent building/merging `SyncTeX`.
    pub synctex_ms: u64,
    /// Total end-to-end build time.
    pub total_ms: u64,
    /// Number of TeX passes executed (smart pass skipping avoids unnecessary reruns).
    pub passes_run: u8,
    /// Total page count of the resulting PDF.
    pub page_count: usize,
    /// Content-addressed cache hit/miss breakdown.
    pub cache: CacheStats,
    /// True when compiled strictly offline.
    pub offline: bool,
}

/// A single positioned block on a preview page (full UTF-8 for Vietnamese typography).
#[derive(Debug, Clone, PartialEq)]
pub struct PagePreviewBlock {
    /// Block kind (`chapter`, `section`, `subsection`, `paragraph`, `equation`, `tikz`, `table`).
    pub kind: String,
    /// Full UTF-8 text content.
    pub text: String,
    /// Project-relative source file.
    pub file: PathBuf,
    /// 1-indexed source line number.
    pub line: u32,
    /// Vertical offset in PDF points from top edge.
    pub y_pt: f64,
    /// Height in PDF points.
    pub height_pt: f64,
    /// True if served from `TikZ` content-addressed cache.
    pub cached: bool,
}

/// Structured page model rendered crisp on Retina displays by the Swiss UI.
#[derive(Debug, Clone, PartialEq)]
pub struct PagePreview {
    /// 1-indexed master page number.
    pub page: u32,
    /// Running header text.
    pub header: String,
    /// Positioned blocks matching `SyncTeX` coordinates.
    pub blocks: Vec<PagePreviewBlock>,
}

/// Complete output of a single [`BuildOrchestrator::build`] call.
#[derive(Debug, Clone)]
pub struct BuildResult {
    /// True when no error-level diagnostics were produced.
    pub success: bool,
    /// Valid PDF 1.4 bytes of the current master output.
    pub pdf_bytes: Vec<u8>,
    /// Uncompressed `SyncTeX` v1 text representing the master PDF.
    pub synctex_text: String,
    /// Structured page previews for zero-flash Swiss paper display.
    pub preview_pages: Vec<PagePreview>,
    /// Parsed structured diagnostics (errors, warnings, info hints).
    pub diagnostics: Vec<Diagnostic>,
    /// Combined raw log text.
    pub raw_log: String,
    /// Detailed timing and cache telemetry.
    pub telemetry: BuildTelemetry,
}

/// Deterministic, zero-dependency backend used for offline dev, tests, and UI previews
/// when Tectonic/TeX Live is not yet linked or installed.
#[derive(Debug, Default)]
pub struct MockBackend;

impl MockBackend {
    /// Creates a new [`MockBackend`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl CompileBackend for MockBackend {
    fn name(&self) -> &'static str {
        "mock-pure-rust"
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            offline_capable: true,
            supports_synctex: true,
            supports_unicode_fonts: true,
            supports_tikz_externalization: true,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn compile(&self, req: &CompileRequest) -> Result<CompileOutput, BackendError> {
        let mut raw_log = String::from("This is lrc mock-pure-rust engine (offline, zero-dep)\n");
        let mut page_specs = Vec::new();
        let mut preview_pages = Vec::new();
        let mut sync_items = Vec::new();

        let root_ast = parse_latex(&req.primary_input);
        let mut target_files: Vec<(PathBuf, String)> = Vec::new();

        if let Some(ref hint) = req.chapter_hint {
            let candidate = PathBuf::from(hint).with_extension("tex");
            let alt = PathBuf::from(hint);
            if let Some(src) = req
                .virtual_files
                .get(&candidate)
                .or_else(|| req.source_files.get(&candidate))
                .or_else(|| req.virtual_files.get(&alt))
                .or_else(|| req.source_files.get(&alt))
            {
                let path = if req.source_files.contains_key(&candidate)
                    || req.virtual_files.contains_key(&candidate)
                {
                    candidate
                } else {
                    alt
                };
                target_files.push((path, src.clone()));
            }
        } else {
            for dir in &root_ast.includes {
                if matches!(dir.kind, IncludeKind::Include | IncludeKind::Input) {
                    for target in &dir.targets {
                        let p = PathBuf::from(target);
                        let with_ext = if p.extension().is_none() {
                            p.with_extension("tex")
                        } else {
                            p
                        };
                        if let Some(src) = req
                            .virtual_files
                            .get(&with_ext)
                            .or_else(|| req.source_files.get(&with_ext))
                        {
                            target_files.push((with_ext, src.clone()));
                        }
                    }
                }
            }
            if target_files.is_empty() {
                target_files.push((req.root_file.clone(), req.primary_input.clone()));
            }
        }

        let mut page_num: u32 = 1;
        for (rel_path, src) in &target_files {
            let _ = writeln!(raw_log, "(./{}", rel_path.display());
            let blocks = extract_preview_blocks(rel_path, src, &mut raw_log);
            let header = blocks
                .iter()
                .find(|b| b.kind == "chapter")
                .map_or_else(|| rel_path.display().to_string(), |b| b.text.clone());

            let mut pdf_lines = Vec::new();
            let mut cursor_y_top = 72.0_f64;
            let mut current_page_blocks = Vec::new();

            for mut block in blocks {
                if cursor_y_top + block.height_pt > 780.0 && !current_page_blocks.is_empty() {
                    page_specs.push(PdfPageSpec {
                        page_number: page_num,
                        header: header.clone(),
                        lines: std::mem::take(&mut pdf_lines),
                    });
                    preview_pages.push(PagePreview {
                        page: page_num,
                        header: header.clone(),
                        blocks: std::mem::take(&mut current_page_blocks),
                    });
                    page_num += 1;
                    cursor_y_top = 72.0;
                }

                block.y_pt = cursor_y_top;
                let size_pt = match block.kind.as_str() {
                    "chapter" => 16,
                    "section" => 13,
                    "subsection" => 11,
                    _ => 10,
                };
                let bold = matches!(block.kind.as_str(), "chapter" | "section" | "subsection");
                let y_pdf = clamp_y_bottom(cursor_y_top);
                let truncated = truncate_chars(&block.text, 82);
                pdf_lines.push(PdfLine {
                    text: truncated,
                    size_pt,
                    x_pt: 56,
                    y_pt: y_pdf,
                    bold,
                });

                sync_items.push((
                    rel_path.clone(),
                    block.line,
                    1,
                    PdfRect {
                        page: page_num,
                        x_pt: 56.0,
                        y_pt: cursor_y_top,
                        width_pt: 483.0,
                        height_pt: block.height_pt,
                    },
                ));

                cursor_y_top += block.height_pt + 8.0;
                current_page_blocks.push(block);
            }

            page_specs.push(PdfPageSpec {
                page_number: page_num,
                header: header.clone(),
                lines: pdf_lines,
            });
            preview_pages.push(PagePreview {
                page: page_num,
                header,
                blocks: current_page_blocks,
            });
            page_num += 1;
            raw_log.push_str(")\n");
        }

        let pdf_bytes = build_pdf_document(&page_specs);
        let synctex_text = Some(SyncTexIndex::from_records(sync_items).to_synctex_text());

        // Smart pass convergence: reuse seed_aux hash to simulate 1 pass when stable.
        let aux_content = build_aux_summary(&target_files);
        let passes_run = match req.seed_aux.as_deref() {
            Some(prev) if prev == aux_content.as_bytes() => 1,
            _ if req.max_passes > 1 => 2,
            _ => 1,
        };

        Ok(CompileOutput {
            pdf_bytes,
            synctex_text,
            aux_bytes: Some(aux_content.into_bytes()),
            bbl_bytes: None,
            raw_log,
            passes_run,
            page_specs,
            preview_pages,
        })
    }

    fn compile_tikz(
        &self,
        standalone_tex: &str,
        _project_root: &Path,
        _offline: bool,
    ) -> Result<Vec<u8>, BackendError> {
        let preview = standalone_tex.lines().take(4).collect::<Vec<_>>().join(" ");
        let spec = PdfPageSpec {
            page_number: 1,
            header: "Cached TikZ/PGFPlots Graphic".to_string(),
            lines: vec![PdfLine {
                text: truncate_chars(&preview, 80),
                size_pt: 10,
                x_pt: 56,
                y_pt: 740,
                bold: false,
            }],
        };
        Ok(build_pdf_document(&[spec]))
    }
}

/// Optional backend invoking a locally installed `tectonic` or `xelatex` executable.
#[derive(Debug, Clone)]
pub struct SystemTexBackend {
    kind: SystemTexKind,
    executable: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SystemTexKind {
    Tectonic,
    XeLaTeX,
}

impl SystemTexBackend {
    /// Probes `$PATH` for `tectonic` first, then `xelatex`.
    #[must_use]
    pub fn detect() -> Option<Self> {
        for (name, kind) in [
            ("tectonic", SystemTexKind::Tectonic),
            ("xelatex", SystemTexKind::XeLaTeX),
        ] {
            if let Some(path) = find_in_path(name) {
                return Some(Self {
                    kind,
                    executable: path,
                });
            }
        }
        None
    }
}

impl CompileBackend for SystemTexBackend {
    fn name(&self) -> &'static str {
        match self.kind {
            SystemTexKind::Tectonic => "system-tectonic",
            SystemTexKind::XeLaTeX => "system-xelatex",
        }
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            offline_capable: matches!(self.kind, SystemTexKind::XeLaTeX),
            supports_synctex: true,
            supports_unicode_fonts: true,
            supports_tikz_externalization: true,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn compile(&self, req: &CompileRequest) -> Result<CompileOutput, BackendError> {
        let project_root =
            fs::canonicalize(&req.project_root).unwrap_or_else(|_| req.project_root.clone());
        let cache_dir = project_root.join(".lrc-cache");
        let stage_dir = cache_dir.join("stage");
        let out_dir = cache_dir.join("system-out");
        let _ = fs::create_dir_all(&out_dir);

        let input_path =
            stage_system_workspace(&project_root, &stage_dir, req).map_err(|err| BackendError {
                message: format!("failed to stage virtual workspace: {err}"),
                raw_log: String::new(),
            })?;

        let texinputs = build_texinputs(&stage_dir, &project_root);
        let mut raw_log = String::new();
        let mut passes_run: u8 = 0;

        match self.kind {
            SystemTexKind::Tectonic => {
                let bundle_path = std::env::var_os("LRC_BUNDLE_PATH")
                    .map(PathBuf::from)
                    .filter(|p| p.exists());
                let args =
                    build_tectonic_args(&input_path, &out_dir, req.offline, bundle_path.as_deref());
                let mut cmd = Command::new(&self.executable);
                cmd.current_dir(&project_root)
                    .env("TEXINPUTS", &texinputs)
                    .env("BIBINPUTS", &texinputs)
                    .args(&args);
                let output = cmd.output().map_err(|err| BackendError {
                    message: format!("failed to run `{}`: {err}", self.executable.display()),
                    raw_log: String::new(),
                })?;
                let _ = writeln!(
                    raw_log,
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                passes_run = 1;
                if !output.status.success() {
                    let detail = first_error_summary(&raw_log);
                    let message = if detail.is_empty() {
                        format!("{} exited with status {}", self.name(), output.status)
                    } else {
                        format!(
                            "{} exited with status {}: {detail}",
                            self.name(),
                            output.status
                        )
                    };
                    return Err(BackendError { message, raw_log });
                }
            }
            SystemTexKind::XeLaTeX => {
                let args = build_xelatex_args(&input_path, &out_dir);
                let max_passes = req.max_passes.max(1);
                let mut prev_aux_hash = req.seed_aux.as_deref().map(ContentHash::of_bytes);
                let mut bib_ran = false;

                for _ in 0..max_passes {
                    let mut cmd = Command::new(&self.executable);
                    cmd.current_dir(&project_root)
                        .env("TEXINPUTS", &texinputs)
                        .env("BIBINPUTS", &texinputs)
                        .args(&args);
                    let output = cmd.output().map_err(|err| BackendError {
                        message: format!("failed to run `{}`: {err}", self.executable.display()),
                        raw_log: String::new(),
                    })?;
                    let _ = writeln!(
                        raw_log,
                        "{}\n{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    passes_run = passes_run.saturating_add(1);
                    if !output.status.success() {
                        let detail = first_error_summary(&raw_log);
                        let message = if detail.is_empty() {
                            format!("{} exited with status {}", self.name(), output.status)
                        } else {
                            format!(
                                "{} exited with status {}: {detail}",
                                self.name(),
                                output.status
                            )
                        };
                        return Err(BackendError { message, raw_log });
                    }

                    let bcf_path = out_dir.join("lrc_driver.bcf");
                    let aux_path = out_dir.join("lrc_driver.aux");
                    let bbl_path = out_dir.join("lrc_driver.bbl");
                    if !bib_ran && !bbl_path.is_file() {
                        let aux_text = fs::read_to_string(&aux_path).unwrap_or_default();
                        if bcf_path.is_file() {
                            run_bib_tool(
                                "LRC_BIBER_PATH",
                                "biber",
                                &out_dir,
                                "lrc_driver",
                                &mut raw_log,
                            );
                            bib_ran = true;
                            continue;
                        } else if aux_text.contains("\\citation{") {
                            run_bib_tool(
                                "LRC_BIBTEX_PATH",
                                "bibtex",
                                &out_dir,
                                "lrc_driver",
                                &mut raw_log,
                            );
                            bib_ran = true;
                            continue;
                        }
                    }

                    let next_hash = fs::read(&aux_path).ok().map(|b| ContentHash::of_bytes(&b));
                    if next_hash == prev_aux_hash {
                        break;
                    }
                    prev_aux_hash = next_hash;
                }
            }
        }

        let pdf_path = out_dir.join("lrc_driver.pdf");
        if !pdf_path.is_file() {
            return Err(BackendError {
                message: format!("{} did not produce PDF output", self.name()),
                raw_log,
            });
        }
        let pdf_bytes = fs::read(&pdf_path).map_err(|err| BackendError {
            message: format!("failed to read compiled PDF: {err}"),
            raw_log: raw_log.clone(),
        })?;
        let aux_bytes = fs::read(out_dir.join("lrc_driver.aux")).ok();
        let bbl_bytes = fs::read(out_dir.join("lrc_driver.bbl")).ok();
        let synctex_text = read_synctex_from_dir(&out_dir, "lrc_driver");

        Ok(CompileOutput {
            pdf_bytes,
            synctex_text,
            aux_bytes,
            bbl_bytes,
            raw_log,
            passes_run,
            page_specs: Vec::new(),
            preview_pages: Vec::new(),
        })
    }

    fn compile_tikz(
        &self,
        standalone_tex: &str,
        project_root: &Path,
        offline: bool,
    ) -> Result<Vec<u8>, BackendError> {
        let req = CompileRequest {
            project_root: project_root.to_path_buf(),
            primary_input: standalone_tex.to_string(),
            virtual_files: BTreeMap::new(),
            seed_aux: None,
            offline,
            max_passes: 1,
            chapter_hint: None,
            source_files: BTreeMap::new(),
            root_file: PathBuf::from("tikz.tex"),
        };
        Ok(self.compile(&req)?.pdf_bytes)
    }
}

/// Stateful incremental orchestrator coordinating AST parsing, caching, slicing,
/// pass convergence, PDF stitching, diagnostics, and bidirectional `SyncTeX`.
pub struct BuildOrchestrator {
    root_dir: PathBuf,
    cache: ArtifactCache,
    backend: Box<dyn CompileBackend>,
    offline: bool,
    revision: u64,
    last_snapshot: Option<ProjectSnapshot>,
    master_pdf: Vec<u8>,
    master_pages: Vec<PdfPageSpec>,
    master_preview: Vec<PagePreview>,
    chapter_page_ranges: BTreeMap<String, Range<usize>>,
    synctex: SyncTexIndex,
    last_result: Option<BuildResult>,
}

impl BuildOrchestrator {
    /// Creates a new [`BuildOrchestrator`] for `root_dir`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `.lrc-cache/` cannot be initialized.
    pub fn new(
        root_dir: impl Into<PathBuf>,
        backend: Box<dyn CompileBackend>,
        offline: bool,
    ) -> std::io::Result<Self> {
        let root_dir = root_dir.into();
        let root_dir = fs::canonicalize(&root_dir).unwrap_or(root_dir);
        let cache = ArtifactCache::open(&root_dir)?;
        Ok(Self {
            root_dir,
            cache,
            backend,
            offline,
            revision: 0,
            last_snapshot: None,
            master_pdf: Vec::new(),
            master_pages: Vec::new(),
            master_preview: Vec::new(),
            chapter_page_ranges: BTreeMap::new(),
            synctex: SyncTexIndex::default(),
            last_result: None,
        })
    }

    /// Returns the name of the active compile backend.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    /// Returns whether strict offline mode is active.
    #[must_use]
    pub const fn is_offline(&self) -> bool {
        self.offline
    }

    /// Returns the most recent compiled PDF bytes, if any.
    #[must_use]
    pub fn latest_pdf(&self) -> &[u8] {
        &self.master_pdf
    }

    /// Returns the current `SyncTeX` index.
    #[must_use]
    pub const fn synctex(&self) -> &SyncTexIndex {
        &self.synctex
    }

    /// Performs forward search `(file, line) -> Vec<PdfRect>`.
    #[must_use]
    pub fn forward_search(&self, file: &Path, line: u32) -> Vec<PdfRect> {
        self.synctex.forward_search(file, line)
    }

    /// Performs inverse search `(page, x_pt, y_pt) -> Option<SourceLocation>`.
    #[must_use]
    pub fn inverse_search(&self, page: u32, x_pt: f64, y_pt: f64) -> Option<SourceLocation> {
        self.synctex.inverse_search(page, x_pt, y_pt)
    }

    /// Scans the project and executes an incremental build.
    ///
    /// # Errors
    /// Returns a descriptive error string if project scanning or compilation fails fatally.
    #[allow(clippy::too_many_lines)]
    pub fn build(
        &mut self,
        mode: BuildMode,
        overrides: &BTreeMap<PathBuf, String>,
    ) -> Result<BuildResult, String> {
        let total_start = Instant::now();

        let parse_start = Instant::now();
        let graph = ProjectGraph::scan(&self.root_dir, overrides).map_err(|e| e.to_string())?;
        let parse_ms = elapsed_ms(parse_start);

        let force_full = mode == BuildMode::Full || self.last_snapshot.is_none();
        let plan = graph.plan_build(self.last_snapshot.as_ref(), force_full);

        let mut diagnostics = collect_static_diagnostics(&graph);

        if matches!(plan, BuildPlan::NoOp)
            && let Some(prev) = self.last_result.as_ref()
        {
            self.revision += 1;
            let mut cache_stats = prev.telemetry.cache;
            cache_stats.aux_hits = cache_stats.aux_hits.saturating_add(1);
            let telemetry = BuildTelemetry {
                revision: self.revision,
                backend: self.backend.name().to_string(),
                strategy: "noop".to_string(),
                detail: "no source changes detected".to_string(),
                parse_ms,
                tikz_cache_ms: 0,
                tex_pass_ms: 0,
                stitch_ms: 0,
                synctex_ms: 0,
                total_ms: elapsed_ms(total_start),
                passes_run: 0,
                page_count: prev.telemetry.page_count,
                cache: cache_stats,
                offline: self.offline,
            };
            let res = BuildResult {
                success: prev.success,
                pdf_bytes: prev.pdf_bytes.clone(),
                synctex_text: prev.synctex_text.clone(),
                preview_pages: prev.preview_pages.clone(),
                diagnostics,
                raw_log: "No-op build: project unchanged.\n".to_string(),
                telemetry,
            };
            self.last_result = Some(res.clone());
            return Ok(res);
        }

        // Step 1: Content-addressed TikZ/PGFPlots caching & virtual buffer substitution.
        let tikz_start = Instant::now();
        let (virtual_files, mut cache_stats) = self.prepare_tikz_cache(&graph, &mut diagnostics);
        let tikz_cache_ms = elapsed_ms(tikz_start);

        let root_src = virtual_files
            .get(&graph.root_file)
            .cloned()
            .or_else(|| graph.files.get(&graph.root_file).map(|n| n.content.clone()))
            .unwrap_or_default();
        let root_ast = graph.files.get(&graph.root_file).map(|n| &n.ast);

        let (strategy, detail, chapter_target, primary_input) = match (&plan, mode) {
            (BuildPlan::ChapterFast { chapter_id, .. }, BuildMode::Auto | BuildMode::Fast) => {
                let unit = graph.chapters.iter().find(|c| &c.id == chapter_id);
                if let (Some(unit), Some(ast)) = (unit, root_ast) {
                    let body = virtual_files
                        .get(&unit.rel_path)
                        .or_else(|| graph.files.get(&unit.rel_path).map(|n| &n.content))
                        .map(String::as_str);
                    let virtual_root = synthesize_chapter_document(
                        &root_src,
                        ast,
                        &unit.id,
                        unit.is_include,
                        body,
                    )
                    .unwrap_or_else(|_| root_src.clone());
                    (
                        "chapter-fast",
                        unit.id.clone(),
                        Some(unit.clone()),
                        virtual_root,
                    )
                } else {
                    ("full", "fallback full build".to_string(), None, root_src)
                }
            }
            (BuildPlan::Full { reason, .. }, _) => ("full", reason.clone(), None, root_src),
            _ => ("full", "full rebuild".to_string(), None, root_src),
        };

        // Step 2: Reuse global `.aux` snapshot to preserve cross-chapter counters/refs.
        let seed_aux = self.cache.load_aux_snapshot("main.aux");
        if seed_aux.is_some() {
            cache_stats.aux_hits = cache_stats.aux_hits.saturating_add(1);
        }

        let source_files: BTreeMap<PathBuf, String> = graph
            .files
            .iter()
            .map(|(p, n)| (p.clone(), n.content.clone()))
            .collect();

        let req = CompileRequest {
            project_root: self.root_dir.clone(),
            primary_input,
            virtual_files,
            seed_aux,
            offline: self.offline,
            max_passes: 3,
            chapter_hint: chapter_target.as_ref().map(|u| u.id.clone()),
            source_files,
            root_file: graph.root_file.clone(),
        };

        // Step 3: Run backend.
        let tex_start = Instant::now();
        let output = self.backend.compile(&req).map_err(|err| err.to_string())?;
        let tex_pass_ms = elapsed_ms(tex_start);

        if let Some(aux) = output.aux_bytes.as_deref() {
            let _ = self.cache.save_aux_snapshot("main.aux", aux);
        }

        diagnostics.extend(parse_tex_log(&output.raw_log, &graph.root_file));

        // Step 4: Stitch chapter slice or replace master PDF.
        let stitch_start = Instant::now();
        let synctex_slice = output
            .synctex_text
            .as_deref()
            .map(SyncTexIndex::parse)
            .unwrap_or_default();

        let page_count = if let Some(unit) = chapter_target.as_ref()
            && !output.page_specs.is_empty()
            && let Some(old_range) = self.chapter_page_ranges.get(&unit.id).cloned()
        {
            cache_stats.chapter_misses = cache_stats.chapter_misses.saturating_add(1);
            let other_chapters = u32::try_from(graph.chapters.len().saturating_sub(1)).unwrap_or(0);
            cache_stats.chapter_hits = cache_stats.chapter_hits.saturating_add(other_chapters);
            cache_stats.saved_ms_estimate = cache_stats
                .saved_ms_estimate
                .saturating_add(u64::from(other_chapters) * 240);

            let (stitched_specs, stitched_pdf) =
                stitch_chapter_pages(&self.master_pages, old_range.clone(), &output.page_specs);
            let new_len = output.page_specs.len();
            let old_len = old_range.end.saturating_sub(old_range.start);
            let delta =
                isize::try_from(new_len).unwrap_or(0) - isize::try_from(old_len).unwrap_or(0);

            // Merge preview pages with updated page numbers.
            let mut merged_preview =
                Vec::with_capacity(self.master_preview.len().saturating_sub(old_len) + new_len);
            let start = old_range.start.min(self.master_preview.len());
            let end = old_range.end.min(self.master_preview.len()).max(start);
            merged_preview.extend_from_slice(&self.master_preview[..start]);
            merged_preview.extend_from_slice(&output.preview_pages);
            merged_preview.extend_from_slice(&self.master_preview[end..]);
            for (idx, p) in merged_preview.iter_mut().enumerate() {
                p.page = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            }

            // Update chapter page range table.
            for (cid, range) in &mut self.chapter_page_ranges {
                if cid == &unit.id {
                    *range = start..(start + new_len);
                } else if range.start >= end {
                    let ns = shift_index(range.start, delta);
                    let ne = shift_index(range.end, delta);
                    *range = ns..ne;
                }
            }

            let start_page_1 = u32::try_from(start + 1).unwrap_or(1);
            let old_pages_u32 = u32::try_from(old_len).unwrap_or(0);
            let new_pages_u32 = u32::try_from(new_len).unwrap_or(1);
            self.synctex.replace_page_range(
                start_page_1,
                old_pages_u32,
                &synctex_slice,
                new_pages_u32,
            );

            self.master_pages = stitched_specs;
            self.master_preview = merged_preview;
            self.master_pdf = stitched_pdf;
            self.master_pages.len()
        } else if let Some(unit) = chapter_target.as_ref()
            && output.page_specs.is_empty()
            && let Some(old_range) = self.chapter_page_ranges.get(&unit.id).cloned()
            && let Some(stitched_pdf) =
                self.backend
                    .stitch_pdf(&self.master_pdf, old_range.clone(), &output.pdf_bytes)
        {
            cache_stats.chapter_misses = cache_stats.chapter_misses.saturating_add(1);
            let other_chapters = u32::try_from(graph.chapters.len().saturating_sub(1)).unwrap_or(0);
            cache_stats.chapter_hits = cache_stats.chapter_hits.saturating_add(other_chapters);
            cache_stats.saved_ms_estimate = cache_stats
                .saved_ms_estimate
                .saturating_add(u64::from(other_chapters) * 240);

            let new_len = extract_page_count(&output.pdf_bytes)
                .or_else(|| usize::try_from(synctex_slice.max_page()).ok())
                .unwrap_or(1)
                .max(1);
            let old_len = old_range.end.saturating_sub(old_range.start);
            let delta =
                isize::try_from(new_len).unwrap_or(0) - isize::try_from(old_len).unwrap_or(0);
            let start = old_range.start;
            let end = old_range.end;

            for (cid, range) in &mut self.chapter_page_ranges {
                if cid == &unit.id {
                    *range = start..(start + new_len);
                } else if range.start >= end {
                    let ns = shift_index(range.start, delta);
                    let ne = shift_index(range.end, delta);
                    *range = ns..ne;
                }
            }

            let start_page_1 = u32::try_from(start + 1).unwrap_or(1);
            let old_pages_u32 = u32::try_from(old_len).unwrap_or(0);
            let new_pages_u32 = u32::try_from(new_len).unwrap_or(1);
            self.synctex.replace_page_range(
                start_page_1,
                old_pages_u32,
                &synctex_slice,
                new_pages_u32,
            );

            self.master_pdf = stitched_pdf;
            extract_page_count(&self.master_pdf).unwrap_or(new_len)
        } else {
            self.master_pdf.clone_from(&output.pdf_bytes);
            self.master_pages.clone_from(&output.page_specs);
            self.master_preview.clone_from(&output.preview_pages);
            self.chapter_page_ranges = if self.master_preview.is_empty() {
                compute_chapter_ranges_from_synctex(&graph.chapters, &synctex_slice)
            } else {
                compute_chapter_ranges(&graph.chapters, &self.master_preview)
            };
            self.synctex = synctex_slice;
            extract_page_count(&self.master_pdf).unwrap_or(self.master_preview.len().max(1))
        };
        let stitch_ms = elapsed_ms(stitch_start);

        let synctex_start = Instant::now();
        let synctex_text = self.synctex.to_synctex_text();
        let synctex_ms = elapsed_ms(synctex_start);

        let _ = self.cache.save_master_pdf(&self.master_pdf);
        self.last_snapshot = Some(graph.snapshot);
        self.revision += 1;

        let success = !diagnostics.iter().any(|d| d.severity == Severity::Error);
        let telemetry = BuildTelemetry {
            revision: self.revision,
            backend: self.backend.name().to_string(),
            strategy: strategy.to_string(),
            detail,
            parse_ms,
            tikz_cache_ms,
            tex_pass_ms,
            stitch_ms,
            synctex_ms,
            total_ms: elapsed_ms(total_start),
            passes_run: output.passes_run,
            page_count,
            cache: cache_stats,
            offline: self.offline,
        };

        let result = BuildResult {
            success,
            pdf_bytes: self.master_pdf.clone(),
            synctex_text,
            preview_pages: self.master_preview.clone(),
            diagnostics,
            raw_log: output.raw_log,
            telemetry,
        };
        self.last_result = Some(result.clone());
        Ok(result)
    }

    fn prepare_tikz_cache(
        &self,
        graph: &ProjectGraph,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> (BTreeMap<PathBuf, String>, CacheStats) {
        let mut virtual_files = BTreeMap::new();
        let mut stats = CacheStats::default();
        let tikz_preamble = graph
            .files
            .get(&graph.root_file)
            .map_or(&[][..], |n| n.ast.tikz_preamble.as_slice());

        for (rel_path, node) in &graph.files {
            let jobs = extract_tikz_jobs(&node.ast, rel_path, tikz_preamble);
            let mut replacements = Vec::new();
            for job in jobs {
                if let Some(cached_pdf) = self.cache.get_tikz_pdf(&job.hash) {
                    stats.tikz_hits = stats.tikz_hits.saturating_add(1);
                    stats.saved_ms_estimate = stats.saved_ms_estimate.saturating_add(850);
                    let rel_pdf = cached_pdf
                        .strip_prefix(&self.root_dir)
                        .unwrap_or(&cached_pdf)
                        .to_path_buf();
                    replacements.push((job.span, rel_pdf));
                } else {
                    stats.tikz_misses = stats.tikz_misses.saturating_add(1);
                    match self.backend.compile_tikz(
                        &job.standalone_tex,
                        &self.root_dir,
                        self.offline,
                    ) {
                        Ok(pdf_bytes) => {
                            if let Ok(path) = self.cache.put_tikz_pdf(&job.hash, &pdf_bytes) {
                                let rel_pdf = path
                                    .strip_prefix(&self.root_dir)
                                    .unwrap_or(&path)
                                    .to_path_buf();
                                replacements.push((job.span, rel_pdf));
                            }
                        }
                        Err(err) => {
                            diagnostics.push(Diagnostic {
                                severity: Severity::Error,
                                file: rel_path.clone(),
                                line: Some(job.span.line),
                                column: Some(job.span.column),
                                code: Some("tikz-cache".to_string()),
                                message: format!("TikZ externalization failed: {}", err.message),
                                hint: Some(
                                    "Add `[remember picture]` or inspect the TikZ preamble dependencies."
                                        .to_string(),
                                ),
                                raw_excerpt: err.raw_log,
                            });
                        }
                    }
                }
            }
            if !replacements.is_empty() {
                virtual_files.insert(
                    rel_path.clone(),
                    substitute_cached_tikz(&node.content, &replacements),
                );
            }
        }
        (virtual_files, stats)
    }
}

fn collect_static_diagnostics(graph: &ProjectGraph) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for (rel_path, node) in &graph.files {
        diags.extend(from_syntax_issues(rel_path, &node.ast.syntax_issues));
    }
    for cycle in &graph.cycles {
        diags.push(Diagnostic {
            severity: Severity::Error,
            file: graph.root_file.clone(),
            line: None,
            column: None,
            code: Some("include-cycle".to_string()),
            message: cycle.clone(),
            hint: Some("Break the circular \\input / \\include dependency.".to_string()),
            raw_excerpt: cycle.clone(),
        });
    }
    let missing = graph.missing_citations();
    diags.extend(from_missing_citations(&graph.root_file, &missing));
    diags
}

#[allow(clippy::too_many_lines)]
fn extract_preview_blocks(
    rel_path: &Path,
    src: &str,
    raw_log: &mut String,
) -> Vec<PagePreviewBlock> {
    let mut blocks = Vec::new();
    let mut in_tikz = false;
    let mut in_table = false;
    let mut in_math = false;

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('%') {
            continue;
        }
        if trimmed.contains("\\unknowncmd") {
            let _ = writeln!(
                raw_log,
                "! Undefined control sequence.\nl.{line_no} {trimmed}"
            );
        }

        if trimmed.starts_with("\\begin{tikzpicture}") || trimmed.starts_with("\\begin{pgfpicture}")
        {
            in_tikz = true;
            let cached = trimmed.contains(".lrc-cache");
            blocks.push(PagePreviewBlock {
                kind: "tikz".to_string(),
                text: "TikZ / PGFPlots Vector Figure".to_string(),
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: 92.0,
                cached,
            });
            continue;
        }
        if trimmed.starts_with("\\end{tikzpicture}") || trimmed.starts_with("\\end{pgfpicture}") {
            in_tikz = false;
            continue;
        }
        if in_tikz {
            continue;
        }

        if trimmed.starts_with("\\includegraphics") && trimmed.contains(".lrc-cache/tikz") {
            blocks.push(PagePreviewBlock {
                kind: "tikz".to_string(),
                text: "TikZ / PGFPlots Vector Figure (cached)".to_string(),
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: 92.0,
                cached: true,
            });
            continue;
        }

        if trimmed.starts_with("\\begin{tabular}") {
            in_table = true;
            blocks.push(PagePreviewBlock {
                kind: "table".to_string(),
                text: "Table Environment".to_string(),
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: 68.0,
                cached: false,
            });
            continue;
        }
        if trimmed.starts_with("\\end{tabular}") {
            in_table = false;
            continue;
        }
        if in_table {
            continue;
        }

        if trimmed.starts_with("\\begin{equation}") || trimmed == "\\[" {
            in_math = true;
            continue;
        }
        if trimmed.starts_with("\\end{equation}") || trimmed == "\\]" {
            in_math = false;
            continue;
        }
        if in_math {
            if !trimmed.starts_with("\\label") {
                blocks.push(PagePreviewBlock {
                    kind: "equation".to_string(),
                    text: trimmed.to_string(),
                    file: rel_path.to_path_buf(),
                    line: line_no,
                    y_pt: 0.0,
                    height_pt: 32.0,
                    cached: false,
                });
            }
            continue;
        }

        if let Some(title) = extract_brace_command(trimmed, "\\chapter") {
            blocks.push(PagePreviewBlock {
                kind: "chapter".to_string(),
                text: title,
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: 34.0,
                cached: false,
            });
        } else if let Some(title) = extract_brace_command(trimmed, "\\section") {
            blocks.push(PagePreviewBlock {
                kind: "section".to_string(),
                text: title,
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: 24.0,
                cached: false,
            });
        } else if let Some(title) = extract_brace_command(trimmed, "\\subsection") {
            blocks.push(PagePreviewBlock {
                kind: "subsection".to_string(),
                text: title,
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: 20.0,
                cached: false,
            });
        } else if !trimmed.starts_with('\\') {
            blocks.push(PagePreviewBlock {
                kind: "paragraph".to_string(),
                text: strip_simple_latex(trimmed),
                file: rel_path.to_path_buf(),
                line: line_no,
                y_pt: 0.0,
                height_pt: estimate_paragraph_height(trimmed),
                cached: false,
            });
        }
    }
    blocks
}

fn extract_brace_command(line: &str, prefix: &str) -> Option<String> {
    let rest = line.strip_prefix(prefix)?;
    let rest = rest.strip_prefix('*').unwrap_or(rest).trim_start();
    let inner = rest.strip_prefix('{')?;
    let end = inner.rfind('}')?;
    Some(strip_simple_latex(inner[..end].trim()))
}

fn parse_balanced_group(s: &str, open: char, close: char) -> Option<(&str, &str)> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if first != open {
        return None;
    }
    let start = first.len_utf8();
    let mut depth = 1usize;
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&s[start..idx], &s[idx + ch.len_utf8()..]));
            }
        }
    }
    None
}

fn render_inline_command<'a>(cmd: &str, rest: &'a str, out: &mut String) -> &'a str {
    let rest_no_star = rest.strip_prefix('*').unwrap_or(rest);
    if matches!(
        cmd,
        "cite" | "citep" | "citet" | "autocite" | "parencite" | "textcite"
    ) {
        let mut cursor = rest_no_star.trim_start();
        let mut opt_note: Option<&str> = None;
        if let Some((opt, after)) = parse_balanced_group(cursor, '[', ']') {
            let trimmed = opt.trim();
            if !trimmed.is_empty() {
                opt_note = Some(trimmed);
            }
            cursor = after.trim_start();
        }
        if let Some((keys, after)) = parse_balanced_group(cursor, '{', '}') {
            let formatted: Vec<&str> = keys
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .collect();
            out.push('[');
            out.push_str(&formatted.join(", "));
            if let Some(note) = opt_note {
                out.push_str(", ");
                out.push_str(&strip_simple_latex(note));
            }
            out.push(']');
            return after;
        }
        return rest;
    }

    if cmd == "eqref"
        && let Some((label, after)) = parse_balanced_group(rest_no_star.trim_start(), '{', '}')
    {
        out.push('(');
        out.push_str(label.trim());
        out.push(')');
        return after;
    }

    if matches!(cmd, "ref" | "pageref" | "autoref" | "cref" | "Cref")
        && let Some((label, after)) = parse_balanced_group(rest_no_star.trim_start(), '{', '}')
    {
        out.push('[');
        out.push_str(label.trim());
        out.push(']');
        return after;
    }

    if matches!(
        cmd,
        "texttt"
            | "textit"
            | "textbf"
            | "emph"
            | "textsc"
            | "underline"
            | "text"
            | "textrm"
            | "textsf"
            | "mathrm"
    ) && let Some((inner, after)) = parse_balanced_group(rest.trim_start(), '{', '}')
    {
        out.push_str(&strip_simple_latex(inner));
        return after;
    }

    match cmd {
        "textbackslash" => {
            out.push('\\');
            rest.strip_prefix(' ').unwrap_or(rest)
        }
        "LaTeX" => {
            out.push_str("LaTeX");
            rest
        }
        "TeX" => {
            out.push_str("TeX");
            rest
        }
        _ => rest,
    }
}

fn strip_simple_latex(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(ch) = rest.chars().next() {
        if ch == '\\' {
            let after_slash = &rest[1..];
            let Some(next) = after_slash.chars().next() else {
                break;
            };
            match next {
                '%' | '&' | '_' | '#' | '$' | '{' | '}' => {
                    out.push(next);
                    rest = &after_slash[next.len_utf8()..];
                }
                ',' => {
                    out.push(' ');
                    rest = &after_slash[1..];
                }
                c if c.is_ascii_alphabetic() => {
                    let cmd_len = after_slash
                        .find(|x: char| !x.is_ascii_alphabetic())
                        .unwrap_or(after_slash.len());
                    let cmd = &after_slash[..cmd_len];
                    let after_cmd = &after_slash[cmd_len..];
                    rest = render_inline_command(cmd, after_cmd, &mut out);
                }
                _ => {
                    rest = &after_slash[next.len_utf8()..];
                }
            }
            continue;
        }

        if rest.starts_with("---") {
            out.push('—');
            rest = &rest[3..];
        } else if rest.starts_with("--") {
            out.push('–');
            rest = &rest[2..];
        } else if ch == '~' {
            out.push(' ');
            rest = &rest[1..];
        } else if matches!(ch, '{' | '}') {
            rest = &rest[1..];
        } else {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }

    out
}

fn estimate_paragraph_height(text: &str) -> f64 {
    let chars = text.chars().count();
    let lines = (chars / 82).max(1) + 1;
    #[allow(clippy::cast_precision_loss)]
    let out = (lines as f64) * 14.5;
    out
}

fn clamp_y_bottom(y_top: f64) -> u32 {
    let bottom = (842.0 - y_top - 14.0).clamp(40.0, 790.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out = bottom as u32;
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn build_aux_summary(targets: &[(PathBuf, String)]) -> String {
    let mut aux = String::new();
    for (path, src) in targets {
        let ast = parse_latex(src);
        for label in &ast.labels {
            let _ = writeln!(aux, "\\newlabel{{{}}}{{{}}}", label.key, path.display());
        }
    }
    aux
}

fn compute_chapter_ranges(
    chapters: &[ChapterUnit],
    preview_pages: &[PagePreview],
) -> BTreeMap<String, Range<usize>> {
    let mut ranges = BTreeMap::new();
    for unit in chapters {
        let mut first = None;
        let mut last = None;
        for (idx, page) in preview_pages.iter().enumerate() {
            let belongs = page.blocks.iter().any(|b| b.file == unit.rel_path);
            if belongs {
                if first.is_none() {
                    first = Some(idx);
                }
                last = Some(idx + 1);
            }
        }
        if let (Some(s), Some(e)) = (first, last) {
            ranges.insert(unit.id.clone(), s..e);
        }
    }
    ranges
}

fn compute_chapter_ranges_from_synctex(
    chapters: &[ChapterUnit],
    synctex: &SyncTexIndex,
) -> BTreeMap<String, Range<usize>> {
    let mut ranges = BTreeMap::new();
    for unit in chapters {
        if let Some(range) = synctex.page_range_for_file(&unit.rel_path) {
            ranges.insert(unit.id.clone(), range);
        }
    }
    ranges
}

fn shift_index(val: usize, delta: isize) -> usize {
    if delta >= 0 {
        val.saturating_add(delta.unsigned_abs())
    } else {
        val.saturating_sub(delta.unsigned_abs())
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
fn stage_virtual_workspace(
    stage_dir: &Path,
    primary_input: &str,
    virtual_files: &BTreeMap<PathBuf, String>,
    seed_aux: Option<&[u8]>,
) -> std::io::Result<PathBuf> {
    if stage_dir.exists() {
        let _ = fs::remove_dir_all(stage_dir);
    }
    fs::create_dir_all(stage_dir)?;
    let driver_path = stage_dir.join("lrc_driver.tex");
    fs::write(&driver_path, primary_input)?;
    if let Some(aux) = seed_aux {
        fs::write(stage_dir.join("lrc_driver.aux"), aux)?;
    }
    for (rel, content) in virtual_files {
        let dest = stage_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, content)?;
    }
    Ok(driver_path)
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".lrc-cache" || name == ".git" || name == "target" {
            continue;
        }
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if file_type.is_dir() {
            copy_dir_filtered(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn stage_system_workspace(
    project_root: &Path,
    stage_dir: &Path,
    req: &CompileRequest,
) -> std::io::Result<PathBuf> {
    if stage_dir.exists() {
        let _ = fs::remove_dir_all(stage_dir);
    }
    fs::create_dir_all(stage_dir)?;
    copy_dir_filtered(project_root, stage_dir)?;

    let tikz_src = project_root.join(".lrc-cache").join("tikz");
    if tikz_src.is_dir() {
        copy_dir_filtered(&tikz_src, &stage_dir.join(".lrc-cache").join("tikz"))?;
    }

    for (rel, content) in &req.source_files {
        let dest = stage_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, content)?;
    }
    for (rel, content) in &req.virtual_files {
        let dest = stage_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, content)?;
    }

    let driver_path = stage_dir.join("lrc_driver.tex");
    fs::write(&driver_path, &req.primary_input)?;
    if let Some(aux) = req.seed_aux.as_deref() {
        fs::write(stage_dir.join("lrc_driver.aux"), aux)?;
    }
    Ok(driver_path)
}

fn build_texinputs(stage_dir: &Path, project_root: &Path) -> String {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let existing = std::env::var("TEXINPUTS").unwrap_or_default();
    format!(
        "{}{sep}{}{sep}{existing}",
        stage_dir.display(),
        project_root.display()
    )
}

fn first_error_summary(raw_log: &str) -> String {
    if let Some(line) = raw_log.lines().find(|l| {
        let t = l.trim();
        t.starts_with("error:") || t.starts_with("! ")
    }) {
        return line.trim().to_string();
    }
    raw_log
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn build_tectonic_args(
    input_path: &Path,
    out_dir: &Path,
    offline: bool,
    bundle_path: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        "-X".to_string(),
        "compile".to_string(),
        "--synctex".to_string(),
        "--outdir".to_string(),
        out_dir.to_string_lossy().into_owned(),
    ];
    if offline {
        args.push("--only-cached".to_string());
    }
    if let Some(bundle) = bundle_path {
        args.push("-b".to_string());
        args.push(bundle.to_string_lossy().into_owned());
    }
    args.push(input_path.to_string_lossy().into_owned());
    args
}

fn build_xelatex_args(input_path: &Path, out_dir: &Path) -> Vec<String> {
    vec![
        "-interaction=nonstopmode".to_string(),
        "-synctex=1".to_string(),
        format!("-output-directory={}", out_dir.display()),
        input_path.to_string_lossy().into_owned(),
    ]
}

fn run_bib_tool(
    env_override: &str,
    default_bin: &str,
    out_dir: &Path,
    stem: &str,
    raw_log: &mut String,
) {
    let bin = std::env::var_os(env_override)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| find_in_path(default_bin));
    let Some(exe) = bin else {
        let _ = writeln!(
            raw_log,
            "Warning: bibliography tool `{default_bin}` not found."
        );
        return;
    };
    if let Ok(out) = Command::new(exe).current_dir(out_dir).arg(stem).output() {
        let _ = writeln!(
            raw_log,
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn read_synctex_from_dir(out_dir: &Path, stem: &str) -> Option<String> {
    for ext in ["synctex.gz", "synctex"] {
        let path = out_dir.join(format!("{stem}.{ext}"));
        if path.is_file()
            && let Ok(bytes) = fs::read(&path)
            && let Ok(text) = decompress_maybe_gzip(&bytes)
        {
            return Some(text);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn incremental_pipeline_caches_tikz_slices_chapter_and_maps_synctex() {
        let tmp = std::env::temp_dir().join(format!("lrc_engine_test_{}", std::process::id()));
        copy_fixture(&tmp);

        let orch = BuildOrchestrator::new(&tmp, Box::new(MockBackend::new()), true);
        assert!(orch.is_ok());
        let Ok(mut orch) = orch else { return };

        // 1. Cold full build
        let cold = orch.build(BuildMode::Auto, &BTreeMap::new());
        assert!(cold.is_ok(), "cold build failed: {cold:?}");
        let Ok(cold) = cold else { return };
        assert!(cold.success);
        assert_eq!(cold.telemetry.strategy, "full");
        assert!(cold.pdf_bytes.starts_with(b"%PDF-1.4\n"));
        assert!(cold.pdf_bytes.ends_with(b"%%EOF\n"));
        assert_eq!(cold.telemetry.cache.tikz_misses, 2);
        assert_eq!(cold.telemetry.cache.tikz_hits, 0);

        // 2. Warm NoOp build
        let noop = orch.build(BuildMode::Auto, &BTreeMap::new());
        assert!(noop.is_ok());
        if let Ok(noop) = noop {
            assert_eq!(noop.telemetry.strategy, "noop");
            assert_eq!(noop.telemetry.passes_run, 0);
        }

        // 3. Edit single chapter -> ChapterFast + 100% TikZ cache hit
        let ch4 = PathBuf::from("chapters/ch04_thuc_nghiem.tex");
        let orig = fs::read_to_string(tmp.join(&ch4)).unwrap_or_default();
        let mut overrides = BTreeMap::new();
        overrides.insert(
            ch4.clone(),
            format!("{orig}\nĐoạn văn bổ sung kiểm tra biên dịch tăng dần.\n"),
        );
        let fast = orch.build(BuildMode::Auto, &overrides);
        assert!(fast.is_ok(), "fast build failed: {fast:?}");
        let Ok(fast) = fast else { return };
        assert!(fast.success);
        assert_eq!(fast.telemetry.strategy, "chapter-fast");
        assert_eq!(fast.telemetry.cache.tikz_hits, 2);
        assert_eq!(fast.telemetry.cache.tikz_misses, 0);

        // SyncTeX forward + inverse still resolves edited chapter
        let fwd = orch.forward_search(&ch4, 1);
        assert_ne!(fwd, []);
        let inv = orch.inverse_search(fwd[0].page, fwd[0].x_pt + 10.0, fwd[0].y_pt + 4.0);
        assert_eq!(inv.map(|loc| loc.file), Some(ch4.clone()));

        // 4. Deliberate TeX error produces structured Diagnostic
        overrides.insert(ch4, format!("{orig}\n\\unknowncmd{{boom}}\n"));
        let err_build = orch.build(BuildMode::Auto, &overrides);
        assert!(err_build.is_ok());
        if let Ok(err_build) = err_build {
            assert!(!err_build.success);
            assert!(
                err_build
                    .diagnostics
                    .iter()
                    .any(|d| d.severity == Severity::Error
                        && d.message.contains("Undefined control sequence"))
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn system_backend_helpers_stage_workspace_build_args_and_read_synctex_gz() {
        use std::io::Write as _;
        use std::process::Stdio;

        let tmp = std::env::temp_dir().join(format!("lrc_sys_helpers_{}", std::process::id()));
        let stage = tmp.join("stage");
        let out = tmp.join("out");
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::create_dir_all(&out);

        let mut virtuals = BTreeMap::new();
        virtuals.insert(
            PathBuf::from("chapters/ch01.tex"),
            "\\includegraphics{.lrc-cache/tikz/abc.pdf}\n".to_string(),
        );
        let driver = stage_virtual_workspace(
            &stage,
            "\\documentclass{report}\n",
            &virtuals,
            Some(b"\\newlabel{a}{1}\n"),
        );
        assert!(driver.is_ok());
        assert!(stage.join("lrc_driver.tex").is_file());
        assert!(stage.join("lrc_driver.aux").is_file());
        assert!(stage.join("chapters/ch01.tex").is_file());

        let texinputs = build_texinputs(&stage, &tmp);
        assert!(texinputs.contains(&stage.to_string_lossy().into_owned()));

        let tec_off = build_tectonic_args(
            Path::new("d.tex"),
            Path::new("out"),
            true,
            Some(Path::new("/tmp/academic.zip")),
        );
        assert!(tec_off.contains(&"--only-cached".to_string()));
        assert!(tec_off.contains(&"-b".to_string()));
        assert!(tec_off.contains(&"/tmp/academic.zip".to_string()));

        let tec_on = build_tectonic_args(Path::new("d.tex"), Path::new("out"), false, None);
        assert!(!tec_on.contains(&"--only-cached".to_string()));
        assert!(!tec_on.contains(&"-b".to_string()));

        let xe = build_xelatex_args(Path::new("d.tex"), Path::new("out"));
        assert!(xe.contains(&"-synctex=1".to_string()));
        assert!(xe.iter().any(|a| a.starts_with("-output-directory=")));

        // Compress a real .synctex.gz file and confirm read_synctex_from_dir decodes it.
        let synctex = "SyncTeX Version:1\nInput:1:main.tex\nContent:\n{1\nh1,3:10,20:30,40,0\n}\n";
        if let Ok(mut child) = Command::new("gzip")
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(synctex.as_bytes());
            }
            if let Ok(res) = child.wait_with_output()
                && res.status.success()
            {
                let _ = fs::write(out.join("lrc_driver.synctex.gz"), res.stdout);
                let loaded = read_synctex_from_dir(&out, "lrc_driver");
                assert!(
                    loaded
                        .as_deref()
                        .is_some_and(|s| s.contains("Input:1:main.tex"))
                );
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    struct BinaryStitchMockBackend;

    impl BinaryStitchMockBackend {
        fn mk_pdf(count: usize) -> Vec<u8> {
            let specs: Vec<PdfPageSpec> = (1..=count)
                .map(|n| PdfPageSpec {
                    page_number: u32::try_from(n).unwrap_or(1),
                    header: format!("Binary Page {n}"),
                    lines: vec![],
                })
                .collect();
            build_pdf_document(&specs)
        }
    }

    impl CompileBackend for BinaryStitchMockBackend {
        fn name(&self) -> &'static str {
            "binary-stitch-mock"
        }

        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                offline_capable: true,
                supports_synctex: true,
                supports_unicode_fonts: true,
                supports_tikz_externalization: false,
            }
        }

        fn compile(&self, req: &CompileRequest) -> Result<CompileOutput, BackendError> {
            let (pdf_bytes, synctex) = if req.chapter_hint.is_some() {
                // Edited chapter grows from 1 page to 2 pages.
                let slice = SyncTexIndex::from_records(vec![
                    (
                        PathBuf::from("chapters/ch01.tex"),
                        1,
                        1,
                        PdfRect {
                            page: 1,
                            x_pt: 56.0,
                            y_pt: 72.0,
                            width_pt: 400.0,
                            height_pt: 16.0,
                        },
                    ),
                    (
                        PathBuf::from("chapters/ch01.tex"),
                        20,
                        1,
                        PdfRect {
                            page: 2,
                            x_pt: 56.0,
                            y_pt: 72.0,
                            width_pt: 400.0,
                            height_pt: 16.0,
                        },
                    ),
                ]);
                (Self::mk_pdf(2), slice)
            } else {
                // Initial full compile: ch01 on page 1, ch02 on page 2.
                let full = SyncTexIndex::from_records(vec![
                    (
                        PathBuf::from("chapters/ch01.tex"),
                        1,
                        1,
                        PdfRect {
                            page: 1,
                            x_pt: 56.0,
                            y_pt: 72.0,
                            width_pt: 400.0,
                            height_pt: 16.0,
                        },
                    ),
                    (
                        PathBuf::from("chapters/ch02.tex"),
                        1,
                        1,
                        PdfRect {
                            page: 2,
                            x_pt: 56.0,
                            y_pt: 72.0,
                            width_pt: 400.0,
                            height_pt: 16.0,
                        },
                    ),
                ]);
                (Self::mk_pdf(2), full)
            };

            Ok(CompileOutput {
                pdf_bytes,
                synctex_text: Some(synctex.to_synctex_text()),
                aux_bytes: Some(b"aux".to_vec()),
                bbl_bytes: None,
                raw_log: String::new(),
                passes_run: 1,
                page_specs: Vec::new(),
                preview_pages: Vec::new(),
            })
        }

        fn compile_tikz(
            &self,
            _standalone_tex: &str,
            _project_root: &Path,
            _offline: bool,
        ) -> Result<Vec<u8>, BackendError> {
            Ok(Self::mk_pdf(1))
        }

        fn stitch_pdf(
            &self,
            master_pdf: &[u8],
            replace_range: Range<usize>,
            slice_pdf: &[u8],
        ) -> Option<Vec<u8>> {
            let master_len = extract_page_count(master_pdf)?;
            let slice_len = extract_page_count(slice_pdf)?;
            let removed = replace_range
                .end
                .min(master_len)
                .saturating_sub(replace_range.start.min(master_len));
            Some(Self::mk_pdf(master_len - removed + slice_len))
        }
    }

    #[test]
    fn binary_backend_stitches_chapter_slice_and_shifts_synctex() {
        let tmp = std::env::temp_dir().join(format!("lrc_bin_stitch_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::create_dir_all(tmp.join("chapters"));
        let _ = fs::write(
            tmp.join("main.tex"),
            "\\documentclass{report}\n\\begin{document}\n\\include{chapters/ch01}\n\\include{chapters/ch02}\n\\end{document}\n",
        );
        let _ = fs::write(tmp.join("chapters/ch01.tex"), "\\chapter{Một}\nNội dung.\n");
        let _ = fs::write(tmp.join("chapters/ch02.tex"), "\\chapter{Hai}\nNội dung.\n");

        let orch = BuildOrchestrator::new(&tmp, Box::new(BinaryStitchMockBackend), true);
        assert!(orch.is_ok());
        let Ok(mut orch) = orch else { return };

        let full = orch.build(BuildMode::Full, &BTreeMap::new());
        assert!(full.is_ok());
        let Ok(full) = full else { return };
        assert_eq!(full.telemetry.strategy, "full");
        assert_eq!(full.telemetry.page_count, 2);
        assert_eq!(
            orch.forward_search(Path::new("chapters/ch02.tex"), 1)
                .first()
                .map(|r| r.page),
            Some(2)
        );

        let mut overrides = BTreeMap::new();
        overrides.insert(
            PathBuf::from("chapters/ch01.tex"),
            "\\chapter{Một}\nNội dung dài hơn.\n".to_string(),
        );
        let fast = orch.build(BuildMode::Auto, &overrides);
        assert!(fast.is_ok());
        let Ok(fast) = fast else { return };
        assert_eq!(fast.telemetry.strategy, "chapter-fast");
        assert_eq!(fast.telemetry.page_count, 3);
        assert_eq!(
            orch.forward_search(Path::new("chapters/ch01.tex"), 20)
                .first()
                .map(|r| r.page),
            Some(2)
        );
        assert_eq!(
            orch.forward_search(Path::new("chapters/ch02.tex"), 1)
                .first()
                .map(|r| r.page),
            Some(3)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn strip_simple_latex_renders_citations_refs_formatting_and_dashes() {
        assert_eq!(
            strip_simple_latex(r"\cite{knuth1984tex,lamport1994latex}"),
            "[knuth1984tex, lamport1994latex]"
        );
        assert_eq!(strip_simple_latex(r"\cite{tectonic2024}"), "[tectonic2024]");
        assert_eq!(
            strip_simple_latex(r"\cite[p.~12]{knuth1984tex}"),
            "[knuth1984tex, p. 12]"
        );
        assert_eq!(
            strip_simple_latex(r"Chương~\ref{chap:exp}"),
            "Chương [chap:exp]"
        );
        assert_eq!(
            strip_simple_latex(r"công thức~\eqref{eq:demerits}"),
            "công thức (eq:demerits)"
        );
        assert_eq!(
            strip_simple_latex(r"\texttt{\textbackslash input}"),
            r"\input"
        );
        assert_eq!(strip_simple_latex("Knuth--Plass"), "Knuth–Plass");
        assert_eq!(strip_simple_latex("a---b"), "a—b");
    }
}
