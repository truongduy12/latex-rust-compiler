#![forbid(unsafe_code)]
//! Pure-Rust `.bib` parser, UTF-8 author/title index, and citation validator.

use std::collections::{BTreeMap, BTreeSet};

/// A single parsed bibliography entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibEntry {
    /// Entry key (e.g., `knuth1984tex`).
    pub key: String,
    /// Lowercased entry type (e.g., `article`, `book`, `phdthesis`).
    pub entry_type: String,
    /// Parsed field map with lowercased field names.
    pub fields: BTreeMap<String, String>,
    /// Authors split on ` and `.
    pub authors: Vec<String>,
    /// 1-indexed source line where the entry begins.
    pub line: u32,
}

impl BibEntry {
    /// Returns the entry title, if present.
    #[must_use]
    pub fn title(&self) -> &str {
        self.fields.get("title").map_or("", String::as_str)
    }

    /// Returns the publication year, if present.
    #[must_use]
    pub fn year(&self) -> &str {
        self.fields
            .get("year")
            .or_else(|| self.fields.get("date"))
            .map_or("", String::as_str)
    }
}

/// Warning emitted while parsing a `.bib` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibWarning {
    /// 1-indexed line number.
    pub line: u32,
    /// Warning description.
    pub message: String,
}

/// Parsed bibliography database supporting search and citation checking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BibDatabase {
    /// Entries stored in sorted key order.
    pub entries: BTreeMap<String, BibEntry>,
    /// `@string` macro definitions.
    pub strings: BTreeMap<String, String>,
    /// Parse warnings (e.g., duplicate keys).
    pub warnings: Vec<BibWarning>,
}

impl BibDatabase {
    /// Merges another [`BibDatabase`] into this database.
    pub fn merge(&mut self, other: Self) {
        self.strings.extend(other.strings);
        for (key, entry) in other.entries {
            if self.entries.contains_key(&key) {
                self.warnings.push(BibWarning {
                    line: entry.line,
                    message: format!("Duplicate bibliography key `{key}`"),
                });
            }
            self.entries.insert(key, entry);
        }
        self.warnings.extend(other.warnings);
    }

    /// Searches entries matching `query` across key, title, authors, and year.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&BibEntry> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return self.entries.values().collect();
        }
        self.entries
            .values()
            .filter(|entry| {
                entry.key.to_lowercase().contains(&needle)
                    || entry.title().to_lowercase().contains(&needle)
                    || entry.year().to_lowercase().contains(&needle)
                    || entry
                        .authors
                        .iter()
                        .any(|a| a.to_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Returns sorted citation keys that are referenced in TeX but missing here.
    #[must_use]
    pub fn find_missing_citations(&self, cited: &[&str]) -> Vec<String> {
        let mut missing = BTreeSet::new();
        for key in cited {
            if *key != "*" && !self.entries.contains_key(*key) {
                missing.insert((*key).to_string());
            }
        }
        missing.into_iter().collect()
    }

    /// Returns sorted keys defined in the database but never cited.
    #[must_use]
    pub fn find_unused_keys(&self, cited: &[&str]) -> Vec<String> {
        if cited.contains(&"*") {
            return Vec::new();
        }
        let cited_set: BTreeSet<&str> = cited.iter().copied().collect();
        self.entries
            .keys()
            .filter(|k| !cited_set.contains(k.as_str()))
            .cloned()
            .collect()
    }
}

struct BibCursor<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
}

impl<'a> BibCursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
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
        }
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.' | '+' | '/') {
                self.bump();
            } else {
                break;
            }
        }
        self.src[start..self.pos].to_string()
    }

    fn read_balanced(&mut self, open: char, close: char) -> String {
        if self.peek() != Some(open) {
            return String::new();
        }
        self.bump();
        let start = self.pos;
        let mut depth: usize = 1;
        while let Some(ch) = self.bump() {
            if ch == '\\' {
                self.bump();
            } else if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return self.src[start..self.pos - close.len_utf8()].to_string();
                }
            }
        }
        self.src[start..].to_string()
    }

    fn read_quoted(&mut self) -> String {
        if self.peek() != Some('"') {
            return String::new();
        }
        self.bump();
        let start = self.pos;
        let mut brace_depth: usize = 0;
        while let Some(ch) = self.bump() {
            match ch {
                '\\' => {
                    self.bump();
                }
                '{' => brace_depth += 1,
                '}' => brace_depth = brace_depth.saturating_sub(1),
                '"' if brace_depth == 0 => {
                    return self.src[start..self.pos - 1].to_string();
                }
                _ => {}
            }
        }
        self.src[start..].to_string()
    }

    fn read_value(&mut self, strings: &BTreeMap<String, String>) -> String {
        let mut parts = Vec::new();
        loop {
            self.skip_ws();
            let piece = match self.peek() {
                Some('{') => self.read_balanced('{', '}'),
                Some('"') => self.read_quoted(),
                Some(_) => {
                    let token = self.read_ident();
                    let lower = token.to_lowercase();
                    strings.get(&lower).cloned().unwrap_or(token)
                }
                None => break,
            };
            parts.push(piece);
            self.skip_ws();
            if self.peek() == Some('#') {
                self.bump();
            } else {
                break;
            }
        }
        parts.concat()
    }
}

