#!/usr/bin/env python3
"""Print the text of a .docx, .pptx or .xlsx using only the Python standard library.

    python3 readoffice.py FILE [MAX_ROWS]

Word: paragraphs (headings marked with #), tables as "a | b | c".
PowerPoint: one block per slide, with the speaker notes.
Excel: one block per sheet, rows as "A1=value<TAB>B1=value", formulas shown with their stored result.
MAX_ROWS (default 200) caps the rows printed per sheet. Nothing is written anywhere.
"""
import re
import sys
import zipfile
import xml.etree.ElementTree as ET

LIMIT = 50 * 1024 * 1024  # largest single part we will unpack


def part(z, name):
    info = z.getinfo(name)
    if info.file_size > LIMIT:
        sys.exit(f"{name} unpacks to {info.file_size} bytes; refusing (possible zip bomb)")
    data = z.read(name)
    if b"<!DOCTYPE" in data[:4096] or b"<!ENTITY" in data[:4096]:
        sys.exit(f"{name} declares entities; refusing to parse it")
    return ET.fromstring(data)


def local(tag):
    return tag.rsplit("}", 1)[-1]


def runs(p):
    out = []
    for e in p.iter():
        t = local(e.tag)
        if t in ("t", "delText") and e.text:
            out.append(e.text)
        elif t == "tab":
            out.append("\t")
        elif t in ("br", "cr"):
            out.append("\n")
    return "".join(out)


def docx(z):
    body = part(z, "word/document.xml")

    def paragraph(p):
        style = ""
        for s in p.iter():
            if local(s.tag) == "pStyle":
                style = next(iter(s.attrib.values()), "")
        text = runs(p)
        if style.lower().startswith("heading"):
            text = "#" * int(re.sub(r"\D", "", style) or "1") + " " + text
        return text

    def walk(node):
        for ch in node:
            n = local(ch.tag)
            if n == "p":
                text = paragraph(ch)
                if text.strip():
                    print(text)
            elif n == "tbl":
                for tr in (r for r in ch if local(r.tag) == "tr"):
                    cells = [" ".join(runs(p) for p in tc.iter() if local(p.tag) == "p")
                             for tc in tr if local(tc.tag) == "tc"]
                    print(" | ".join(cells))
                print()
            elif n in ("body", "sdt", "sdtContent"):
                walk(ch)

    walk(body)


def pptx(z):
    def num(n):
        return int(re.search(r"(\d+)\.xml$", n).group(1))
    slides = sorted((n for n in z.namelist() if re.fullmatch(r"ppt/slides/slide\d+\.xml", n)), key=num)
    for n in slides:
        print(f"=== Slide {num(n)} ===")
        for p in (e for e in part(z, n).iter() if local(e.tag) == "p"):
            t = runs(p)
            if t.strip():
                print(t)
        notes = f"ppt/notesSlides/notesSlide{num(n)}.xml"
        if notes in z.namelist():
            text = [runs(p) for p in part(z, notes).iter() if local(p.tag) == "p"]
            text = [t for t in text if t.strip() and not t.strip().isdigit()]
            if text:
                print("[notes]", " ".join(text))


def col_row(ref):
    m = re.fullmatch(r"([A-Z]+)(\d+)", ref)
    return m.group(1), int(m.group(2))


def xlsx(z, limit):
    shared = []
    if "xl/sharedStrings.xml" in z.namelist():
        for si in part(z, "xl/sharedStrings.xml"):
            shared.append("".join(e.text or "" for e in si.iter() if local(e.tag) == "t"))
    wb = part(z, "xl/workbook.xml")
    rels = {r.get("Id"): r.get("Target") for r in part(z, "xl/_rels/workbook.xml.rels")}
    for sh in (e for e in wb.iter() if local(e.tag) == "sheet"):
        rid = next(v for k, v in sh.attrib.items() if k.endswith("}id"))
        target = rels[rid].lstrip("/")
        path = target if target.startswith("xl/") else "xl/" + target
        state = sh.get("state", "visible")
        print(f"=== Sheet: {sh.get('name')}" + (f" ({state})" if state != "visible" else "") + " ===")
        shown = 0
        for row in (e for e in part(z, path).iter() if local(e.tag) == "row"):
            cells = []
            for c in row:
                if local(c.tag) != "c":
                    continue
                v = next((x for x in c if local(x.tag) == "v"), None)
                f = next((x for x in c if local(x.tag) == "f"), None)
                kind = c.get("t")
                if kind == "s" and v is not None:
                    val = shared[int(v.text)]
                elif kind == "inlineStr":
                    val = "".join(e.text or "" for e in c.iter() if local(e.tag) == "t")
                elif v is not None:
                    val = v.text or ""
                else:
                    val = ""
                if f is not None:
                    val = f"{val}  [formula: ={f.text or '(shared)'}]"
                if val != "":
                    cells.append(f"{c.get('r')}={val}")
            if cells:
                print("\t".join(cells))
                shown += 1
                if shown >= limit:
                    print(f"... stopped after {limit} rows; pass a larger MAX_ROWS to see more")
                    break


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    path = sys.argv[1]
    limit = int(sys.argv[2]) if len(sys.argv) > 2 else 200
    try:
        z = zipfile.ZipFile(path)
    except (zipfile.BadZipFile, OSError) as e:
        sys.exit(f"cannot open {path}: {e} (old .doc/.xls/.ppt files are not supported here)")
    names = z.namelist()
    if "word/document.xml" in names:
        docx(z)
    elif any(n.startswith("ppt/slides/") for n in names):
        pptx(z)
    elif "xl/workbook.xml" in names:
        xlsx(z, limit)
    else:
        sys.exit("not a .docx, .pptx or .xlsx file")


main()
