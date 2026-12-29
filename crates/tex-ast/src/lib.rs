#![forbid(unsafe_code)]
//! Fast, zero-dependency, span-tracked LaTeX structural parser.
//!
//! Extracts preamble boundaries, TikZ/PGF preamble directives, section
//! headings, file include directives, labels, cross-references, citations,
//! cacheable `tikzpicture`/`pgfpicture` blocks, and early syntax diagnostics
//! with exact UTF-8 byte offsets and 1-indexed line/column coordinates.

/// Source span with UTF-8 byte offsets and 1-indexed line/column positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Start byte offset (inclusive).
    pub start: usize,
    /// End byte offset (exclusive).
    pub end: usize,
    /// 1-indexed start line number.
    pub line: u32,
    /// 1-indexed start Unicode scalar column number.
    pub column: u32,
}

impl Span {
    /// Creates a new [`Span`].
    #[must_use]
    pub const fn new(start: usize, end: usize, line: u32, column: u32) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }
}

/// Hierarchical document section level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SectionLevel {
    /// `\part`
    Part = 0,
    /// `\chapter`
    Chapter = 1,
    /// `\section`
    Section = 2,
    /// `\subsection`
    Subsection = 3,
    /// `\subsubsection`
    Subsubsection = 4,
}

impl SectionLevel {
    /// Returns the numeric depth (`0` for part, `1` for chapter, etc.).
    #[must_use]
    pub const fn depth(self) -> u8 {
        self as u8
    }

    /// Returns a lowercase label suitable for UI and JSON serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Part => "part",
            Self::Chapter => "chapter",
            Self::Section => "section",
            Self::Subsection => "subsection",
            Self::Subsubsection => "subsubsection",
        }
    }
}

/// Parsed section heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Heading hierarchy level.
    pub level: SectionLevel,
    /// Unstarred (`false`) or starred (`true`) heading command.
    pub starred: bool,
    /// Extracted heading title text.
    pub title: String,
    /// Source span of the heading command.
    pub span: Span,
}

/// Kind of external file directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncludeKind {
    /// `\input{...}`
    Input,
    /// `\include{...}`
    Include,
    /// `\includeonly{...}`
    IncludeOnly,
    /// `\subfile{...}`
    Subfile,
    /// `\bibliography{...}`
    Bibliography,
    /// `\addbibresource{...}`
    AddBibResource,
    /// `\includegraphics{...}`
    Graphics,
}

/// Parsed external file reference directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeDirective {
    /// Directive category.
    pub kind: IncludeKind,
    /// Target path(s) (split on commas for `\includeonly` and `\bibliography`).
    pub targets: Vec<String>,
    /// Source span of the command.
    pub span: Span,
}

/// Parsed `\label{...}` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelDef {
    /// Label identifier.
    pub key: String,
    /// Source span.
    pub span: Span,
}

/// Parsed cross-reference command (`\ref`, `\eqref`, `\autoref`, `\cref`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefUse {
    /// Referenced label keys (comma-separated in `\cref`).
    pub keys: Vec<String>,
    /// Command name without leading backslash.
    pub command: String,
    /// Source span.
    pub span: Span,
}

/// Parsed citation command (`\cite`, `\parencite`, `\textcite`, `\citep`, `\citet`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiteUse {
    /// Cited bibliography keys.
    pub keys: Vec<String>,
    /// Command name without leading backslash.
    pub command: String,
    /// Source span.
    pub span: Span,
}

/// Extracted `tikzpicture` or `pgfpicture` environment block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TikzBlock {
    /// Environment name (`tikzpicture` or `pgfpicture`).
    pub env_name: String,
    /// Optional `[...]` argument if present.
    pub options: Option<String>,
    /// Raw LaTeX source of the entire environment (from `\begin` through `\end`).
    pub raw_source: String,
    /// True if options request `remember picture`, which must not be externalized.
    pub has_remember_picture: bool,
    /// True if the block contains a `pgfplots` `axis` environment.
    pub is_pgfplots: bool,
    /// Full source span of the environment.
    pub span: Span,
}

/// Early structural syntax issue detected before invoking TeX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxIssue {
    /// Human-readable error message.
    pub message: String,
    /// Actionable fix hint.
    pub hint: String,
    /// Source span where the problem was detected.
    pub span: Span,
}

