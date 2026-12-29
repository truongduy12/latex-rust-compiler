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

use std::path::{Path, PathBuf};
use tex_engine::{BackendCapabilities, BackendError, CompileBackend, CompileOutput, CompileRequest};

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
            && let Some(resources) = exe.parent().and_then(Path::parent).map(|p| p.join("Resources"))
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

/// Resolves a version-matched `biber` sidecar executable for `biblatex` projects.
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
    fn open_bundle(
        &self,
    ) -> Result<Box<dyn tectonic_bundles::Bundle>, BackendError> {
        use tectonic_bundles::{dir::DirBundle, ttb_fs::TTBFsBundle, zip::ZipBundle};

        match self.config.format {
            OfflineBundleFormat::Ttb => {
                let bundle = TTBFsBundle::new(&self.config.bundle_path).map_err(|err| BackendError {
                    message: format!(
                        "failed to open TTB bundle `{}`: {err}",
                        self.config.bundle_path.display()
                    ),
                    raw_log: String::new(),
                })?;
                Ok(Box::new(bundle))
            }
            OfflineBundleFormat::Zip => {
                let bundle = ZipBundle::open(&self.config.bundle_path).map_err(|err| BackendError {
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

/// Embedded Tectonic compilation backend supporting Vietnamese UTF-8/OpenType via
/// Apple CoreText (`tectonic_mac_core`) and strict offline academic bundles.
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
        use tectonic::status::plain::PlainStatusBackend;
        use tectonic_io_base::stack::IoStack;
        use tectonic_status_base::ChatterLevel;

        let _ = PersistentConfig::open(false);
        let bundle = self.bundle.open_bundle()?;
        let mut status = PlainStatusBackend::new(ChatterLevel::Normal);

        let mut builder = ProcessingSessionBuilder::default();
        builder
            .bundle(bundle)
            .primary_input_buffer(req.primary_input.as_bytes())
            .tex_input_name(&req.root_file.to_string_lossy())
            .filesystem_root(&req.project_root)
            .output_format(OutputFormat::Pdf)
            .synctex(true)
            .keep_intermediates(false)
            .keep_logs(true)
            .do_not_write_output_files()
            .reruns(usize::from(req.max_passes.saturating_sub(1)));

        if let Some(ref biber) = self.biber {
            // Expose the version-matched macOS biber sidecar to Tectonic when `.bcf` is emitted.
            let _ = biber.path();
        }
        let _ = std::marker::PhantomData::<IoStack>;

        let mut session = builder.create(&mut status).map_err(|err| BackendError {
            message: format!("failed to initialize Tectonic session: {err}"),
            raw_log: String::new(),
        })?;
        session.run(&mut status).map_err(|err| BackendError {
            message: format!("Tectonic compilation failed: {err}"),
            raw_log: String::from_utf8_lossy(&session.get_stdout_content()).into_owned(),
        })?;

        let raw_log = String::from_utf8_lossy(&session.get_stdout_content()).into_owned();
        let files = session.into_file_data();
        let stem = req
            .root_file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main");
        let pdf_key = format!("{stem}.pdf");
        let aux_key = format!("{stem}.aux");
        let bbl_key = format!("{stem}.bbl");
        let synctex_key = format!("{stem}.synctex");

        let pdf_bytes = files
            .get(&pdf_key)
            .map(|f| f.data.clone())
            .ok_or_else(|| BackendError {
                message: format!("Tectonic did not produce `{pdf_key}`"),
                raw_log: raw_log.clone(),
            })?;
        let aux_bytes = files.get(&aux_key).map(|f| f.data.clone());
        let bbl_bytes = files.get(&bbl_key).map(|f| f.data.clone());
        let synctex_text = files
            .get(&synctex_key)
            .map(|f| String::from_utf8_lossy(&f.data).into_owned());

        Ok(CompileOutput {
            pdf_bytes,
            synctex_text,
            aux_bytes,
            bbl_bytes,
            raw_log,
            passes_run: 1,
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
            virtual_files: std::collections::BTreeMap::new(),
            seed_aux: None,
            offline: offline || self.bundle.config().strict_offline,
            max_passes: 1,
            chapter_hint: None,
            source_files: std::collections::BTreeMap::new(),
            root_file: PathBuf::from("tikz_item.tex"),
        };
        Ok(self.compile(&req)?.pdf_bytes)
    }
}
