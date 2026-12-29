#![forbid(unsafe_code)]
//! Bidirectional `SyncTeX` v1 index supporting chapter-sliced PDF page remapping.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Rectangle in PDF page points (origin top-left for UI overlays).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRect {
    /// 1-indexed page number in the master PDF.
    pub page: u32,
    /// Horizontal offset from left edge in PDF points.
    pub x_pt: f64,
    /// Vertical offset from top edge in PDF points.
    pub y_pt: f64,
    /// Width in PDF points.
    pub width_pt: f64,
    /// Height in PDF points.
    pub height_pt: f64,
}

/// Source code location returned by inverse search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// Project-relative source file path.
    pub file: PathBuf,
    /// 1-indexed line number.
    pub line: u32,
    /// 1-indexed column number.
    pub column: u32,
}

/// Maps local page numbers from a chapter-sliced compile into master PDF pages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChapterPageMap {
    /// Mapping: `chapter_local_page (1-indexed) -> master_page (1-indexed)`.
    pub local_to_master: BTreeMap<u32, u32>,
}

impl ChapterPageMap {
    /// Creates a contiguous range mapping starting at `master_start_page`.
    #[must_use]
    pub fn contiguous(master_start_page: u32, page_count: u32) -> Self {
        let mut local_to_master = BTreeMap::new();
        for offset in 0..page_count {
            local_to_master.insert(offset + 1, master_start_page + offset);
        }
        Self { local_to_master }
    }

    /// Translates a slice-local page number to its master PDF page number.
    #[must_use]
    pub fn to_master(&self, local_page: u32) -> u32 {
        self.local_to_master
            .get(&local_page)
            .copied()
            .unwrap_or(local_page)
    }

    /// Translates a master PDF page number back to the slice-local page number.
    #[must_use]
    pub fn to_local(&self, master_page: u32) -> Option<u32> {
        self.local_to_master
            .iter()
            .find_map(|(&local, &master)| (master == master_page).then_some(local))
    }
}

#[derive(Debug, Clone)]
struct SyncRecord {
    input_id: u32,
    line: u32,
    column: u32,
    rect: PdfRect,
}

/// Parsed bidirectional `SyncTeX` index.
#[derive(Debug, Clone, Default)]
pub struct SyncTexIndex {
    inputs: BTreeMap<u32, PathBuf>,
    records: Vec<SyncRecord>,
    unit_scale_pt: f64,
}

impl SyncTexIndex {
    /// Parses plain or gzip-compressed (`.synctex.gz`) `SyncTeX` v1 bytes into an index.
    ///
    /// # Errors
    /// Returns an `io::Error` if gzip decompression fails.
    pub fn parse_maybe_gzip(bytes: &[u8]) -> io::Result<Self> {
        let text = decompress_maybe_gzip(bytes)?;
        Ok(Self::parse(&text))
    }

