//! Minimal pure-Rust PDF 1.4 generator and page-range stitcher.

use std::fmt::Write as _;
use std::ops::Range;

/// Visual line rendered inside a generated PDF page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfLine {
    /// Text string (UTF-8; non-ASCII safely transliterated for built-in Type1 Helvetica).
    pub text: String,
    /// Font size in PDF points.
    pub size_pt: u16,
    /// Horizontal position in points from left edge.
    pub x_pt: u32,
    /// Vertical position in points from bottom edge.
    pub y_pt: u32,
    /// Bold styling flag.
    pub bold: bool,
}

/// Abstract page content for building and stitching valid A4 PDF 1.4 files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfPageSpec {
    /// 1-indexed page number.
    pub page_number: u32,
    /// Running header text.
    pub header: String,
    /// Lines placed on the page.
    pub lines: Vec<PdfLine>,
}

/// Builds a standards-compliant A4 (`595 x 842 pt`) PDF 1.4 document with valid xref offsets.
#[must_use]
pub fn build_pdf_document(pages: &[PdfPageSpec]) -> Vec<u8> {
    let page_count = pages.len().max(1);
    let mut out = Vec::with_capacity(page_count * 1024 + 512);
    out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");

    let mut offsets = vec![0usize];

    // Object 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Object 2: Pages (children start at object 5: page obj + content obj pairs)
    offsets.push(out.len());
    let mut kids = String::new();
    for i in 0..page_count {
        let obj_id = 5 + i * 2;
        let _ = write!(kids, "{obj_id} 0 R ");
    }
    let pages_obj =
        format!("2 0 obj\n<< /Type /Pages /Kids [ {kids}] /Count {page_count} >>\nendobj\n");
    out.extend_from_slice(pages_obj.as_bytes());

    // Object 3: Regular Helvetica font
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    // Object 4: Bold Helvetica font
    offsets.push(out.len());
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    let fallback_page = PdfPageSpec {
        page_number: 1,
        header: "latex-rust-compiler (lrc)".to_string(),
        lines: vec![PdfLine {
            text: "Empty document".to_string(),
            size_pt: 11,
            x_pt: 56,
            y_pt: 760,
            bold: false,
        }],
    };

    for i in 0..page_count {
        let page = pages.get(i).unwrap_or(&fallback_page);
        let page_obj_id = 5 + i * 2;
        let content_obj_id = page_obj_id + 1;

        offsets.push(out.len());
        let page_dict = format!(
            "{page_obj_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {content_obj_id} 0 R >>\nendobj\n"
        );
        out.extend_from_slice(page_dict.as_bytes());

        let stream = build_page_stream(page);
        offsets.push(out.len());
        let header = format!(
            "{content_obj_id} 0 obj\n<< /Length {} >>\nstream\n",
            stream.len()
        );
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(stream.as_bytes());
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    let xref_offset = out.len();
    let total_objs = offsets.len();
    out.extend_from_slice(format!("xref\n0 {total_objs}\n").as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets[1..] {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let trailer =
        format!("trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n");
    out.extend_from_slice(trailer.as_bytes());
    out
}

/// Replaces `range` in `master_pages` with `replacement`, renumbers pages sequentially,
/// and returns the stitched page list plus encoded PDF 1.4 bytes.
#[must_use]
pub fn stitch_chapter_pages(
    master_pages: &[PdfPageSpec],
    range: Range<usize>,
    replacement: &[PdfPageSpec],
) -> (Vec<PdfPageSpec>, Vec<u8>) {
    let start = range.start.min(master_pages.len());
    let end = range.end.min(master_pages.len()).max(start);

    let mut merged = Vec::with_capacity(master_pages.len() - (end - start) + replacement.len());
    merged.extend_from_slice(&master_pages[..start]);
    merged.extend_from_slice(replacement);
    merged.extend_from_slice(&master_pages[end..]);

    for (idx, page) in merged.iter_mut().enumerate() {
        let page_num = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        page.page_number = page_num;
    }

    let bytes = build_pdf_document(&merged);
    (merged, bytes)
}

/// Extracts the root `/Count N` page count from a PDF buffer when present.
#[must_use]
pub fn extract_page_count(pdf: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(pdf);
    let marker = "/Count ";
    let mut best: Option<usize> = None;
    let mut rest = text.as_ref();
    while let Some(idx) = rest.find(marker) {
        let after = &rest[idx + marker.len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(count) = digits.parse::<usize>()
            && count > 0
        {
            best = Some(best.map_or(count, |prev| prev.max(count)));
        }
        rest = after;
    }
    best
}

fn build_page_stream(page: &PdfPageSpec) -> String {
    let mut s = String::new();
    // Swiss hairline header rule
    s.push_str("0.886 0.886 0.871 RG 0.75 w 56 802 m 539 802 l S\n");
    // Header label
    let header_escaped = escape_pdf_text(&to_pdf_ascii(&page.header));
    let _ = writeln!(
        s,
        "BT /F1 8 Tf 0.35 0.35 0.35 rg 56 808 Td ({header_escaped}) Tj ET"
    );
    // Page number right-aligned approximation
    let _ = writeln!(
        s,
        "BT /F1 8 Tf 0.1 0.1 0.1 rg 520 808 Td ({}) Tj ET",
        page.page_number
    );
    // Body lines
    for line in &page.lines {
        let font = if line.bold { "/F2" } else { "/F1" };
        let escaped = escape_pdf_text(&to_pdf_ascii(&line.text));
        let _ = writeln!(
            s,
            "BT {font} {} Tf 0.067 0.067 0.067 rg {} {} Td ({escaped}) Tj ET",
            line.size_pt, line.x_pt, line.y_pt
        );
    }
    s
}

fn escape_pdf_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

/// Transliterates common Vietnamese diacritics to clean ASCII for the minimal Type1 Helvetica fallback.
/// Real Unicode/Vietnamese OpenType rendering is handled by `TectonicBackend` (`fontspec` + `HarfBuzz`).
#[must_use]
pub fn to_pdf_ascii(input: &str) -> String {
    input.chars().map(fold_vietnamese_char).collect()
}

fn fold_vietnamese_char(c: char) -> char {
    match c {
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ' | 'ẩ'
        | 'ẫ' | 'ậ' => 'a',
        'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ'
        | 'Ẫ' | 'Ậ' => 'A',
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
        'È' | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' => 'E',
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
        'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' => 'I',
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ' | 'ở'
        | 'ỡ' | 'ợ' => 'o',
        'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở'
        | 'Ỡ' | 'Ợ' => 'O',
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
        'Ù' | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' => 'U',
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
        'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' => 'Y',
        'đ' => 'd',
        'Đ' => 'D',
        '–' | '—' => '-',
        '“' | '”' => '"',
        '‘' | '’' => '\'',
        other if other.is_ascii() => other,
        _ => '?',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_stitches_valid_pdf14() {
        let p1 = PdfPageSpec {
            page_number: 1,
            header: "Chapter 1".to_string(),
            lines: vec![PdfLine {
                text: "Giới thiệu (Intro)".to_string(),
                size_pt: 14,
                x_pt: 56,
                y_pt: 750,
                bold: true,
            }],
        };
        let p2 = PdfPageSpec {
            page_number: 2,
            header: "Chapter 2".to_string(),
            lines: vec![PdfLine {
                text: "Old chapter 2".to_string(),
                size_pt: 11,
                x_pt: 56,
                y_pt: 750,
                bold: false,
            }],
        };
        let pdf = build_pdf_document(&[p1.clone(), p2]);
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        assert_eq!(extract_page_count(&pdf), Some(2));

        let replacement = vec![
            PdfPageSpec {
                page_number: 1,
                header: "Chapter 2 (updated)".to_string(),
                lines: vec![],
            },
            PdfPageSpec {
                page_number: 2,
                header: "Chapter 2 (cont.)".to_string(),
                lines: vec![],
            },
        ];
        let (stitched, stitched_pdf) = stitch_chapter_pages(
            &[
                p1,
                PdfPageSpec {
                    page_number: 2,
                    header: "Chapter 2".to_string(),
                    lines: vec![],
                },
            ],
            1..2,
            &replacement,
        );
        assert_eq!(stitched.len(), 3);
        assert_eq!(stitched[2].page_number, 3);
        assert_eq!(extract_page_count(&stitched_pdf), Some(3));
    }

    #[test]
    fn stitches_shrink_first_last_empty_fallback_and_escapes_vietnamese() {
        let empty_pdf = build_pdf_document(&[]);
        assert!(empty_pdf.starts_with(b"%PDF-1.4\n"));
        assert_eq!(extract_page_count(&empty_pdf), Some(1));

        let mk_page = |n: u32, label: &str| PdfPageSpec {
            page_number: n,
            header: label.to_string(),
            lines: vec![PdfLine {
                text: format!("{label} (a\\b)"),
                size_pt: 11,
                x_pt: 56,
                y_pt: 740,
                bold: false,
            }],
        };

        let master = vec![mk_page(1, "C1"), mk_page(2, "C2"), mk_page(3, "C3")];

        // Shrink middle range 0..2 -> 1 page
        let (shrunk, shrunk_pdf) = stitch_chapter_pages(&master, 0..2, &[mk_page(1, "C12")]);
        assert_eq!(shrunk.len(), 2);
        assert_eq!(shrunk[0].header, "C12");
        assert_eq!(shrunk[1].header, "C3");
        assert_eq!(shrunk[1].page_number, 2);
        assert_eq!(extract_page_count(&shrunk_pdf), Some(2));

        // Replace last page with 2 pages
        let (grown, grown_pdf) =
            stitch_chapter_pages(&master, 2..3, &[mk_page(1, "C3a"), mk_page(2, "C3b")]);
        assert_eq!(grown.len(), 4);
        assert_eq!(grown[3].page_number, 4);
        assert_eq!(extract_page_count(&grown_pdf), Some(4));
        let pdf_text = String::from_utf8_lossy(&grown_pdf);
        assert!(pdf_text.contains(r"\(a\\b\)"));

        assert_eq!(
            to_pdf_ascii(
                "àáảãạăằắẳẵặâầấẩẫậ đ Đ èéẻẽẹêềếểễệ ìíỉĩị òóỏõọôồốổỗộơờớởỡợ ùúủũụưừứửữự ỳýỷỹỵ – “hi”"
            ),
            "aaaaaaaaaaaaaaaaa d D eeeeeeeeeee iiiii ooooooooooooooooo uuuuuuuuuuu yyyyy - \"hi\""
        );

        let nested = b"1 0 obj\n<< /Type /Pages /Count 3 >>\nendobj\n2 0 obj\n<< /Type /Pages /Count 12 >>\nendobj\n";
        assert_eq!(extract_page_count(nested), Some(12));
    }
}
