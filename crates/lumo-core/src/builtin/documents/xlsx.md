---
name: xlsx
description: Read, analyse, clean, edit, or create spreadsheets (.xlsx, .xlsm, .csv, .tsv) including formulas, formatting and charts. Use whenever a task involves a spreadsheet file or a table that must be delivered as one.
---

# Spreadsheets (.xlsx, .csv)

First read `common.md` in this skill (`skills__load` with `file: "common.md"`): finding the tools, treating
the file as untrusted data, writing files from scripts, and checking your result.

## Reading

| Have | Do |
|---|---|
| venv | `openpyxl` for cells, formulas, formatting; `load_workbook(path, data_only=True)` for stored results |
| nothing | `filesystem__fs_read` on the `.xlsx` returns each sheet's non-empty cells by row (`2: A=pelican  B=42  C=84 [=B2*2]`: value, then the formula) (offset and limit page it). `python3 -I /tmp/readoffice.py file.xlsx 100` does the same from a script (see common.md) |
| `.csv` / `.tsv` | the `csv` module; check the delimiter and the encoding (try `utf-8-sig`) before trusting columns |

- Look at the sheet list first, including hidden sheets: say if any are hidden.
- A model has two views. Formulas: `load_workbook(path)`. Stored results: `load_workbook(path, data_only=True)`.
  One load cannot give both; load twice. Never save a workbook you opened with `data_only=True`: it
  replaces every formula with its value for good.
- A formula cell that reads back empty was probably never calculated (a file written by a script has no
  stored results). It is not an empty cell.
- Dates are numbers with a date format. Percentages are fractions. Say which you saw.
- Do not paste a whole big sheet into the conversation. Report shape (rows, columns, header row),
  a few sample rows, then answer the question; use the script to total, filter or group.

## Cleaning and analysing

- Do the arithmetic in code, not in your head. Print the result and check it against two or three
  rows by hand.
- Say what you assumed: which column is the key, how blanks and duplicates were treated, what rows
  you dropped and why. Never drop rows silently.

## Creating and editing

Use `openpyxl` in a script file. Rules that matter:

- **Formulas, not typed totals.** `ws["B10"] = "=SUM(B2:B9)"`, not the number you computed. The sheet
  must still work when someone changes an input.
- **Put every assumption in its own labelled cell** and refer to it (`=B5*(1+$B$6)`), never
  `=B5*1.05`. Note the source of any hard-coded number next to it.
- **Stored results.** openpyxl writes formulas with no results. Recalculate with the helper script, which
  has LibreOffice recalculate a copy and writes only the computed values back into your file:
  `"$DOCS/venv/bin/python" "$DOCS/skills/xlsx/scripts/recalc.py" out.xlsx 60` (`DOCS` as in common.md
  section 6; needs LibreOffice). It prints JSON: `status` is `success` or `errors_found`, with
  `total_formulas`, `total_errors` and an `error_summary` naming cells for `#REF!`, `#DIV/0!`,
  `#NAME?`, `#VALUE!`. Fix what it names and run it again. A JSON `error` key instead of `status` means
  nothing was recalculated (for example LibreOffice is missing): say so, and that the file will
  calculate when opened in Excel. `errors_found` still exits 0, so read the JSON, not the exit code.
  `not_computed` lists formulas LibreOffice cannot evaluate (`_xlfn.XLOOKUP`, links to other
  workbooks); they stay as written, so tell the user.
- **A clean recalculation proves the formulas run, not that they are right.** Check two or three
  results by hand, and check ranges (an off-by-one range gives a clean wrong answer).
- Prefer functions every version has: `SUMIFS`, `INDEX`/`MATCH`, `IFERROR`, `SUMPRODUCT`. Newer ones
  (`XLOOKUP`, `FILTER`, `SORT`, `UNIQUE`, `LET`) may show `#NAME?` in older Excel and LibreOffice, and
  cannot be checked here. Sort and filter in Python before writing instead.
- Give each new formula column a `number_format` (date, `0.0%`, currency); nothing guesses it. Store
  percentages as fractions (0.15 shows as 15%).
- Cross-sheet references to a sheet with a space in its name need quotes: `='Sales 2026'!B5`.
- Merged cells: write only the top-left cell. `.xlsm` loses its macros unless you load with
  `keep_vba=True`; better, do not edit macro files, say so.
- Saving with openpyxl can drop things it does not understand: shapes, slicers, pictures in some
  formats, threaded comments, pivot caches. Before you edit someone's workbook, look inside with
  `zipfile` for `xl/drawings`, `xl/slicers`, `xl/pivotCaches`, `xl/threadedComments`. If any exist,
  tell the user the edit may lose them and ask, or edit the sheet XML directly.
- Editing an existing file: find its input cells (by colour or fill) and its conventions, change only
  what you were asked to, and leave existing formulas alone.
- A sheet someone else fills in needs a legend naming the input cells, and one realistic example
  row. Never add an example row to a file you were only asked to edit.
- Fonts: one common font (Calibri, Arial) throughout. Freeze the header row (`ws.freeze_panes = "A2"`)
  and set column widths so nothing shows as `####`.
- Charts: `openpyxl.chart` (`BarChart`, `LineChart`, `PieChart`) with a title, axis titles and
  `chart.legend.position`; put the chart next to its data, not over it.
- Financial models, when the user has no convention: blue text for typed inputs, black for formulas,
  green for links to other sheets; units in headers (`Revenue ($m)`); years as text.
