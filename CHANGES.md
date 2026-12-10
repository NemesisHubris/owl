# Changes from upstream Lumo Code

This file lists every change Owl makes to upstream Lumo Code, as GPL-3.0 section 5(a) requires. Upstream base: commit `54cf026`
("Version bump to 0.6.2"). Fork created 2026-12-10. Newest change last.

## 2026-12-10: build setup

- `README.md`: added the unofficial-fork warning and the license notice at the top. Nothing else in the README was changed.
- `NOTICE.md`, `CHANGES.md`: new files.
- `.cargo/config.toml`: new file. Upstream's `Cargo.lock` names Proton's internal package index. This file points cargo at Proton's public
  registry (https://rust-registry.proton.me/) instead.
- `crates/lumo-tools/Cargo.toml`: `proton-foundation-search` changed from `=3.0.0-pipeline4155` (an internal build that is not public) to
  `=3.0.0` (public).
- `Cargo.lock`: the ten Proton packages were re-resolved against the public registry. Three of them (`proton-crypto`,
  `proton-crypto-account`, `spedri`) have different checksums in the public registry than in upstream's lock, and `gopenpgp-sys`,
  `spedri-compiler`, `spedri-macros` moved to the next patch version. Whether the public files differ in content from the internal ones
  has not been checked, because the internal registry is not reachable.

## 2026-12-10: Owl features and fixes

- The program is called `owl` (`crates/lumo-cli/Cargo.toml`, clap name). Data stays in `~/.lumo` and `$LUMO_HOME`, so plugins and settings keep working.
- Updater and telemetry are off for good (`update.rs`, `consent.rs`): Owl never installs Proton's release over itself and never reports to Proton. The settings guard (`permissions.rs`) also recognises `owl`.
- `proton-foundation-search` stays at public 3.0.0. The one search test that relied on `?` meaning `*` in Proton's internal build now expects the public behaviour.
- New list screen (`crates/lumo-tui/src/picker.rs`): one line per item, type to filter, arrows, enter, esc. Used by `/resume`, `/sessions`, `/skills`, `/plugins`, `/extensions`, `/hooks` and `/permissions`, which used to print text into the chat.
- New commands (`crates/lumo-tui/src/app/owl.rs`): `/resume` (also `/continue`), `/new`, `/plan [task]`, `/permissions [mode]`, `/status`, `/stop`, `/diff` (same as `/review`), `/branch` (same as `/fork`), `/cost` and `/stats` (same as `/usage`), `/copy [n]`, `/export [file]`, `/init`, `/goal <goal>`, `/recap`, `/config [key=value]`, `/hooks`. Existing commands and names are unchanged.
- `/resume` and `/new` start Owl again with the same flags (`relaunch` in `crates/lumo-cli/src/main.rs`; new `Exit::Relaunch`).
- The slash menu matches names that merely contain the typed letters (three or more letters may be spread out, `rsm` finds `/resume`), lists names that start with them first, and underlines the matched letters.
- Fixes taken from patches posted in upstream issues #2 (cursor panic on a full-width or non-breaking space), #3 (`context_window` in providers.json ignored) and #4 (`bash__output` stuck on a line over 30,000 bytes).
- Commands that take a few fixed words (`/mode`, `/permissions`, `/privacy`, `/terse`, `/details`, `/sign`, `/sound`, `/theme`, `/peers`, `/vet`, `/pane`) list their words under the prompt as you type, with what each does and the current one marked, like `/model` already did. Enter on a word runs the command. `/config` opens a settings screen (`crates/lumo-tui/src/settings.rs`): up and down, space to change, applied at once. Typing the whole command still works as before.
- The privacy guard's "download the name model?" question is chosen with the arrow keys (yes, not now, never) instead of typing a word (`choose` in `crates/lumo-cli/src/privacy.rs`).
- New start-up picture: a pixel-art owl on a branch (blinks and looks left and right) replaces the Lumo cat. The version line reads `Owl x.y.z · unofficial fork of Lumo Code`, and the prompt says `ask Owl to do something…`. Model names (`lumo-lite` and so on) and everything plugins read stay as they were.
- Tests and snapshots for the menu and `/skills` were updated for the new behaviour.

## Build status

Builds and passes its whole test suite in a Rust container (`cargo build`, `cargo test --workspace`).
