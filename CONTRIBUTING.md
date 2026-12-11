# Contributing to Owl

Owl is a personal fork of Lumo Code, shared in case it is useful. Changes are welcome as pull
requests to `main`; read [ARCHITECTURE.md](ARCHITECTURE.md) first to see where things live.

## Ground rules

- **Add, don't rename.** Lumo plugins, hooks, skills, MCP files and extension tools must keep
  working with zero changes. Never rename or remove a name, path, field, event, exit code,
  environment variable or tool name that already exists.
- **No telemetry, no self-update, nothing sent to a service you didn't ask for.**
- **Safe by default.** A feature that reads files, runs commands or uses the network needs an
  answer to "what is the worst that can happen if the model, a web page or a plugin is hostile?"
  Add a test for the refusal, not only for the working case.
- **License.** The code is GPL-3.0-or-later. Anything copied from elsewhere keeps its licence and
  is listed in `NOTICE.md`. Every change is listed, with its date, in `CHANGES.md`.
- Check what already exists before building something: several ideas have turned out to
  overlap with a setting that was already there.

## Building and testing

Build in a container, not on your machine, because dependencies run build scripts:

```
docker run --rm -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
  -v "$PWD":/src -v owl-target:/target -v owl-cargo:/cargo -w /src rust:1 cargo build
```

Before a pull request, these must pass (CI runs them on every push, see `.github/workflows/ci.yml`):

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
```

While you work, `cargo test -p <crate> <name>` runs just the part you touched.

To see a screen change, run Owl in a scratch folder with `LUMO_HOME` pointing at a temporary
directory and `--provider mock`, so no model or account is involved.

## Style

- Plain words in comments and docs. A comment says why, not what.
- A module starts with a `//!` paragraph saying what it is for. A public function says what it
  returns and when it refuses.
- Prefer a small new file for a feature over growing a big one. Lumo Code's big files stay whole.
- No dead code, no `unwrap()` on anything a user or the network controls.
