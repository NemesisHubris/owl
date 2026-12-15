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
- Lists (`/sessions`, `/skills`, `/plugins`, `/hooks`, `/music`) and `/config` open as a short panel at the bottom, where the prompt was, with the conversation still visible above (they used to take the whole screen).
- Other names for a command (`/resume` and `/continue` for `/sessions`, `/diff` for `/review`, `/branch` for `/fork`, `/cost` and `/stats` for `/usage`, `/permissions` for `/mode`) are found by typing them but never listed as their own rows: the menu shows the command's own row marked "also /resume".
- New `/music`: a list of the nine playlists of the YouTube channel Neumes and Tunes (sacred chant), opened in the browser. The links are fixed in the program (`MUSIC` in `crates/lumo-tui/src/app/owl.rs`).
- The spinner's phrases are plain, owl-themed words ("Hooting softly", "Gliding through your files") instead of coding jargon; "Compacting the conversation" and "Connecting MCP servers" read "Tidying up the conversation" and "Plugging in your tools".
- (Undone later the same day; see "Back to the big pixel owl" below.) The start-up screen is compact, in the style of Claude Code's: a small pixel owl (it blinks) with five short lines beside it, a line of notes, and four buttons (Resume, Settings, Music, Help) you can click when the mouse is on. The long `[Version]`, `[Model]` ... list is gone; `/status` shows the same facts.
- No emoji: the shield, padlock and chain symbols in the screen and the status line became words (`U2L encrypted`, `N steps`, `Privacy mode on`).
- New colours (`crates/lumo-tui/src/theme.rs`): Owl's amber instead of Lumo's purple, soft green, rose and peach for ok, error and warning, and a calmer grey for secondary text. The values are from the Catppuccin Mocha palette, whose contrast was designed for dark terminals; the light theme has darker versions.
- The slash menu bolds the letters you typed in each name (only when they all fall in the name).
- New flags that other agents use, mapped to what Lumo already has: `--yolo` (also `--dangerously-skip-permissions` and `--dangerously-bypass-approvals-and-sandbox`) is `--mode yolo`; `--full-auto` is `--mode auto-edit`; `--permission-mode default|acceptEdits|plan|bypassPermissions`; `--effort off|low|medium|high|xhigh|max` (any level but `off` turns `--reasoning` on, since Lumo only thinks on or off); `--output-format` for `--output`; `--cd` for `--cwd`; `--search` for `--web-search`. The examples in `owl --help` say `owl`.
- Tests and snapshots for the menu and `/skills` were updated for the new behaviour.

## Build status

Builds and passes its whole test suite in a Rust container (`cargo build`, `cargo test --workspace`).

## 2026-12-10 (later)

