#![forbid(unsafe_code)]
//! `TikZ`/`PGFPlots` externalization cache extraction and chapter-isolated slicing.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use tex_ast::{ParsedDocument, Span};
use tex_cache::ContentHash;

/// Errors raised while slicing a LaTeX document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SliceError {
    /// Root document is missing `\begin{document}` or `\end{document}`.
    MissingDocumentEnvironment,
}

impl fmt::Display for SliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDocumentEnvironment => {
                f.write_str("root document is missing \\begin{document} or \\end{document}")
            }
        }
    }
}

impl std::error::Error for SliceError {}

/// Standalone `TikZ`/`PGFPlots` compile job ready for content-addressed caching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TikzJob {
    /// Content hash keyed by `(tikz_preamble, raw_source)`.
    pub hash: ContentHash,
    /// Project-relative source file containing the block.
    pub source_file: PathBuf,
    /// Exact byte span inside `source_file` for virtual substitution.
    pub span: Span,
    /// True if the block uses `pgfplots`.
    pub is_pgfplots: bool,
    /// Generated standalone `.tex` document wrapping this graphic.
    pub standalone_tex: String,
}

/// Extracts all cacheable `TikZ`/`PGFPlots` blocks from `doc`.
///
/// Blocks specifying `remember picture` are intentionally skipped because they
/// depend on absolute page coordinates.
#[must_use]
pub fn extract_tikz_jobs(
    doc: &ParsedDocument,
    source_file: &Path,
    preamble_tikz: &[String],
) -> Vec<TikzJob> {
    let preamble_joined = preamble_tikz.join("\n");
    let mut jobs = Vec::new();
    for block in &doc.tikz_blocks {
        if block.has_remember_picture {
            continue;
        }
        let hash =
            ContentHash::of_parts(&[preamble_joined.as_bytes(), block.raw_source.as_bytes()]);
        let standalone_tex = build_standalone_wrapper(&preamble_joined, &block.raw_source);
        jobs.push(TikzJob {
            hash,
            source_file: source_file.to_path_buf(),
            span: block.span,
            is_pgfplots: block.is_pgfplots,
            standalone_tex,
        });
    }
    jobs
}

/// Replaces cached `TikZ` spans in `source` with `\includegraphics{<pdf_path>}` without mutating disk files.
#[must_use]
pub fn substitute_cached_tikz(source: &str, replacements: &[(Span, PathBuf)]) -> String {
    if replacements.is_empty() {
        return source.to_string();
    }
    let mut sorted: Vec<&(Span, PathBuf)> = replacements.iter().collect();
    sorted.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));

    let mut out = source.to_string();
    for (span, pdf_path) in sorted {
        if span.start <= span.end && span.end <= out.len() {
            let posix_path = pdf_path.to_string_lossy().replace('\\', "/");
            let replacement = format!("\\includegraphics{{{posix_path}}}");
            out.replace_range(span.start..span.end, &replacement);
        }
    }
    out
}

/// Synthesizes a chapter-isolated virtual root `.tex` buffer in memory.
///
/// - When `is_include` is true, injects `\includeonly{<chapter_target>}` right
///   before `\begin{document}` so global `.aux` counters remain intact.
/// - When `is_include` is false (e.g., `\input`), wraps `chapter_body` inside
///   the root preamble and `\begin{document}...\end{document}`.
///
/// # Errors
/// Returns [`SliceError::MissingDocumentEnvironment`] if `root_ast` lacks `\begin{document}`.
pub fn synthesize_chapter_document(
    root_source: &str,
    root_ast: &ParsedDocument,
    chapter_target: &str,
    is_include: bool,
    chapter_body: Option<&str>,
) -> Result<String, SliceError> {
    let Some(doc_begin) = root_ast.document_begin else {
        return Err(SliceError::MissingDocumentEnvironment);
    };

    if is_include {
        let mut out = String::with_capacity(root_source.len() + chapter_target.len() + 32);
        out.push_str(&root_source[..doc_begin]);
        let _ = writeln!(out, "\\includeonly{{{chapter_target}}}");
        out.push_str(&root_source[doc_begin..]);
        Ok(out)
    } else {
        let body = chapter_body.unwrap_or("");
        let mut out = String::with_capacity(doc_begin + body.len() + 64);
        out.push_str(&root_source[..doc_begin]);
        out.push_str("\\begin{document}\n");
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("\\end{document}\n");
        Ok(out)
    }
}

