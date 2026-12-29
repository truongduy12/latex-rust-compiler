#![forbid(unsafe_code)]
//! Parses verbose TeX/LaTeX/BibTeX/Biber logs into concise, structured diagnostics.

use std::path::{Path, PathBuf};
use tex_ast::SyntaxIssue;

/// Diagnostic severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Fatal or compile-blocking error.
    Error,
    /// Non-fatal academic warning (undefined ref/cite, overfull box).
    Warning,
    /// Informational hint.
    Info,
}

impl Severity {
    /// Returns the lowercase wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

/// Structured error or warning displayed in the Swiss Diagnostics Drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Severity level.
    pub severity: Severity,
    /// Source file path (relative to project root when known).
    pub file: PathBuf,
    /// 1-indexed line number if available.
    pub line: Option<u32>,
    /// 1-indexed column number if available.
    pub column: Option<u32>,
    /// Short diagnostic category code.
    pub code: Option<String>,
    /// Concise summary message.
    pub message: String,
    /// Optional fix suggestion.
    pub hint: Option<String>,
    /// Excerpt from the raw TeX log.
    pub raw_excerpt: String,
}

/// Parses a `XeTeX` / LaTeX / BibTeX / Biber log string into structured [`Diagnostic`]s.
#[must_use]
pub fn parse_tex_log(log: &str, root_file: &Path) -> Vec<Diagnostic> {
    let lines: Vec<&str> = log.lines().collect();
    let mut file_stack = vec![root_file.to_path_buf()];
    let mut diagnostics = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let current_file = file_stack
            .last()
            .cloned()
            .unwrap_or_else(|| root_file.to_path_buf());

        if let Some(msg) = line.strip_prefix("! ") {
            let (err_line, excerpt) = extract_error_line(&lines, i);
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                file: current_file,
                line: err_line,
                column: None,
                code: Some("tex-error".to_string()),
                message: msg.trim().to_string(),
                hint: suggest_hint(msg),
                raw_excerpt: excerpt,
            });
            i += 1;
            continue;
        }

        if line.starts_with("LaTeX Warning:")
            || line.starts_with("Package ") && line.contains("Warning:")
        {
            let warn_line = extract_input_line(line);
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                file: current_file,
                line: warn_line,
                column: None,
                code: Some("latex-warning".to_string()),
                message: line.trim().to_string(),
                hint: suggest_hint(line),
                raw_excerpt: line.to_string(),
            });
            i += 1;
            continue;
        }

        if line.starts_with("Overfull \\hbox") || line.starts_with("Underfull \\hbox") {
            let warn_line = extract_range_line(line);
            diagnostics.push(Diagnostic {
                severity: Severity::Info,
                file: current_file,
                line: warn_line,
                column: None,
                code: Some("layout-box".to_string()),
                message: line.trim().to_string(),
                hint: suggest_hint(line),
                raw_excerpt: line.to_string(),
            });
            i += 1;
            continue;
        }

        if line.starts_with("Missing character:") {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                file: current_file,
                line: None,
                column: None,
                code: Some("missing-glyph".to_string()),
                message: line.trim().to_string(),
                hint: Some(
                    "Select an OpenType font with full Vietnamese/Unicode coverage via \\setmainfont{...}.".to_string(),
                ),
                raw_excerpt: line.to_string(),
            });
            i += 1;
            continue;
        }

        if line.starts_with("Warning--") || line.starts_with("ERROR -") {
            let sev = if line.starts_with("ERROR") {
                Severity::Error
            } else {
                Severity::Warning
            };
            diagnostics.push(Diagnostic {
                severity: sev,
                file: current_file,
                line: None,
                column: None,
                code: Some("bibliography".to_string()),
                message: line.trim().to_string(),
                hint: suggest_hint(line),
                raw_excerpt: line.to_string(),
            });
            i += 1;
            continue;
        }

        update_file_stack(line, &mut file_stack);
        i += 1;
    }

    diagnostics
}

/// Converts early [`SyntaxIssue`]s from `tex-ast` into [`Diagnostic`]s.
#[must_use]
pub fn from_syntax_issues(file: &Path, issues: &[SyntaxIssue]) -> Vec<Diagnostic> {
    issues
        .iter()
        .map(|issue| Diagnostic {
            severity: Severity::Error,
            file: file.to_path_buf(),
            line: Some(issue.span.line),
            column: Some(issue.span.column),
            code: Some("syntax".to_string()),
            message: issue.message.clone(),
            hint: Some(issue.hint.clone()),
            raw_excerpt: issue.message.clone(),
        })
        .collect()
}

/// Converts unresolved citation keys into warning [`Diagnostic`]s.
#[must_use]
pub fn from_missing_citations(file: &Path, missing: &[String]) -> Vec<Diagnostic> {
    missing
        .iter()
        .map(|key| Diagnostic {
            severity: Severity::Warning,
            file: file.to_path_buf(),
            line: None,
            column: None,
            code: Some("undefined-citation".to_string()),
            message: format!("Citation `{key}` is not defined in any .bib file"),
            hint: Some(format!(
                "Add `@{key}` entry to your .bib file or check for typos."
            )),
            raw_excerpt: format!("Citation `{key}' undefined"),
        })
        .collect()
}

fn update_file_stack(line: &str, stack: &mut Vec<PathBuf>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            let rest = &line[i + 1..];
            if rest.starts_with("./") || rest.starts_with('/') {
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == ')' || c == '(')
                    .unwrap_or(rest.len());
                let candidate = rest[..end].trim_start_matches("./");
                if !candidate.is_empty() {
                    stack.push(PathBuf::from(candidate));
                }
                i += end + 1;
                continue;
            }
        } else if bytes[i] == b')' && stack.len() > 1 {
            stack.pop();
        }
        i += 1;
    }
}

