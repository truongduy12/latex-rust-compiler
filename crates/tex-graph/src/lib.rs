#![forbid(unsafe_code)]
//! Multi-file LaTeX project dependency graph, outline builder, and incremental build planner.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use tex_ast::{IncludeKind, ParsedDocument, SectionLevel, parse_latex};
use tex_bib::{BibDatabase, parse_bib};
use tex_cache::ContentHash;

/// Errors raised while scanning a LaTeX project.
#[derive(Debug)]
pub enum GraphError {
    /// No root `.tex` file containing `\documentclass` and `\begin{document}` was found.
    RootNotFound(PathBuf),
    /// Filesystem I/O failure.
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootNotFound(dir) => {
                write!(f, "no root LaTeX document found in `{}`", dir.display())
            }
            Self::Io { path, source } => {
                write!(f, "failed to read `{}`: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for GraphError {}

/// Single parsed `.tex` file node in the project DAG.
#[derive(Debug, Clone)]
pub struct FileNode {
    /// Project-relative normalized path.
    pub rel_path: PathBuf,
    /// Raw UTF-8 source text.
    pub content: String,
    /// Content hash of `content`.
    pub hash: ContentHash,
    /// Parsed structural AST.
    pub ast: ParsedDocument,
    /// Resolved project-relative child `.tex` files included by this file.
    pub children: Vec<PathBuf>,
}

/// Logical chapter slice unit eligible for fast isolated builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterUnit {
    /// Stable identifier (usually include target like `chapters/ch01_gioi_thieu`).
    pub id: String,
    /// Resolved project-relative `.tex` file path.
    pub rel_path: PathBuf,
    /// Human-readable title from the first heading if present.
    pub title: String,
    /// True if referenced via `\include{...}` (supports `\includeonly`).
    pub is_include: bool,
    /// Content hash of the chapter file and its transitive dependencies.
    pub content_hash: ContentHash,
}

/// Flat/hierarchical document outline item returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineNode {
    /// Hierarchy level (`part`, `chapter`, `section`, ...).
    pub level: SectionLevel,
    /// Heading title text.
    pub title: String,
    /// Project-relative source file.
    pub file: PathBuf,
    /// 1-indexed line number.
    pub line: u32,
}

/// Lightweight fingerprint of a prior build used for incremental diffing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSnapshot {
    /// Hash of root file preamble.
    pub preamble_hash: ContentHash,
    /// Combined hash of all `.bib` sources.
    pub bib_hash: ContentHash,
    /// Ordered chapter hashes (`chapter_id -> content_hash`).
    pub chapter_hashes: BTreeMap<String, ContentHash>,
    /// Per-file hashes (`rel_path -> content_hash`).
    pub file_hashes: BTreeMap<PathBuf, ContentHash>,
    /// Known `TikZ` block hashes (`hash -> raw_source_hash`).
    pub tikz_hashes: BTreeSet<ContentHash>,
    /// Hash of the root file's structure (body outside chapters).
    pub root_hash: ContentHash,
}

/// Incremental compilation strategy chosen by [`ProjectGraph::plan_build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildPlan {
    /// Nothing affecting the PDF changed.
    NoOp,
    /// Only one chapter changed; compile that chapter slice while reusing global `.aux`.
    ChapterFast {
        /// Identifier of the modified [`ChapterUnit`].
        chapter_id: String,
        /// `TikZ` block hashes needing compilation before slicing.
        dirty_tikz_hashes: Vec<ContentHash>,
    },
    /// Full document rebuild required.
    Full {
        /// `TikZ` block hashes needing compilation before full build.
        dirty_tikz_hashes: Vec<ContentHash>,
        /// Human-readable reason explaining why a full rebuild was chosen.
        reason: String,
    },
}

