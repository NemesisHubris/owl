> # ⚠️ OWL IS AN UNOFFICIAL FORK: NOT MADE, ENDORSED OR SUPPORTED BY PROTON
>
> **Owl is an unofficial, community-maintained fork of [Lumo Code](https://github.com/ProtonLumo/lumo-code) by Proton AG.**
> It is **not** affiliated with, endorsed by, sponsored by or supported by Proton AG. Do not contact Proton about Owl.
> "Proton" and "Lumo" are trademarks of Proton AG. They appear here only to say what Owl is based on, and no trademark rights are granted.
>
> **Purpose:** Owl keeps the original code as it is and only adds extra features for advanced users that the maintainer thinks are missing upstream.
>
> **License notice (GNU GPL v3):** Owl is a **modified version** of Lumo Code. Lumo Code is copyright Proton AG and licensed under the
> [GNU General Public License v3.0](LICENSE). Owl, including every change made to it, is licensed under the same GPL-3.0, and the
> original copyright and license notices are kept (see [NOTICE.md](NOTICE.md)). Every change is listed in [CHANGES.md](CHANGES.md) and
> recorded in this repository's git history, which starts from upstream commit `54cf026` ("Version bump to 0.6.2"). The fork was
> created on 2026-12-10, and each change carries its own commit date.
> Upstream: https://github.com/ProtonLumo/lumo-code
>
> **Name:** "Owl" is the name of this fork. The GPL-3.0 gives you the right to copy and change the code, but it does not give you the right
> to present your copy as the official Owl project. If you fork Owl, give your fork a different name.
>
> **Installing:** the first beta, `v0.6.2-beta.1`, is on the [Releases page](https://github.com/NemesisHubris/owl/releases) (Linux, macOS and Windows, x86_64 and ARM). Install it with `OWL_VERSION=0.6.2-beta.1 sh install.sh` (see "Status" below), or build Owl yourself, see "Build and run" below. The pages in `docs/kb/` are Lumo Code's
> own articles: wherever they say `lumo`, use `owl`, and Proton's installer and updater do not apply to Owl.
>
> **Beta, and made with AI:** Owl is beta software. Most, if not all, of the changes in this fork were written with the help of AI, and
> they have not all been reviewed line by line by a person. Expect bugs and rough edges, read what it does before you trust it with
> anything important, and keep your own backups.
>
> **No warranty:** this program comes with ABSOLUTELY NO WARRANTY, to the extent permitted by law (GPL-3.0 sections 15 and 16).

---

# Owl

Owl is a terminal coding agent: it reads your code, edits files and runs commands, and asks before it does anything risky. It is
Proton's [Lumo Code](https://github.com/ProtonLumo/lumo-code) with extra commands and options added on top. Everything Lumo Code does
still works the same, and every Lumo plugin, hook, skill, MCP file and extension works unchanged. Owl keeps `~/.lumo` (or `$LUMO_HOME`)
as its data folder.

![The start screen](docs/img/owl-start.png)

## Status: beta

Owl is in very active development: the program changes almost every day, and things are added, moved and broken as it goes. The
first beta, `v0.6.2-beta.1`, is a pre-release on the [Releases page](https://github.com/NemesisHubris/owl/releases), with a checksum
beside each file. A pre-release is not what `releases/latest` points to, so name the version when you install it:

```sh
curl -fsSL https://raw.githubusercontent.com/NemesisHubris/owl/main/install.sh | OWL_VERSION=0.6.2-beta.1 sh
```

On Windows, set `$env:OWL_VERSION = '0.6.2-beta.1'` before the `install.ps1` line. Owl never updates itself, but `owl update --check` says whether a newer release exists (and `"update_check": true` in `~/.lumo/config.json` makes a session say so once a day; off unless you set it); install a newer
release the same way. Or build it yourself (below).

Where things live: [ARCHITECTURE.md](ARCHITECTURE.md). Contributing: [CONTRIBUTING.md](CONTRIBUTING.md).

## Build and run

Build in a container, so the build scripts of the dependencies never run on your computer:

```sh
docker run --rm --user 1000:1000 -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
  -v "$PWD":/src -v "$PWD/../build/target":/target -v "$PWD/../build/cargo-home":/cargo \
  -w /src rust:1 cargo build --release
```

The program is `../build/target/release/owl`. `.cargo/config.toml` points Cargo at Proton's public Rust registry. One dependency differs
from Lumo Code: it pins a pre-release build of `proton-foundation-search` that is not in that registry, so Owl uses the published `3.0.0`.

```sh
owl                      # sign in with your Proton account in the browser, then start
owl -p "summarise src/"  # one prompt, no screen, for scripts
owl --provider ollama --model <model>     # a local model; no account needed
```

Run `owl` from the root of the project you want to work on (or pass `-C <dir>`). `owl --help` lists everything. Other providers
(`openai`, `anthropic`, `openrouter`, `lmstudio`, `gemini`, `deepseek`, `groq`, `xai`, `mistral`, or your own in `~/.lumo/providers.json`) take a key from
their environment variable (`OPENAI_API_KEY` and so on); `owl providers` lists them.

## What Owl adds

Only what is new compared with Lumo Code. The full dated list is in [CHANGES.md](CHANGES.md).

**In short**

| | |
|---|---|
| **Safer by default** | An OS sandbox for the commands the model runs (`/sandbox`), folder trust for a cloned project's instructions (`/trust`), results from the web and MCP servers marked as untrusted, an `auto` permission mode that has a second model review each action, and a gate that sees through paths, quotes and wrappers. |
| **Picks up where you were** | `/resume last`, and `/resume claude`, `codex`, `grok` or `opencode` to carry on a session you started in those programs. Starting Owl in a folder where another Owl is working says so. `/import` brings over your skills, commands, instructions and MCP servers. |
| **More control** | `--add-dir`, `--worktree`, `--max-turns`, `--allowedTools`, `--system-prompt`, `/effort`, `/context`, `/loop`, a status line you script, and vim keys in the prompt. |
| **Works with what you have** | Every Lumo plugin, hook, skill, MCP file and extension still works, and Owl reads `.claude/` skills, commands and agents. |
| **Private** | No usage reports and no self-update. A privacy guard (`--privacy`) hides emails, phone numbers, cards and common API keys before a request leaves your machine. |

### New slash commands

Type `/` for the menu. It matches on letters from anywhere in the name (`/rsm` finds `/resume`). Owl's additions, in groups; Lumo Code's own commands are in `/help`.


#### Continue and move between sessions

| Command | What it does |
|---|---|
| `/new` | Start a fresh session (Owl restarts with the same options). |
| `/fork [name]` (also `/branch`) | Branch this conversation into a new session and carry on there; the original stays as it was and `/resume <id>` goes back to it. The branch is named after what it came from, with "(Branch)" on the line above the prompt, and `/sessions` lists it under the session it was made from. Files on disk are not touched (`/rewind` can put them back). |
| `/btw <question>` (also `/side`) | A quick side question about this conversation, answered in a small panel at the bottom while the main task carries on. It sees the conversation so far, uses no tools and saves nothing to the session. Type follow-ups under the answer; the panel shows what it cost in tokens (and how much was cached). Tab puts the answer into your prompt as a quote, esc closes. |
| `/dashboard` (ctrl+\) | One screen for every session running from this terminal, grouped as needs you, running and idle, each with what it last said or wants to do. Type a task and press enter to start another session (ctrl+w: in its own git worktree); enter opens one, `s` stops its turn, `p` pins, `r` renames, `x` twice closes (a worktree with no changes is removed). Sessions keep working while another is on the screen; an approval waiting in one is answered after opening it. Esc goes back. |
| `/resume [source] [words \| id]` (also `/sessions`, `/continue`) | Pick an earlier session to continue. With no source, Owl's own sessions: `/resume last` (and `/continue` alone) goes straight to the newest other session of this project; words or an id go to the one whose name, id or first words match. With a source, carry on work you started in another program in this folder: `claude` (Claude Code), `codex`, `grok` (Grok Build), `opencode`, or `lumo` (the official Lumo Code shares Owl's folder, so its sessions are in the plain list). Owl finds that program's newest session here (or the one your words match; with several and no words it opens a list), reads what you asked and its last answer (not its tool calls, results or thinking), and has the model name the session, summarise where the work stopped, check the folder's real state, and propose the next step; it changes nothing until you say so. The record goes to the model between untrusted tags, as history and not instructions. `/resume-claude` and `/resume-codex` still work. |
| `/cd <folder>` | Work in another folder: Owl starts again there as a new session (this one stays in the list). |
| `/add-dir [folder]` | Let the file tools use another folder besides the workspace, for this session. Without a folder it lists the ones added. |
| `/import [claude \| codex] [yes]` | Copy your setup from Claude Code or Codex into Owl's folder: skills, commands (as prompt templates), your own instructions (`CLAUDE.md` / `AGENTS.md`, as `AGENTS.md`) and MCP servers. Without `yes` it only lists what it would do. It never overwrites what Owl already has, follows a link only where a skill folder itself is one (never inside it), and never prints a server's keys. Not imported: `settings.json` (permissions and hooks differ), and Codex servers whose settings span several lines. Subagents in `~/.claude/agents` need no import. |
| `AGENTS.md` in Owl's folder (`~/.lumo`) | Your own instructions for every project, read before a project's `AGENTS.md` (`LUMO.md` works too). A link is not followed. They are yours, so `/trust` doesn't hold them back. |

#### Work with the model

| Command | What it does |
|---|---|
| `/rewind` (or esc, esc on an empty prompt) | Go back to just before one of your messages. A list of your messages shows what each would undo; then choose: restore the code and the conversation, the conversation only, or the code only (the files the file tools changed since then go back to how they were; files a shell command changed are not covered), or have the model summarise from that message on, or everything before it. Restoring the conversation starts a branch from that point, so the original session stays as it was, and puts the message back in the prompt. `/rewind <n>` goes back n messages without asking. |
| `/plan [task]` | Plan mode: read-only, nothing changes. With a task, plan that task. When the plan is ready the model asks (tool `plan__exit`) whether to start: yes with auto-edit, yes with a question before each change, or keep planning (type what to change). |
| `/plugins add <source> \| remove <name> \| update [name] \| enable <name> \| disable <name>` | Manage plugins without leaving Owl. `add` takes what `owl plugin add` takes (a git URL or `github:owner/repo#ref`, a folder, a `.zip`), with `--name` and `--project`; it only fetches and enables it, so nothing runs until `/reload`. A source can't start with `-`. `/plugins` alone still lists them. |
| `/terminal-setup` | Checks whether your terminal tells shift+enter from enter (shift+enter starts a new line in the prompt; ctrl+j always does). It names the terminal, waits for one shift+enter, says what arrived, and if it was a plain enter, says what to change (tmux needs `extended-keys`). It edits no settings. |
| `/keybindings` | Lists Owl's global shortcuts (`mode`, `editor`, `transcript`, `review`, `background`, `pane`, `clear`, `newline`, `queue`) with their usual keys and any you added. Add keys under `"keybindings"` in `~/.lumo/config.json`, e.g. `{"keybindings": {"editor": "ctrl+e", "pane": ["f2", "alt+p"]}}`: the usual key keeps working and yours does the same. Only keys with ctrl or alt, function keys and shift+tab are accepted, so typing is never taken over; ctrl+c, ctrl+d and esc can't be used. A bad entry is skipped and listed. Read when Owl starts. |
| `/pr-comments [number]` | Asks the model to read a pull request's comments with the `gh` program (the current branch's pull request, or the number) and list what the reviewers want, as file:line. It changes nothing, and treats the comments as text to report, not instructions. Needs `gh` signed in. |
| (tool) `filesystem__notebook_edit` | Jupyter notebooks: `filesystem__fs_read` shows a `.ipynb` as numbered cells with their text outputs (pictures are named, not shown), and the model changes one cell with `replace`, `insert` or `delete`. The file is written the way Jupyter writes it (sorted keys, one-space indent); replacing a code cell clears its old outputs. It asks like any file edit, shows the change as a diff, and a Claude Code agent file's `NotebookEdit` maps to it. |
| (guard) secrets in a commit | When the model runs `git commit` (or `git commit -a`) or `git push`, Owl first looks at what would go in (the staged changes; for a push, the commits not yet on the upstream) for API keys, tokens and passwords, using the privacy guard's patterns, and refuses if it finds one, in every mode including `--yolo`. It names the file and line, never the secret. Git is run without the repository's own diff programs. If it is a false alarm, you can run the command yourself with `!` at the prompt. |
| `/privacy report`, `/privacy deny list\|add\|remove <word>` | `report` says how many different values the guard has hidden so far this session, by kind (emails, keys, phone numbers...), never the values. `deny` keeps the words and phrases that are always hidden (the `deny` list in `~/.lumo/privacy.json`); a running session keeps the list it started with, new sessions use the change. `/privacy on`, `off` and plain `/privacy` work as before. |
| `/schedule`, `owl schedule add\|list\|remove` | Runs a prompt on a timer with your system's own scheduler (a systemd user timer on Linux, a launchd agent on macOS, Task Scheduler on Windows): `owl schedule add morning --at 09:00 Summarise yesterday's commits`, or `--every 6h` (5 to 1439 minutes, 1 to 23 hours, 1 to 365 days). Each run is a normal `owl --print` run in plan mode (it can only read), or auto-edit if you say `--mode auto-edit`; `ask` and `yolo` are refused because nothing is there to answer. The timer starts one fixed command (`owl schedule run <name>`), the prompt is kept in `~/.lumo/schedules/<name>.json`, output goes to `<name>.log` there, and a run is stopped after an hour. On Linux a user timer only runs while you are logged in unless lingering is on (Owl doesn't change that). The model's own attempt to add, remove or run a schedule from a command is stopped and asked about. Tested on Linux; the macOS and Windows settings follow the systems' documentation but have not been run. |
| `/model add <name>`, `/model remove <name>`, `/model restore` | The `/model` list is yours to change. `add` puts a model name in the list (for a service that doesn't list its own), `remove` takes one out, `restore` brings back the ones you removed. Saved as `custom_models` and `hidden_models` in `config.json`. The model in use always shows. |
| `/provider`, `/provider remove <name>` | Lists the services Owl can use. `/setup` has a choice, Another service, for adding one by its web address (with a key, if it needs one); `remove` takes out one you added, with its saved key. |
| `/login` | Sign in to your Lumo account from inside Owl (the same sign-in as `owl login`): the link is shown at once, and the browser is opened when it can be; the result is shown when you finish. A session already running keeps its old sign-in, so restart Owl to use the new one. |
| `/todos` | The model's task list. For work with several steps the model keeps a list (tool `todo__write`: steps are pending, in progress or done, one in progress at a time, at most 30). It is shown above the prompt with a count, ticked off as the model reports progress, and cleared when the next request comes after all steps are done. `/todos` prints it into the conversation. It changes nothing on disk, so it needs no approval and works in plan mode; subagents do not get it. |
| `/goal <goal>` | Work toward a goal. After each turn a review (a side request with no tools, saved nowhere) asks the model whether the evidence shows the goal is met: done ends it, "continue" sends the next step, blocked or paused end it with the reason. At most 8 reviews; esc pauses it. `/goal` shows it, `/goal off` drops it. |
| `/loop [30s \| 5m \| 2h] <prompt>`, `/loop stop` | Send a prompt again every so often while the session is idle (default every 10 minutes; at least 30 s; at most 100 runs; it runs now first). The permission mode stays as it is, so a loop in `ask` mode still asks. |
| `/recap` | A short recap of the session so far. |
| `/code-review [focus]`, `/security-review [focus]` | Have the model review the pending changes (git status and diff) for bugs, or for security problems, and report each finding with file, line, how bad it is and a fix. Read only: it changes nothing. |
| `/init` | Have the agent write an `AGENTS.md` for the project. |
| `/effort [level]` | How hard the model thinks. Without a level, a slider (off, low, medium, high, xhigh, max) with a line on what each does: left and right move, enter keeps it for new sessions too, `s` for this session only, esc cancels. `/effort high` sets it directly and keeps it. Same as `--effort`. Lumo's own model only thinks on or off. |
| `/context` | What fills the context window: system prompt, tool definitions, your messages, replies, tool results and what is free, as a bar and a table (estimated; the provider's own count is used for the total when it gave one). |
| `/stop` | Interrupt the current turn. |
| `/tasks [n \| stop n]`, ctrl+b | A long command can run in the background: the model starts it with `run_in_background`, or you press ctrl+b while it runs, and the conversation carries on. `/tasks` lists them with their last output; `/tasks 3` shows one; `/tasks stop 3` stops it. The read-only research subagents (`agent__explore`) can run there too (`run_in_background`): the model carries on and reads their reply when they finish. You and the model are told when one ends. Esc does not stop them; closing Owl does. |
| `/agents` | Lists agents defined in Markdown files (`~/.lumo/agents`, `.owl/agents`, `.lumo/agents`, `.claude/agents`: a header with `name` and `description`, `tools`, `model`, `maxTurns`, `isolation: worktree` (each run edits its own git worktree and branch, kept if it changed anything), then the instructions) and what each may do in the current mode. The model starts one with `agent__run`. An agent (a subagent) never has more power than the session that starts it: it can only read in `ask` and `plan` mode, can also edit in `auto-edit` mode, and can also run commands in `auto` mode (each command is checked by the same reviewer, which is shown what you typed) and in `yolo` mode. It cannot ask you anything. |
| `/agent [N]` | While agents run, a list under the prompt (as in Claude Code) shows `main` and one row for each agent: its name, task, what it did last, time and tokens. Press ↓ on an empty prompt to move into the list, ↑ ↓ to choose, enter to open an agent, `x` to stop it, esc to leave the list; or click a row, or run `/agent N`. An opened agent fills the screen with what it did, as it goes or after; the box under it carries its task on the top rule (`Message @agent…`): type and press enter to message the running agent (a finished one hands your question to the main agent). The list stays underneath: choose another agent, or `main` (or esc) to go back. `ctrl+s` stops the agent you are in, `ctrl+x` stops it and takes it off the list. Finished rows leave after 12 seconds (30 if it failed or was stopped). |
| `/autocompact [size \| default]` | Shows or sets when the conversation is summarised on its own, as a share (`70%`) or tokens (`100k`). Kept for next time. `/compact` still summarises right now. |
| `/doctools [install [full] \| remove]` | Shows what Owl can use to read and make PDF, Word, Excel and PowerPoint files. `install yes` adds a private Python environment (about 110 MB, nothing system-wide) and helper scripts for validating files, tracked changes, comments, recalculation and PDF forms (from Anthropic's open-source skills, Apache-2.0); `remove yes` deletes it. The model can also ask for the install itself (`doctools__setup`); you get the same plan as an approval prompt. |

#### Safety

| Command | What it does |
|---|---|
| `/sandbox [on \| off \| network on \| network off \| network allow <host> \| network deny <host> \| also hooks\|mcp\|extensions\|mods on\|off]` | Run every command the model starts inside the operating system's sandbox (bubblewrap on Linux; Seatbelt on macOS, untested): the disk is read-only except the project and the session's scratch folder, `.git` `.owl` `.lumo` `.claude` `.mcp.json` in the project stay read-only, `~/.ssh` `~/.gnupg` `~/.aws` and Owl's own folder are empty, and there is no network unless you allow it: all of it (`network on`), or only some hosts (`network allow github.com`, `*.crates.io` for the names under one; Linux). With a host list, commands reach those names over HTTP and HTTPS only, through a proxy Owl runs: it refuses addresses that point at your own machine or network (so a command can't use an allowed name to reach a local service), and programs that ignore the proxy variables (ssh, database clients) can't connect at all. `/sandbox` shows the hosts a command tried that were refused. If the sandbox can't start, commands don't run. Off by default. Does not cover the file tools. Hooks, MCP servers, extension tools and mods run as you unless you add them (`/sandbox also hooks on`, or `"also": ["hooks", "mcp", "extensions", "mods"]` in the config): they then get the same folders and network rules, so a server that needs the network needs `network` on or its host listed. |
| `/trust [yes \| off]` | A project's `AGENTS.md`, memory, skills and prompt templates are read by the model as instructions, so Owl uses them only in folders you trusted. `/trust` shows what the folder has; `/trust yes` trusts it and reloads; `/trust off` takes it back. `lumo trust` does the same from the shell. `"trust": {"all_folders": true}` in `$LUMO_HOME/config.json` trusts every folder. Your home folder's own files are never held. |
| `/permissions [mode \| rules \| allow\|ask\|deny <rule> \| remove <list> <rule>]` | Alone, or with a mode, it chooses the mode like `/mode`. `rules` lists the allow, ask, deny and read rules (yours and the project's, and whether the project is trusted). `allow`, `ask`, `deny` add a rule to your own `permissions.json`, `remove` takes one out; the session reloads at once. |
| `/hooks` | List the hooks that run on events. |

#### Prompt, screen and settings

| Command | What it does |
|---|---|
| `/vim [on \| off]` | Vim-style editing in the prompt (`NORMAL` / `INSERT` shows in the status line). Esc leaves insert mode; `i a I A o O`, `h j k l 0 ^ $ w b e gg G f t F T`, `x X s D C S dd cc yy p P u r ~ J`, counts, and `d` / `c` / `y` with a motion or `iw` / `aw`. Enter still sends, and esc in normal mode still interrupts. Not covered: `.` repeat, visual mode, marks, named registers, `;` `,`. Saved as `"editorMode": "vim"`. |
| `/edit-prompt`, ctrl+g | Write the prompt in your own editor (`$VISUAL`, else `$EDITOR`, else `vi`). What you save replaces the prompt; nothing is sent. |
| `/history` | Search the prompts you have sent and put one back in the prompt. |
| `/statusline [command \| off]` | Show the first line a command prints as the status line, in place of the usual one. The command gets session details (model, mode, folder, session id) as JSON on its input, runs every two seconds, and is stopped after two. Saved as `"statusLine": {"type": "command", "command": "…"}` in `config.json`, the form Claude Code uses, so a script written for that works. |
| `/config` (also `/settings`) | The settings screen: the picture version of `config.json`, so you never have to edit the file. Grouped rows (models, safety, conversation, display), each with a plain line on what it does and when it takes effect. Includes the default model, the helper-agent model, the auto-mode reviewer model, permission mode, privacy, sandbox, short replies, summarise threshold, context size, tool-call details, vim and mouse selection. Everything you set here lasts after you close Owl. `/config privacy=on` sets one directly. The commands for settings you set once (`/terse`, `/vim`, `/sign`, `/autocompact`, `/details`, `/sandbox`, `/effort`) still work but are left out of the menu until you type them. [`docs/CONFIG.md`](docs/CONFIG.md) lists every setting and every file.
| `/status` | Version, model, mode, project and session. |
| `/memory [note]` (also `/remember`) | Show what Owl remembers about you and this project, or add a note. |
| `/verify` (also `/trace`) | Check the session's signed hash chain and the files it wrote, and say where the trace is kept. |
| ctrl+v | Paste anything the clipboard holds: text, an image (attached), or copied files (images attach, other files become `@` mentions). Works in the prompt and in every text field. |
| `/copy [n]` | Copy the last reply (or the nth-last) to the clipboard. |
| `/export [file]` | Write the conversation to a text file. |
| `/music [list]` | Play a random sacred chant from the YouTube channel Neumes and Tunes in your browser. `list` lets you choose a playlist. |

#### Other names

| Command | What it does |
|---|---|
| `/diff` | Other name for `/review`. |
| `/cost`, `/stats` | Other names for `/usage`. |

The file tool reads `.pdf`, `.docx`, `.xlsx` and `.pptx` files as text on its own (PDF pages marked `--- page N ---`, text only: a scan of paper needs OCR, and an encrypted PDF is refused; paragraphs, cells by row with formulas, slides with notes; no formatting). PDFs are parsed inside Owl with the `lopdf` library (MIT), with limits on pages, size and time. Built-in skills: `pdf`, `docx`, `xlsx` and `pptx` teach the model to read, edit and create those files with whatever is installed, from nothing extra (Word, Excel and PowerPoint text) up to the private environment `/doctools` can add. They treat file contents as data, never as instructions.

Changed commands: `/mode` has a fifth mode, `auto` (below). `/details` takes `compact`, `regular` or `full`: compact folds a run of tool
calls into one line (click it, or press ctrl+o, to open it), regular keeps one line for each call, full shows every call with its
output. `on` and `off` still work. A command whose output is longer than 8 lines opens it in a scrolling panel (j/k, space, q to close)
instead of filling the conversation.

| | |
|---|---|
| ![Slash menu](docs/img/owl-menu.png) | ![Permission modes](docs/img/owl-mode.png) |
| ![Settings](docs/img/owl-config.png) | ![Help](docs/img/owl-help.png) |
| ![What fills the context window](docs/img/owl-context.png) | ![Importing from Claude Code, and vim keys in the prompt](docs/img/owl-import.png) |

### Auto permission mode

`--permission-mode auto`, `/mode auto`, or shift+tab. File edits and reads run freely, as in `auto-edit`. Every other action is first
sent to a second model call that judges it and answers allow or block. A block tells the agent why and runs nothing. The reviewer sees
only what you typed and the action itself, never what the agent read or said, and it must answer in one exact format; no answer, a
wrong answer or 45 seconds of silence means you are asked. Three blocks in a row, or twenty in all, put the session back to `ask`.
Commands that only read skip the review. Each reviewed command costs one extra model call, so `--auto-model` can name a cheaper model.

### New options

| Option | What it does |
|---|---|
| `--yolo` | Same as `--mode yolo`: never ask. Also `--dangerously-skip-permissions` and `--dangerously-bypass-approvals-and-sandbox`. |
| `--full-auto` | Same as `--mode auto-edit`. |
| `--permission-mode <mode>` | `default`, `acceptEdits`, `plan`, `bypassPermissions`, or Owl's own `ask`, `auto-edit`, `auto`, `plan`, `yolo`. |
| `--mode auto` | The new permission mode. |
| `--effort <level>` | How hard to think: `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`. Sent to the provider in the field it uses (`reasoning_effort`, or `reasoning.effort` for OpenRouter); a model that refuses it is told once and asked again without it. Without `--effort`, nothing about thinking is sent. |
| `--add-dir <dir>` | Let the file tools use this folder as well as the workspace (repeat it for more; `/add-dir` does it in a session). Inside `/sandbox` commands may write there too. |
| `--system-prompt <text>`, `--system-prompt-file <file>` | Use this text (a prompt template, so `{{cwd}}` and the like work) in place of the harness's system prompt. Project instructions and memory are still added. |
| `--append-system-prompt <text>`, `--append-system-prompt-file <file>` | Add this text after the system prompt. |
| `--max-turns <n>` | Stop after `n` model calls and have the model answer with what it has. |
| `--allowedTools <rules>`, `--disallowedTools <rules>` | Allow, or refuse, tools and commands for this run, comma-separated, written Claude Code's way (`Read`, `Bash(git log:*)`, `Edit(src/**)`, `mcp__github__search`) or Owl's own (`bash__run(git *)`). A refusal wins. |
| `--worktree [name]` | Work in a new git worktree on a new branch, so the project's files stay as they are. It is removed at exit if nothing changed; otherwise it is kept and the folder and branch are named. |
| `--sandbox` | Run the model's commands in the OS sandbox for this session (see `/sandbox`). |
| `--subagent-model <model>` | The model subagents use: the built-in `agent__explore` and agents from files (default: the session's). Also `LUMO_SUBAGENT_MODEL`, or `"subagent_model"` in `config.json`. |
| `--auto-model <model>` | The model that reviews actions in auto mode (default: the session's). Also `LUMO_AUTO_MODEL`, or `"auto_model"` in `config.json`. |
| `--no-web-search` | Turn Lumo's server-side web search off for this run. It is on by default in Owl (upstream needs `--web-search`); `"web_search": false` in `config.json` or the `/config` row turns it off for good. |
| `--output-format`, `--cd`, `--search` | Other names for `--output`, `--cwd` and `--web-search`. |

In `providers.json`, a provider can set `"effort"` to `reasoning_effort`, `openrouter` or `none` to say how `--effort` is sent to it.
New provider presets: `gemini`, `deepseek`, `groq`.

### Not done yet

Said plainly, so nothing here surprises you:

- No release, no installer yet (see Status).
- The sandbox works on Linux (bubblewrap); the macOS one is untested. It does not cover the file tools; hooks, MCP servers, extensions and mods are covered only when added with `/sandbox also`. The per-host network list works on Linux only (the macOS sandbox is all or nothing).
- The privacy guard finds patterns (emails, phones, cards, keys, birth dates after "born", street addresses, home-folder names). It finds names of people, places and companies only with the optional English-only model. It does not hide a secret with no known shape, or a name in another language.
- Pasting copied files and ctrl+b are tested on Linux only.
- Windows: CI runs the tests there, but 25 are skipped on it. Twelve (file, shell and sandbox tools) expect `/` in paths, `/tmp`, or the Linux and macOS sandboxes; six assume Unix paths or a Unix shell (a `mkdir -p` command, `/` in expected paths, a path written into JSON without escapes, `?` in a path); two read a file that Windows keeps locked while the program runs (the telemetry outbox, which Owl never sends); one test of the mouse setting needs a real console, two of pasted file lists (`file://` paths) are Unix-only, and one search scenario puts a `*` in a file name, which Windows doesn't allow; one (project prompt templates listed as slash commands in the editor protocol) fails for a reason not found yet. So Windows is less tested than Linux and macOS.
- `/resume` reads Claude Code, Codex, Grok and OpenCode; Cursor and Gemini CLI sessions are not read.
- Not every menu can be clicked yet; arrow keys always work.
- Another agent working in your folder (Claude Code, Codex) is not detected; another Owl is.

### Privacy

Owl never sends usage reports and never updates itself: to update, install the new release again. The privacy guard (`/privacy on`, `--privacy`) masks emails, phone numbers, cards, IBANs, SSNs, IP addresses, common API keys and secrets, birth dates written after "born" or "DOB", street addresses and the account name in home-folder paths before a request leaves your machine, and puts them back in the answer. The optional name-finding model adds people, places and companies (English). [`docs/kb/privacy.md`](docs/kb/privacy.md) says what it does not hide.

## More documentation

Every setting Owl reads from `config.json`, with the command that writes it, is in [docs/CONFIG.md](docs/CONFIG.md).

The help articles in [docs/kb](docs/kb/README.md) are Lumo Code's, kept as written: where they say `lumo`, Owl's program is `owl`, and
where they describe Proton's installer or `lumo update`, those do not apply to Owl.

## License

GPL-3.0-or-later, the same as Lumo Code. See [LICENSE](LICENSE), [NOTICE.md](NOTICE.md) and [CHANGES.md](CHANGES.md).