- Back to the big pixel owl and the `[Version]`, `[Model]` ... list on the start screen, as before the compact try. The buttons under it are written the same way (`[Resume] [Settings] [Music] [Help]`) and click when the mouse is on.
- `/config` applies what you changed when you close it, and prints no note for each change (errors and the yolo warning still show). The Sound row is gone from it.
- `/sound` is out of the command menu and `/config`; typing it still works (it is Lumo's command, so it stays for anyone who has it in a script).
- `/music` now picks a random song from the nine Neumes and Tunes playlists and opens it in the browser inside its playlist, so it plays on. `/music list` shows the playlists to choose from. The video ids are fixed in the program.
- A word such as `/tmp/x/y` that starts with a slash and has another slash in it is text, not a command: no command menu, and it is sent as a message.
- The search screen stops looking after 1.5 seconds or 100,000 files and shows what it has, so a search from a home folder no longer freezes the chat.
- Changing the theme redraws the start screen in the new colours.
- New permission mode `auto` (`--permission-mode auto`, `/mode auto`, shift+tab, `/config`). Reads and file edits run freely, as in auto-edit. Every other action is first sent to a second model call that judges it and answers allow or block; a block tells the agent why and runs nothing. The reviewer sees only what you typed and the action itself, never what the agent read or said, gets the action as data between random markers, and must answer in one exact JSON shape; no answer, a wrong shape or 45 seconds without one means you are asked. Three blocks in a row, or twenty in all, send the session back to `ask`. Commands that only read and name nothing private skip the review; blanket allow rules (`bash__run(*)`) and "always" do not skip it; the gate for destructive-looking commands still asks you directly. Idea from Claude Code's auto mode, written from its published description. Each reviewed command costs one extra model call.
- `/config` shows a short sentence for the current permission mode and theme, and the mode lists use one shared sentence per mode.
- `--subagent-model` and `--auto-model` (also `LUMO_SUBAGENT_MODEL`, `LUMO_AUTO_MODEL`, and `"subagent_model"`, `"auto_model"` in `config.json`; `"auto_model"` also in `permissions.json`): the model for the `agent__explore` subagent and for auto mode's reviewer, when they should not be the session's. Auto mode also remembers actions the reviewer allowed until you write another message, and reads your last 10 messages instead of 20.
- In full screen the menu under the prompt is only as tall as its choices (no blank rows above them) and a blank row sits under the status line. Inline mode keeps the fixed slot Lumo Code's tests rely on.
- A prompt a command wrote for the agent (`/vet fix`, `/init`, `/recap`) shows in the conversation as the command, not as pages of text.
- Changes made in `/config` no longer print a confirming note (turning privacy off still does).
- README: an "About Owl" section.
- `/details compact | regular | full` (the settings panel too) replaces the on/off switch: compact folds a run of tool calls into one line (click it, or ctrl+o, to open), regular keeps one line per call, full shows every call with its output. `on` and `off` still work.
- One rule for what a slash command prints: up to 8 lines go into the conversation; more opens in the scrolling panel (j/k, space, q to close), so `/help` and the like no longer fill the chat.
- Text with no colour of its own is drawn in a clear white on the dark theme (near black on the light one) instead of the terminal's default grey.
- `/reload` shows one line when it finds many warnings (`/vet` lists them) and a shorter summary.
- `--effort` now reaches providers other than Lumo, in the field each one uses: `reasoning_effort` (OpenAI, Gemini, Ollama, DeepSeek, Groq and your own providers) or `reasoning: {effort}` (OpenRouter); Anthropic's and LM Studio's chat endpoints have no such field, so nothing is sent. Set `"effort"` in a provider of `providers.json` to `reasoning_effort`, `openrouter` or `none` to change that. Without `--effort` nothing about thinking is sent. A model that answers the field with an error is told so once and asked again without it.
- New provider presets: `gemini`, `deepseek`, `groq`.
- A `turn_end` hook that keeps saying the task is not finished is cut off after 3 rounds (as before), and now the user is told; the hook's input also carries `stop_hook_active`, true on the second and later rounds, so a hook can stand down.
- README: a notice that Owl is beta software (removed again for 1.0.0).
- README rewritten for Owl: what it adds (new commands, options, the auto mode), build steps, and the status (beta, no release yet). Lumo Code's pictures, video and install text are removed from it, and screenshots of Owl replace them (`docs/img/owl-*.png`).
- `install.sh` and `install.ps1` now install Owl from this repository's GitHub releases (checksum checked) and stop with a message while there is no release. `update.sh`, `update.ps1` and `docs/install-from-folder.md`, which belonged to Proton's installer, are removed.
- `.github/workflows/release.yml`: builds Owl for Linux x86_64, macOS arm64 and Windows x64 and publishes a pre-release when a `v*` tag is pushed. It has not run yet.
- Typing a whole command name selects that command in the menu, so `/mode` then Enter is `/mode` and not `/model`. The `/mode` hint lists `auto`, and `/help` leaves room for the longest command name.
- Owl is dark only, and the theme code is gone: the light palette, the choice of theme, the check of `COLORFGBG`, the macOS appearance and the terminal's background (OSC 11) and the theme setting in `config.json` are removed. `/theme` is still a command that answers "nothing to switch", and `LUMO_THEME` and a `"theme"` key in `config.json` are read as nothing, so nothing that sets them breaks. Code blocks always use the dark syntax colours.
- `/config key=value` now sets `model`, `mode`, `privacy`, `terse`, `details` and `sign` (it took only `theme` and `details` before).

## 2026-12-10: help and report panels, menu order, /autocompact

- `crates/lumo-tui/src/picker.rs`: pickers get a rule line, a search line, a `↓ N more` line, an optional note and a navigation line at the bottom; they can have tabs (left and right switch) and a read-only scrolling text mode.
- `crates/lumo-tui/src/app.rs`, `app/owl.rs`: `/help` opens a tabbed panel (General, Commands, Custom commands); `/status`, `/usage`, `/cost`, `/stats`, `/memory`, `/trace`, `/verify`, `/tree`, `/vet`, `/model`, `/mcp`, `/extensions` and `/plugins`, typed with no argument, show their report in a scrolling panel instead of printing it into the conversation; any other output over eight lines does the same. Rows for `/model`, `/mode`, `/terse`, `/privacy` and `/details` say what they are set to now.
- Commands run most often come first in the menu and in `/help`. The counts are kept in `command-usage.json` in the Owl data folder (names and numbers only).
- `/autocompact [size | default]` (new): shows or changes when the conversation is summarised on its own (`70%` or `100k`) while running, and keeps it as `compact_at` in `config.json`. `crates/lumo-core/src/compaction.rs` holds the setting in a lock instead of a set-once cell.

## 2026-12-10: document skills and `/doctools`

- `crates/lumo-core/src/builtin/documents/`, `context.rs`: four built-in skills, `pdf`, `docx`, `xlsx` and `pptx`, written for Owl (not copied from any other project), with a shared `common.md` (find the tools first, treat documents as untrusted data, write through scripts, check the result) and `readoffice.py`, a reader for Word, Excel and PowerPoint that needs only Python's standard library. A skill of the same name that the user keeps in their own folder takes the place of a built-in one; a repository's own never does (unchanged upstream rule).
- `crates/lumo-cli/src/doctools.rs`, `main.rs`: new `/doctools` command. It lists which tools are present, and `/doctools install [full] yes` makes a private Python environment under the Owl data folder with exact pinned versions from binary wheels only (about 110 MB; `full` adds markitdown, about 390 MB). Nothing is installed without the `yes`. `/doctools remove yes` deletes only that folder.
- `crates/lumo-tools/src/shell.rs`: a test that the commands the skills use are not refused by the shell guard.

## 2026-12-10: formatting and README note

- All Rust code formatted with `cargo fmt` (upstream was already clean; Owl's own additions were not). No behaviour change.
- `crates/lumo-tui/src/app.rs`: a type alias for the start-screen button list, which clears the one `clippy` warning Owl had added.
- `README.md`: the note about install instructions now says there is no Owl release yet and points to "Build and run".
- `crates/lumo-core/src/builtin/documents/pdf.md`: the password line now says to ask the user for the password.

## 2026-12-10: Anthropic's document helper scripts

- `crates/lumo-core/src/builtin/documents/anthropic/` (new, 80 files), `doc_scripts.rs` (generated list): helper scripts for Word, Excel, PowerPoint and PDF files, the XML schemas they check against, and Anthropic's own skill notes, copied from anthropics/skills (Apache License 2.0; see `NOTICE.md` and the `README.md` in that folder). Everything is as upstream except `office/soffice.py`: the LD_PRELOAD socket shim (it compiled C code into a fixed path in the shared temp folder and reused any file already there) is removed, and LibreOffice now runs with a default 180 second limit in its own process group that is killed on timeout.
- `crates/lumo-cli/src/doctools.rs`: `/doctools install yes` also writes the scripts to `<Owl data folder>/tools/docs/skills/`; `pdf2image` (MIT, pinned) added to the installed packages because the PDF form scripts use it. `/doctools` status shows whether the scripts are there.
- The `pdf`, `docx`, `xlsx` and `pptx` skills carry Anthropic's SKILL.md as `upstream.md` (and `FORMS.md`, `REFERENCE.md` for PDF) and Owl's own text now points at the installed scripts, including the LibreOffice wrapper.

## 2026-12-10: a private scratch folder for each session

- `crates/lumo-tools/src/scratch.rs` (new): each Owl process makes its own folder, `<temp>/owl-<uid>/s<pid>-<random>`, mode 0700, and deletes it on exit. The parent folder is checked first (a real folder, owned by the user, closed to others; if not, there is no scratch folder and Owl behaves as before). A folder left by a crashed Owl is deleted by the next one to start, once its process is gone. `OWL_TMPDIR` moves the temp root.
- Shell commands get it as `TMPDIR` (and `OWL_SCRATCH`), the same for every command. The file tools may now write outside the workspace only there; reading the machine's shared temp folder works as before. The system prompt names the folder, and the "delete your scratch files" reminder skips it.
- Why: files in the shared `/tmp` can be planted or read by other programs and users, and Claude Code's changelog shows seven fixes from sandboxed and unsandboxed commands seeing different temp folders (see `research/claude-code-sandbox-agents.md`).

## 2026-12-10: agents defined in files

- `crates/lumo-core/src/agents.rs` (new), `agent__run` tool, `/agents` command: Markdown agent files, Claude Code's format, read from `~/.lumo/agents`, `~/.claude/agents`, and the project's `.lumo/agents`, `.owl/agents`, `.claude/agents`. Fields used: `name`, `description`, `tools` (Claude Code's tool names work), `disallowedTools`, `model`, `maxTurns`. A project's file never replaces one of the user's or the built-in `explore`, and a file that links outside the project is not read.
- An agent never has more power than the session that starts it: `ask` and `plan` give a read-only agent; `auto-edit` and `auto` give one that can edit but whose commands are refused (it can't ask, and auto mode's reviewer judges against what the user typed, which an agent hasn't seen); `yolo` gives both. Its file can't change that: `permissionMode`, `hooks` and `mcpServers` are ignored and `/agents` says so. Agents can't start agents, ask the user, or message other sessions. Agents that can change files run one after another.
- `ToolContext.permission_mode` (lumo-tools): the session's mode, so a tool that starts agents can cap them. `subagent::run_agent` is the loop `agent__explore` already used, now shared.

## 2026-12-10: the agent bar

- `Event::AgentStatus` and `AgentStatus` / `AgentState` (lumo-core `protocol.rs`): an agent started by `agent__explore` or `agent__run` reports its state, tool calls, tokens and last action through the call's progress channel (a marked line the agent loop turns into the event; the final state is no longer lost to a race with the call finishing). The old `↳` progress line stays.
- `lumo-tui`: a bar above the prompt with a row for each running or lately finished agent (five at most, then a count), a click on a row (full screen) or `/agent N` opens a panel with what that agent did, read from its own trace (`subagent::transcript`). `/agent` is new.

## 2026-12-10: `isolation: worktree` for agents

- `lumo-core/src/worktree.rs` (new): an agent file with `isolation: worktree` edits its own git worktree (under the cache folder, branch `owl/<agent>-<id>`), one for each task, so such tasks run together and can't overwrite each other or the project. When the agent ends the worktree is removed if git says it is clean and the branch is where it began; otherwise it is kept and the report names the folder, the branch and how to merge or drop it. Not a git repository, or no commit yet: the agent is not run (never run unisolated). Every git command runs with hooks, fsmonitor and `ext::` remotes off. Changes in the project not yet committed are not in the worktree. Read-only runs (ask mode) don't need one and run in the project.
- `AgentStatus.root`: where an isolated agent's session is kept, so the bar's transcript finds it. `/agents` lists "own git worktree".


## 2026-12-10: `/side`

- `Control::Side`, `Event::SideChanged` (lumo-core `protocol.rs`), `/side [question]` and `/side end` (lumo-tui): a read-only side chat branched from the current session (`Session::fork` at the head). The agent goes to plan mode and refuses any other mode, offers the model no `agent__*` tools, and adds a paragraph (`prompt::SIDE`) to the system prompt of each request saying it is a side chat that can't change anything. A `side` entry in the new session records the parent (`session::side_of`), so resuming a side chat keeps it read-only. `/side end` relaunches into the parent session. The status line shows "side chat".

## 2026-12-10: `OWL_CODE=1`

- Hooks, MCP servers, extensions, the bash tool and mods now get `OWL_CODE=1` next to `LUMO_CODE=1` (which stays, so plugins written for Lumo Code keep working).

## 2026-12-10: the OS sandbox

- `lumo-tools/src/sandbox.rs` (new), used by `bash__run`: with `"sandbox": {"enabled": true}` in `$LUMO_HOME/config.json` (or `/sandbox on`), every command the model runs starts inside bubblewrap (Linux) or Seatbelt (`sandbox-exec`, macOS; written but not tested on a Mac). The disk is read-only except the project folder and the session's scratch folder (and any `writable` folders the user lists); `.git`, `.owl`, `.lumo`, `.claude` and `.mcp.json` in the project stay read-only; `~/.ssh`, `~/.gnupg`, `~/.aws`, Owl's own home and other secret folders are empty; there is no network unless `network` is on; processes outside can't be seen (Linux). It fails closed: if the sandbox can't start, the command is not run. Settings are read from the user's config only, never from the project, on every command, so agents started by the session inherit them. `/sandbox [on | off | network on | network off | status]` and a row in `/settings`; the status line shows "sandbox".
- Not covered: the file tools (they have their own path checks), hooks, MCP servers, extensions and mods; there is no per-host network allowlist (all on or all off).

## 2026-12-10: folder trust

- A project's `AGENTS.md` / `LUMO.md` / `CLAUDE.md`, its `.lumo/memory.md`, its skills (`.lumo`, `.agents`, `.claude`) and its prompt templates are text the model reads as instructions, so a cloned repository could use them to steer it. They are now used only in a folder the user trusted (`lumo-core/src/trust.rs`: `folder_trusted`, `trust_folder`, `untrust_folder`, `folder_held`; `Context.folder_held` and `Context.held`). Until then the start-up notices say what was held back and the banner says "AGENTS.md not used: /trust". `/trust` lists what is there, `/trust yes` trusts the folder and reloads, `/trust off` takes it back; `lumo trust` asks the same. Folder trust is the folder, not the file's bytes (these files change all the time), unlike hooks, MCP servers and allow rules, which keep their per-file trust. The user's home folder is never held. `"trust": {"all_folders": true}` in `$LUMO_HOME/config.json` (never a project file) trusts every folder.

## 2026-12-10: untrusted tool results in tags

- `lumo-core/src/untrusted.rs` (new): the result of a tool from outside (a web page, an MCP server, a command that fetched from the network) reaches the model between `<untrusted id="…" source="…">` and `</untrusted id="…">` tags with a random id, as pasted text already did; a result can't close the block early or pass for a note, and Lumo Code's own note about it follows the block. The system prompt has one rule about the tags. The trace keeps what the model got, so a resumed session sends the same; the screen shows the page without the tags. (Hidden characters were already stripped from results.)

## 2026-12-10: security fixes from the audit (F5, F6, F7, F8, F11)

- F5: session transcripts are created mode 0600, and the project's session folder and `sessions` mode 0700 (`session.rs`), also for forks and for folders an earlier version left open.
- F6: the "dangerous command" check (`permissions::dangerous`) reads `/bin/rm`, `\rm`, `'rm'`, `command rm`, `env X=1 rm`, `nohup`/`timeout`/`nice`/`xargs` wrappers and `sh -c '…'` as the command they run.
- F7: a prefix allow rule with a `*` (`find *`, `git *`, `cargo test*`) no longer covers a command that runs another program through its arguments (`find -exec/-delete`, `git -c`, `cargo --config`, `env`, `xargs`, `sh -c`, `tar --to-command`, interpreters with `-e`/`-c`); only a rule that spells the whole command out does (`permissions::runs_through_args`).
- F8: resuming a session now refuses one whose checkpoints are signed by a key that is neither the key in its header nor this device's (`Session::open`).
- F11: the web fetch private-address list also covers 198.18.0.0/15, 240.0.0.0/4, IPv4-compatible, NAT64 (and its local-use prefix), 6to4 and documentation IPv6 addresses (`web::private`).
- F9 is the folder trust entry above; F12 stays as designed (the private scratch folder replaced the shared `/tmp` earlier); F10 is not reachable because the updater is off. F1 to F4 are fixed as well (guarded settings paths, build-file and memory writes, secret environment variables).

## 2026-12-10: more flags

- `--add-dir <dir>` and `/add-dir` (`lumo_tools::add_dir`, used by every path check; inside `/sandbox` the folders are writable); `--system-prompt`, `--system-prompt-file`, `--append-system-prompt`, `--append-system-prompt-file` (`Setup.prompt_replace`, `prompt_append`; they also apply after a reload); `--max-turns` (a `Budget` with no context clearing); `--allowedTools` and `--disallowedTools` with Claude Code's rule names (`agents::rule_from_claude`); `--worktree [name]` (the agents' worktree code, removed at exit when nothing changed); `--sandbox` (`OWL_SANDBOX=1`).

## 2026-12-10: /effort and /cd

- `/effort [level]` sets the thinking level in a session (`Control::SetEffort`, `Event::EffortChanged`, `Provider::effort`/`set_effort`; the level is shared by clones of the provider and recorded as an "effort" entry). `/cd <folder>` ends the session and starts Owl again in that folder (`Exit::Cd`; `--worktree` and `-C` are not carried over).

## 2026-12-10: /statusline and /vim

- `/statusline` (`lumo-tui/src/statusline.rs`): a user command's first output line replaces the status line; config key `statusLine`, as Claude Code's. `/vim` (`lumo-tui/src/vim.rs`): a normal/insert mode layer over the prompt editor; config key `editorMode`.

## 2026-12-10: /import and your own instructions

- `/import [claude | codex] [yes]` (`lumo-core/src/import.rs`, `lumo_tools::config::edit_file`): plans first, copies skills, commands, instructions and MCP servers, never overwrites. New: `AGENTS.md` / `LUMO.md` in `$LUMO_HOME` is the user's own instruction file for every project (`prompt::user_instructions`).

## 2026-12-10: pick up another agent's session

- `/resume claude|codex [words|id]`, `/resume-claude`, `/resume-codex` (`lumo-core/src/foreign.rs`): reads that agent's newest session for the folder and hands the model a summary to continue from. Also `/resume last` and `/resume <words>`; `/continue` alone goes to the newest other session.

## 2026-12-10: /context, /loop, /history, /edit-prompt

- `/context` (`Control::ContextReport`, `Event::Context`), `/loop` (timer in the main loop, shared with `/statusline`), `/history` (prompt history picker), `/edit-prompt` and ctrl+g (`release_terminal` / `retake_terminal` / `external_edit` in `lumo-tui/src/lib.rs`). Other names: `/doctor` for `/vet`, `/info` and `/session-info` for `/status`, `/settings` for `/config`. The menu now lists `/import`, `/resume-claude` and `/resume-codex`, which were missing from it.

- The `/config` panel has a row for vim editing (and the sandbox row from before is in the README's list).

- `/resume claude|codex`: the handoff now asks the model to name the session so the user can see whether it is the right one, summarise the project and where the work stopped, check the folder, and propose the next step without changing anything; the conversation shows the command and the first request, not the whole record (`foreign::handoff_label`).

- `/resume claude|codex`: the handoff carries every request the user made (up to about 28,000 characters); past that it keeps the first three and the newest ones and says how many in the middle were left out, instead of only the last 14.

- The working line names what the agent is doing from the tool calls in flight ("Reading src/auth.rs", "Running cargo test", "... and 2 more") instead of a rotating owl phrase, and goes back to the phrase when no call is running. It uses no extra model call (`App::activity`).

- `docs/CONFIG.md`: new page listing every key Owl reads from `config.json`, what it does and which command writes it. README links to it.

- `/rewind` opens a two-step panel (`crates/lumo-tui/src/rewind.rs`): pick one of your messages (each shows the files and lines the tools changed since), then restore code and conversation, conversation, code, summarise from there, or summarise up to there. Files come back from the originals the engine already keeps for review (`changes::changes_after`, `revert_all`); a conversation restore branches the session, clears the screen and replays the history up to that point, and puts the message back in the prompt. Esc twice on an empty prompt opens it. `Control::{RewindList, Rewind, Summarize}`, `Event::{RewindPoints, Restored, Cleared}`; a compaction entry may carry `keep_head` (a summary of the end of the conversation).

- `/fork [name]` (and `/branch`): the new session is named after its source with "(Branch)" (or the given name), which shows on the rule above the prompt; its note says how to go back; `/sessions` lists a branch under the session it came from (`nested` in `app/owl.rs`).

- `/dashboard` (ctrl+\): several sessions run in one program (`crates/lumo-cli/src/hub.rs`, `crates/lumo-tui/src/orchestrator.rs`, `dashboard.rs`); the dashboard lists them by status, starts new ones (optionally in a git worktree), opens, stops, pins, renames and closes them. 2026-12-10.
- Compaction shows a full-width divider with the token change at its point, and a sweeping bar on the working line while the summary is written (`app.rs`). 2026-12-10.
- /rewind marks messages from before a compaction, offers "Branch from the summary instead", and every fork note says roughly how many tokens the branch starts with (`Event::Forked.tokens`, `RewindPoint.before_compaction`). 2026-12-10.

- `/btw <question>`: side questions in a panel beside a running task (`Control::Btw`, `Event::BtwText/BtwDone/BtwError`, `crates/lumo-tui/src/btw.rs`); the request reuses the main prompt prefix, allows no tool calls and records nothing. 2026-12-10.

- Commands the model runs no longer get environment variables whose names look like secrets (`crates/lumo-tools/src/secret_env.rs`); `shell.pass_env` and `shell.keep_secrets` in the user's config adjust it. 2026-12-10.
- Privacy guard: also hides xAI, Groq, Perplexity, Replicate, Fireworks, Databricks, SendGrid, DigitalOcean and Shopify keys, and any value of an environment variable whose name looks like a secret (`EnvSecrets` in `recognize.rs`). 2026-12-10.
- Permissions: a write into the settings folder is caught when its name is quoted, escaped, patterned (`~/.lum?`) or built from a variable; in auto-edit and auto modes, writes to build and CI files and to memory ask unless a rule names them (`build_runner` in `lumo-tools/src/path.rs`, `Rules::decide`). 2026-12-10.
- Transcript (ctrl+o): calls show in a shorter form (title plus the last lines of output) and open on a click, or all at once with `d`; the mouse wheel scrolls it; tool names, your messages and results have separate colours. 2026-12-10.
- `/resume` is the one command for going back to a session: alone it lists Owl's own; `/resume claude`, `codex`, `grok` or `opencode` lists that tool's sessions for this folder and carries one on (grok is read from its session folder, opencode through its own `session list` and `export` commands, read-only); `/resume lumo` is the same list, as official Lumo Code uses the same folder. `/resume-claude`, `/resume-codex` and `/sessions` still work and are no longer separate menu rows. 2026-12-10.
- `/side` is now another name for `/btw`, one command that answers a question from the conversation in a panel. 2026-12-10.
- ctrl+v pastes whatever the clipboard holds: files copied in a file manager (images attach, other files become @"path" mentions), then an image, then text; it also pastes into list searches, question boxes and the side panel. 2026-12-10.
- A project's personal settings (`.lumo/permissions.json`, `privacy.json`, `config.json`, `memory.md`, `mcp.json`) are added to the repository's local exclude list (`.git/info/exclude`) when a session starts, so they are not committed by accident. 2026-12-10.
- Background commands: `bash__run` takes `run_in_background`; ctrl+b moves the command that is running to the background and the turn carries on; `bash__task_output` and `bash__task_stop` read and stop a task; `/tasks` lists them for the user; the model and the user are told when one ends; Esc does not stop a background task, quitting does. 2026-12-10.
- `/config` is now the one settings screen: grouped rows (models, safety, conversation, display), each with a plain explanation, scrolling, written to `config.json`; it adds the subagent model, the auto-mode reviewer model, thinking effort, summarise threshold and mouse selection. The commands for settings that are set once (`/terse`, `/vim`, `/sign`, `/autocompact`, `/details`, `/sandbox`, `/effort`) still work but only show in the menu once typed. 2026-12-10.
- `/effort` opens a slider (off, low, medium, high, xhigh, max) with a line on what each level does: left and right move, enter keeps it for new sessions too (`effort` in config.json), `s` for this session only, esc cancels; `/effort high` still sets it directly. 2026-12-10.
- "Add a server" in `/mcp` and `mcp add` no longer carry a built-in list of ready-made servers or a Mail setup check, so there is nothing of that kind to keep up to date: you give a server's URL or the command that starts it. Servers already in `mcp.json` keep working. 2026-12-10.
- New `mode` setting (the permission mode a new session starts in; `yolo` is never read from the file) with a row in `/config`. 2026-12-10.
- Fewer overlapping commands: `/remember <note>` is now `/memory <note>` (the old name still works), `/trace` is part of `/verify` (it also prints where the trace is stored; the old name still works); the `/mcp` line no longer names ready-made servers. 2026-12-10.
- When a session starts in a folder where another Owl session is working right now, it says so (with the other session's name and how long ago it started) and points to `/dashboard` and `/peers`. 2026-12-10.
- The privacy guard also masks birth dates written after a word like "born" or "DOB", street addresses, and the account name in home folder paths; the privacy page lists what it still does not hide. 2026-12-10.
- New tool `config__set`: the model can change a short list of the user's settings (model, subagent model, auto-mode reviewer model, effort, starting mode, summarise threshold, mouse selection) for new sessions. Every change asks first, in every mode except yolo; the sandbox, trust, plugins, status line command and telemetry cannot be changed this way, and yolo is never saved. 2026-12-10.
- Settings now last: `/terse`, `/details` and `/effort <level>` are saved to `config.json` and apply to the next start (`terse`, `details`; `effort` was already read), and the permission mode row in `/config` is kept for new sessions (yolo never). New "Context size" setting (`context_window`) for providers that do not report their size; the model list now also reads `max_input_tokens` (Anthropic), `max_model_len` and `context_window`. 2026-12-10.
- README brought up to date: one `/resume`, `/btw` with `/side`, `/tasks` and ctrl+b, ctrl+v, the settings screen and slider, privacy additions, and a "Not done yet" list. 2026-12-10.
- Lumo's server-side web search is on by default (it was off unless `--web-search` was given). `--no-web-search`, `"web_search": false` or the `/config` row turns it off. The session now counts as having read the web only once a search actually ran, not from the start, so commands are not confirmed in every session. New `/code-review` and `/security-review` commands. 2026-12-10.
- Prompt: the default prompt now says changes already in the working tree are the user's, no commit or push unless asked, fix the cause and never weaken a test, add a test for changed behaviour, and comment only the non-obvious; and it asks for a one-line note before long work instead of saying nothing about tools. `/init` is rewritten to read the README, build files, CI and older instruction files first and write only what an agent would get wrong. Auto mode's reviewer also judges the destination and payload of anything sent over the network, publishing, and dumping the environment. A folder's own `AGENTS.md` reaches the model with the first file it touches in that folder (trusted folders, once per session). 2026-12-10.
- DeepSeek with tools: the model's thinking behind its tool calls is sent back with them for the rest of that turn (kept in memory only, masked by the privacy guard, never saved with the session; DeepSeek's thinking mode refuses a request without it). 2026-12-10.
- `/resume claude|codex` shows the last requests and the last reply it is about to hand to the model. 2026-12-11.
- Setup is shown once: finishing it or skipping any of it marks it done (`"onboarded": true` in `config.json`), and Skip on a question goes on to the next one. Its questions are how to reach a model, privacy mode (and the names-and-places model when it is on), the helper models, how careful Owl should be (ask, edit freely, Auto, read only), the sandbox, and copying the setup of Claude Code or Codex; each can be changed later in `/config`, `/login`, `/setup`, `/privacy`, `/mode`, `/sandbox` and `/import`. Skipping the model choice starts Owl without a model and says how to get one. 2026-12-11.
- New `/setup`: choose how Owl reaches a model with the screen closed, then Owl starts again. `/login` was already there. 2026-12-11.
- `/privacy download-model` downloads the names-and-places model from inside a session (English only, about 117 MB) and switches it on for new sessions. The "Download it now?" question at start is gone. 2026-12-11.
- Argument menus: after the command and a space, `/sandbox`, `/vim`, `/effort`, `/music` and `/privacy` list their words (the one in force first), and any command that takes typed text shows what to type. 2026-12-11.
- Pages of text such as `/context` are as tall as their text instead of the whole screen; the working line has a blank line above and below it. 2026-12-11.
- Key bindings are read from the `"keybindings"` object of `config.json` (a `keybindings.json` is still read when `config.json` has none). `config__set` accepts mode `auto`. 2026-12-11.
- `owl update` now installs the newest Owl release (or `--version X`, with `--force` to go back) from the GitHub release: it checks the download against its `.sha256` file, checks that the new program runs, then swaps it in. It only runs when you type it; nothing updates by itself. The installers also say when another `owl` earlier in the PATH would run instead, and the Windows installer moves a running `owl.exe` aside so a reinstall works. 2026-12-11.
- New `/release-notes` shows this file inside Owl, newest section first; the settings confirmation for the `config__set` tool no longer says "this this". 2026-12-11.
- New provider presets: `xai` (https://api.x.ai/v1, key in `XAI_API_KEY`) and `mistral` (https://api.mistral.ai/v1, key in `MISTRAL_API_KEY`); no thinking-level field is sent to either. 2026-12-11.
- Subagents in the bar open into a panel (`crates/lumo-tui/src/agentview.rs`): what the agent has done so far, a line to message a running agent, ctrl+s to stop it, ctrl+x to close it, esc to go back (`subagent::{stop, tell}` in lumo-core). 2026-12-11.
- Mouse: with mouse on in full screen, a click chooses a row of any open list (the help tabs and their names, `/resume`, `/skills` and the other pickers), a setting in `/config` (changes it to the next value), a message or choice in `/rewind`, a level on the `/effort` slider (a second click on the chosen level saves it), and an entry of the command menu. 2026-12-11.
- The file tool (`filesystem__fs_read`) reads `.docx`, `.xlsx` and `.pptx` files as text without Python (`crates/lumo-tools/src/office.rs`, using the `zip` crate already in the build): paragraphs, cells by row with their formulas, slides in order with notes; offset and limit page it. The document skills say so. 2026-12-11.
- Release workflow and installers also build and pick Linux ARM (`aarch64-unknown-linux-gnu`), Intel Mac (`x86_64-apple-darwin`, built on the Apple Silicon runner) and Windows ARM (`aarch64-pc-windows-msvc`); none of the workflow has run yet. 2026-12-11.
- `docs/kb/getting-started.md` rewritten for Owl: how to install (build from source, installers for the day there is a release), no Proton installer or updater, `owl` instead of `lumo`. The other pages in `docs/kb/` are still Lumo Code's own words. 2026-12-11.
- `/goal <text>` now keeps going until a review says it is done: after each turn a no-tools side request (the one `/btw` uses, nothing saved) asks the model, as a reviewer, whether the evidence in the conversation shows the goal is met; done ends it, "continue" sends the next step, blocked and paused end it with the reason; at most 8 reviews, esc pauses it, `/goal` shows it and `/goal off` drops it. The reviewer text follows the idea of opencode's goal judge, worded anew. 2026-12-11.
- `/context`, `/peers`, `/tasks`, `/trust`, `/sandbox`, `/permissions` and `/info` show their report in a panel that closes with esc (like `/status`), instead of in the conversation. 2026-12-11.
- Click a row in `/mcp` (servers, a server's actions) and in the sessions dashboard, and the mouse wheel scrolls full-screen views (pagers, review, `/mcp`); the `/mcp` hints no longer name Slack, Atlassian or Proton Mail (Owl keeps no server list). 2026-12-11.
- The research subagents (`agent__explore`) take `run_in_background`: they start as a background task, the agent carries on, is told when they finish, reads the reply with `bash__task_output` and can stop them with `bash__task_stop` (they also show in `/tasks`). Esc does not stop them. 2026-12-11.
- New tool `doctools__setup`: the model can ask to install the private Python environment for the document skills; it is shown as a normal approval prompt (what, where, how big) and nothing is installed without a yes. `/doctools install` still works by hand. 2026-12-11.
- `/permissions rules` lists the allow, ask, deny and read rules (your own `permissions.json` and the project's, and whether the project is trusted); `/permissions allow|ask|deny <rule>` and `/permissions remove <list> <rule>` change your own file and reload. `/permissions` alone and `/permissions plan` still choose the mode. 2026-12-11.
- Subagents now look and work like the list in Claude Code: the agents are listed under the prompt (`main`, then a row per agent with its task, time and tokens); ↓ on an empty prompt moves into the list, ↑ ↓ choose, enter opens an agent, `x` stops it; a click on a row opens it too. An opened agent fills the screen with what it did, a box with its task on the top rule (`Message @agent…`), and the list underneath to move to another agent or back to `main` (enter on it, or esc). ctrl+s stops and ctrl+x closes the agent you are in. 2026-12-11.
- First beta release `v0.6.2-beta.1` published by the release workflow (Linux, macOS, Windows; x86_64 and ARM; checksums beside each file); README says how to install it. 2026-12-11.
- New tool `todo__write` and command `/todos`: the model keeps a task list for work with several steps, shown above the prompt with a count (done, in progress, waiting) and updated as it goes. It needs no approval, works in plan mode, and subagents do not get it.
- New command `/login`: sign in (or sign in again) from inside Owl, as `owl login` does. The sign-in link is shown in the conversation at once and the result when it is done.
- `/plugins` takes `add`, `remove`, `update`, `enable` and `disable`, so plugins can be managed inside a session (the same work as `owl plugin`; a running session picks changes up with `/reload`).
- New command `/terminal-setup`: names the terminal and checks whether shift+enter reaches Owl as shift+enter, and says what to change if not (it edits no files).
- New command `/keybindings` and file `~/.lumo/keybindings.json`: add your own keys for the global shortcuts (the usual keys keep working).
- New command `/pr-comments [number]` (reads a pull request's review comments with `gh` and lists what to change) and `docs/CI.md` (running Owl read-only in a GitHub Actions pull request review).
- Jupyter notebooks: `filesystem__fs_read` shows a `.ipynb` as numbered cells, and the new tool `filesystem__notebook_edit` replaces, inserts or deletes a cell (it asks like a file edit; `NotebookEdit` in agent files and rules maps to it).
- The model can no longer commit or push a secret: before `git commit`, `git commit -a` or `git push` Owl scans what would go in with the privacy guard's secret patterns and refuses, naming the file and line (never the secret), in every mode.
- `/privacy report` (what the guard hid this session, by kind, never the values) and `/privacy deny list|add|remove` (the always-hidden words, kept in `privacy.json`).
- New hook event `notification`: runs when Owl is waiting for you (an approval or a question), with `kind` and `message`, so a hook can send a desktop notification. It runs in the background and cannot answer or block. Claude Code's `Notification` name is accepted.
- `owl update --check` says whether a newer Owl release exists and prints the install line; `"update_check": true` in `config.json` makes sessions look once a day. Off by default, only asks Owl's own releases page, never downloads or installs anything.
- Added ARCHITECTURE.md (where Owl's additions live and the rules behind them) and CONTRIBUTING.md.
- `owl schedule add|list|remove` and `/schedule`: run a prompt on a timer with the system scheduler (systemd user timer, launchd agent, Task Scheduler). Plan mode by default, auto-edit only if asked, never ask or yolo; the timer starts one fixed command; commands that add, remove or run a schedule need confirming when the model issues them.
- The sandbox can allow only some hosts: `"network": ["github.com", "*.crates.io"]` or `/sandbox network allow <host>` (Linux). Commands reach those names over HTTP and HTTPS through a filtering proxy that refuses IP addresses, `localhost`, other ports, and any name that resolves to a private, loopback, link-local or otherwise non-public address.
- At start, Owl says when another Owl session is already running in the same folder (name, busy or idle), since two sessions changing the same files can overwrite each other. It only sees Owl and Lumo sessions on this machine, not other programs.
- The system prompt now tells the model to make the smallest change that does what was asked, and when the obvious way is blocked to stop and say so instead of switching to a bigger workaround on its own.
- The file tool reads `.pdf` files as text, page by page, without needing pdftotext (the `lopdf` library, with limits on pages, text size and time; encrypted PDFs are refused).
- Windows: a path made with `canonicalize` no longer carries the `\\?\` prefix, so it compares equal to one that was never canonicalized; project instructions, skills and prompts are no longer reported as "linking outside the workspace" there.
- Windows tests: 25 tests are skipped there (listed in the README under "Not done yet").
- A `.gitattributes` makes text files check out with LF endings on Windows too, so the embedded key matches its test fixture there.

## 2026-12-11: sandbox for hooks, MCP servers, extension tools and mods

- `lumo-tools/src/sandbox.rs`: new `"also"` setting (`"sandbox": {"also": ["hooks", "mcp", "extensions", "mods"]}`) and `confine_part()`. With the sandbox on, the kinds named run inside the same sandbox as the model's commands (same folders, hidden secrets, network rules); the others run as before. If the sandbox can't start, the command is not run.
- Used where each kind starts a command: `lumo-core/src/hooks.rs`, `lumo-tools/src/extension.rs`, `lumo-tui/src/mods.rs`, `lumo-mcp/src/client.rs`. `/sandbox also <hooks|mcp|extensions|mods> on|off` sets it and `/sandbox` lists what is inside.

## 2026-12-11: smaller details in prompts and errors

- "Always" on a shell command (`a` in the approval box) now remembers that command and what follows it for the session (`cargo test` and `cargo test *`), not every shell command. Commands that run other programs through their arguments, interpreters, network and deleting commands, and anything with redirects, substitutions or several parts are remembered only as exactly that line. The box says "don't ask again for this command this session", and a note names what is remembered (`permissions::always_rules`, `agent.rs`, `app.rs`). Other tools keep the old whole-tool "always".
- Pressing esc while a steering message is waiting puts the text back in the input box (when the box is empty) and says it wasn't delivered.
- Sign-in, rate-limit and server errors from the model say what to do next; hitting the step limit says to send `continue`.
- `/vet` (and `/doctor`) also checks the setup: whether git is installed, and whether the sandbox can start when it is turned on (`vet.rs`, new "Setup" group).
- The approval box has a `t` key, "no, and say why": what is typed (enter sends, esc goes back) is sent to the model with the refusal (`app.rs`).
- `?` on an empty prompt opens the help screen (listed in its keys); two of Proton's approval-box snapshots now show the new `t` key (`snapshots/*.snap`).
- Plan mode ends with a choice: new tool `plan__exit` (engine-handled like `user__ask`, offered only where someone can answer, never to subagents). When the plan is ready the user picks to start with auto-edit, start with asking before each change, or keep planning; a yes switches the mode (`ask.rs`, `agent.rs`, `setup.rs`).
- ↑ on an empty prompt while Owl works takes back the newest message waiting to be sent (queued ones first, then steering ones) and puts it in the prompt to edit. New `Control::Unqueue` and `Event::Unqueued`; a message with images stays where it is.
- A rate-limit answer that carries a `Retry-After` header now says how long the service asks to wait (`lumo-llm/src/chat.rs`).

## 2026-12-11: setup questions can be skipped; installer; workflow versions

- `install.sh` and `install.ps1` install the newest release, a pre-release included, when no version is named.
- GitHub workflows use `actions/checkout@v7`, `actions/upload-artifact@v7` and `actions/download-artifact@v8`, which run on Node 24 (the old ones print a Node 20 deprecation warning).

## 2026-12-11: plain words, subagents in auto mode, your own models and services

- A subagent in auto mode runs commands too, each checked by the auto-mode reviewer, which is given what the person typed to the session (not the task the model wrote): `child_mode`, `Rules::reviewer_messages`, `ToolContext::person_said` (`crates/lumo-core/src/agents.rs`, `agent.rs`, `permissions.rs`, `crates/lumo-tools/src/lib.rs`). Before, it could only edit. In `auto-edit` mode it still edits only, in `ask` and `plan` mode it reads.
- The text of the Subagent model setting (`/config`) says what a subagent is.
- `/model add <name>`, `/model remove <name>`, `/model restore`: `custom_models` and `hidden_models` in `config.json` (`lumo_core::listed_models`, `lumo_tools::config::names` and `set_name`).
- Setup has a choice, Another service, to add a service by its web address, with a key if it needs one, and `/provider` lists the services and removes ones you added (`crates/lumo-cli/src/onboarding.rs`, `account.rs`).
- The setup questions, the `/config` hints, the slash-menu lines and the messages about keys, privacy, the sandbox and helpers are written in plainer words, and say what happens if you skip.
- Yolo mode asks about nothing: the checks that still asked in it (destructive-looking commands, files that run on their own, Owl's own settings, hidden characters, what was read from the web, a changed tool definition, `ask` rules) no longer do. A rule that forbids a call still stops it. In auto mode the same cases go to the reviewer first, with the reason they were flagged, and the person is asked only if it cannot decide (or a tool definition changed). The reviewer allows a web search or a public page that carries nothing private (`crates/lumo-core/src/permissions.rs`, `agent.rs`, `auto_review.rs`).
- Messages that told you to run `lumo login`, `lumo trust` and the like now say `owl`, the name of the program.
- `owl config` lists every setting in `config.json` with its value and what it does; `owl config set <name> <value>`, `unset <name>`, `edit` (opens your editor, keeps `config.json.bak`, and says if Owl can't read the result) and `path` (`crates/lumo-cli/src/settings_cmd.rs`). A wrong value is refused in words and a typo in a name gets a suggestion. `docs/CONFIG.md` lists `keybindings`, `update_check` and `onboarded`, and `mode` can be `auto`.
- The footer and start screen say "Encrypted to Lumo" in place of "U2L". Setup asks how big an added service's model memory is (`context_window` in `providers.json`).
- The README is shorter: a three-line notice, one install line, and one short line for each command and option. The long descriptions moved to `docs/COMMANDS.md`; Windows install and building moved to `docs/BUILD.md`.
- Messages that called the program "Lumo" or "Lumo Code" now say "Owl": the yolo warning (which also now says that none of Owl's own safety checks run), questions from the model, the tab title, `owl update`, trust, setup-check and MCP messages, and the hunt's posts. Lumo the service, Lumo Desktop, the Lumo account and its API are still called Lumo. Left as they were: the `[Lumo Code note: …]` marker the model sees, the keychain and API key names, titles of conversations saved to a Lumo account, and the macOS app bundle name.
- `"past_sessions": false` in `config.json` (`owl config set past_sessions false`) stops the model from searching or reading earlier sessions with `sessions__search` and `sessions__read`; it can still look back in the current session. On by default, as before.
- The sandbox is clearer: setup offers it with the internet allowed or without, the start screen has a Sandbox line that says whether commands can use the internet, and `/config` has a Sandbox internet row beside the Sandbox row.
- Setup asks whether the model may look at your earlier sessions, and `/config` has an Earlier sessions row (`past_sessions`).
- The model is told the permission mode and the sandbox (and whether commands have internet) whenever they differ from the usual, so it doesn't take a chat message for a mode change. The prompt asks it to answer in the person's language.
- Auto mode's reviewer blocks downloading or installing something other than what the person named (a substitute or "similar" one), and a way of reaching a goal that has side effects nobody asked for. The prompt tells the model to get exactly what was named, stop when only something similar exists, and ask when a request could mean two different downloads.
- In auto mode the reviewer now also sees the questions the model asked the person and the answers they picked, so an answer like "allow it" counts as approval for what the question plainly says.
- When auto mode's reviewer would block an action, you are now asked, with its reason, instead of the action being refused. The reviewer also allows saving a file or package the task needs from its official source, and low and medium risk actions that serve the request. The prompt asks the model to treat the request as a checklist, keep going when an attempt fails, say something is done only when a tool result shows it, answer questions without editing, fix what the user points out, never invent URLs, flags or names, and end with a message that stands alone.
- `/grill-me`: Owl asks questions one at a time, with a recommended answer first, until the task is clear. Auto mode's reviewer now also reads what the agent ran just before, and does not ask again about an action you already approved. The prompt asks the model to run the project's own checks before saying done, to leave processes it did not start alone, and to hand back what you said you would check yourself.

## 2026-12-12: Owl 1.0.0

- Version `1.0.0`, prepared as the first official release. Owl has its own version numbers from here; the API is still told the Lumo Code version it is based on (`lumo-auth/src/lib.rs`).
- The release workflow takes its title and notes from `docs/releases/`, marks a normal tag as the latest release, and both workflows can also be started by hand.
- README, install notes and help pages no longer describe Owl as a beta or as unreleased.

## 2026-12-14: fewer false matches in the privacy guard

- `crates/lumo-llm/src/privacy/recognize.rs`: US SSNs and phone numbers without a `+` are masked only when a nearby word says what they are. Numbers in the 555 area code, role mailboxes (`info@`, `admin@`, `test@` and the like), private IPv4 addresses, and short hex or hex named as a commit or colour are no longer masked. `docs/kb/privacy.md` lists what is left alone.

## 2026-12-14: privacy guard on by default, and a way to show the model one value

- `crates/lumo-cli/src/privacy.rs`, `onboarding.rs`: the privacy guard starts on unless `privacy.json` says `"enabled": false`.
- `crates/lumo-llm/src/privacy/reveal.rs` (new), `mod.rs`, `lib.rs`, `hermes.rs`, `crates/lumo-core/src/reveal.rs` (new), `agent.rs`: a `privacy__reveal` tool lets the model see one masked value once, with a reason. Keys, passwords and `deny` words are never shown. Requests are logged to `~/.lumo/privacy-audit.jsonl`. New settings `reveal_allow_kinds` and `reveal_deny_kinds`.
- `crates/lumo-llm/src/privacy/`: a secret is also hidden when written as base64, hex, URL or JSON escapes, reversed, spaced out or in one case. Environment values under names with `AUTH`, `COOKIE` or `PAT` are treated as secrets; names ending in `_PATH`, `_FILE`, `_URL` and the like are not.

## 2026-12-14: fixes

- `crates/lumo-llm/src/privacy/ml.rs`: with the name-finding model on, the program no longer aborts as it exits (`corrupted size vs. prev_size`).
- `crates/lumo-core/src/vet.rs`: `owl vet` no longer reports documented settings as unread.
- `crates/lumo-cli/src/main.rs`: `owl insights` takes `--days N` as well as `--since`.
- `docs/kb/privacy.md`: says that reserved example domains are not masked.

## 2026-12-15: fixes from a code audit

- `crates/lumo-llm/src/privacy/recognize.rs`: a deny term inside an email or key no longer leaves the rest unmasked: deny terms are settled after the other hits, the whole email or key stays masked, and it counts as a deny hit (never shown to the model). Overlaps are settled with a lookup instead of a pass over every kept hit.
- `crates/lumo-llm/src/privacy/mod.rs`: the sorted list of masked values is kept between calls and rebuilt only when a value is added. The name model's folder defaults to `models` in the data folder (`$LUMO_HOME`, else `~/.lumo`), not a path relative to the current folder.
- `crates/lumo-core/src/session.rs`: listing sessions parses only the first line, the name entries and the first message. A damaged line (such as a write cut short by a crash) is skipped instead of making the session unreadable; a session with a gap in the middle still fails verification. A failed write no longer moves the hash chain ahead of the file. An entry appended after a cut-short line starts a line of its own. No `expect` on the key folder's parent.
- `crates/lumo-cli/src/headless.rs`, `crates/lumo-core/src/subagent.rs`, `crates/lumo-cli/src/hunt_fix.rs`: an agent that panics is a failure: `owl -p` exits non-zero and says `ok: false`, and a subagent or fix run reports the error.
- `crates/lumo-tools/src/secretscan.rs`: the scan before a commit or push also sees a private key wrapped over many lines, the first push of a branch that has no upstream yet, and `git commit` inside `( )`, `$( )` or `sh -c "..."`.
- `crates/lumo-tools/src/fs.rs`, `crates/lumo-core/src/recall.rs`: file reads, writes, edits and session search run on blocking threads.
- `crates/lumo-core/src/hunt/mod.rs`, `crates/lumo-auth/src/sync.rs`: four `unwrap` calls that could panic return normally instead.
- `crates/lumo-auth/src/plan.rs`: accounts with more than one subscription are checked against the second subscription list, as upstream 0.6.7 does, so they are no longer told the API is unavailable.
- `crates/lumo-llm/src/privacy/reveal.rs`: tests for granting once, expiry, markers the model made up, the log and its failure.
- `crates/lumo-tools/tests_tmp.rs` (empty) deleted; the unused `rand` dependency of `lumo-auth` removed.
- `docs/kb/privacy.md`: says that environment values are read when the program starts.

## 2026-12-15: prompt rules and headless clarification exit

- `crates/lumo-core/src/prompt.rs`: three more system prompt rules: commit only when the user explicitly asks, follow `AGENTS.md`
  files in subdirectories for work there, and fix only the root cause of the stated problem.
- `crates/lumo-cli/src/headless.rs`: in `--print` mode, a first reply that asks for clarification (ends with a question, or says
  "clarify" or "unclear") with no tool run prints a clarification note to stderr and exits with code 2.

## 2026-12-15: config and vet checks

- `crates/lumo-core/src/vet.rs`: `owl vet` now flags settings of the wrong type (true/false, number, text, object), unknown fields inside object settings (sandbox, shell, trust, git, memory, keybindings), and HTTP MCP servers that cannot be reached.
- `crates/lumo-cli/src/settings_cmd.rs`: `owl config set` rejects unknown fields in object settings and warns when `subagent_model` or `auto_model` names a model Owl does not know.

## 2026-12-15: security fixes

- `crates/lumo-llm/src/privacy/recognize.rs`: the privacy guard now also ignores left-to-right and right-to-left marks, the combining grapheme joiner, the invisible math operators (U+2061 to U+2064) and the whole tag block (U+E0000 to U+E007F), so they can no longer hide an address or number. Added a bounds check (`debug_assert!`) where hits are mapped back onto the original text.
- `crates/lumo-cli/src/headless.rs`: a reply now counts as a request for clarification only when no tool ran, it ends with a question mark and it contains a clarification word ("clarify", "clarification", "unclear", "specify", "more detail"). It used to fire on any reply ending with a question mark.
- `crates/lumo-core/src/vet.rs`: `owl vet` checks all HTTP MCP servers at the same time, so unreachable servers cost one timeout in total instead of one each.

## 2026-12-15: bug fixes and small improvements

- `owl privacy check --help` now describes its `TEXT` argument (it was blank).
- `owl insights --apply` stops with a clear message when no model is set up, before it starts an agent run. The report now says "1 session", "1 prompt" and so on, and a turn you interrupted is shown as "turn interrupted ×N, while you were asking: ..." instead of a bare code-styled `turn`.
- A binary file given where text is needed (`--system-prompt-file`, `--append-system-prompt-file`, `owl trust`, text piped into `owl privacy check`) now gets "not a text file: byte N is not valid UTF-8" instead of the bare "stream did not contain valid UTF-8".
- `owl config set <name> <value>` accepts negative numbers such as `-1`; they were read as flags.
- New `owl config get <name>`: prints just the value (or the default, with a note on stderr), for scripts. `owl config` lists it.
- `owl sessions` with nothing to list says how to start a session. `/vet` in a session ends with "Nothing to fix." when the setup is clean (`owl vet` already did).
- `owl whoami` when signed out says "Not signed in." first (scripts that check that line keep working), then explains that your own key needs no account and where `owl login` and `LUMO_API_KEY` come in. It used to suggest signing in was needed to use Owl at all.
- `owl --help`: two descriptions (`--resume`, `--full-auto`) used the third person ("lists", "edits", "asks"); they now use the same imperative as the rest.
- Test fix: `startup_policy_comes_from_config_and_defaults_to_asking` failed whenever `LUMO_NO_UPDATE_CHECK` was set in the shell running the tests, because that variable turns update checks off by design. The test now clears the variable itself (and checks that it wins over the config), then restores it.
- Test fixes: the `hunt` snapshot expected `lumo hunt` where the program now says `owl hunt`, and the clean `/vet` test expects the new last line.

## 2026-12-15: test fix

- `crates/lumo-llm/src/privacy/reveal.rs`: fixed wrong expected value in `placeholders_and_reasons_are_checked` test. The assertion `parse("josefwade@protonmail.com") == None` was incorrect; the parse function accepts both bare and angle-bracket forms, so the expected value is `Some(("EMAIL_ADDRESS", 1))`.

## 2026-12-15: upstream merge (lumo-code 0.6.7, MR !160 and !162)

- Merged upstream commits c2d697c (bump 0.6.5) and 111d729 (server-side image tools) into Owl. All conflicts resolved in favor of Owl's version: Owl keeps version 1.0.0, its privacy guard, its CLI changes and its security hardening. Upstream's new files (`crates/lumo-core/src/images.rs`, `macos/lumo.entitlements`) and non-conflicting additions are included. `update.sh` remains deleted (Owl does not auto-update).

## 2026-12-15: upstream merge post-conflict fixes

After resolving merge conflicts taking Owl's side, several compilation errors remained because upstream's auto-merged code (server-side image tools) referenced new APIs not yet present in our conflicted files. Fixed by:
- `crates/lumo-llm/src/lib.rs`: added `images: Vec<Image>` field to `ChatMessage::Assistant` (upstream MR !162 addition); added `server_image_tools() -> bool` method to the `Provider` trait with default `false`.
- `crates/lumo-llm/src/chat.rs`: added `models: Arc<tokio::sync::OnceCell<...>>` field to `ChatCompletions` for lazy model-list caching (upstream MR !162); fixed Assistant match arms to bind or ignore the new `images` field.
- `crates/lumo-llm/src/hermes.rs`: added `images: vec![]` to Assistant struct initializer.
- `crates/lumo-llm/src/privacy/mod.rs`: fixed `build()` function body (merge artifact); added `..` to Assistant match arm; kept Owl's `default_models_dir()` and `grants` field.
- `crates/lumo-core/src/agent.rs`: added `StreamEvent::Image` handler calling `keep_image`; fixed `content: text` naming; added `images: vec![]` to two struct initializers.
- `crates/lumo-core/src/compaction.rs`: bound `images` in the token-count match arm.
- `crates/lumo-core/src/session.rs`: added `images: vec![]` to Assistant struct initializer.

## 2026-12-15: more post-merge fixes

- `crates/lumo-llm/src/lib.rs`: added `server_image_tools()` default to Provider trait (returns false); added `images: Vec<Image>` to ChatMessage::Assistant with serde skip-if-empty.
- `crates/lumo-llm/src/chat.rs`: added `with_chat_completions_url()` builder method (upstream MR !162); fixed Assistant handling in non-lumo_roles branch to call `multimodal()` for Lumo when images present; fixed missing fields in test code.
- `crates/lumo-llm/src/privacy/reveal.rs` and `crates/lumo-llm/src/privacy/mod.rs`: added `images: vec![]` to Assistant struct initializers in test code.
- `crates/lumo-core/src/agent.rs`: Assistant message push now stores made images via `load_images(&made).0` and appends image notes to content text; fixed answer() test closure to populate images from count parameter.
- `crates/lumo-tools/src/bash.rs`: updated line-cut format to upstream's `[line cut: bytes {start}–{end} of {}]` using `match_at()` and `window()` helpers (MR !162 improvement).

## 2026-12-15: fifteen bug fixes (static review and live testing)

- `crates/lumo-core/src/context.rs`, `vet.rs`: `MAX_MEMORY_BYTES` renamed `MAX_MEMORY_CHARS`, because memory is cut by characters, not bytes. The vet warning now says "N characters; only the first 16384 are read" instead of a wrong KB figure for non-ASCII memory.
- `crates/lumo-core/src/vet.rs`: removed the second, redundant sort of findings in `vet_with()` (`vet()` sorts once, after the setup findings are added).
- `crates/lumo-cli/src/headless.rs`, `main.rs`: `headless::run` now returns the exit code (0, 1, or 2 for a clarification request) instead of calling `process::exit(2)` itself. `-p` and `insights` runs clean up the scratch folder and the `--worktree` checkout before they exit. `asks_for_clarification()` also recognises "which one", "could you be more specific", "please provide" and "what exactly".
- `crates/lumo-cli/src/main.rs`: a bad command-line argument cleans up the scratch folder before clap exits. `--base-url` help says `/chat/completions` is added to the end as written, so the `/v1` part must be included.
- `crates/lumo-llm/src/chat.rs`, `lib.rs`, `crates/lumo-core/src/protocol.rs`: a chunk of `{"type":"server_error"}` (bare, with a message, or as an error object's type) used to be ignored, so the stream ended early and the session retried about ten times over roughly fourteen minutes with no output in JSON mode. It is now a new final error, `LlmError::Server`, shown at once; `owl -p` prints it and exits 1. `{"error":"text"}` and `{"type":"error"}` chunks are also read as errors. New error variant only; no existing name changed. Reports as the existing `server` failure kind.
- `crates/lumo-llm/src/privacy/mod.rs`: `unmask()` in JSON no longer substitutes an empty string for a real value if it cannot be quoted; the placeholder stays. Vault re-masking checks overlaps with an interval map (as `Detector::scan` does) instead of scanning every hit. `reveal()` refuses only when a hidden value is held whole (equal, or as a whole word) and never for an empty value or a fragment of a word.
- `crates/lumo-llm/src/privacy/recognize.rs`: national phone numbers (`020 7946 0958`) need a phone word nearby or to stand alone, so dates, versions and firmware ids stay unmasked; the phone words now include `tél`, `telefon`, `portable`, `numéro` and others. New seven-digit `NXX-XXXX` pattern, masked when it stands alone or has a phone word nearby, never as the end of a longer number or in the 555-01XX fiction range. `no_reply` added to the role mailboxes left alone.
- `crates/lumo-cli/src/settings_cmd.rs`: new test that every setting `owl config` lists is a key `owl vet` knows.
- Not reproduced, so unchanged: `owl version` already works (added in an earlier commit). `owl vet` does not flag `details`, `mode` or `onboarded` in `~/.lumo/config.json`; it flags them only in a project's `.lumo/config.json`, where they really are ignored.

## 2026-12-15: fix Windows path separator in image tests

- `crates/lumo-core/src/agent.rs`: test assertion for the saved-image message now uses `std::path::MAIN_SEPARATOR` instead of a hardcoded `/`, so it passes on Windows.
- `crates/lumo-core/src/images.rs`: `starts_with("lumo-images/image-")` on the returned path string replaced with `Path::starts_with("lumo-images")` plus a filename prefix check, avoiding the platform-specific separator.

## 2026-12-15: five more bug fixes

- `crates/lumo-cli/src/main.rs`: `owl insights --apply` with `--worktree` left the checkout behind, because `process::exit` skips what `main` does afterwards. It now calls `finish_worktree()` (then the scratch cleanup) before exiting, as the normal session exit does.
- `crates/lumo-llm/src/lib.rs`, `chat.rs`, `crates/lumo-core/src/hunt/mod.rs`: a `model_not_found` error was retried about ten times at ten seconds each. It is now final and shows at once. This covers the stream (an error chunk) and an HTTP reply whose body says `model_not_found` (`LlmError::is_transient`). The final error's text is now "the service reported an error: ..." (it said "server error"); the hunt counts it as a stop caused by the model, like the other service errors.
- `crates/lumo-llm/src/chat.rs`: `stream_failure` made an error chunk with no recognised type a retried `Failure`. Now every error chunk is final unless it says it passes (overloaded, rate limit, timeout, unavailable, "temporarily", or the service's "An error occurred during generation."), which are still retried. Before this, a chunk like `{"error":{"message":"context too long"}}` was retried for minutes.
- `crates/lumo-cli/src/main.rs`: restored the call `.with_chat_completions_url(chat_completions_url(..))` in `provider()` and the `uses_session_token` variable that feeds it. Upstream has both; the merge of upstream 0.6.7 (`de36e3d`) dropped the call, so `chat_completions_url` was only used by its test (a dead-code warning) and an API key for the Lumo provider was sent to the session address instead of the dedicated API address (`https://lumo-api.proton.me/v1/chat/completions`). A session sign-in, `--base-url` and non-Lumo providers still use `<base_url>/chat/completions`. This replaces an earlier entry that removed `uses_session_token` as unused: that was wrong, because the variable only looked unused after the call was lost.
- `crates/lumo-llm/src/privacy/recognize.rs`: the phone words now include `at`, `available` and `is` (`reach` was already there), so "I'm available at 867-5309" is masked. Downside: these are very common words, so a phone-shaped number within 80 characters of any "at" or "is" now counts as a phone number. That errs toward masking more.
