#![forbid(unsafe_code)]
//! Embedded offline-first Tectonic (`XeTeX` + `BibTeX` + `xdvipdfmx` + `SyncTeX`)
//! adapter implementing [`tex_engine::CompileBackend`].
//!
//! This crate is excluded from the default `std`-only workspace so core crates
//! compile and test rapidly anywhere without native C/C++ libraries. Build it on
//! macOS (Apple Silicon / Intel) with Homebrew dependencies installed:
//!
//! ```sh
//! brew install pkg-config freetype graphite2 harfbuzz icu4c libpng openssl
//! cargo build --manifest-path crates/tex-backend-tectonic/Cargo.toml
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tex_engine::{
    BackendCapabilities, BackendError, CompileBackend, CompileOutput, CompileRequest,
};
use tex_synctex::decompress_maybe_gzip;

/// Supported local offline bundle formats from `tectonic_bundles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineBundleFormat {
    /// Tectonic's indexed `.ttb` bundle format (`TTBFsBundle`).
    Ttb,
    /// Compressed archive bundle (`ZipBundle`).
    Zip,
    /// Plain extracted directory tree (`DirBundle`).
    Directory,
}

/// Configuration for resolving the bundled offline academic TeX assets.
#[derive(Debug, Clone)]
pub struct OfflineBundleConfig {
    /// Filesystem path to the local bundle (`academic.ttb`, `academic.zip`, or directory).
    pub bundle_path: PathBuf,
    /// Container format of `bundle_path`.
    pub format: OfflineBundleFormat,
    /// When true, never touch the network for missing CTAN packages.
    pub strict_offline: bool,
    /// Optional path to a bundled macOS `biber` binary matching the bundle's `biblatex` version.
    pub biber_sidecar: Option<PathBuf>,
}

impl OfflineBundleConfig {
    /// Resolves the default bundle path from `LRC_BUNDLE_PATH` or macOS app bundle resources.
    #[must_use]
    pub fn discover_macos() -> Option<Self> {
        if let Ok(raw) = std::env::var("LRC_BUNDLE_PATH") {
            let path = PathBuf::from(raw);
            if path.exists() {
                return Some(Self::from_path(path, true));
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(resources) = exe
                .parent()
                .and_then(Path::parent)
                .map(|p| p.join("Resources"))
        {
            for (name, fmt) in [
                ("bundles/academic.ttb", OfflineBundleFormat::Ttb),
                ("bundles/academic.zip", OfflineBundleFormat::Zip),
                ("bundles/academic", OfflineBundleFormat::Directory),
            ] {
                let candidate = resources.join(name);
                if candidate.exists() {
                    let biber = resources.join("bin/biber");
                    return Some(Self {
                        bundle_path: candidate,
                        format: fmt,
                        strict_offline: true,
                        biber_sidecar: biber.is_file().then_some(biber),
                    });
                }
            }
        }
        None
    }

    /// Infers [`OfflineBundleFormat`] from a path extension or directory check.
    #[must_use]
    pub fn from_path(bundle_path: PathBuf, strict_offline: bool) -> Self {
        let format = if bundle_path.is_dir() {
            OfflineBundleFormat::Directory
        } else if bundle_path.extension().and_then(|e| e.to_str()) == Some("zip") {
            OfflineBundleFormat::Zip
        } else {
            OfflineBundleFormat::Ttb
        };
        let biber_sidecar = std::env::var_os("LRC_BIBER_PATH")
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        Self {
            bundle_path,
            format,
            strict_offline,
            biber_sidecar,
        }
    }
}

/// Resolves and runs a version-matched `biber` sidecar executable for `biblatex` projects.
#[derive(Debug, Clone)]
pub struct BiberSidecar {
    executable: PathBuf,
}

impl BiberSidecar {
    /// Creates a [`BiberSidecar`] if `path` points to an existing executable file.
    #[must_use]
    pub fn from_config(config: &OfflineBundleConfig) -> Option<Self> {
        let path = config.biber_sidecar.clone()?;
        path.is_file().then_some(Self { executable: path })
    }

    /// Returns the sidecar binary path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.executable
    }

    /// Runs the `biber` sidecar against `<work_dir>/<stem>.bcf` and returns combined stdout/stderr.
    ///
    /// # Errors
    /// Returns [`BackendError`] if launching `biber` fails or it exits non-zero.
    pub fn run_on_bcf(&self, work_dir: &Path, stem: &str) -> Result<String, BackendError> {
        let output = Command::new(&self.executable)
            .current_dir(work_dir)
            .arg(stem)
            .output()
            .map_err(|err| BackendError {
                message: format!(
                    "failed to launch biber sidecar `{}`: {err}",
                    self.executable.display()
                ),
                raw_log: String::new(),
            })?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() {
            return Err(BackendError {
                message: format!("biber exited with status {}", output.status),
                raw_log: combined,
            });
        }
        Ok(combined)
    }
}

/// Offline-first Tectonic wrapper targeting `tectonic_bundles` (`TTBFsBundle` / `ZipBundle` / `DirBundle`).
#[derive(Debug, Clone)]
pub struct OfflineFirstBundle {
    config: OfflineBundleConfig,
}

impl OfflineFirstBundle {
    /// Wraps an [`OfflineBundleConfig`].
    #[must_use]
    pub const fn new(config: OfflineBundleConfig) -> Self {
        Self { config }
    }