/// Parses a UTF-8 `.bib` file into a [`BibDatabase`].
#[must_use]
pub fn parse_bib(source: &str) -> BibDatabase {
    let mut db = BibDatabase::default();
    let mut cursor = BibCursor::new(source);

    while let Some(ch) = cursor.bump() {
        if ch != '@' {
            continue;
        }
        let entry_line = cursor.line;
        cursor.skip_ws();
        let entry_type = cursor.read_ident().to_lowercase();
        if entry_type.is_empty() {
            continue;
        }
        cursor.skip_ws();
        let close = match cursor.peek() {
            Some('{') => '}',
            Some('(') => ')',
            _ => continue,
        };
        let open = if close == '}' { '{' } else { '(' };
        let body = cursor.read_balanced(open, close);

        if matches!(entry_type.as_str(), "preamble" | "comment") {
            continue;
        }
        if entry_type == "string" {
            parse_string_macro(&body, &mut db.strings);
            continue;
        }

        parse_entry_body(&entry_type, entry_line, &body, &mut db);
    }

    db
}

fn parse_string_macro(body: &str, strings: &mut BTreeMap<String, String>) {
    let mut c = BibCursor::new(body);
    c.skip_ws();
    let name = c.read_ident().to_lowercase();
    c.skip_ws();
    if c.peek() == Some('=') {
        c.bump();
        let val = c.read_value(strings);
        if !name.is_empty() {
            strings.insert(name, val);
        }
    }
}

