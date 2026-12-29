#![forbid(unsafe_code)]
//! Integration stress tests for a synthetic 200+ page Vietnamese+English academic thesis.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use tex_diagnostics::Severity;
use tex_engine::{
    BackendCapabilities, BackendError, BuildMode, BuildOrchestrator, CompileBackend, CompileOutput,
    CompileRequest, MockBackend,
};

const CHAPTER_COUNT: usize = 10;
const PARAGRAPHS_PER_CHAPTER: usize = 400;

fn generate_thesis_200p(root: &Path) {
    let _ = fs::remove_dir_all(root);
    let _ = fs::create_dir_all(root.join("chapters"));

    let mut main_tex = String::from(
        "\\documentclass[12pt,a4paper]{report}\n\
         \\usepackage{fontspec}\n\
         \\usepackage{tikz}\n\
         \\usepackage{pgfplots}\n\
         \\begin{document}\n",
    );
    for ch in 1..=CHAPTER_COUNT {
        let _ = writeln!(main_tex, "\\include{{chapters/ch{ch:02}}}");
    }
    main_tex.push_str("\\bibliography{refs}\n\\end{document}\n");
    let _ = fs::write(root.join("main.tex"), main_tex);

    let _ = fs::write(
        root.join("refs.bib"),
        "@book{knuth1984, author={Donald E. Knuth}, title={The TeXbook}, year={1984}}\n",
    );

    for ch in 1..=CHAPTER_COUNT {
        let mut body = String::new();
        let _ = writeln!(body, "\\chapter{{Chương {ch}: Phân tích hệ thống}}");
        let _ = writeln!(body, "\\label{{chap:c{ch:02}}}");

        // Chapter 1 also contains a remember-picture overlay that must NOT be cached.
        if ch == 1 {
            body.push_str(
                "\\begin{tikzpicture}[remember picture, overlay]\n  \\node {DRAFT};\n\\end{tikzpicture}\n",
            );
        }

        // Two distinct cacheable TikZ/PGFPlots blocks per chapter => 20 cached graphics total.
        let _ = writeln!(
            body,
            "\\begin{{tikzpicture}}\n  \\draw (0,0) -- ({ch},1);\n\\end{{tikzpicture}}"
        );
        let _ = writeln!(
            body,
            "\\begin{{tikzpicture}}\n  \\begin{{axis}}\n    \\addplot coordinates {{(0,0) ({ch},{ch})}};\n  \\end{{axis}}\n\\end{{tikzpicture}}"
        );

        for p in 1..=PARAGRAPHS_PER_CHAPTER {
            let _ = writeln!(
                body,
                "Đoạn văn số {p} của chương {ch}: mô tả chi tiết mô hình biên dịch tăng dần cho luận văn dài tiếng Việt \\cite{{knuth1984}} và giữ nguyên độ chính xác PDF."
            );
        }
        let _ = fs::write(root.join(format!("chapters/ch{ch:02}.tex")), body);
    }
}

struct FailingTikzBackend;

impl CompileBackend for FailingTikzBackend {
    fn name(&self) -> &'static str {
        "failing-tikz-stub"
    }

    fn capabilities(&self) -> BackendCapabilities {
        MockBackend::new().capabilities()
    }

    fn compile(&self, req: &CompileRequest) -> Result<CompileOutput, BackendError> {
        MockBackend::new().compile(req)
    }

    fn compile_tikz(
        &self,
        _standalone_tex: &str,
        _project_root: &Path,
        _offline: bool,
    ) -> Result<Vec<u8>, BackendError> {
        Err(BackendError {
            message: "synthetic tikz failure".to_string(),
            raw_log: "! Package pgf Error: simulated boom.".to_string(),
        })
    }
}