/// Result of parsing a single `.tex` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedDocument {
    /// True if the document contains `\documentclass`.
    pub has_documentclass: bool,
    /// Byte offset where `\begin{document}` starts, if present.
    pub document_begin: Option<usize>,
    /// Byte offset where `\end{document}` starts, if present.
    pub document_end: Option<usize>,
    /// Slice of the preamble up to `\begin{document}`, if present.
    pub preamble: String,
    /// Package names loaded via `\usepackage`.
    pub packages: Vec<String>,
    /// Preamble lines relevant for compiling standalone TikZ/PGFPlots figures.
    pub tikz_preamble: Vec<String>,
    /// Document headings in source order.
    pub headings: Vec<Heading>,
    /// External file inclusion directives.
    pub includes: Vec<IncludeDirective>,
    /// Defined labels.
    pub labels: Vec<LabelDef>,
    /// Cross-reference usages.
    pub refs: Vec<RefUse>,
    /// Citation usages.
    pub citations: Vec<CiteUse>,
    /// Extracted TikZ/PGFPlots blocks.
    pub tikz_blocks: Vec<TikzBlock>,
    /// Early syntax issues (unmatched braces, mismatched environments, unclosed math).
    pub syntax_issues: Vec<SyntaxIssue>,
}

impl ParsedDocument {
    /// Returns true if this file is a candidate root document.
    #[must_use]
    pub const fn is_root_document(&self) -> bool {
        self.has_documentclass && self.document_begin.is_some()
    }
}

struct Cursor<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    col: u32,
}

impl<'a> Cursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.bump();
            } else if ch == '%' {
                self.skip_line_comment();
            } else {
                break;
            }
        }
    }

    fn skip_line_comment(&mut self) {
        while let Some(ch) = self.bump() {
            if ch == '\n' {
                break;
            }
        }
    }

    fn read_command_name(&mut self) -> String {
        let start = self.pos;
        if let Some(first) = self.peek() {
            if first.is_ascii_alphabetic() || first == '@' {
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_alphabetic() || ch == '@' {
                        self.bump();
                    } else {
                        break;
                    }
                }
            } else {
                self.bump();
            }
        }
        self.src[start..self.pos].to_string()
    }

    fn read_optional_arg(&mut self) -> Option<String> {
        let saved = (self.pos, self.line, self.col);
        self.skip_ws_and_comments();
        if self.peek() != Some('[') {
            (self.pos, self.line, self.col) = saved;
            return None;
        }
        self.bump();
        let content_start = self.pos;
        let mut bracket_depth: usize = 1;
        let mut brace_depth: usize = 0;
        while let Some(ch) = self.bump() {
            match ch {
                '\\' => {
                    self.bump();
                }
                '%' => self.skip_line_comment(),
                '{' => brace_depth += 1,
                '}' => brace_depth = brace_depth.saturating_sub(1),
                '[' if brace_depth == 0 => bracket_depth += 1,
                ']' if brace_depth == 0 => {
                    bracket_depth -= 1;
                    if bracket_depth == 0 {
                        let end = self.pos - 1;
                        return Some(self.src[content_start..end].to_string());
                    }
                }
                _ => {}
            }
        }
        (self.pos, self.line, self.col) = saved;
        None
    }

    fn read_braced_arg(&mut self) -> Option<String> {
        let saved = (self.pos, self.line, self.col);
        self.skip_ws_and_comments();
        if self.peek() != Some('{') {
            (self.pos, self.line, self.col) = saved;
            return None;
        }
        self.bump();
        let content_start = self.pos;
        let mut depth: usize = 1;
        while let Some(ch) = self.bump() {
            match ch {
                '\\' => {
                    self.bump();
                }
                '%' => self.skip_line_comment(),
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.pos - 1;
                        return Some(self.src[content_start..end].to_string());
                    }
                }
                _ => {}
            }
        }
        (self.pos, self.line, self.col) = saved;
        None
    }

    fn consume_star(&mut self) -> bool {
        let saved = (self.pos, self.line, self.col);
        if self.peek() == Some('*') {
            self.bump();
            true
        } else {
            (self.pos, self.line, self.col) = saved;
            false
        }
    }
}

struct ParseState {
    doc: ParsedDocument,
    brace_stack: Vec<Span>,
    env_stack: Vec<(String, Span)>,
    display_math_start: Option<Span>,
    active_tikz: Option<(String, Option<String>, Span, usize)>,
}

