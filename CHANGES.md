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

## Build status

Dependencies resolve and download (`cargo fetch`, `cargo metadata --locked --offline`). A full build has not been run yet.