/// Complete scanned project dependency graph.
#[derive(Debug, Clone)]
pub struct ProjectGraph {
    /// Canonical or caller-supplied project root directory.
    pub root_dir: PathBuf,
    /// Project-relative root `.tex` file path.
    pub root_file: PathBuf,
    /// All discovered `.tex` nodes keyed by normalized relative path.
    pub files: BTreeMap<PathBuf, FileNode>,
    /// All discovered `.bib` files keyed by normalized relative path (`rel_path -> content`).
    pub bib_files: BTreeMap<PathBuf, String>,
    /// Merged bibliography database across all discovered `.bib` files.
    pub bib: BibDatabase,
    /// Ordered chapter units.
    pub chapters: Vec<ChapterUnit>,
    /// Document outline entries in traversal order.
    pub outline: Vec<OutlineNode>,
    /// All defined `\label{...}` keys mapped to `(file, line)`.
    pub labels: BTreeMap<String, (PathBuf, u32)>,
    /// All cited bibliography keys referenced across the project.
    pub citations: BTreeSet<String>,
    /// Detected include cycles (human-readable descriptions).
    pub cycles: Vec<String>,
    /// Content hashes of all cacheable TikZ/PGFPlots blocks in the project.
    pub tikz_hashes: BTreeSet<ContentHash>,
    /// Snapshot capturing the current project state.
    pub snapshot: ProjectSnapshot,
}

impl ProjectGraph {
    /// Scans `root_dir`, applying optional unsaved in-memory buffer `overrides`.
    ///
    /// # Errors
    /// Returns [`GraphError`] if no root document exists or reading a file fails.
    pub fn scan(
        root_dir: &Path,
        overrides: &BTreeMap<PathBuf, String>,
    ) -> Result<Self, GraphError> {
        let root_file = discover_root_file(root_dir, overrides)?;
        let norm_overrides = normalize_override_map(overrides);

        let mut files = BTreeMap::new();
        let mut bib_files = BTreeMap::new();
        let mut bib = BibDatabase::default();
        let mut outline = Vec::new();
        let mut labels = BTreeMap::new();
        let mut citations = BTreeSet::new();
        let mut cycles = Vec::new();
        let mut visiting = BTreeSet::new();

        visit_tex(
            root_dir,
            &root_file,
            &norm_overrides,
            &mut visiting,
            &mut files,
            &mut bib_files,
            &mut bib,
            &mut outline,
            &mut labels,
            &mut citations,
            &mut cycles,
        )?;

        let root_node = files
            .get(&root_file)
            .ok_or_else(|| GraphError::RootNotFound(root_dir.to_path_buf()))?;
        let preamble_hash = ContentHash::of_str(&root_node.ast.preamble);
        let root_hash = root_node.hash.clone();
        let tikz_preamble = root_node.ast.tikz_preamble.clone();

        let chapters = build_chapters(&root_node.ast, &files);
        let tikz_hashes = collect_tikz_hashes(&files, &tikz_preamble);

        let mut bib_hasher_parts: Vec<&[u8]> = Vec::new();
        for (path, content) in &bib_files {
            bib_hasher_parts.push(path.as_os_str().as_encoded_bytes());
            bib_hasher_parts.push(content.as_bytes());
        }
        let bib_hash = ContentHash::of_parts(&bib_hasher_parts);

        let chapter_hashes = chapters
            .iter()
            .map(|c| (c.id.clone(), c.content_hash.clone()))
            .collect();
        let file_hashes = files
            .iter()
            .map(|(p, n)| (p.clone(), n.hash.clone()))
            .collect();

        let snapshot = ProjectSnapshot {
            preamble_hash,
            bib_hash,
            chapter_hashes,
            file_hashes,
            tikz_hashes: tikz_hashes.clone(),
            root_hash,
        };

        Ok(Self {
            root_dir: root_dir.to_path_buf(),
            root_file,
            files,
            bib_files,
            bib,
            chapters,
            outline,
            labels,
            citations,
            cycles,
            tikz_hashes,
            snapshot,
        })
    }

