//! The text of a PDF, for the file tool to read like any other file. Owl addition.
//!
//! A PDF is parsed by a program that reads a file someone else made, so this keeps to what can
//! be bounded: a size limit (the file tool's own), at most [`MAX_PAGES`] pages, at most
//! [`MAX_TEXT`] bytes of text, a time limit, and a panic in the parser is an error, not a crash.
//! Only text is taken: no pictures, and no text that is part of a scanned image (that needs OCR).
//! An encrypted PDF is refused. Pages are marked `--- page N ---` so a reader can say where
//! something is.

use std::sync::mpsc;
use std::time::Duration;

const MAX_PAGES: usize = 300;
const MAX_TEXT: usize = 4 * 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(20);

/// The text of `bytes` when `name` ends in `.pdf` and the bytes start like one. `None` for any
/// other file; `Some(Err)` when it is a PDF that can't be read.
pub fn text(name: &str, bytes: &[u8]) -> Option<Result<String, String>> {
    if !name.to_ascii_lowercase().ends_with(".pdf") || !bytes.starts_with(b"%PDF-") {
        return None;
    }
    let owned = bytes.to_vec();
    let (tx, rx) = mpsc::channel();
    // A thread, so a file that sends the parser round in circles can be given up on. It can't be
    // stopped, but the read goes on without it.
    std::thread::spawn(move || {
        let done = std::panic::catch_unwind(|| extract(&owned))
            .unwrap_or_else(|_| Err("the PDF's structure broke the reader".into()));
        let _ = tx.send(done);
    });
    Some(
        rx.recv_timeout(TIME_LIMIT)
            .unwrap_or_else(|_| Err("reading the PDF took too long; try pdftotext".into())),
    )
}

fn extract(bytes: &[u8]) -> Result<String, String> {
    let doc = lopdf::Document::load_mem(bytes).map_err(|e| format!("not a readable PDF: {e}"))?;
    if doc.is_encrypted() {
        return Err("the PDF is encrypted; it can't be read here".into());
    }
    let pages = doc.get_pages();
    let total = pages.len();
    let mut out = String::new();
    let mut empty = 0;
    for &number in pages.keys().take(MAX_PAGES) {
        let text = doc.extract_text(&[number]).unwrap_or_default();
        let text = text.trim_end();
        if text.trim().is_empty() {
            empty += 1;
        }
        out.push_str(&format!("--- page {number} ---\n{text}\n\n"));
        if out.len() > MAX_TEXT {
            out.truncate(floor(&out, MAX_TEXT));
            out.push_str("\n[the text goes on; read fewer pages with pdftotext -f N -l M]\n");
            return Ok(out);
        }
    }
    if total > MAX_PAGES {
        out.push_str(&format!(
            "[{total} pages; the first {MAX_PAGES} are shown]\n"
        ));
    }
    if empty == total.min(MAX_PAGES) && total > 0 {
        out.push_str("[no text found: this may be a scan of paper, which needs OCR]\n");
    }
    Ok(out)
}

fn floor(s: &str, mut at: usize) -> usize {
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        use lopdf::content::{Content, Operation};
        use lopdf::{Document, Object, Stream, dictionary};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
        let mut kids = Vec::new();
        for words in ["Hello from page one", "Second page has numbers 12345"] {
            let content = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), 24.into()]),
                    Operation::new("Td", vec![72.into(), 700.into()]),
                    Operation::new("Tj", vec![Object::string_literal(words)]),
                    Operation::new("ET", vec![]),
                ],
            };
            let stream = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
            let page = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => stream,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => resources,
            });
            kids.push(page.into());
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => 2,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn a_pdf_reads_as_its_pages() {
        let got = text("report.PDF", &sample()).unwrap().unwrap();
        assert!(got.contains("--- page 1 ---\nHello from page one"), "{got}");
        assert!(
            got.contains("--- page 2 ---\nSecond page has numbers 12345"),
            "{got}"
        );
    }

    #[test]
    fn other_files_and_broken_pdfs_are_dealt_with() {
        assert!(text("a.txt", b"%PDF-1.4").is_none());
        assert!(text("a.pdf", b"not a pdf").is_none());
        let broken = text("a.pdf", b"%PDF-1.4\nthis is not a real file").unwrap();
        assert!(broken.is_err());
        let mut cut = sample();
        cut.truncate(cut.len() / 2);
        // A cut-off file is an error or whatever text survived; never a crash.
        let _ = text("a.pdf", &cut).unwrap();
    }
}
