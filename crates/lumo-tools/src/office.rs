//! The text of a Word, Excel or PowerPoint file (`.docx`, `.xlsx`, `.pptx`), for the file tool to
//! read like any other file. These are zip files of XML; only the words and cell values are
//! taken, no formatting, images or charts. Owl addition.

use std::io::Read;

/// What one part of the zip may unpack to: a bomb can't fill memory.
const MAX_PART: u64 = 32 * 1024 * 1024;
/// Rows of a sheet and cells of a row kept, so a huge sheet reads as a page of it.
const MAX_ROWS: usize = 5000;

/// The text of `bytes` when `name` is a `.docx`, `.xlsx` or `.pptx`. `None` for any other file;
/// `Some(Err)` when it is one but can't be read.
pub fn text(name: &str, bytes: &[u8]) -> Option<Result<String, String>> {
    let lower = name.to_ascii_lowercase();
    let kind = [".docx", ".xlsx", ".pptx"]
        .into_iter()
        .find(|e| lower.ends_with(e))?;
    Some(read(kind, bytes))
}

fn read(kind: &str, bytes: &[u8]) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("not a readable Office file: {e}"))?;
    match kind {
        ".docx" => {
            let xml = part(&mut zip, "word/document.xml")?;
            Ok(docx(&xml))
        }
        ".pptx" => Ok(pptx(&mut zip)),
        _ => xlsx(&mut zip),
    }
}