    /// Computes the optimal incremental [`BuildPlan`] against an optional `previous` snapshot.
    #[must_use]
    pub fn plan_build(&self, previous: Option<&ProjectSnapshot>, force_full: bool) -> BuildPlan {
        let Some(prev) = previous else {
            return BuildPlan::Full {
                dirty_tikz_hashes: self.tikz_hashes.iter().cloned().collect(),
                reason: "initial cold build".to_string(),
            };
        };

        let dirty_tikz_hashes: Vec<ContentHash> = self
            .tikz_hashes
            .difference(&prev.tikz_hashes)
            .cloned()
            .collect();

        if force_full {
            return BuildPlan::Full {
                dirty_tikz_hashes,
                reason: "full build requested".to_string(),
            };
        }

        if self.snapshot.preamble_hash != prev.preamble_hash {
            return BuildPlan::Full {
                dirty_tikz_hashes,
                reason: "preamble modified".to_string(),
            };
        }

        if self.snapshot.root_hash != prev.root_hash {
            return BuildPlan::Full {
                dirty_tikz_hashes,
                reason: "root document structure modified".to_string(),
            };
        }

        if self.snapshot.bib_hash != prev.bib_hash {
            return BuildPlan::Full {
                dirty_tikz_hashes,
                reason: "bibliography modified".to_string(),
            };
        }

        if self.snapshot.chapter_hashes.len() != prev.chapter_hashes.len()
            || !self
                .snapshot
                .chapter_hashes
                .keys()
                .all(|k| prev.chapter_hashes.contains_key(k))
        {
            return BuildPlan::Full {
                dirty_tikz_hashes,
                reason: "chapter list changed".to_string(),
            };
        }

        let changed_chapters: Vec<&String> = self
            .snapshot
            .chapter_hashes
            .iter()
            .filter_map(|(id, hash)| (prev.chapter_hashes.get(id) != Some(hash)).then_some(id))
            .collect();

        match changed_chapters.as_slice() {
            [] if self.snapshot.file_hashes == prev.file_hashes && dirty_tikz_hashes.is_empty() => {
                BuildPlan::NoOp
            }
            [single] => BuildPlan::ChapterFast {
                chapter_id: (*single).clone(),
                dirty_tikz_hashes,
            },
            [] => BuildPlan::Full {
                dirty_tikz_hashes,
                reason: "auxiliary project file changed".to_string(),
            },
            _ => BuildPlan::Full {
                dirty_tikz_hashes,
                reason: format!(
                    "{} chapters modified simultaneously",
                    changed_chapters.len()
                ),
            },
        }
    }

    /// Returns missing citation keys referenced in TeX but absent from `.bib`.
    #[must_use]
    pub fn missing_citations(&self) -> Vec<String> {
        let cited: Vec<&str> = self.citations.iter().map(String::as_str).collect();
        self.bib.find_missing_citations(&cited)
    }

    /// Returns unused bibliography keys present in `.bib` but never cited.
    #[must_use]
    pub fn unused_citations(&self) -> Vec<String> {
        let cited: Vec<&str> = self.citations.iter().map(String::as_str).collect();
        self.bib.find_unused_keys(&cited)
    }

    /// Returns sorted list of all project-relative `.tex` and `.bib` files.
    #[must_use]
    pub fn all_files(&self) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = self
            .files
            .keys()
            .chain(self.bib_files.keys())
            .cloned()
            .collect();
        all.sort();
        all
    }
}

