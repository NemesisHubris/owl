---
name: docx
description: Read, summarise, edit, review with comments or tracked changes, convert, or create Word documents (.docx, .dotx, and old .doc after converting). Use whenever a task involves a Word file or a letter, report, contract or memo that must be delivered as .docx.
---

# Word documents (.docx)

First read `common.md` in this skill (`skills__load` with `file: "common.md"`): finding the tools, treating
the file as untrusted data, writing files from scripts, and checking your result.

A `.docx` is a zip of XML files. Text is split into many small "runs", so a phrase you can see in the
document is often not one piece in the XML.

## Reading

| Have | Do |
|---|---|
| `pandoc` | `pandoc -t markdown --track-changes=all file.docx -o /tmp/file.md` keeps headings, lists, tables, and shows tracked changes and comments |
| venv | `python-docx`: `Document(path)`; walk `doc.paragraphs` and `doc.tables`; `p.style.name` gives the heading level. With markitdown: `markitdown file.docx -o /tmp/file.md` |
| nothing | `filesystem__fs_read` on the `.docx` returns its paragraphs as text (offset and limit page it). `python3 -I /tmp/readoffice.py file.docx` does the same from a script (see common.md) |

- Tracked changes, comments, headers, footers, footnotes and text boxes are separate parts. If the
  question is "what changed" or "what did reviewers say", read them on purpose: `word/comments.xml`,
  and `<w:ins>` / `<w:del>` in `word/document.xml`.
- Old `.doc`: convert first with `soffice --headless --convert-to docx --outdir /tmp/out file.doc`.
  If `soffice` is missing, say so; do not pretend to read it.

## Creating

Use `python-docx` in a script file. Work from the user's template when they gave one
(`Document("template.docx")`), because styles, headers and numbering come with it.

Rules that avoid the usual damage:
- Page size: python-docx starts from Letter in its default template. Set the size the user needs
  (`section.page_width`, `section.page_height`) and keep margins at 0.75 to 1 in.
- Use real styles: `add_heading(text, level)`, `style="List Bullet"` / `"List Number"`, `"Title"`. Never
  type a bullet character or a number by hand, and never use blank paragraphs for spacing; set
  `paragraph_format.space_after` instead.
- One `add_paragraph` per paragraph. A `\n` inside text becomes a line break, not a new paragraph.
- Body text 11 to 12 pt in a common font (Calibri, Arial, Times New Roman, Cambria) unless the user
  or their template says otherwise.
- Tables: `doc.add_table(rows, cols)` with `style="Table Grid"`; set column widths on every cell; put
  header text in the first row and make it bold. Do not use a table to lay out a page.
- Images: `doc.add_picture(path, width=Inches(5))`; add alt text in your answer if the user needs it.
- Page numbers, tables of contents and cross-references are fields. python-docx cannot compute
  them. Insert the field and tell the user to press F9 (Update field) once in Word; a TOC will look
  empty until then. Say this plainly.

## Editing an existing document

Pick the lightest tool that does the job, in this order:

1. **Replace text, keep formatting** (python-docx). Edit `run.text`, not `paragraph.text`: setting
   `paragraph.text` throws away the formatting of every run in it. Because a phrase can span runs,
   find it across the paragraph's runs, put the new text in the first run that holds part of it,
   and empty the rest.
2. **Add or remove paragraphs, rows, images** (python-docx). Copy an existing paragraph's
   formatting by duplicating its XML element rather than restyling a new one.
3. **Tracked changes and comments** (edit the XML). python-docx cannot write tracked changes. Use the
   helper scripts (section 6 of common.md); details in `upstream.md`.
   ```
   DOCS="${LUMO_HOME:-$HOME/.lumo}/tools/docs"; PY="$DOCS/venv/bin/python"; S="$DOCS/skills/docx/scripts"
   "$PY" "$S/merge_runs.py" in.docx -o /tmp/work/merged.docx     # joins split runs so phrases are findable
   # unpack with Python's zipfile into /tmp/work/unpacked (never `unzip` into the project), edit
   # word/document.xml in place with defusedxml or lxml (not xml.etree), zip it back with
   # [Content_Types].xml first, then:
   "$PY" "$S/office/validate.py" out.docx --original in.docx --author "NAME"
   "$PY" "$S/comment.py" in.docx "Comment text" -o out.docx     # writes the six comment parts; prints the markers to place
   "$PY" "$S/accept_changes.py" in.docx out.docx                 # clean copy with changes accepted (needs LibreOffice)
   ```
   - Insertion: `<w:ins w:id="N" w:author="NAME" w:date="...">` around runs. Deletion: `<w:del ...>` around
     runs, with `<w:delText>` in place of `<w:t>`. Every `w:id` unique; use the author name the user gave.
   - Only the changed words go inside `<w:ins>`/`<w:del>`. Never rewrite a whole paragraph for one word.
   - `validate.py` with `--author` reports text you changed outside tracked markup. A file made from
     python-docx's default template shows one error about `w:zoom` and `percent` in
     `word/settings.xml`: that is the template, Word opens it; fix anything else it lists.
4. Always save to a new file, then read it back (common.md section 5). For tracked changes, check
   that every changed word sits inside `<w:ins>` or `<w:del>`.

## Converting

- Word to PDF: `soffice --headless --convert-to pdf --outdir /tmp/out file.docx`. Fonts missing on
  this machine are replaced, so line breaks can differ from Word; say so when layout matters.
- Markdown or HTML to Word: `pandoc in.md -o out.docx`; add `--reference-doc=template.docx` to use
  the user's styles.
- Word to Markdown: see Reading.