    /// Parses uncompressed `SyncTeX` v1 text into an index.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut inputs = BTreeMap::new();
        let mut records = Vec::new();
        let mut unit: f64 = 1.0;
        let mut magnification: f64 = 1000.0;
        let mut current_page: u32 = 0;

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if let Some(rest) = line.strip_prefix("Input:") {
                if let Some((id_str, path_str)) = rest.split_once(':')
                    && let Ok(id) = id_str.trim().parse::<u32>()
                {
                    let normalized = normalize_path(path_str.trim());
                    inputs.insert(id, normalized);
                }
            } else if let Some(rest) = line.strip_prefix("Unit:") {
                if let Ok(val) = rest.trim().parse::<f64>()
                    && val > 0.0
                {
                    unit = val;
                }
            } else if let Some(rest) = line.strip_prefix("Magnification:") {
                if let Ok(val) = rest.trim().parse::<f64>()
                    && val > 0.0
                {
                    magnification = val;
                }
            } else if let Some(rest) = line.strip_prefix('{') {
                if let Ok(page) = rest.trim().parse::<u32>() {
                    current_page = page;
                }
            } else if line == "}" {
                current_page = 0;
            } else if current_page > 0 {
                let scale = unit * (magnification / 1000.0) / 65_781.76;
                let effective_scale = if scale > 0.000_000_1 { scale } else { 1.0 };
                if let Some(record) = parse_record_line(line, current_page, effective_scale) {
                    records.push(record);
                }
            }
        }

        let unit_scale_pt = unit * (magnification / 1000.0) / 65_781.76;
        Self {
            inputs,
            records,
            unit_scale_pt,
        }
    }

    /// Creates a new [`SyncTexIndex`] from explicit records (already in PDF points).
    #[must_use]
    pub fn from_records(items: Vec<(PathBuf, u32, u32, PdfRect)>) -> Self {
        let mut path_ids: BTreeMap<PathBuf, u32> = BTreeMap::new();
        let mut inputs = BTreeMap::new();
        let mut records = Vec::with_capacity(items.len());
        let mut next_id: u32 = 1;

        for (path, line, column, rect) in items {
            let norm = normalize_path(&path.to_string_lossy());
            let input_id = *path_ids.entry(norm.clone()).or_insert_with(|| {
                let id = next_id;
                next_id += 1;
                inputs.insert(id, norm);
                id
            });
            records.push(SyncRecord {
                input_id,
                line,
                column,
                rect,
            });
        }

        Self {
            inputs,
            records,
            unit_scale_pt: 1.0,
        }
    }

    /// Replaces records belonging to pages in `page_map` with remapped records from `slice`.
    pub fn merge_chapter_slice(&mut self, slice: &Self, page_map: &ChapterPageMap) {
        let target_pages: Vec<u32> = page_map.local_to_master.values().copied().collect();
        self.records
            .retain(|r| !target_pages.contains(&r.rect.page));

        let mut next_id = self.inputs.keys().max().copied().unwrap_or(0) + 1;
        let mut id_remap = BTreeMap::new();
        for (&slice_id, path) in &slice.inputs {
            if let Some((&existing_id, _)) = self.inputs.iter().find(|(_, p)| *p == path) {
                id_remap.insert(slice_id, existing_id);
            } else {
                self.inputs.insert(next_id, path.clone());
                id_remap.insert(slice_id, next_id);
                next_id += 1;
            }
        }

        for rec in &slice.records {
            if let Some(&new_id) = id_remap.get(&rec.input_id) {
                let mut rect = rec.rect;
                rect.page = page_map.to_master(rect.page);
                self.records.push(SyncRecord {
                    input_id: new_id,
                    line: rec.line,
                    column: rec.column,
                    rect,
                });
            }
        }
    }

    /// Replaces the contiguous page range `start_page..start_page + old_page_count`
    /// with `slice` (remapped starting at `start_page`) and shifts all subsequent
    /// pages by `new_page_count - old_page_count`.
    pub fn replace_page_range(
        &mut self,
        start_page: u32,
        old_page_count: u32,
        slice: &Self,
        new_page_count: u32,
    ) {
        let old_end = start_page.saturating_add(old_page_count);
        let delta = i64::from(new_page_count) - i64::from(old_page_count);

        self.records.retain_mut(|r| {
            if r.rect.page >= start_page && r.rect.page < old_end {
                false
            } else {
                if r.rect.page >= old_end {
                    let shifted = (i64::from(r.rect.page) + delta).max(1);
                    r.rect.page = u32::try_from(shifted).unwrap_or(u32::MAX);
                }
                true
            }
        });

        let page_map = ChapterPageMap::contiguous(start_page, new_page_count);
        self.merge_chapter_slice(slice, &page_map);
    }

    /// Returns the number of indexed `SyncTeX` records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns true if the index contains no records.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Returns the highest 1-indexed page number present in the index, or `0` if empty.
    #[must_use]
    pub fn max_page(&self) -> u32 {
        self.records.iter().map(|r| r.rect.page).max().unwrap_or(0)
    }

    /// Returns the 0-indexed half-open page range covering all records belonging to `file`.
    #[must_use]
    pub fn page_range_for_file(&self, file: &Path) -> Option<std::ops::Range<usize>> {
        let target = normalize_path(&file.to_string_lossy());
        let matching_ids: Vec<u32> = self
            .inputs
            .iter()
            .filter_map(|(&id, p)| (paths_match(p, &target)).then_some(id))
            .collect();
        if matching_ids.is_empty() {
            return None;
        }

        let mut min_page = u32::MAX;
        let mut max_page = 0_u32;
        for rec in &self.records {
            if matching_ids.contains(&rec.input_id) {
                min_page = min_page.min(rec.rect.page);
                max_page = max_page.max(rec.rect.page);
            }
        }
        if max_page == 0 || min_page == 0 || min_page > max_page {
            return None;
        }
        let start = usize::try_from(min_page - 1).ok()?;
        let end = usize::try_from(max_page).ok()?;
        Some(start..end)
    }

    /// Serializes this index as valid `SyncTeX` v1 text (in scaled points).
    #[must_use]
    pub fn to_synctex_text(&self) -> String {
        let mut out = String::from("SyncTeX Version:1\n");
        for (id, path) in &self.inputs {
            let _ = writeln!(out, "Input:{id}:{}", path.display());
        }
        out.push_str("Unit:1\nMagnification:1000\nContent:\n");

        let mut by_page: BTreeMap<u32, Vec<&SyncRecord>> = BTreeMap::new();
        for rec in &self.records {
            by_page.entry(rec.rect.page).or_default().push(rec);
        }

        for (page, recs) in by_page {
            let _ = writeln!(out, "{{{page}");
            for rec in recs {
                let x = pt_to_sp(rec.rect.x_pt);
                let y = pt_to_sp(rec.rect.y_pt);
                let w = pt_to_sp(rec.rect.width_pt);
                let h = pt_to_sp(rec.rect.height_pt);
                let _ = writeln!(out, "h{},{}:{x},{y}:{w},{h},0", rec.input_id, rec.line);
            }
            out.push_str("}\n");
        }
        let _ = self.unit_scale_pt;
        out
    }

    /// Performs forward search from `(file, line)` to matching PDF rectangles.
    #[must_use]
    pub fn forward_search(&self, file: &Path, line: u32) -> Vec<PdfRect> {
        let target = normalize_path(&file.to_string_lossy());
        let matching_ids: Vec<u32> = self
            .inputs
            .iter()
            .filter_map(|(&id, p)| (paths_match(p, &target)).then_some(id))
            .collect();
        if matching_ids.is_empty() {
            return Vec::new();
        }

        let exact: Vec<PdfRect> = self
            .records
            .iter()
            .filter(|r| matching_ids.contains(&r.input_id) && r.line == line)
            .map(|r| r.rect)
            .collect();
        if !exact.is_empty() {
            return exact;
        }

        self.records
            .iter()
            .filter(|r| matching_ids.contains(&r.input_id))
            .min_by_key(|r| r.line.abs_diff(line))
            .map(|r| vec![r.rect])
            .unwrap_or_default()
    }

    /// Performs inverse search from `(page, x_pt, y_pt)` to the nearest source location.
    #[must_use]
    pub fn inverse_search(&self, page: u32, x_pt: f64, y_pt: f64) -> Option<SourceLocation> {
        let best = self
            .records
            .iter()
            .filter(|r| r.rect.page == page)
            .min_by(|a, b| {
                let da = rect_distance(a.rect, x_pt, y_pt);
                let db = rect_distance(b.rect, x_pt, y_pt);
                da.total_cmp(&db)
            })?;
        let file = self.inputs.get(&best.input_id)?.clone();
        Some(SourceLocation {
            file,
            line: best.line,
            column: best.column.max(1),
        })
    }
}