fn discover_root_file(
    root_dir: &Path,
    overrides: &BTreeMap<PathBuf, String>,
) -> Result<PathBuf, GraphError> {
    let preferred = PathBuf::from("main.tex");
    if overrides.contains_key(&preferred) || root_dir.join(&preferred).is_file() {
        return Ok(preferred);
    }

    let entries = fs::read_dir(root_dir).map_err(|source| GraphError::Io {
        path: root_dir.to_path_buf(),
        source,
    })?;
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("tex")
            && let Some(name) = path.file_name()
        {
            candidates.push(PathBuf::from(name));
        }
    }
    candidates.sort();

    for cand in candidates {
        let content = read_with_override(root_dir, &cand, &normalize_override_map(overrides))?;
        if parse_latex(&content).is_root_document() {
            return Ok(cand);
        }
    }
    Err(GraphError::RootNotFound(root_dir.to_path_buf()))
}

#[allow(clippy::too_many_arguments)]
fn visit_tex(
    root_dir: &Path,
    rel_path: &Path,
    overrides: &BTreeMap<PathBuf, String>,
    visiting: &mut BTreeSet<PathBuf>,
    files: &mut BTreeMap<PathBuf, FileNode>,
    bib_files: &mut BTreeMap<PathBuf, String>,
    bib: &mut BibDatabase,
    outline: &mut Vec<OutlineNode>,
    labels: &mut BTreeMap<String, (PathBuf, u32)>,
    citations: &mut BTreeSet<String>,
    cycles: &mut Vec<String>,
) -> Result<(), GraphError> {
    let norm = normalize_rel(rel_path);
    if files.contains_key(&norm) {
        return Ok(());
    }
    if !visiting.insert(norm.clone()) {
        cycles.push(format!(
            "Detected cyclic include involving `{}`",
            norm.display()
        ));
        return Ok(());
    }

    let content = read_with_override(root_dir, &norm, overrides)?;
    let hash = ContentHash::of_str(&content);
    let ast = parse_latex(&content);

    for heading in &ast.headings {
        outline.push(OutlineNode {
            level: heading.level,
            title: heading.title.clone(),
            file: norm.clone(),
            line: heading.span.line,
        });
    }
    for label in &ast.labels {
        labels
            .entry(label.key.clone())
            .or_insert_with(|| (norm.clone(), label.span.line));
    }
    for cite in &ast.citations {
        for key in &cite.keys {
            citations.insert(key.clone());
        }
    }

    let mut children = Vec::new();
    let parent_dir = norm.parent().unwrap_or_else(|| Path::new(""));
    for dir in &ast.includes {
        match dir.kind {
            IncludeKind::Input | IncludeKind::Include | IncludeKind::Subfile => {
                for target in &dir.targets {
                    if let Some(resolved) =
                        resolve_tex_target(root_dir, parent_dir, target, overrides)
                    {
                        children.push(resolved.clone());
                        if visiting.contains(&resolved) {
                            cycles.push(format!(
                                "Cyclic include: `{}` -> `{}`",
                                norm.display(),
                                resolved.display()
                            ));
                        } else if !files.contains_key(&resolved) {
                            // Insert placeholder later? Defer recursively after recording node?
                            // Record node after child traversal? No, track in `visiting`!
                            visit_tex(
                                root_dir, &resolved, overrides, visiting, files, bib_files, bib,
                                outline, labels, citations, cycles,
                            )?;
                        }
                    }
                }
            }
            IncludeKind::Bibliography | IncludeKind::AddBibResource => {
                for target in &dir.targets {
                    if let Some(resolved) =
                        resolve_bib_target(root_dir, parent_dir, target, overrides)
                        && !bib_files.contains_key(&resolved)
                    {
                        let bib_src = read_with_override(root_dir, &resolved, overrides)?;
                        bib.merge(parse_bib(&bib_src));
                        bib_files.insert(resolved, bib_src);
                    }
                }
            }
            IncludeKind::IncludeOnly | IncludeKind::Graphics => {}
        }
    }

    visiting.remove(&norm);
    files.insert(
        norm.clone(),
        FileNode {
            rel_path: norm,
            content,
            hash,
            ast,
            children,
        },
    );
    Ok(())
}