fn build_standalone_wrapper(preamble_tikz: &str, block_source: &str) -> String {
    let mut out = String::from("\\documentclass[tikz,border=2pt]{standalone}\n");
    for line in preamble_tikz.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.contains("{tikz}") {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out.push_str("\\begin{document}\n");
    out.push_str(block_source);
    if !block_source.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("\\end{document}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tex_ast::parse_latex;

    #[test]
    fn extracts_cacheable_tikz_and_skips_remember_picture() {
        let src = r"\documentclass{report}
\usepackage{tikz}
\begin{document}
Trước hình.
\begin{tikzpicture}[remember picture]
  \node {A};
\end{tikzpicture}
\begin{tikzpicture}
  \draw (0,0) -- (1,1);
\end{tikzpicture}
Sau hình.
\end{document}
";
        let ast = parse_latex(src);
        let jobs = extract_tikz_jobs(&ast, Path::new("ch03.tex"), &ast.tikz_preamble);
        assert_eq!(jobs.len(), 1);
        assert!(
            jobs[0]
                .standalone_tex
                .contains("\\documentclass[tikz,border=2pt]{standalone}")
        );

        let replaced = substitute_cached_tikz(
            src,
            &[(jobs[0].span, PathBuf::from(".lrc-cache/tikz/abc.pdf"))],
        );
        assert!(replaced.contains("\\includegraphics{.lrc-cache/tikz/abc.pdf}"));
        assert!(replaced.contains("Trước hình."));
        assert!(replaced.contains("Sau hình."));
        assert!(replaced.contains("remember picture"));
    }

    #[test]
    fn synthesizes_includeonly_and_input_wrapper() {
        let root = "\\documentclass{report}\n\\begin{document}\n\\include{chapters/ch04}\n\\end{document}\n";
        let ast = parse_latex(root);
        let inc = synthesize_chapter_document(root, &ast, "chapters/ch04", true, None);
        assert!(inc.is_ok());
        if let Ok(inc) = inc {
            assert!(inc.contains("\\includeonly{chapters/ch04}\n\\begin{document}"));
        }

        let inp = synthesize_chapter_document(
            root,
            &ast,
            "chapters/ch04",
            false,
            Some("\\chapter{Thử nghiệm}\nNội dung tiếng Việt."),
        );
        assert!(inp.is_ok());
        if let Ok(inp) = inp {
            assert!(inp.contains("\\chapter{Thử nghiệm}"));
            assert!(inp.ends_with("\\end{document}\n"));
            assert!(!inp.contains("\\include{chapters/ch04}"));
        }

        let no_doc = parse_latex("\\chapter{Missing begin}");
        assert_eq!(
            synthesize_chapter_document("\\chapter{Missing begin}", &no_doc, "ch", true, None),
            Err(SliceError::MissingDocumentEnvironment)
        );
    }

    #[test]
    fn substitutes_multiple_tikz_blocks_and_tracks_preamble_hash() {
        let src = "\
\\documentclass{report}
\\usepackage{tikz}
\\begin{document}
Đoạn mở đầu tiếng Việt.
\\begin{tikzpicture}
  \\draw (0,0) -- (1,0);
\\end{tikzpicture}
Đoạn giữa chứa dấu tiếng Việt: ă â đ ê ô ơ ư.
\\begin{tikzpicture}
  \\draw (0,0) -- (0,1);
\\end{tikzpicture}
Đoạn kết.
\\end{document}
";
        let ast = parse_latex(src);
        let jobs_a = extract_tikz_jobs(
            &ast,
            Path::new("ch.tex"),
            &["\\definecolor{a}{HTML}{111111}".to_string()],
        );
        let jobs_b = extract_tikz_jobs(
            &ast,
            Path::new("ch.tex"),
            &["\\definecolor{a}{HTML}{E1251B}".to_string()],
        );
        assert_eq!(jobs_a.len(), 2);
        assert_ne!(jobs_a[0].hash, jobs_b[0].hash);
        assert_ne!(jobs_a[0].hash, jobs_a[1].hash);

        let replaced = substitute_cached_tikz(
            src,
            &[
                (jobs_a[0].span, PathBuf::from(".lrc-cache\\tikz\\one.pdf")),
                (jobs_a[1].span, PathBuf::from(".lrc-cache/tikz/two.pdf")),
            ],
        );
        assert!(replaced.contains("\\includegraphics{.lrc-cache/tikz/one.pdf}"));
        assert!(replaced.contains("\\includegraphics{.lrc-cache/tikz/two.pdf}"));
        assert!(replaced.contains("Đoạn mở đầu tiếng Việt."));
        assert!(replaced.contains("Đoạn giữa chứa dấu tiếng Việt: ă â đ ê ô ơ ư."));
        assert!(replaced.contains("Đoạn kết."));
    }
}