impl ParseState {
    fn new() -> Self {
        Self {
            doc: ParsedDocument::default(),
            brace_stack: Vec::new(),
            env_stack: Vec::new(),
            display_math_start: None,
            active_tikz: None,
        }
    }

    fn push_syntax_issue(
        &mut self,
        message: impl Into<String>,
        hint: impl Into<String>,
        span: Span,
    ) {
        self.doc.syntax_issues.push(SyntaxIssue {
            message: message.into(),
            hint: hint.into(),
            span,
        });
    }
}

/// Parses a LaTeX source buffer into a [`ParsedDocument`].
#[must_use]
pub fn parse_latex(source: &str) -> ParsedDocument {
    let mut cursor = Cursor::new(source);
    let mut state = ParseState::new();

    while let Some(ch) = cursor.peek() {
        let start_pos = cursor.pos;
        let start_line = cursor.line;
        let start_col = cursor.col;

        match ch {
            '%' => cursor.skip_line_comment(),
            '{' => {
                cursor.bump();
                state
                    .brace_stack
                    .push(Span::new(start_pos, cursor.pos, start_line, start_col));
            }
            '}' => {
                cursor.bump();
                if state.brace_stack.pop().is_none() {
                    state.push_syntax_issue(
                        "Unmatched closing brace `}`",
                        "Remove the extra `}` or add the missing opening `{`.",
                        Span::new(start_pos, cursor.pos, start_line, start_col),
                    );
                }
            }
            '\\' => {
                cursor.bump();
                handle_command(&mut cursor, &mut state, start_pos, start_line, start_col);
            }
            _ => {
                cursor.bump();
            }
        }
    }

    finalize_parse(source, &mut state);
    state.doc
}

fn finalize_parse(source: &str, state: &mut ParseState) {
    if let Some(begin_pos) = state.doc.document_begin {
        state.doc.preamble = source[..begin_pos].to_string();
    } else if state.doc.has_documentclass {
        state.doc.preamble = source.to_string();
    }

    for span in state.brace_stack.drain(..) {
        state.doc.syntax_issues.push(SyntaxIssue {
            message: "Unclosed opening brace `{`".to_string(),
            hint: "Add a matching `}` before the end of the file.".to_string(),
            span,
        });
    }

    for (env, span) in state.env_stack.drain(..) {
        state.doc.syntax_issues.push(SyntaxIssue {
            message: format!("Unclosed environment `\\begin{{{env}}}`"),
            hint: format!("Add `\\end{{{env}}}` to close this environment."),
            span,
        });
    }

    if let Some(span) = state.display_math_start.take() {
        state.doc.syntax_issues.push(SyntaxIssue {
            message: "Unclosed display math block `\\[`".to_string(),
            hint: "Add `\\]` to close the display math block.".to_string(),
            span,
        });
    }
}

