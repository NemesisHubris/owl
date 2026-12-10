# Notice

Owl is a modified version of Lumo Code.

- Lumo Code is copyright Proton AG and is licensed under the GNU General Public License, version 3 (see `LICENSE`).
  Upstream source: https://github.com/ProtonLumo/lumo-code
- Owl's own changes are copyright their authors (see the git history) and are licensed under the same GPL-3.0.
- Owl depends on libraries that Proton AG publishes in its public Rust registry (https://rust-registry.proton.me/).
  They keep their own licenses: `proton-foundation-search` is GPL-3.0-only; `proton-crypto-account` and `proton-crypto-subtle` are MIT.
- "Proton" and "Lumo" are trademarks of Proton AG. Owl is not affiliated with Proton AG, and no trademark rights are granted.
- Owl comes with ABSOLUTELY NO WARRANTY, to the extent permitted by law (GPL-3.0 sections 15 and 16).
- The document helper scripts, the XML schemas next to them and the `upstream.md` / `FORMS.md` / `REFERENCE.md` notes under
  `crates/lumo-core/src/builtin/documents/anthropic/` come from https://github.com/anthropics/skills (commit
  `c82f95bc9d46711013adb11f692bcd915f559ce0`, folders `skills/docx`, `skills/xlsx`, `skills/pptx`, `skills/pdf`). They are licensed
  under the Apache License, Version 2.0; the licence text is in `crates/lumo-core/src/builtin/documents/anthropic/LICENSE.txt`.
  One file was changed (`office/soffice.py`) and says so in its header; the other files are as upstream. The schemas keep the terms of
  their publishers (ISO/IEC, Ecma, Microsoft). Anthropic does not endorse Owl.