    /// Returns the underlying configuration.
    #[must_use]
    pub const fn config(&self) -> &OfflineBundleConfig {
        &self.config
    }

    #[cfg(feature = "tectonic-backend")]
    fn open_bundle(&self) -> Result<Box<dyn tectonic_bundles::Bundle>, BackendError> {
        use tectonic_bundles::{dir::DirBundle, ttb_fs::TTBFsBundle, zip::ZipBundle};

        match self.config.format {
            OfflineBundleFormat::Ttb => {
                let file =
                    fs::File::open(&self.config.bundle_path).map_err(|err| BackendError {
                        message: format!(
                            "failed to open TTB bundle `{}`: {err}",
                            self.config.bundle_path.display()
                        ),
                        raw_log: String::new(),
                    })?;
                let bundle = TTBFsBundle::new(file).map_err(|err| BackendError {
                    message: format!(
                        "failed to initialize TTB bundle `{}`: {err}",
                        self.config.bundle_path.display()
                    ),
                    raw_log: String::new(),
                })?;
                Ok(Box::new(bundle))
            }
            OfflineBundleFormat::Zip => {
                let bundle =
                    ZipBundle::open(&self.config.bundle_path).map_err(|err| BackendError {
                        message: format!(
                            "failed to open ZIP bundle `{}`: {err}",
                            self.config.bundle_path.display()
                        ),
                        raw_log: String::new(),
                    })?;
                Ok(Box::new(bundle))
            }
            OfflineBundleFormat::Directory => {
                let bundle = DirBundle::new(&self.config.bundle_path);
                Ok(Box::new(bundle))
            }
        }
    }
}

/// Replaces 0-indexed page range `replace_range` in `master_pdf` with all pages
/// from `slice_pdf` using `lopdf`, returning a valid merged binary PDF.
///
/// # Errors
/// Returns [`BackendError`] if either PDF cannot be parsed or saved.
#[cfg(feature = "pdf-stitch")]
pub fn stitch_binary_pdf(
    master_pdf: &[u8],
    replace_range: std::ops::Range<usize>,
    slice_pdf: &[u8],
) -> Result<Vec<u8>, BackendError> {
    use lopdf::{Document, Object, ObjectId};
    use std::collections::BTreeSet;

    let mut master = Document::load_mem(master_pdf).map_err(|err| BackendError {
        message: format!("failed to parse master PDF: {err}"),
        raw_log: String::new(),
    })?;
    let mut slice = Document::load_mem(slice_pdf).map_err(|err| BackendError {
        message: format!("failed to parse slice PDF: {err}"),
        raw_log: String::new(),
    })?;

    let master_page_ids: Vec<ObjectId> = master.get_pages().into_values().collect();
    let master_pages_id = master
        .catalog()
        .and_then(|cat| cat.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|err| BackendError {
            message: format!("master PDF missing root /Pages reference: {err}"),
            raw_log: String::new(),
        })?;

    slice.renumber_objects_with(master.max_id.saturating_add(1));
    let slice_page_ids: Vec<ObjectId> = slice.get_pages().into_values().collect();
    let mut skip_ids = BTreeSet::new();
    if let Ok(root_ref) = slice.trailer.get(b"Root").and_then(Object::as_reference) {
        skip_ids.insert(root_ref);
    }
    if let Ok(pages_ref) = slice
        .catalog()
        .and_then(|cat| cat.get(b"Pages"))
        .and_then(Object::as_reference)
    {
        skip_ids.insert(pages_ref);
    }
    // Also skip intermediate /Pages container nodes from slice; we flatten into master's root /Pages.
    for (&id, obj) in &slice.objects {
        if let Ok(dict) = obj.as_dict()
            && dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"Pages")
        {
            skip_ids.insert(id);
        }
    }

