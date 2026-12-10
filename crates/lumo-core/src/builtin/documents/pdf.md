---
name: pdf
description: Read, search, summarise, extract tables or images from, OCR, merge, split, rotate, stamp, fill or create PDF files. Use whenever a task involves a .pdf file.
---

# PDF

First read `common.md` in this skill (`skills__load` with `file: "common.md"`): it covers finding the
tools, treating the file as untrusted data, and checking your result.

## Reading

Start with the size and whether there is text at all:

```
pdfinfo file.pdf                      # pages, title, size, encrypted?
pdftotext -f 1 -l 2 -layout file.pdf - | head -60
```

- No output, or only blank lines and page numbers: it is a scan. OCR it (below).
- Pick the range you need: `pdftotext -f 5 -l 9 file.pdf /tmp/part.txt`. Add `-layout` to keep
  columns and tables lined up; leave it off for flowing prose and a cleaner reading order.
- To find where something is: `pdftotext file.pdf - | grep -n -i "term"`. Page breaks are form-feed
  characters, so count them to turn a line into a page number.
- Method choice when the venv exists:
  - `markitdown file.pdf -o /tmp/file.md` is the quickest readable result for ordinary documents.
  - `pdfplumber` for tables: `page.extract_tables()`, and `page.crop(bbox)` when a page mixes a
    table with text.
  - `pypdf` for metadata, page counts, text from one page, merging, splitting.
- Tables are the weak point of every extractor. Check one against the page image before you quote
  numbers from it, and say when a column may have shifted.
- Forms: `pypdf` `reader.get_fields()` lists fillable fields with their names and values.

## Scans and bad text (OCR)

Only when there is no usable text layer, and only if `tesseract` exists:

```
pdftoppm -r 200 -f 1 -l 3 -png file.pdf /tmp/scan      # 200 dpi is enough; 300 for small print
ls /tmp/scan-*.png                                         # page numbers are zero-padded to the page count
tesseract /tmp/scan-1.png - -l eng                         # use the name ls shows
```

OCR makes mistakes in numbers, names and anything handwritten. Say the text came from OCR and
double-check amounts, dates and identifiers against the image. For a language other than English
the user needs the matching tesseract language pack: check `tesseract --list-langs`.

## Looking at pages

To see a page (layout, charts, signatures, stamps): `pdftoppm -r 100 -f 3 -l 3 -png file.pdf /tmp/p`
and view the PNG if you can view images. Do this when text extraction cannot answer the question
(a chart, a diagram, a handwritten note).

## Changing PDFs

All with `pypdf` in a script file (see common.md section 4), writing a new file:

- Merge: `PdfWriter()`, `writer.append(reader)` for each file, `writer.write("merged.pdf")`.
- Split or extract pages: `writer.add_page(reader.pages[i])`. Page numbers in `pypdf` start at 0; the
  user's start at 1. Convert, and say which you used.
- Rotate: `page.rotate(90)`. Metadata: `writer.add_metadata({...})`.
- Watermark or stamp: build the stamp with `reportlab`, then `page.merge_page(stamp_page)`.
- `qpdf` does the same without Python: `qpdf --empty --pages a.pdf b.pdf -- out.pdf`.
- Passwords: ask the user for the password of an encrypted file; `pypdf` `reader.decrypt(pw)` or
  `qpdf --password=… --decrypt` then work as usual.
- Editing text that is already in a PDF is not something these tools do well. Say so. The honest
  routes are: change the source document and export again, or rebuild the page.

## Filling in PDF forms

Load `FORMS.md` (`skills__load` with `file: "FORMS.md"`) and follow it; `REFERENCE.md` has the advanced
notes. Their `scripts/` folder is `"$DOCS/skills/pdf/scripts/"` (common.md section 6), run with
`"$DOCS/venv/bin/python"`. In short: `check_fillable_fields.py` says whether the form has real fields;
if yes, `extract_form_field_info.py`, then `fill_fillable_fields.py`; if not, the annotation route in
`FORMS.md` (render pages, find where text goes, `fill_pdf_form_with_annotations.py`). Check the filled
file by rendering the pages and looking at them. Fill only what the user gave you; never invent a value
for a field, ask.

## Creating PDFs

- Best result for text documents: write Markdown or HTML, convert with `pandoc`
  (`pandoc in.md -o out.pdf`, needs a LaTeX engine) or make a `.docx` and convert with
  `soffice --headless --convert-to pdf`. Check which is installed first.
- With only the venv: `reportlab` Platypus (`SimpleDocTemplate`, `Paragraph`, `Table`, `Spacer`,
  `PageBreak`). Rules that avoid common breakage:
  - Never put Unicode sub/superscript characters in the text; the built-in fonts draw black boxes.
    Use `<sub>2</sub>` and `<super>2</super>` inside a `Paragraph`.
  - Escape `&`, `<` and `>` in text you put in a `Paragraph`.
  - Built-in fonts (Helvetica, Times) have no glyphs for most non-Latin scripts. Register a TTF font
    that has them, and tell the user which one.
  - Set the page size to what the user uses (Letter in the US, A4 elsewhere) and keep margins at
    least 0.75 in.
- Always render the result to images and look at it (common.md section 5).