fn parse_entry_body(entry_type: &str, line: u32, body: &str, db: &mut BibDatabase) {
    let mut c = BibCursor::new(body);
    c.skip_ws();
    let key = c.read_ident();
    c.skip_ws();
    if c.peek() != Some(',') || key.is_empty() {
        db.warnings.push(BibWarning {
            line,
            message: format!("Malformed @{entry_type} entry missing citation key or comma"),
        });
        return;
    }
    c.bump();

    let mut fields = BTreeMap::new();
    loop {
        c.skip_ws();
        if c.peek().is_none() {
            break;
        }
        let field_name = c.read_ident().to_lowercase();
        if field_name.is_empty() {
            break;
        }
        c.skip_ws();
        if c.peek() != Some('=') {
            break;
        }
        c.bump();
        let value = normalize_value(&c.read_value(&db.strings));
        fields.insert(field_name, value);
        c.skip_ws();
        if c.peek() == Some(',') {
            c.bump();
        }
    }

    let authors = fields
        .get("author")
        .map(|raw| {
            raw.split(" and ")
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    if db.entries.contains_key(&key) {
        db.warnings.push(BibWarning {
            line,
            message: format!("Duplicate bibliography key `{key}`"),
        });
    }

    db.entries.insert(
        key.clone(),
        BibEntry {
            key,
            entry_type: entry_type.to_string(),
            fields,
            authors,
            line,
        },
    );
}

fn normalize_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vietnamese_entries_and_macros() {
        let bib = r#"
@string{AW = "Addison-Wesley"}
@string{PREFIX = "NXB "}

@phdthesis{nguyen2025,
  author = {Nguyễn Minh Duy and Trần Hoàng Nam},
  title  = {Biên dịch tăng dần cho {\LaTeX}},
  school = PREFIX # {Bách Khoa},
  year   = {2025}
}

@book{knuth1984,
  author    = "Donald E. Knuth",
  title     = "The {\TeX}book",
  publisher = AW,
  year      = 1984
}
"#;
        let db = parse_bib(bib);
        assert_eq!(db.entries.len(), 2);
        assert_eq!(db.warnings, []);

        let vi = db.entries.get("nguyen2025");
        assert!(vi.is_some());
        if let Some(entry) = vi {
            assert_eq!(entry.authors.len(), 2);
            assert_eq!(
                entry.fields.get("school").map(String::as_str),
                Some("NXB Bách Khoa")
            );
            assert_eq!(entry.year(), "2025");
        }

        assert_eq!(db.search("Nguyễn").len(), 1);
        assert_eq!(db.search("knuth").len(), 1);
        assert_eq!(
            db.find_missing_citations(&["nguyen2025", "missing2026"]),
            vec!["missing2026"]
        );
        assert_eq!(db.find_unused_keys(&["nguyen2025"]), vec!["knuth1984"]);
    }

    #[test]
    fn handles_comments_preamble_parens_nested_braces_and_nocite_star() {
        let bib = r#"
@comment{ignore @book{fake2020, title={No}}}
@preamble{"\newcommand{\noop}[1]{#1}"}
@STRING{pub = "IEEE "}
@STRING{suf = "Press"}

@article(nested2024,
  author = {Phạm Thị Lan},
  title  = {On {LaTeX} and {Tiếng Việt}},
  publisher = PUB # suf,
  year   = {2024}
)

@book{broken_missing_comma
  title = {Broken}
}

@book{nested2024,
  title = {Duplicate Entry},
  year  = {2025}
}
"#;
        let mut db = parse_bib(bib);
        assert_eq!(db.entries.len(), 1);
        assert_eq!(db.warnings.len(), 2);
        let entry = db.entries.get("nested2024");
        assert!(entry.is_some());
        if let Some(e) = entry {
            assert_eq!(e.title(), "Duplicate Entry");
            assert_eq!(e.year(), "2025");
        }

        let mut other = parse_bib("@misc{nested2024, title={Merged}, year={2026}}");
        other.entries.insert(
            "extra2026".to_string(),
            BibEntry {
                key: "extra2026".to_string(),
                entry_type: "misc".to_string(),
                fields: BTreeMap::from([
                    ("title".to_string(), "Extra Paper".to_string()),
                    ("year".to_string(), "2026".to_string()),
                ]),
                authors: vec!["Ada Lovelace".to_string()],
                line: 1,
            },
        );
        db.merge(other);
        assert_eq!(db.entries.len(), 2);
        assert!(db.warnings.iter().any(|w| {
            w.message
                .contains("Duplicate bibliography key `nested2024`")
        }));
        assert_eq!(db.search("").len(), 2);
        assert_eq!(db.search("lovelace").len(), 1);
        assert_eq!(db.search("2026").len(), 2);
        assert_eq!(db.find_missing_citations(&["*"]), [] as [String; 0]);
        assert_eq!(db.find_unused_keys(&["*"]), [] as [String; 0]);
    }
}