fn build_chapters(
    root_ast: &ParsedDocument,
    files: &BTreeMap<PathBuf, FileNode>,
) -> Vec<ChapterUnit> {
    let mut chapters = Vec::new();
    for dir in &root_ast.includes {
        if !matches!(dir.kind, IncludeKind::Include | IncludeKind::Input) {
            continue;
        }
        for target in &dir.targets {
            let candidate_no_ext = normalize_rel(Path::new(target));
            let candidate_tex = if candidate_no_ext.extension().is_none() {
                candidate_no_ext.with_extension("tex")
            } else {
                candidate_no_ext.clone()
            };
            if let Some(node) = files.get(&candidate_tex) {
                let title = node
                    .ast
                    .headings
                    .first()
                    .map_or_else(|| target.clone(), |h| h.title.clone());
                let content_hash = hash_subtree(&candidate_tex, files, &mut BTreeSet::new());
                chapters.push(ChapterUnit {
                    id: target.trim_end_matches(".tex").to_string(),
                    rel_path: candidate_tex,
                    title,
                    is_include: dir.kind == IncludeKind::Include,
                    content_hash,
                });
            }
        }
    }
    chapters
}

fn hash_subtree(
    path: &Path,
    files: &BTreeMap<PathBuf, FileNode>,
    seen: &mut BTreeSet<PathBuf>,
) -> ContentHash {
    let norm = normalize_rel(path);
    if !seen.insert(norm.clone()) {
        return ContentHash::of_str("cycle");
    }
    let Some(node) = files.get(&norm) else {
        return ContentHash::of_str("");
    };
    let mut parts: Vec<String> = vec![node.hash.to_string()];
    for child in &node.children {
        parts.push(hash_subtree(child, files, seen).to_string());
    }
    let refs: Vec<&[u8]> = parts.iter().map(String::as_bytes).collect();
    ContentHash::of_parts(&refs)
}

fn collect_tikz_hashes(
    files: &BTreeMap<PathBuf, FileNode>,
    tikz_preamble: &[String],
) -> BTreeSet<ContentHash> {
    let preamble_joined = tikz_preamble.join("\n");
    let mut hashes = BTreeSet::new();
    for node in files.values() {
        for block in &node.ast.tikz_blocks {
            if !block.has_remember_picture {
                hashes.insert(ContentHash::of_parts(&[
                    preamble_joined.as_bytes(),
                    block.raw_source.as_bytes(),
                ]));
            }
        }
    }
    hashes
}

fn resolve_tex_target(
    root_dir: &Path,
    parent_dir: &Path,
    target: &str,
    overrides: &BTreeMap<PathBuf, String>,
) -> Option<PathBuf> {
    let raw = PathBuf::from(target.trim());
    let with_ext = if raw.extension().is_none() {
        raw.with_extension("tex")
    } else {
        raw
    };
    [
        normalize_rel(&with_ext),
        normalize_rel(&parent_dir.join(&with_ext)),
    ]
    .into_iter()
    .find(|candidate| overrides.contains_key(candidate) || root_dir.join(candidate).is_file())
}

fn resolve_bib_target(
    root_dir: &Path,
    parent_dir: &Path,
    target: &str,
    overrides: &BTreeMap<PathBuf, String>,
) -> Option<PathBuf> {
    let raw = PathBuf::from(target.trim());
    let with_ext = if raw.extension().is_none() {
        raw.with_extension("bib")
    } else {
        raw
    };
    [
        normalize_rel(&with_ext),
        normalize_rel(&parent_dir.join(&with_ext)),
    ]
    .into_iter()
    .find(|candidate| overrides.contains_key(candidate) || root_dir.join(candidate).is_file())
}

fn read_with_override(
    root_dir: &Path,
    rel_path: &Path,
    overrides: &BTreeMap<PathBuf, String>,
) -> Result<String, GraphError> {
    let norm = normalize_rel(rel_path);
    if let Some(buf) = overrides.get(&norm) {
        return Ok(buf.clone());
    }
    let full = root_dir.join(&norm);
    fs::read_to_string(&full).map_err(|source| GraphError::Io { path: full, source })
}