fn handle_command(
    cursor: &mut Cursor<'_>,
    state: &mut ParseState,
    start_pos: usize,
    start_line: u32,
    start_col: u32,
) {
    let cmd = cursor.read_command_name();
    match cmd.as_str() {
        "[" => {
            let span = Span::new(start_pos, cursor.pos, start_line, start_col);
            if state.display_math_start.is_some() {
                state.push_syntax_issue(
                    "Nested or repeated `\\[` display math opening",
                    "Close the previous display math block with `\\]` before opening another.",
                    span,
                );
            }
            state.display_math_start = Some(span);
        }
        "]" => {
            let span = Span::new(start_pos, cursor.pos, start_line, start_col);
            if state.display_math_start.take().is_none() {
                state.push_syntax_issue(
                    "Unmatched display math closing `\\]`",
                    "Remove `\\]` or add a matching `\\[`.",
                    span,
                );
            }
        }
        "documentclass" => {
            let _ = cursor.read_optional_arg();
            let _ = cursor.read_braced_arg();
            state.doc.has_documentclass = true;
        }
        "usepackage" | "RequirePackage" => handle_usepackage(cursor, state, start_pos),
        "usetikzlibrary" | "usepgfplotslibrary" | "tikzset" | "pgfplotsset" | "definecolor" => {
            let _ = cursor.read_optional_arg();
            let _ = cursor.read_braced_arg();
            if cmd == "definecolor" {
                let _ = cursor.read_braced_arg();
                let _ = cursor.read_braced_arg();
            }
            if state.doc.document_begin.is_none() {
                state
                    .doc
                    .tikz_preamble
                    .push(cursor.src[start_pos..cursor.pos].trim().to_string());
            }
        }
        "begin" => handle_begin(cursor, state, start_pos, start_line, start_col),
        "end" => handle_end(cursor, state, start_pos, start_line, start_col),
        "part" | "chapter" | "section" | "subsection" | "subsubsection" => {
            handle_heading(cursor, state, &cmd, start_pos, start_line, start_col);
        }
        "label" => {
            if let Some(key) = cursor.read_braced_arg() {
                let span = Span::new(start_pos, cursor.pos, start_line, start_col);
                state.doc.labels.push(LabelDef {
                    key: key.trim().to_string(),
                    span,
                });
            }
        }
        "ref" | "eqref" | "autoref" | "cref" | "Cref" | "pageref" => {
            if let Some(raw) = cursor.read_braced_arg() {
                let span = Span::new(start_pos, cursor.pos, start_line, start_col);
                state.doc.refs.push(RefUse {
                    keys: split_csv(&raw),
                    command: cmd,
                    span,
                });
            }
        }
        "cite" | "parencite" | "textcite" | "citep" | "citet" | "autocite" | "nocite" => {
            let _ = cursor.read_optional_arg();
            let _ = cursor.read_optional_arg();
            if let Some(raw) = cursor.read_braced_arg() {
                let span = Span::new(start_pos, cursor.pos, start_line, start_col);
                state.doc.citations.push(CiteUse {
                    keys: split_csv(&raw),
                    command: cmd,
                    span,
                });
            }
        }
        "input" | "include" | "includeonly" | "subfile" | "bibliography" | "addbibresource"
        | "includegraphics" => {
            handle_include(cursor, state, &cmd, start_pos, start_line, start_col);
        }
        _ => {}
    }
}

fn handle_usepackage(cursor: &mut Cursor<'_>, state: &mut ParseState, start_pos: usize) {
    let _ = cursor.read_optional_arg();
    if let Some(raw_pkgs) = cursor.read_braced_arg() {
        let pkgs = split_csv(&raw_pkgs);
        let needs_tikz = pkgs.iter().any(|p| {
            matches!(
                p.as_str(),
                "tikz" | "pgfplots" | "pgf" | "xcolor" | "amsmath" | "amssymb" | "fontspec"
            )
        });
        if needs_tikz && state.doc.document_begin.is_none() {
            state
                .doc
                .tikz_preamble
                .push(cursor.src[start_pos..cursor.pos].trim().to_string());
        }
        state.doc.packages.extend(pkgs);
    }
}

fn handle_begin(
    cursor: &mut Cursor<'_>,
    state: &mut ParseState,
    start_pos: usize,
    start_line: u32,
    start_col: u32,
) {
    let Some(env_raw) = cursor.read_braced_arg() else {
        return;
    };
    let env = env_raw.trim().to_string();
    let span = Span::new(start_pos, cursor.pos, start_line, start_col);

    if env == "document" && state.doc.document_begin.is_none() {
        state.doc.document_begin = Some(start_pos);
    }

    if env == "tikzpicture" || env == "pgfpicture" {
        let options = cursor.read_optional_arg();
        if state.active_tikz.is_none() {
            state.active_tikz = Some((env.clone(), options, span, start_pos));
        }
    }

    state.env_stack.push((env, span));
}