fn part<R: Read + std::io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<String, String> {
    let file = zip
        .by_name(name)
        .map_err(|_| format!("{name} is missing: not a complete Office file"))?;
    let mut out = Vec::new();
    file.take(MAX_PART)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The `.xml` parts whose names start with `prefix`.
fn names_like<R: Read + std::io::Seek>(zip: &zip::ZipArchive<R>, prefix: &str) -> Vec<String> {
    zip.file_names()
        .filter_map(Result::ok)
        .map(|n| n.into_owned())
        .filter(|n| n.starts_with(prefix) && n.ends_with(".xml"))
        .collect()
}

fn optional<R: Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Option<String> {
    part(zip, name).ok()
}

/// A piece of XML: a tag (`name` without the slash, whether it closes, its attributes) or text.
enum Tok<'a> {
    Open(&'a str, &'a str),
    SelfClose(&'a str, &'a str),
    Close(&'a str),
    Text(String),
}

fn tokens(xml: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut rest = xml;
    while !rest.is_empty() {
        match rest.find('<') {
            None => {
                out.push(Tok::Text(unescape(rest)));
                break;
            }
            Some(i) => {
                if i > 0 {
                    out.push(Tok::Text(unescape(&rest[..i])));
                }
                rest = &rest[i..];
                if let Some(r) = rest.strip_prefix("<![CDATA[") {
                    let end = r.find("]]>").unwrap_or(r.len());
                    out.push(Tok::Text(r[..end].to_string()));
                    rest = r.get(end + 3..).unwrap_or("");
                    continue;
                }
                if rest.starts_with("<!--") {
                    rest = rest.find("-->").map_or("", |e| &rest[e + 3..]);
                    continue;
                }
                let end = rest.find('>').map_or(rest.len(), |e| e + 1);
                let inner = &rest[1..end.saturating_sub(1).max(1)];
                rest = &rest[end..];
                if inner.starts_with('?') || inner.starts_with('!') {
                    continue;
                }
                if let Some(name) = inner.strip_prefix('/') {
                    out.push(Tok::Close(name.trim()));
                    continue;
                }
                let selfc = inner.ends_with('/');
                let inner = inner.trim_end_matches('/');
                let (name, attrs) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
                out.push(if selfc {
                    Tok::SelfClose(name, attrs)
                } else {
                    Tok::Open(name, attrs)
                });
            }
        }
    }
    out
}

fn attr(attrs: &str, key: &str) -> Option<String> {
    let pat = format!("{key}=\"");
    let at = if attrs.starts_with(&pat) {
        0
    } else {
        attrs.find(&format!(" {pat}"))? + 1
    };
    let from = at + pat.len();
    let to = attrs[from..].find('"')? + from;
    Some(unescape(&attrs[from..to]))
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Paragraphs of a Word document, one per line, table cells separated by tabs.
fn docx(xml: &str) -> String {
    let mut out = String::new();
    let mut in_text = false;
    for t in tokens(xml) {
        match t {
            Tok::Open(n, _) if local(n) == "t" => in_text = true,
            Tok::Close(n) if local(n) == "t" => in_text = false,
            Tok::Text(s) if in_text => out.push_str(&s),
            Tok::SelfClose(n, _) if local(n) == "tab" => out.push('\t'),
            Tok::SelfClose(n, _) if local(n) == "br" || local(n) == "cr" => out.push('\n'),
            Tok::Close(n) if local(n) == "tc" => out.push('\t'),
            Tok::Close(n) if local(n) == "p" => out.push('\n'),
            _ => {}
        }
    }
    clean(&out)
}

/// Collapse the blank runs and trailing tabs table rows leave behind.
fn clean(s: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in s.lines() {
        let line = line.trim_end_matches(['\t', ' ']);
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn number_in(name: &str) -> usize {
    name.chars()
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

fn pptx<R: Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>) -> String {
    let mut slides = names_like(zip, "ppt/slides/slide");
    slides.sort_by_key(|n| number_in(n));
    let mut out = String::new();
    for (i, name) in slides.iter().enumerate() {
        out.push_str(&format!("--- slide {} ---\n", i + 1));
        if let Some(xml) = optional(zip, name) {
            out.push_str(&slide_text(&xml));
        }
        let notes = format!("ppt/notesSlides/notesSlide{}.xml", number_in(name));
        if let Some(xml) = optional(zip, &notes) {
            let text = slide_text(&xml);
            // The notes page repeats the slide's number as a field: only real words count.
            if text.lines().any(|l| l.chars().any(char::is_alphabetic)) {
                out.push_str("[notes]\n");
                out.push_str(&text);
            }
        }
        out.push('\n');
    }
    out
}

fn slide_text(xml: &str) -> String {
    let mut out = String::new();
    let mut in_text = false;
    for t in tokens(xml) {
        match t {
            Tok::Open(n, _) if local(n) == "t" => in_text = true,
            Tok::Close(n) if local(n) == "t" => in_text = false,
            Tok::Text(s) if in_text => out.push_str(&s),
            Tok::Close(n) if local(n) == "p" => out.push('\n'),
            _ => {}
        }
    }
    clean(&out)
}

fn xlsx<R: Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>) -> Result<String, String> {
    let shared = optional(zip, "xl/sharedStrings.xml")
        .map(|x| shared_strings(&x))
        .unwrap_or_default();
    let names = optional(zip, "xl/workbook.xml")
        .map(|x| {
            tokens(&x)
                .into_iter()
                .filter_map(|t| match t {
                    Tok::SelfClose(n, a) | Tok::Open(n, a) if local(n) == "sheet" => {
                        attr(a, "name")
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut sheets = names_like(zip, "xl/worksheets/sheet");
    if sheets.is_empty() {
        return Err("no sheets in this file".into());
    }
    sheets.sort_by_key(|n| number_in(n));
    let mut out = String::new();
    for (i, name) in sheets.iter().enumerate() {
        let title = names
            .get(i)
            .cloned()
            .unwrap_or_else(|| format!("Sheet{}", i + 1));
        out.push_str(&format!("## Sheet: {title}\n"));
        let xml = part(zip, name)?;
        out.push_str(&sheet(&xml, &shared));
        out.push('\n');
    }
    Ok(out)
}

fn shared_strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut in_si, mut in_t, mut in_phonetic) = (false, false, false);
    for t in tokens(xml) {
        match t {
            Tok::Open(n, _) if local(n) == "si" => {
                in_si = true;
                cur.clear();
            }
            Tok::Close(n) if local(n) == "si" => {
                in_si = false;
                out.push(std::mem::take(&mut cur));
            }
            Tok::Open(n, _) if local(n) == "rPh" => in_phonetic = true,
            Tok::Close(n) if local(n) == "rPh" => in_phonetic = false,
            Tok::Open(n, _) if in_si && local(n) == "t" => in_t = true,
            Tok::Close(n) if local(n) == "t" => in_t = false,
            Tok::Text(s) if in_t && !in_phonetic => cur.push_str(&s),
            _ => {}
        }
    }
    out
}

/// One line per row that has a value: `<row>: A=… B=…`, with a formula shown as `[=…]` after its value.
fn sheet(xml: &str, shared: &[String]) -> String {
    let mut out = String::new();
    let mut rows = 0;
    let mut line = String::new();
    let mut row_no = String::new();
    let mut cell: Option<(String, String)> = None; // reference, type
    let (mut value, mut formula, mut inline) = (String::new(), String::new(), String::new());
    let (mut in_v, mut in_f, mut in_is) = (false, false, false);
    for t in tokens(xml) {
        match t {
            Tok::Open(n, a) if local(n) == "row" => {
                row_no = attr(a, "r").unwrap_or_default();
                line.clear();
            }
            Tok::Close(n) if local(n) == "row" => {
                if !line.is_empty() {
                    rows += 1;
                    if rows > MAX_ROWS {
                        out.push_str(&format!(
                            "[more than {MAX_ROWS} rows: the rest is left out]\n"
                        ));
                        return out;
                    }
                    out.push_str(&format!("{row_no}: {}\n", line.trim_end()));
                }
            }
            Tok::Open(n, a) if local(n) == "c" => {
                cell = Some((
                    attr(a, "r").unwrap_or_default(),
                    attr(a, "t").unwrap_or_default(),
                ));
                value.clear();
                formula.clear();
                inline.clear();
            }
            Tok::Close(n) if local(n) == "c" => {
                if let Some((r, ty)) = cell.take() {
                    let shown = match ty.as_str() {
                        "s" => value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i).cloned())
                            .unwrap_or_default(),
                        "inlineStr" => inline.clone(),
                        "b" => (if value.trim() == "1" { "TRUE" } else { "FALSE" }).to_string(),
                        _ => value.trim().to_string(),
                    };
                    let col: String = r.chars().take_while(char::is_ascii_alphabetic).collect();
                    if !formula.is_empty() {
                        line.push_str(&format!("{col}={shown} [={formula}]  "));
                    } else if !shown.is_empty() {
                        line.push_str(&format!("{col}={shown}  "));
                    }
                }
            }
            Tok::Open(n, _) if local(n) == "v" => in_v = true,
            Tok::Close(n) if local(n) == "v" => in_v = false,
            Tok::Open(n, _) if local(n) == "f" => in_f = true,
            Tok::Close(n) if local(n) == "f" => in_f = false,
            Tok::Open(n, _) if local(n) == "is" => in_is = true,
            Tok::Close(n) if local(n) == "is" => in_is = false,
            Tok::Text(s) if in_v => value.push_str(&s),
            Tok::Text(s) if in_f => formula.push_str(&s),
            Tok::Text(s) if in_is => inline.push_str(&s),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            for (name, body) in parts {
                w.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(body.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn a_word_file_reads_as_paragraphs() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Hello &amp; welcome</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t></w:r><w:r><w:tab/><w:t>line</w:t></w:r></w:p></w:body></w:document>"#;
        let z = zip_of(&[("word/document.xml", xml)]);
        assert_eq!(
            text("a.docx", &z).unwrap().unwrap(),
            "Hello & welcome\nSecond\tline\n"
        );
    }

    #[test]
    fn a_spreadsheet_reads_cells_by_row_with_shared_strings_and_formulas() {
        let wb = r#"<workbook><sheets><sheet name="Prices" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let ss = r#"<sst><si><t>item</t></si><si><t>pelican</t></si></sst>"#;
        let sh = r#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>price</t></is></c></row>
            <row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>42</v></c><c r="C2"><f>B2*2</f><v>84</v></c></row>
            </sheetData></worksheet>"#;
        let z = zip_of(&[
            ("xl/workbook.xml", wb),
            ("xl/sharedStrings.xml", ss),
            ("xl/worksheets/sheet1.xml", sh),
        ]);
        let t = text("p.xlsx", &z).unwrap().unwrap();
        assert!(t.contains("## Sheet: Prices"), "{t}");
        assert!(t.contains("1: A=item  B=price"), "{t}");
        assert!(t.contains("2: A=pelican  B=42  C=84 [=B2*2]"), "{t}");
    }

    #[test]
    fn slides_come_in_number_order_with_their_notes() {
        let s = |t: &str| format!("<p:sld><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>");
        let z = zip_of(&[
            ("ppt/slides/slide2.xml", &s("Second")),
            ("ppt/slides/slide10.xml", &s("Tenth")),
            ("ppt/slides/slide1.xml", &s("First")),
            ("ppt/notesSlides/notesSlide1.xml", &s("Say hello")),
        ]);
        let t = text("d.pptx", &z).unwrap().unwrap();
        let first = t.find("First").unwrap();
        assert!(
            first < t.find("Second").unwrap()
                && t.find("Second").unwrap() < t.find("Tenth").unwrap()
        );
        assert!(t.contains("[notes]\nSay hello"), "{t}");
    }

    #[test]
    fn other_files_are_not_handled_and_a_broken_one_says_so() {
        assert!(text("a.txt", b"x").is_none());
        assert!(text("a.docx", b"not a zip").unwrap().is_err());
    }
}
