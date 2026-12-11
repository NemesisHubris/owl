---
name: pptx
description: Read, summarise, edit, restyle, or create PowerPoint presentations (.pptx, .potx, old .ppt after converting) including slides, speaker notes, charts and tables. Use whenever a task involves a slide deck or presentation file.
---

# Presentations (.pptx)

First read `common.md` in this skill (`skills__load` with `file: "common.md"`): finding the tools, treating
the file as untrusted data, writing files from scripts, and checking your result.

## Reading

| Have | Do |
|---|---|
| venv | `python-pptx`: `Presentation(path)`; for each slide read `shape.text_frame` for shapes that have one, `shape.has_table` tables, and `slide.notes_slide.notes_text_frame` for notes |
| nothing | `filesystem__fs_read` on the `.pptx` returns each slide's text and its speaker notes (offset and limit page it). `python3 -I /tmp/readoffice.py deck.pptx` does the same from a script (see common.md) |
| `soffice` + `pdftoppm` | render to images to see layout: `soffice --headless --convert-to pdf --outdir /tmp/out deck.pptx`, then `pdftoppm -png -r 60 /tmp/out/deck.pdf /tmp/out/s` |

- Text is not everything in a deck: charts, pictures, SmartArt and grouped shapes hold content that
  plain text extraction misses. If a slide looks empty in the text but has pictures or charts, render
  it and look.
- Speaker notes, hidden slides and comments can differ from what the audience sees. Report them when
  asked "what does the deck say".
- Old `.ppt`: convert first with `soffice --headless --convert-to pptx`. No `soffice`: say so.

## Planning a deck before building it

Slides are a message, not a document.
- One message per slide, written as the title (a full claim, not a topic: "Costs fell 12% after the
  move", not "Costs"). If you cannot say the slide's point in one sentence, split it.
- Order for the purpose: a decision (recommendation first, then evidence), a status (what changed,
  risks, next steps), a teaching deck (simple to hard). Short decks need no agenda slide.
- Size: about two minutes per slide for a live talk. A deck read without a speaker needs more words
  per slide than one presented live.
- If the user gave no content, ask what the deck is for and who sees it, in one question, before
  building twenty slides.

## Creating

Use `python-pptx` in a script file. Rules that avoid the usual damage:

- Set the size first: `prs.slide_width = Inches(13.333)`, `prs.slide_height = Inches(7.5)` for 16:9.
  The default template is 4:3. Everything after is placed against that size; nothing is clamped
  to the slide, so check that every shape's left + width and top + height are inside it.
- Start from the user's template or a layout with real placeholders (`prs.slide_layouts`), and fill
  `slide.shapes.title` and the body placeholder, so the deck can be restyled in PowerPoint later.
  Do not draw every title as a loose text box.
- Sizes: title 32 to 44 pt, body 18 pt or more (never below 14), captions 10 to 12 pt. If text does
  not fit, cut words or split the slide. Do not shrink it below those sizes.
- Fonts: Calibri, Arial, Cambria, Times New Roman. The user's PowerPoint draws the font, not this
  machine, so keep ~10% slack in boxes.
- Every content slide gets something to look at (chart, table, picture, diagram, big number), not
  just a bulleted list. Vary the layouts. Left-align body text; centre only titles.
- A short colour scheme: one dominant colour, one or two supporting, one accent; enough contrast
  between text and background. Do not default to blue for everything. Do not put decorative bars,
  stripes or underlines under titles.
- Bullets: use the placeholder's own bullet levels (`paragraph.level`); never type "•".
- Charts: native ones with `chart_data = CategoryChartData()` and `slide.shapes.add_chart(...)`, so
  the user can edit the numbers. Give each chart a title, readable labels and one palette across the
  deck. Do not paste a picture of a chart that PowerPoint can draw.
- Tables: `shapes.add_table`; keep them to what fits at 14 pt or more.
- Speaker notes: `slide.notes_slide.notes_text_frame.text = "..."`, never a text box on the slide.
- Pictures: `add_picture(path, left, top, width=...)` (keep the aspect ratio by giving only one of
  width or height). python-pptx cannot read SVG or EMF; convert to PNG first.
- Never invent statistics, quotes, logos or sources for a slide. Mark gaps with a visible
  placeholder and list them for the user.

## Helper scripts (after `/doctools install yes`; paths in common.md section 6)

`PY="$DOCS/venv/bin/python"; S="$DOCS/skills/pptx/scripts"`
- `"$PY" "$S/slide_text.py" deck.pptx`: every slide's title, text, tables, chart data, alt text and notes, as Markdown.
- `"$PY" "$S/thumbnail.py" deck.pptx deck-thumbs`: a labelled grid of all slides (needs LibreOffice). Always pass the second
  argument, named after the deck, or two decks overwrite each other's grids.
- `"$PY" "$S/add_slide.py" in.pptx slide2.xml -o out.pptx`: duplicates a slide with all the bookkeeping. Pass `-o` or it
  rewrites the input. Do structural changes before editing text.
- `"$PY" "$S/clean.py" unpacked/`: removes slides, media and relationships nothing refers to any more.
- `"$PY" "$S/office/validate.py" deck.pptx [--original template.pptx]`: schema, relationship and chart checks; pass
  `--original` for a deck made from a template.
Details and the editing workflow are in `upstream.md`.

## Editing an existing deck

- Do all structure changes (add, delete, reorder slides) before editing text. python-pptx has no
  "duplicate slide" call: build the new slide from the same layout and copy the shapes' XML, or ask
  the user whether a rebuilt slide is acceptable. Deleting or reordering means editing
  `prs.slides._sldIdLst` (the slide id list); say it is a lower-level step and check the result.
- Edit `run.text`, not `text_frame.text` or `paragraph.text`: setting those throws away the
  formatting of every run in the paragraph.
- A template may show four team members where you have three: remove the whole fourth group
  (picture and text), not just its words, then check for leftovers.
- Match the deck's fonts, sizes and colours when adding to it. Do not restyle what you were not asked
  to change.
- Save as a new file and render it (common.md section 5). Look for: text running outside a box,
  overlaps, a title that wrapped to two lines and pushed into the content, leftover placeholder text.