#[test]
fn thesis_200p_caches_20_tikz_grows_chapter_7_and_shifts_chapter_10_synctex() {
    let dir = std::env::temp_dir().join(format!("lrc_thesis_200p_{}", std::process::id()));
    generate_thesis_200p(&dir);

    let orch = BuildOrchestrator::new(&dir, Box::new(MockBackend::new()), true);
    assert!(orch.is_ok());
    let Ok(mut orch) = orch else { return };

    // 1. Cold full build must yield 200+ pages and 20 cache misses (skipping remember picture).
    let cold = orch.build(BuildMode::Auto, &BTreeMap::new());
    assert!(cold.is_ok(), "cold 200p build failed: {cold:?}");
    let Ok(cold) = cold else { return };
    assert!(cold.success);
    assert_eq!(cold.telemetry.strategy, "full");
    assert!(
        cold.telemetry.page_count >= 200,
        "expected >=200 pages, got {}",
        cold.telemetry.page_count
    );
    assert_eq!(cold.telemetry.cache.tikz_misses, 20);
    assert_eq!(cold.telemetry.cache.tikz_hits, 0);
    assert!(cold.pdf_bytes.starts_with(b"%PDF-1.4\n"));
    assert!(cold.pdf_bytes.ends_with(b"%%EOF\n"));

    let ch10 = PathBuf::from("chapters/ch10.tex");
    let ch10_before = orch.forward_search(&ch10, 1);
    assert_ne!(ch10_before, []);
    let ch10_page_before = ch10_before[0].page;

    // 2. Warm no-op build.
    let noop = orch.build(BuildMode::Auto, &BTreeMap::new());
    assert!(noop.is_ok());
    if let Ok(noop) = noop {
        assert_eq!(noop.telemetry.strategy, "noop");
        assert_eq!(noop.telemetry.passes_run, 0);
    }

    // 3. Grow Chapter 7 by adding enough Vietnamese paragraphs for >= +1 page.
    let ch7 = PathBuf::from("chapters/ch07.tex");
    let mut ch7_updated = fs::read_to_string(dir.join(&ch7)).unwrap_or_default();
    for extra in 1..=35 {
        let _ = writeln!(
            ch7_updated,
            "Đoạn mở rộng {extra} trong chương 7 để kiểm tra việc chèn thêm trang và dịch chuyển SyncTeX cho các chương sau."
        );
    }
    let mut overrides = BTreeMap::new();
    overrides.insert(ch7.clone(), ch7_updated);

    let fast = orch.build(BuildMode::Auto, &overrides);
    assert!(fast.is_ok(), "fast build failed: {fast:?}");
    let Ok(fast) = fast else { return };
    assert!(fast.success);
    assert_eq!(fast.telemetry.strategy, "chapter-fast");
    assert_eq!(fast.telemetry.cache.tikz_hits, 20);
    assert_eq!(fast.telemetry.cache.tikz_misses, 0);
    assert!(
        fast.telemetry.page_count > cold.telemetry.page_count,
        "expected master page count to grow: {} vs {}",
        fast.telemetry.page_count,
        cold.telemetry.page_count
    );

    let page_delta =
        u32::try_from(fast.telemetry.page_count - cold.telemetry.page_count).unwrap_or(0);
    assert!(
        page_delta >= 1,
        "expected chapter 7 to grow by at least 1 page"
    );
    let ch7_fwd = orch.forward_search(&ch7, 1);
    assert_ne!(ch7_fwd, []);
    let ch7_inv = orch.inverse_search(
        ch7_fwd[0].page,
        ch7_fwd[0].x_pt + 10.0,
        ch7_fwd[0].y_pt + 2.0,
    );
    assert_eq!(ch7_inv.map(|loc| loc.file), Some(ch7));

    // Verify Chapter 10's SyncTeX mapping shifted immediately by exact page_delta.
    let ch10_after = orch.forward_search(&ch10, 1);
    assert_ne!(ch10_after, []);
    assert_eq!(ch10_after[0].page, ch10_page_before + page_delta);

    // 4. Explicit Full rebuild succeeds and keeps 20/20 TikZ cache hits.
    let full = orch.build(BuildMode::Full, &overrides);
    assert!(full.is_ok());
    if let Ok(full) = full {
        assert_eq!(full.telemetry.strategy, "full");
        assert_eq!(full.telemetry.cache.tikz_hits, 20);
        assert_eq!(full.telemetry.cache.tikz_misses, 0);
        let ch10_full = orch.forward_search(&ch10, 1);
        assert_eq!(ch10_full[0].page, ch10_page_before + page_delta);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failing_tikz_backend_emits_structured_error_without_panicking() {
    let dir = std::env::temp_dir().join(format!("lrc_tikz_fail_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(
        dir.join("main.tex"),
        "\\documentclass{article}\n\\usepackage{tikz}\n\\begin{document}\n\\begin{tikzpicture}\n\\draw (0,0)--(1,1);\n\\end{tikzpicture}\n\\end{document}\n",
    );

    let orch = BuildOrchestrator::new(&dir, Box::new(FailingTikzBackend), true);
    assert!(orch.is_ok());
    let Ok(mut orch) = orch else { return };

    let res = orch.build(BuildMode::Full, &BTreeMap::new());
    assert!(res.is_ok());
    if let Ok(res) = res {
        assert!(!res.success);
        assert!(
            res.diagnostics.iter().any(|d| {
                d.severity == Severity::Error && d.code.as_deref() == Some("tikz-cache")
            })
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