    for (id, obj) in slice.objects {
        if !skip_ids.contains(&id) {
            master.max_id = master.max_id.max(id.0);
            master.objects.insert(id, obj);
        }
    }

    let start = replace_range.start.min(master_page_ids.len());
    let end = replace_range.end.min(master_page_ids.len()).max(start);
    let mut merged_ids =
        Vec::with_capacity(master_page_ids.len() - (end - start) + slice_page_ids.len());
    merged_ids.extend_from_slice(&master_page_ids[..start]);
    merged_ids.extend_from_slice(&slice_page_ids);
    merged_ids.extend_from_slice(&master_page_ids[end..]);

    for &page_id in &merged_ids {
        if let Ok(page_dict) = master.get_dictionary_mut(page_id) {
            page_dict.set("Parent", Object::Reference(master_pages_id));
        }
    }

    let kids: Vec<Object> = merged_ids.iter().copied().map(Object::Reference).collect();
    let count = i64::try_from(kids.len()).map_err(|_| BackendError {
        message: "merged PDF page count exceeds i64 range".to_string(),
        raw_log: String::new(),
    })?;
    let pages_dict = master
        .get_dictionary_mut(master_pages_id)
        .map_err(|err| BackendError {
            message: format!("failed to access master /Pages dictionary: {err}"),
            raw_log: String::new(),
        })?;
    pages_dict.set("Kids", Object::Array(kids));
    pages_dict.set("Count", Object::Integer(count));

    master.prune_objects();
    master.renumber_objects();

    let mut out = Vec::new();
    master.save_to(&mut out).map_err(|err| BackendError {
        message: format!("failed to serialize stitched PDF: {err}"),
        raw_log: String::new(),
    })?;
    Ok(out)
}

fn copy_tree_excluding(src: &Path, dst: &Path, skip_roots: &[PathBuf]) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        if skip_roots.contains(&path) {
            continue;
        }
        let target = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_tree_excluding(&path, &target, skip_roots)?;
        } else if file_type.is_file() {
            let _ = fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn stage_overlay_dir(
    project_root: &Path,
    virtual_files: &BTreeMap<PathBuf, String>,
    seed_aux: Option<&[u8]>,
    stem: &str,
) -> std::io::Result<Option<PathBuf>> {
    if virtual_files.is_empty() && seed_aux.is_none() {
        return Ok(None);
    }
    let cache_dir = project_root.join(".lrc-cache");
    let stage_dir = cache_dir.join("tectonic-stage");
    if stage_dir.exists() {
        let _ = fs::remove_dir_all(&stage_dir);
    }
    let skip_roots = vec![
        stage_dir.clone(),
        cache_dir.join("biber-work"),
        cache_dir.join("system-out"),
        cache_dir.join("stage"),
    ];
    copy_tree_excluding(project_root, &stage_dir, &skip_roots)?;
    if let Some(aux) = seed_aux {
        fs::write(stage_dir.join(format!("{stem}.aux")), aux)?;
    }
    for (rel, content) in virtual_files {
        let dest = stage_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, content)?;
    }
    Ok(Some(stage_dir))
}

#[cfg(feature = "tectonic-backend")]
fn decode_synctex_entry(
    files: &tectonic::io::memory::MemoryFileCollection,
    stem: &str,
) -> Option<String> {
    for ext in ["synctex.gz", "synctex"] {
        let key = format!("{stem}.{ext}");
        if let Some(entry) = files.get(&key)
            && let Ok(text) = decompress_maybe_gzip(&entry.data)
        {
            return Some(text);
        }
    }
    None
}

fn copy_bib_files(project_root: &Path, work_dir: &Path) {
    let Ok(entries) = fs::read_dir(project_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("bib")
            && let Some(name) = path.file_name()
        {
            let _ = fs::copy(&path, work_dir.join(name));
        }
    }
}

/// Embedded Tectonic compilation backend supporting Vietnamese UTF-8/OpenType via
/// Apple CoreText (`tectonic_mac_core`) on macOS, `HarfBuzz`/`fontconfig` on Linux,
/// and strict offline academic bundles.
#[derive(Debug, Clone)]
pub struct TectonicBackend {
    bundle: OfflineFirstBundle,
    biber: Option<BiberSidecar>,
}