fn parse_record_line(line: &str, page: u32, scale: f64) -> Option<SyncRecord> {
    let first = line.as_bytes().first().copied()?;
    if !matches!(first, b'h' | b'v' | b'k' | b'g' | b'x' | b'(' | b'[') {
        return None;
    }
    let body = &line[1..];
    let mut sections = body.split(':');
    let src_part = sections.next()?;
    let pos_part = sections.next()?;
    let size_part = sections.next().unwrap_or("0,0,0");

    let (input_str, line_str) = src_part.split_once(',')?;
    let input_id = input_str.trim().parse::<u32>().ok()?;
    let line_num = line_str.split(',').next()?.trim().parse::<u32>().ok()?;

    let (x_str, y_str) = pos_part.split_once(',')?;
    let x_pt = x_str.trim().parse::<f64>().ok()? * scale;
    let y_pt = y_str.trim().parse::<f64>().ok()? * scale;

    let mut dims = size_part.split(',');
    let width_pt = dims
        .next()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(100.0 / scale)
        * scale;
    let height_pt = dims
        .next()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(14.0 / scale)
        * scale;

    Some(SyncRecord {
        input_id,
        line: line_num,
        column: 1,
        rect: PdfRect {
            page,
            x_pt,
            y_pt,
            width_pt: width_pt.max(8.0),
            height_pt: height_pt.max(8.0),
        },
    })
}