fn normalize_override_map(overrides: &BTreeMap<PathBuf, String>) -> BTreeMap<PathBuf, String> {
    overrides
        .iter()
        .map(|(k, v)| (normalize_rel(k), v.clone()))
        .collect()
}

/// Normalizes a relative path by removing `.` segments and resolving `..` safely.
#[must_use]
pub fn normalize_rel(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("thesis-vi")
    }

    #[test]
    fn scans_thesis_vi_and_plans_incremental_builds() {
        let root = fixture_root();
        let empty = BTreeMap::new();
        let graph = ProjectGraph::scan(&root, &empty);
        assert!(graph.is_ok(), "scan failed: {graph:?}");
        let Ok(graph) = graph else { return };

        assert_eq!(graph.chapters.len(), 4);
        assert_eq!(graph.bib.entries.len(), 8);
        assert_eq!(graph.cycles, [] as [String; 0]);
        assert_eq!(graph.missing_citations(), [] as [String; 0]);
        assert_eq!(graph.unused_citations(), vec!["unused2022sample"]);
        // ch01 has remember_picture (excluded), ch03 has 1 diagram, ch04 has 1 pgfplots chart.
        assert_eq!(graph.tikz_hashes.len(), 2);

        // NoOp when unchanged
        assert_eq!(
            graph.plan_build(Some(&graph.snapshot), false),
            BuildPlan::NoOp
        );

        // Single chapter edit -> ChapterFast
        let ch4_path = PathBuf::from("chapters/ch04_thuc_nghiem.tex");
        let mut overrides = BTreeMap::new();
        let orig = fs::read_to_string(root.join(&ch4_path)).unwrap_or_default();
        overrides.insert(ch4_path, format!("{orig}\n% minor text edit\n"));
        let updated = ProjectGraph::scan(&root, &overrides);
        assert!(updated.is_ok());
        if let Ok(updated) = updated {
            let plan = updated.plan_build(Some(&graph.snapshot), false);
            assert!(matches!(
                plan,
                BuildPlan::ChapterFast { ref chapter_id, ref dirty_tikz_hashes }
                if chapter_id == "chapters/ch04_thuc_nghiem" && dirty_tikz_hashes.is_empty()
            ));
        }

        // Preamble edit -> Full
        let mut main_ov = BTreeMap::new();
        let orig_main = fs::read_to_string(root.join("main.tex")).unwrap_or_default();
        main_ov.insert(
            PathBuf::from("main.tex"),
            orig_main.replace(
                "\\usepackage{booktabs}",
                "\\usepackage{booktabs}\n\\usepackage{microtype}",
            ),
        );
        let updated_main = ProjectGraph::scan(&root, &main_ov);
        assert!(updated_main.is_ok());
        if let Ok(updated_main) = updated_main {
            let plan = updated_main.plan_build(Some(&graph.snapshot), false);
            assert!(matches!(plan, BuildPlan::Full { .. }));
        }
    }

    #[test]
    fn detects_include_cycle_without_looping() {
        let dir = std::env::temp_dir().join(format!("lrc_cycle_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(
            dir.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{a}\n\\end{document}\n",
        );
        let _ = fs::write(dir.join("a.tex"), "\\input{b}\n");
        let _ = fs::write(dir.join("b.tex"), "\\input{a}\n");

        let graph = ProjectGraph::scan(&dir, &BTreeMap::new());
        assert!(graph.is_ok());
        if let Ok(graph) = graph {
            assert_ne!(graph.cycles, [] as [String; 0]);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_non_main_root_subfiles_addbibresource_and_errors_on_empty_dir() {
        let dir = std::env::temp_dir().join(format!("lrc_root_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);

        assert!(matches!(
            ProjectGraph::scan(&dir, &BTreeMap::new()),
            Err(GraphError::RootNotFound(_))
        ));

        let _ = fs::write(
            dir.join("thesis.tex"),
            "\\documentclass{report}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\subfile{part1}\n\\end{document}\n",
        );
        let _ = fs::write(dir.join("part1.tex"), "\\chapter{Phần 1}\n\\cite{k1}\n");
        let _ = fs::write(
            dir.join("refs.bib"),
            "@article{k1, author={A}, title={T}, year={2026}}\n",
        );

        let graph = ProjectGraph::scan(&dir, &BTreeMap::new());
        assert!(graph.is_ok());
        if let Ok(graph) = graph {
            assert_eq!(graph.root_file, PathBuf::from("thesis.tex"));
            assert_eq!(graph.bib.entries.len(), 1);
            assert_eq!(graph.missing_citations(), [] as [String; 0]);
            assert_eq!(
                normalize_rel(Path::new("a/./b/../c.tex")),
                PathBuf::from("a/c.tex")
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plans_dirty_tikz_bib_multichapter_and_force_full() {
        let root = fixture_root();
        let base = ProjectGraph::scan(&root, &BTreeMap::new());
        assert!(base.is_ok());
        let Ok(base) = base else { return };

        assert!(matches!(
            base.plan_build(Some(&base.snapshot), true),
            BuildPlan::Full { .. }
        ));

        // Modify TikZ inside ch03 -> ChapterFast with dirty_tikz_hashes
        let ch3 = PathBuf::from("chapters/ch03_phuong_phap.tex");
        let ch3_orig = fs::read_to_string(root.join(&ch3)).unwrap_or_default();
        let mut ov = BTreeMap::new();
        ov.insert(ch3, ch3_orig.replace("Incremental AST", "Fast AST v2"));
        let g_tikz = ProjectGraph::scan(&root, &ov);
        assert!(g_tikz.is_ok());
        if let Ok(g_tikz) = g_tikz {
            let plan = g_tikz.plan_build(Some(&base.snapshot), false);
            assert!(matches!(
                plan,
                BuildPlan::ChapterFast { ref dirty_tikz_hashes, .. }
                if !dirty_tikz_hashes.is_empty()
            ));
        }

        // Modify two chapters -> Full
        let ch1 = PathBuf::from("chapters/ch01_gioi_thieu.tex");
        let ch2 = PathBuf::from("chapters/ch02_co_so_ly_thuyet.tex");
        let mut multi = BTreeMap::new();
        multi.insert(
            ch1.clone(),
            format!(
                "{}\nEdit 1\n",
                fs::read_to_string(root.join(&ch1)).unwrap_or_default()
            ),
        );
        multi.insert(
            ch2.clone(),
            format!(
                "{}\nEdit 2\n",
                fs::read_to_string(root.join(&ch2)).unwrap_or_default()
            ),
        );
        let g_multi = ProjectGraph::scan(&root, &multi);
        assert!(g_multi.is_ok());
        if let Ok(g_multi) = g_multi {
            assert!(matches!(
                g_multi.plan_build(Some(&base.snapshot), false),
                BuildPlan::Full { ref reason, .. } if reason.contains("2 chapters")
            ));
        }

        // Modify bibliography -> Full
        let mut bib_ov = BTreeMap::new();
        bib_ov.insert(
            PathBuf::from("references.bib"),
            format!(
                "{}\n@misc{{new2026, title={{New}}}}\n",
                fs::read_to_string(root.join("references.bib")).unwrap_or_default()
            ),
        );
        let g_bib = ProjectGraph::scan(&root, &bib_ov);
        assert!(g_bib.is_ok());
        if let Ok(g_bib) = g_bib {
            assert!(matches!(
                g_bib.plan_build(Some(&base.snapshot), false),
                BuildPlan::Full { ref reason, .. } if reason.contains("bibliography")
            ));
        }
    }
}