fn extract_error_line(lines: &[&str], start: usize) -> (Option<u32>, String) {
    let end = (start + 5).min(lines.len());
    let mut found_line = None;
    for &line in &lines[start..end] {
        if let Some(rest) = line.strip_prefix("l.") {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(num) = digits.parse::<u32>() {
                found_line = Some(num);
                break;
            }
        }
    }
    (found_line, lines[start..end].join("\n"))
}

fn extract_input_line(line: &str) -> Option<u32> {
    let marker = "on input line ";
    let idx = line.find(marker)?;
    let rest = &line[idx + marker.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok()
}

fn extract_range_line(line: &str) -> Option<u32> {
    let marker = "at lines ";
    let idx = line.find(marker)?;
    let rest = &line[idx + marker.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok()
}

fn suggest_hint(msg: &str) -> Option<String> {
    if msg.contains("Undefined control sequence") {
        Some(
            "Check the macro spelling or add the missing \\usepackage{...} to the preamble."
                .to_string(),
        )
    } else if msg.contains("Missing $ inserted") {
        Some(
            "Wrap math expressions or underscores `_` inside `$...$` or escape as `\\_`."
                .to_string(),
        )
    } else if msg.contains("File ended while scanning") || msg.contains("Too many }") {
        Some("Verify that every `{` has a matching `}`.".to_string())
    } else if msg.contains("Citation `") && msg.contains("undefined") {
        Some(
            "Check the citation key in your .bib file and run a Full Build to refresh BibTeX."
                .to_string(),
        )
    } else if msg.contains("Reference `") && msg.contains("undefined") {
        Some(
            "Ensure a matching \\label{...} exists and run a Full Build to synchronize `.aux`."
                .to_string(),
        )
    } else if msg.contains("Overfull \\hbox") {
        Some(
            "Consider rephrasing long lines, adding `\\break`, or wrapping wide tables/equations."
                .to_string(),
        )
    } else if msg.contains("Missing character:") {
        Some(
            "Switch to a Unicode font with Vietnamese glyphs (e.g., Noto Serif, Libertinus Serif)."
                .to_string(),
        )
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multifile_xetex_and_bibtex_log() {
        let log = r#"
(./chapters/ch04_thuc_nghiem.tex
! Undefined control sequence.
l.42 \unknowncmd{test}
LaTeX Warning: Citation `missing2026' on page 12 undefined on input line 50.
Overfull \hbox (14.2pt too wide) in paragraph at lines 60--65
Missing character: There is no ệ (U+1EC7) in font lmroman12-regular!
)
Warning--didn't find a database entry for "missing2026"
"#;
        let diags = parse_tex_log(log, Path::new("main.tex"));
        assert_eq!(diags.len(), 5);
        assert_eq!(diags[0].severity, Severity::Error);
        assert_eq!(
            diags[0].file,
            PathBuf::from("chapters/ch04_thuc_nghiem.tex")
        );
        assert_eq!(diags[0].line, Some(42));
        assert!(diags[0].hint.is_some());
        assert_eq!(diags[1].severity, Severity::Warning);
        assert_eq!(diags[1].line, Some(50));
        assert_eq!(diags[2].severity, Severity::Info);
        assert_eq!(diags[2].line, Some(60));
        assert_eq!(diags[3].code.as_deref(), Some("missing-glyph"));
        assert_eq!(diags[4].code.as_deref(), Some("bibliography"));
    }

    #[test]
    fn handles_nested_stack_pop_and_actionable_hints() {
        let log = r"
(./main.tex (./ch01.tex
! Missing $ inserted.
l.10 x_1
)
! File ended while scanning use of \textbf.
l.99 \end{document}
Package biblatex Warning: Please (re)run Biber on the file on input line 14.
LaTeX Warning: Reference `eq:missing' on page 3 undefined on input line 20.
Underfull \hbox (badness 10000) in paragraph at lines 30--32
ERROR - Cannot find 'refs.bib'
)
";
        let diags = parse_tex_log(log, Path::new("main.tex"));
        assert_eq!(diags.len(), 6);
        assert_eq!(diags[0].file, PathBuf::from("ch01.tex"));
        assert!(
            diags[0]
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("$...$"))
        );
        assert_eq!(diags[1].file, PathBuf::from("main.tex"));
        assert!(
            diags[1]
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("matching `}`"))
        );
        assert_eq!(diags[2].severity, Severity::Warning);
        assert_eq!(diags[2].line, Some(14));
        assert!(
            diags[3]
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("\\label"))
        );
        assert_eq!(diags[4].severity, Severity::Info);
        assert_eq!(diags[5].severity, Severity::Error);
        assert_eq!(diags[5].code.as_deref(), Some("bibliography"));

        let syntax = from_syntax_issues(
            Path::new("ch02.tex"),
            &[SyntaxIssue {
                message: "Unclosed brace".to_string(),
                hint: "Add `}`".to_string(),
                span: tex_ast::Span::new(0, 1, 7, 3),
            }],
        );
        assert_eq!(syntax.len(), 1);
        assert_eq!(syntax[0].line, Some(7));
        assert_eq!(syntax[0].column, Some(3));

        let missing = from_missing_citations(Path::new("main.tex"), &["ghost2026".to_string()]);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].code.as_deref(), Some("undefined-citation"));
        assert_eq!(missing[0].severity, Severity::Warning);
    }
}
