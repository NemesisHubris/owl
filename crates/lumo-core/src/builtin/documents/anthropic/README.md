# Document helper scripts from anthropics/skills

These files are copied from https://github.com/anthropics/skills (commit
`c82f95bc9d46711013adb11f692bcd915f559ce0`, taken 2026-12-10), folders `skills/docx`, `skills/xlsx`,
`skills/pptx` and `skills/pdf`. The repository's README says these skills are open source, and each
folder carries the Apache License 2.0 (`LICENSE.txt` here is that text, unchanged). Owl is
GPL-3.0-or-later; Apache-2.0 code may be included in a GPL-3.0 work.

What is here and where it goes (`/doctools install` writes it under `<Owl data folder>/tools/docs/skills/`):

| Here | Installed as | Used by |
|---|---|---|
| `office/` (identical in the docx, xlsx and pptx folders upstream, embedded once) | `docx/scripts/office/`, `xlsx/scripts/office/`, `pptx/scripts/office/` | validate, soffice wrapper, XML helpers, XSD schemas |
| `docx/` | `docx/scripts/` | accept tracked changes, add comments, merge runs |
| `xlsx/` | `xlsx/scripts/` | recalculate formulas with LibreOffice |
| `pptx/` | `pptx/scripts/` | slide text, thumbnails, add slide, clean |
| `pdf/*.py` | `pdf/scripts/` | PDF form filling |
| `pdf/FORMS.md`, `pdf/REFERENCE.md` | skill files of the `pdf` skill (`skills__load` with `file`) | the pdf skill |

Not copied: the `SKILL.md` files (Owl has its own), `scripts/apply_theme.js` (needs Node), and
`office/**/__pycache__`.

## Changes made by Owl

- `office/soffice.py` (changed, header of the file says how): removed the `LD_PRELOAD` socket shim, which
  compiled C code into a fixed path in the shared temp folder and reused whatever file was already
  there; added a default 180 second time limit and a process-group kill, so no LibreOffice process
  is left running after a timeout.
- Everything else is byte for byte as upstream.

The ISO/IEC 29500, ECMA-376 and Microsoft schema files under `office/schemas/` are those the
upstream repository ships; their own terms are the schemas' publishers', not Anthropic's.
