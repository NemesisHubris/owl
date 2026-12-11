# Owl's architecture

Owl is Lumo Code with additions. The structure is Lumo Code's: a Cargo workspace of small crates
around one agent loop. This page says where Owl's own code lives, so you can find it and so
merging Lumo Code's later changes stays possible.

## The crates (unchanged from Lumo Code)

| Crate | What it holds |
|---|---|
| `lumo-core` | The agent loop (`agent.rs`), its messages (`protocol.rs`: `Control` in, `Event` out), permissions, hooks, plugins, sessions and their signed trace |
| `lumo-tools` | The tools the model calls: files, commands, web fetch, memory |
| `lumo-llm` | Model providers, and the privacy guard that hides personal data before a request leaves |
| `lumo-tui` | The screen: `app.rs` is the interactive program, the other files are panels and widgets |
| `lumo-cli` | The program itself: flags, subcommands, wiring the crates together |
| `lumo-auth`, `lumo-account`, `lumo-crypto`, `lumo-mcp`, `lumo-connectors`, `lumo-trace`, `lumo-telemetry` | Sign-in, encryption, MCP servers, connectors, the trace, and the (disabled) telemetry types |

The front end and the agent only talk through two channels: the front end sends `Control`
messages, the agent sends `Event` messages. Nothing in the screen reaches into the agent.

## Where Owl's additions live

Owl adds files rather than rewriting Lumo Code's. Where a Lumo file had to change, the change is
small and named in `CHANGES.md`. The big files (`agent.rs`, `app.rs`) are Lumo's own and are
left whole on purpose: splitting them would make every later merge from upstream a fight.

| Area | Files |
|---|---|
| Safety around commands | `lumo-tools/src/sandbox.rs` (operating-system sandbox), `secret_env.rs` (no secrets in a command's environment), `secretscan.rs` (no secret committed or pushed), `scratch.rs` (private scratch folder), `lumo-core/src/untrusted.rs` (results from outside places are data, not orders), `auto_review.rs` (auto mode's reviewer), `private_files.rs` |
| Tools | `lumo-tools/src/background.rs` (background commands), `notebook.rs` (Jupyter), `office.rs` (Word, Excel, PowerPoint text), `lumo-core/src/todo.rs` (task list) |
| Agents | `lumo-core/src/agents.rs` (agents from files), `worktree.rs` (a git worktree per run), `nested.rs` (instructions for one folder) |
| Other agents' data | `lumo-core/src/foreign.rs` (resume a session from another coding agent), `import.rs` (`/import`) |
| Documents | `lumo-core/src/doc_scripts.rs`, `lumo-core/src/builtin/documents/anthropic/` (Apache-2.0 skills, with their licence; see `NOTICE.md`), `lumo-cli/src/doctools.rs` |
| Several sessions | `lumo-cli/src/hub.rs`, `lumo-tui/src/orchestrator.rs`, `dashboard.rs`, `agentview.rs` |
| Screen features | `lumo-tui/src/app/owl.rs` (slash commands Owl adds), `picker.rs`, `settings.rs`, `effort.rs`, `rewind.rs`, `goal.rs`, `btw.rs`, `vim.rs`, `statusline.rs`, `keymap.rs` |
| Release check | `lumo-cli/src/release_check.rs` (tells you; never installs) |

## Rules that shape the code

- **Plugin compatibility.** Names, paths, fields, events, exit codes and environment variables
  that Lumo Code defines are never renamed or removed; Owl only adds. `LUMO_CODE=1` stays, with
  `OWL_CODE=1` beside it, and `~/.lumo` / `$LUMO_HOME` stay the data folder.
- **No telemetry, no self-update.** Nothing is sent anywhere for statistics. The one network
  check Owl makes of its own accord is the optional, off-by-default release check.
- **Anything that can run or write is checked in one place.** Tool calls go through
  `lumo-core/src/permissions.rs`; a new tool that touches files adds itself to the path guard
  there, and a new built-in tool is listed in `lumo-telemetry`'s tool names (a test fails if not).
- **A new slash command** is a row in `lumo-tui/src/complete.rs` (`COMMANDS`) and a case in
  `app.rs` `command()`; Owl's own handlers go in `app/owl.rs`. Commands that need the program
  rather than the screen go through the `Commands` trait (`lumo-tui/src/commands.rs`), which
  every wrapper must forward.