fn rect_distance(r: PdfRect, x: f64, y: f64) -> f64 {
    let dx = if x < r.x_pt {
        r.x_pt - x
    } else if x > r.x_pt + r.width_pt {
        x - (r.x_pt + r.width_pt)
    } else {
        0.0
    };
    let dy = if y < r.y_pt {
        r.y_pt - y
    } else if y > r.y_pt + r.height_pt {
        y - (r.y_pt + r.height_pt)
    } else {
        0.0
    };
    (dx * dx + dy * dy).sqrt()
}

fn pt_to_sp(pt: f64) -> i64 {
    let scaled = (pt * 65_781.76).round();
    #[allow(clippy::cast_possible_truncation)]
    let out = scaled as i64;
    out
}

fn normalize_path(raw: &str) -> PathBuf {
    let replaced = raw.replace('\\', "/");
    let stripped = replaced.strip_prefix("./").unwrap_or(&replaced);
    PathBuf::from(stripped)
}

fn paths_match(a: &Path, b: &Path) -> bool {
    a == b || a.ends_with(b) || b.ends_with(a)
}

/// Decompresses gzip-encoded `SyncTeX` bytes (`.synctex.gz`) using the system `gzip -dc`
/// command, or returns plain UTF-8 bytes directly when no gzip header is present.
///
/// # Errors
/// Returns an `io::Error` if `gzip` cannot be launched or rejects corrupt input.
pub fn decompress_maybe_gzip(bytes: &[u8]) -> io::Result<String> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }

    let mut child = Command::new("gzip")
        .arg("-dc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(bytes);
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("gzip decompression failed: {}", stderr.trim()),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gzip_bytes(input: &[u8]) -> Option<Vec<u8>> {
        let mut child = Command::new("gzip")
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input).ok()?;
        }
        let out = child.wait_with_output().ok()?;
        out.status.success().then_some(out.stdout)
    }

    #[test]
    fn decompresses_synctex_gz_passthrough_and_rejects_corrupt() {
        let sample = "\
SyncTeX Version:1
Input:1:chapters/ch01.tex
Unit:1
Magnification:1000
Content:
{1
h1,7:4736286,7893811:26312704,1052508,0
}
";
        let plain = SyncTexIndex::parse_maybe_gzip(sample.as_bytes());
        assert!(plain.is_ok());
        if let Ok(idx) = plain {
            assert_eq!(idx.len(), 1);
        }

        let compressed = gzip_bytes(sample.as_bytes());
        assert!(compressed.is_some());
        if let Some(gz) = compressed {
            assert!(gz.starts_with(&[0x1f, 0x8b]));
            let parsed = SyncTexIndex::parse_maybe_gzip(&gz);
            assert!(parsed.is_ok());
            if let Ok(idx) = parsed {
                let fwd = idx.forward_search(Path::new("chapters/ch01.tex"), 7);
                assert_eq!(fwd.len(), 1);
                assert_eq!(fwd[0].page, 1);
                let inv = idx.inverse_search(1, fwd[0].x_pt + 5.0, fwd[0].y_pt + 2.0);
                assert_eq!(inv.map(|loc| loc.line), Some(7));
            }
        }

        assert!(SyncTexIndex::parse_maybe_gzip(&[0x1f, 0x8b, 0x00, 0xff]).is_err());
    }

    #[test]
    fn roundtrip_forward_inverse_and_chapter_remap() {
        let mut master = SyncTexIndex::from_records(vec![
            (
                PathBuf::from("chapters/ch01.tex"),
                5,
                1,
                PdfRect {
                    page: 1,
                    x_pt: 72.0,
                    y_pt: 120.0,
                    width_pt: 450.0,
                    height_pt: 18.0,
                },
            ),
            (
                PathBuf::from("chapters/ch04.tex"),
                12,
                1,
                PdfRect {
                    page: 4,
                    x_pt: 72.0,
                    y_pt: 200.0,
                    width_pt: 450.0,
                    height_pt: 18.0,
                },
            ),
        ]);

        let text = master.to_synctex_text();
        let parsed = SyncTexIndex::parse(&text);
        let fwd = parsed.forward_search(Path::new("chapters/ch04.tex"), 12);
        assert_eq!(fwd.len(), 1);
        assert_eq!(fwd[0].page, 4);

        let inv = parsed.inverse_search(4, 100.0, 205.0);
        assert_eq!(
            inv,
            Some(SourceLocation {
                file: PathBuf::from("chapters/ch04.tex"),
                line: 12,
                column: 1,
            })
        );

        let slice = SyncTexIndex::from_records(vec![(
            PathBuf::from("chapters/ch04.tex"),
            20,
            1,
            PdfRect {
                page: 1,
                x_pt: 72.0,
                y_pt: 260.0,
                width_pt: 420.0,
                height_pt: 20.0,
            },
        )]);
        master.merge_chapter_slice(&slice, &ChapterPageMap::contiguous(4, 1));
        let inv2 = master.inverse_search(4, 90.0, 265.0);
        assert_eq!(inv2.map(|l| l.line), Some(20));
    }

    #[test]
    fn supports_unit_scaling_nearest_fallback_paths_and_page_map() {
        let map = ChapterPageMap::contiguous(10, 3);
        assert_eq!(map.to_master(1), 10);
        assert_eq!(map.to_master(3), 12);
        assert_eq!(map.to_local(11), Some(2));
        assert_eq!(map.to_local(9), None);

        let empty = SyncTexIndex::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.forward_search(Path::new("a.tex"), 1), []);
        assert_eq!(empty.inverse_search(1, 0.0, 0.0), None);

        let raw = "\
SyncTeX Version:1
Input:1:./chapters\\ch02.tex
Unit:2
Magnification:500
Content:
{2
h1,10:6578176,13156352:13156352,986726,0
h1,18:6578176,19734528:13156352,986726,0
}
";
        let idx = SyncTexIndex::parse(raw);
        assert_eq!(idx.len(), 2);
        // Unit=2 * Mag=500/1000 => net factor 1.0x sp->pt.
        let near = idx.forward_search(Path::new("chapters/ch02.tex"), 16);
        assert_eq!(near.len(), 1);
        assert!((near[0].y_pt - 300.0).abs() < 0.01);
        assert_eq!(
            idx.inverse_search(2, 120.0, 202.0).map(|l| l.line),
            Some(10)
        );
    }

    #[test]
    fn merging_middle_chapter_preserves_surrounding_pages() {
        let mk = |file: &str, line: u32, page: u32, y: f64| {
            (
                PathBuf::from(file),
                line,
                1,
                PdfRect {
                    page,
                    x_pt: 56.0,
                    y_pt: y,
                    width_pt: 400.0,
                    height_pt: 16.0,
                },
            )
        };
        let mut master = SyncTexIndex::from_records(vec![
            mk("ch01.tex", 1, 1, 72.0),
            mk("ch02.tex", 1, 2, 72.0),
            mk("ch03.tex", 1, 3, 72.0),
        ]);
        let slice = SyncTexIndex::from_records(vec![mk("ch02.tex", 99, 1, 150.0)]);
        master.merge_chapter_slice(&slice, &ChapterPageMap::contiguous(2, 1));

        assert_eq!(
            master.inverse_search(1, 60.0, 75.0).map(|l| l.file),
            Some(PathBuf::from("ch01.tex"))
        );
        assert_eq!(
            master.inverse_search(2, 60.0, 155.0).map(|l| l.line),
            Some(99)
        );
        assert_eq!(
            master.inverse_search(3, 60.0, 75.0).map(|l| l.file),
            Some(PathBuf::from("ch03.tex"))
        );
    }

    #[test]
    fn reports_max_page_and_page_ranges_per_file() {
        let empty = SyncTexIndex::default();
        assert_eq!(empty.max_page(), 0);
        assert_eq!(empty.page_range_for_file(Path::new("ch01.tex")), None);

        let mk = |file: &str, line: u32, page: u32| {
            (
                PathBuf::from(file),
                line,
                1,
                PdfRect {
                    page,
                    x_pt: 56.0,
                    y_pt: 72.0,
                    width_pt: 400.0,
                    height_pt: 16.0,
                },
            )
        };
        let idx = SyncTexIndex::from_records(vec![
            mk("chapters/ch01.tex", 1, 1),
            mk("chapters/ch02.tex", 1, 2),
            mk("chapters/ch02.tex", 20, 4),
            mk("chapters/ch03.tex", 1, 5),
        ]);
        assert_eq!(idx.max_page(), 5);
        assert_eq!(
            idx.page_range_for_file(Path::new("chapters/ch01.tex")),
            Some(0..1)
        );
        assert_eq!(
            idx.page_range_for_file(Path::new("chapters/ch02.tex")),
            Some(1..4)
        );
        assert_eq!(
            idx.page_range_for_file(Path::new("chapters/ch03.tex")),
            Some(4..5)
        );
        assert_eq!(
            idx.page_range_for_file(Path::new("chapters/missing.tex")),
            None
        );
    }
}