impl TectonicBackend {
    /// Constructs a new [`TectonicBackend`] from an [`OfflineBundleConfig`].
    #[must_use]
    pub fn new(config: OfflineBundleConfig) -> Self {
        let biber = BiberSidecar::from_config(&config);
        Self {
            bundle: OfflineFirstBundle::new(config),
            biber,
        }
    }

    /// Returns the configured `biber` sidecar, if bundled.
    #[must_use]
    pub const fn biber_sidecar(&self) -> Option<&BiberSidecar> {
        self.biber.as_ref()
    }
}

impl CompileBackend for TectonicBackend {
    fn name(&self) -> &'static str {
        "tectonic-embedded-offline"
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            offline_capable: true,
            supports_synctex: true,
            supports_unicode_fonts: true,
            supports_tikz_externalization: true,
        }
    }

    #[cfg(feature = "tectonic-backend")]
    fn compile(&self, req: &CompileRequest) -> Result<CompileOutput, BackendError> {
        use tectonic::config::PersistentConfig;
        use tectonic::driver::{OutputFormat, ProcessingSessionBuilder};
        use tectonic::io::memory::MemoryFileCollection;
        use tectonic::status::plain::PlainStatusBackend;
        use tectonic_status_base::ChatterLevel;

        let stem = req
            .root_file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main");
        let stage_dir = stage_overlay_dir(
            &req.project_root,
            &req.virtual_files,
            req.seed_aux.as_deref(),
            stem,
        )
        .map_err(|err| BackendError {
            message: format!("failed to stage Tectonic virtual workspace: {err}"),
            raw_log: String::new(),
        })?;

        let run_pass = |extra_bbl: Option<&[u8]>,
                        reruns: usize|
         -> Result<(MemoryFileCollection, String), BackendError> {
            let _ = PersistentConfig::open(false);
            let bundle = self.bundle.open_bundle()?;
            let mut status = PlainStatusBackend::new(ChatterLevel::Normal);

            let mut builder = ProcessingSessionBuilder::default();
            builder
                .bundle(bundle)
                .primary_input_buffer(req.primary_input.as_bytes())
                .tex_input_name(&req.root_file.to_string_lossy())
                .filesystem_root(stage_dir.as_deref().unwrap_or(&req.project_root))
                .output_format(OutputFormat::Pdf)
                .synctex(true)
                .keep_intermediates(false)
                .keep_logs(true)
                .do_not_write_output_files()
                .reruns(reruns);

            if let (Some(dir), Some(bbl)) = (stage_dir.as_deref(), extra_bbl) {
                let _ = fs::write(dir.join(format!("{stem}.bbl")), bbl);
            }

            let mut session = builder.create(&mut status).map_err(|err| BackendError {
                message: format!("failed to initialize Tectonic session: {err}"),
                raw_log: String::new(),
            })?;
            session.run(&mut status).map_err(|err| BackendError {
                message: format!("Tectonic compilation failed: {err}"),
                raw_log: String::from_utf8_lossy(&session.get_stdout_content()).into_owned(),
            })?;

            let log = String::from_utf8_lossy(&session.get_stdout_content()).into_owned();
            Ok((session.into_file_data(), log))
        };

        let (mut files, mut raw_log) =
            run_pass(None, usize::from(req.max_passes.saturating_sub(1)))?;
        let mut passes_run: u8 = 1;

        let bcf_key = format!("{stem}.bcf");
        let bbl_key = format!("{stem}.bbl");
        if let Some(ref biber) = self.biber
            && let Some(bcf_entry) = files.get(&bcf_key)
            && !files.contains_key(&bbl_key)
        {
            let work_dir = req.project_root.join(".lrc-cache").join("biber-work");
            let _ = fs::create_dir_all(&work_dir);
            let _ = fs::write(work_dir.join(&bcf_key), &bcf_entry.data);
            copy_bib_files(&req.project_root, &work_dir);
            let biber_log = biber.run_on_bcf(&work_dir, stem)?;
            raw_log.push('\n');
            raw_log.push_str(&biber_log);
            if let Ok(bbl_bytes) = fs::read(work_dir.join(&bbl_key)) {
                let (next_files, next_log) = run_pass(Some(&bbl_bytes), 1)?;
                files = next_files;
                raw_log.push('\n');
                raw_log.push_str(&next_log);
                passes_run = 2;
            }
        }

        let pdf_key = format!("{stem}.pdf");
        let aux_key = format!("{stem}.aux");
        let pdf_bytes =
            files
                .get(&pdf_key)
                .map(|f| f.data.clone())
                .ok_or_else(|| BackendError {
                    message: format!("Tectonic did not produce `{pdf_key}`"),
                    raw_log: raw_log.clone(),
                })?;
        let aux_bytes = files.get(&aux_key).map(|f| f.data.clone());
        let bbl_bytes = files.get(&bbl_key).map(|f| f.data.clone());
        let synctex_text = decode_synctex_entry(&files, stem);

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

    #[cfg(not(feature = "tectonic-backend"))]
    fn compile(&self, _req: &CompileRequest) -> Result<CompileOutput, BackendError> {
        Err(BackendError {
            message: format!(
                "tex-backend-tectonic built without `tectonic-backend` feature (bundle: {})",
                self.bundle.config().bundle_path.display()
            ),
            raw_log: String::new(),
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
            offline: offline || self.bundle.config().strict_offline,
            max_passes: 1,
            chapter_hint: None,
            source_files: BTreeMap::new(),
            root_file: PathBuf::from("tikz_item.tex"),
        };
        Ok(self.compile(&req)?.pdf_bytes)
    }

    #[cfg(feature = "pdf-stitch")]
    fn stitch_pdf(
        &self,
        master_pdf: &[u8],
        replace_range: std::ops::Range<usize>,
        slice_pdf: &[u8],
    ) -> Option<Vec<u8>> {
        stitch_binary_pdf(master_pdf, replace_range, slice_pdf).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_bundle_formats_and_optional_biber_sidecar() {
        let ttb = OfflineBundleConfig::from_path(PathBuf::from("/tmp/academic.ttb"), true);
        assert_eq!(ttb.format, OfflineBundleFormat::Ttb);
        assert!(ttb.strict_offline);

        let zip = OfflineBundleConfig::from_path(PathBuf::from("/tmp/academic.zip"), false);
        assert_eq!(zip.format, OfflineBundleFormat::Zip);
        assert!(!zip.strict_offline);

        let dir = std::env::temp_dir();
        let dir_cfg = OfflineBundleConfig::from_path(dir, true);
        assert_eq!(dir_cfg.format, OfflineBundleFormat::Directory);
        assert!(BiberSidecar::from_config(&ttb).is_none());
    }

    #[cfg(feature = "pdf-stitch")]
    #[test]
    fn stitch_binary_pdf_grows_and_shrinks_valid_pdfs() {
        use tex_engine::pdf::{PdfLine, PdfPageSpec, build_pdf_document};

        let mk_pages = |labels: &[&str]| -> Vec<u8> {
            let specs: Vec<PdfPageSpec> = labels
                .iter()
                .enumerate()
                .map(|(i, label)| PdfPageSpec {
                    page_number: u32::try_from(i + 1).unwrap_or(1),
                    header: (*label).to_string(),
                    lines: vec![PdfLine {
                        text: (*label).to_string(),
                        size_pt: 12,
                        x_pt: 56,
                        y_pt: 740,
                        bold: false,
                    }],
                })
                .collect();
            build_pdf_document(&specs)
        };

        let master = mk_pages(&["P1", "P2", "P3", "P4"]);
        let grow_slice = mk_pages(&["S2a", "S2b"]);
        let grown = stitch_binary_pdf(&master, 1..2, &grow_slice);
        assert!(grown.is_ok(), "grow stitch failed: {grown:?}");
        if let Ok(bytes) = grown {
            let doc = lopdf::Document::load_mem(&bytes);
            assert!(doc.is_ok());
            if let Ok(doc) = doc {
                assert_eq!(doc.get_pages().len(), 5);
                let text = doc.extract_text(&[1, 2, 3, 4, 5]).unwrap_or_default();
                assert!(text.contains("P1"));
                assert!(text.contains("S2a"));
                assert!(text.contains("S2b"));
                assert!(text.contains("P3"));
                assert!(text.contains("P4"));
            }
        }

        let shrink_slice = mk_pages(&["Merged"]);
        let shrunk = stitch_binary_pdf(&master, 1..3, &shrink_slice);
        assert!(shrunk.is_ok(), "shrink stitch failed: {shrunk:?}");
        if let Ok(bytes) = shrunk {
            let doc = lopdf::Document::load_mem(&bytes);
            assert!(doc.is_ok());
            if let Ok(doc) = doc {
                assert_eq!(doc.get_pages().len(), 3);
            }
        }
    }
}