fn handle_end(
    cursor: &mut Cursor<'_>,
    state: &mut ParseState,
    start_pos: usize,
    start_line: u32,
    start_col: u32,
) {
    let Some(env_raw) = cursor.read_braced_arg() else {
        return;
    };
    let env = env_raw.trim().to_string();
    let span = Span::new(start_pos, cursor.pos, start_line, start_col);

    if env == "document" {
        state.doc.document_end = Some(start_pos);
    }

    match state.env_stack.pop() {
        Some((open_env, _)) if open_env == env => {}
        Some((open_env, open_span)) => {
            state.push_syntax_issue(
                format!("Mismatched environment: expected `\\end{{{open_env}}}`, found `\\end{{{env}}}`"),
                format!("Change `\\end{{{env}}}` to `\\end{{{open_env}}}` or check nesting around line {}.", open_span.line),
                span,
            );
            if let Some(idx) = state.env_stack.iter().rposition(|(name, _)| name == &env) {
                state.env_stack.remove(idx);
            } else {
                state.env_stack.push((open_env, open_span));
            }
        }
        None => {
            state.push_syntax_issue(
                format!("Unexpected `\\end{{{env}}}` without matching `\\begin{{{env}}}`"),
                format!("Add `\\begin{{{env}}}` before this line or remove `\\end{{{env}}}`."),
                span,
            );
        }
    }

    if (env == "tikzpicture" || env == "pgfpicture")
        && let Some((open_name, options, open_span, begin_byte)) = state.active_tikz.as_ref()
        && *open_name == env
    {
        let raw_source = cursor.src[*begin_byte..cursor.pos].to_string();
        let has_remember_picture = options
            .as_deref()
            .is_some_and(|opts| opts.contains("remember picture"));
        let is_pgfplots = raw_source.contains("\\begin{axis}")
            || raw_source.contains("\\begin{semilogxaxis}")
            || raw_source.contains("\\begin{loglogaxis}");
        let block = TikzBlock {
            env_name: open_name.clone(),
            options: options.clone(),
            raw_source,
            has_remember_picture,
            is_pgfplots,
            span: Span::new(*begin_byte, cursor.pos, open_span.line, open_span.column),
        };
        state.doc.tikz_blocks.push(block);
        state.active_tikz = None;
    }
}

fn handle_heading(
    cursor: &mut Cursor<'_>,
    state: &mut ParseState,
    cmd: &str,
    start_pos: usize,
    start_line: u32,
    start_col: u32,
) {
    let starred = cursor.consume_star();
    let _ = cursor.read_optional_arg();
    if let Some(title) = cursor.read_braced_arg() {
        let level = match cmd {
            "part" => SectionLevel::Part,
            "chapter" => SectionLevel::Chapter,
            "section" => SectionLevel::Section,
            "subsection" => SectionLevel::Subsection,
            _ => SectionLevel::Subsubsection,
        };
        let span = Span::new(start_pos, cursor.pos, start_line, start_col);
        state.doc.headings.push(Heading {
            level,
            starred,
            title: clean_inline_tex(&title),
            span,
        });
    }
}

fn handle_include(
    cursor: &mut Cursor<'_>,
    state: &mut ParseState,
    cmd: &str,
    start_pos: usize,
    start_line: u32,
    start_col: u32,
) {
    let kind = match cmd {
        "input" => IncludeKind::Input,
        "include" => IncludeKind::Include,
        "includeonly" => IncludeKind::IncludeOnly,
        "subfile" => IncludeKind::Subfile,
        "bibliography" => IncludeKind::Bibliography,
        "addbibresource" => IncludeKind::AddBibResource,
        _ => IncludeKind::Graphics,
    };
    if kind == IncludeKind::Graphics {
        let _ = cursor.read_optional_arg();
    }
    if let Some(raw) = cursor.read_braced_arg() {
        let targets = match kind {
            IncludeKind::IncludeOnly | IncludeKind::Bibliography => split_csv(&raw),
            _ => vec![raw.trim().to_string()],
        };
        let span = Span::new(start_pos, cursor.pos, start_line, start_col);
        state.doc.includes.push(IncludeDirective {
            kind,
            targets,
            span,
        });
    }
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn clean_inline_tex(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vietnamese_document_and_tikz_blocks() {
        let src = r"\documentclass{report}
\usepackage{tikz}
\usepackage{pgfplots}
\usetikzlibrary{arrows.meta}
% Comment with \chapter{Ignored} and 100\% escaped
\begin{document}
\chapter{Giới thiệu về biên dịch tăng dần}
\label{chap:intro}
Xem Hình~\ref{fig:arch} và \cite{knuth1984tex, nguyen2025incremental}.
\include{chapters/ch01}
\begin{tikzpicture}[remember picture, overlay]
  \node {DRAFT};
\end{tikzpicture}
\begin{tikzpicture}
  \begin{axis}
    \addplot coordinates {(0,0) (1,1)};
  \end{axis}
\end{tikzpicture}
\end{document}
";
        let doc = parse_latex(src);
        assert!(doc.is_root_document());
        assert_eq!(doc.packages, vec!["tikz", "pgfplots"]);
        assert_eq!(doc.tikz_preamble.len(), 3);
        assert_eq!(doc.headings.len(), 1);
        assert_eq!(doc.headings[0].title, "Giới thiệu về biên dịch tăng dần");
        assert_eq!(doc.headings[0].line_check(), 7);
        assert_eq!(doc.labels.len(), 1);
        assert_eq!(doc.labels[0].key, "chap:intro");
        assert_eq!(doc.refs[0].keys, vec!["fig:arch"]);
        assert_eq!(
            doc.citations[0].keys,
            vec!["knuth1984tex", "nguyen2025incremental"]
        );
        assert_eq!(doc.includes.len(), 1);
        assert_eq!(doc.includes[0].kind, IncludeKind::Include);
        assert_eq!(doc.includes[0].targets, vec!["chapters/ch01"]);
        assert_eq!(doc.tikz_blocks.len(), 2);
        assert!(doc.tikz_blocks[0].has_remember_picture);
        assert!(!doc.tikz_blocks[1].has_remember_picture);
        assert!(doc.tikz_blocks[1].is_pgfplots);
        assert_eq!(doc.syntax_issues, []);
    }

    #[test]
    fn detects_syntax_issues() {
        let src = "\\begin{document}\n\\begin{itemize}\n\\item Xin chào {thiếu ngoặc\n\\end{enumerate}\n\\[\na+b\n";
        let doc = parse_latex(src);
        assert!(doc.syntax_issues.len() >= 3);
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Mismatched environment"))
        );
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Unclosed opening brace"))
        );
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Unclosed display math"))
        );
    }

    #[test]
    fn parses_starred_headings_short_titles_citations_refs_and_pgfpicture() {
        let src = r"\documentclass{book}
\begin{document}
% \begin{document} \chapter{Fake} \begin{tikzpicture}\end{tikzpicture}
\chapter*{Lời cảm ơn}
\section[Ngắn]{Tiêu đề dài tiếng Việt}
Tỷ lệ 95\% \parencite[see][p. 4]{a2024, b2025} và \cref{eq:one,eq:two}.
\begin{figure}
  \begin{itemize}
    \item Một mục.
  \end{itemize}
\end{figure}
\begin{pgfpicture}
  \pgfpathmoveto{\pgfpointorigin}
\end{pgfpicture}
\end{document}
";
        let doc = parse_latex(src);
        assert_eq!(doc.headings.len(), 2);
        assert!(doc.headings[0].starred);
        assert_eq!(doc.headings[0].title, "Lời cảm ơn");
        assert!(!doc.headings[1].starred);
        assert_eq!(doc.headings[1].title, "Tiêu đề dài tiếng Việt");
        assert_eq!(doc.citations.len(), 1);
        assert_eq!(doc.citations[0].command, "parencite");
        assert_eq!(doc.citations[0].keys, vec!["a2024", "b2025"]);
        assert_eq!(doc.refs.len(), 1);
        assert_eq!(doc.refs[0].command, "cref");
        assert_eq!(doc.refs[0].keys, vec!["eq:one", "eq:two"]);
        assert_eq!(doc.tikz_blocks.len(), 1);
        assert_eq!(doc.tikz_blocks[0].env_name, "pgfpicture");
        assert!(!doc.tikz_blocks[0].has_remember_picture);
        assert_eq!(doc.syntax_issues, []);
    }

    #[test]
    fn tracks_unmatched_closers_nested_display_math_and_utf8_columns() {
        let src = "Xin chào } \\end{orphan} \\] \\[ \\[\n";
        let doc = parse_latex(src);
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Unmatched closing brace"))
        );
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Unexpected `\\end{orphan}`"))
        );
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Unmatched display math closing"))
        );
        assert!(
            doc.syntax_issues
                .iter()
                .any(|i| i.message.contains("Nested or repeated `\\[`"))
        );
        // "Xin chào " is 9 Unicode scalar values, so `}` starts at column 10.
        let brace_issue = doc
            .syntax_issues
            .iter()
            .find(|i| i.message.contains("Unmatched closing brace"));
        assert_eq!(brace_issue.map(|i| i.span.column), Some(10));
    }

    trait HeadingExt {
        fn line_check(&self) -> u32;
    }

    impl HeadingExt for Heading {
        fn line_check(&self) -> u32 {
            self.span.line
        }
    }
}
