> ⚠️ **Owl is an unofficial fork of Proton's [Lumo Code](https://github.com/ProtonLumo/lumo-code). Proton did not make it, does not endorse it and does not support it: do not contact Proton about it.** "Proton" and "Lumo" are Proton AG's trademarks.
> **Beta, and mostly written with AI** that a person has not reviewed line by line: keep backups. No warranty (GPL-3.0 sections 15 and 16).
> Licensed GPL-3.0-or-later like Lumo Code; see [NOTICE.md](NOTICE.md) and [CHANGES.md](CHANGES.md) (based on upstream `54cf026`, forked 2026-12-10). If you fork Owl, pick another name.

# Owl

A terminal coding agent: it reads your code, edits files and runs commands, and asks before anything risky. It is Lumo Code with
more on top, and everything from Lumo Code (plugins, hooks, skills, MCP files) still works. Settings and sessions live in `~/.lumo`.

![The start screen](docs/img/owl-start.png)

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/NemesisHubris/owl/main/install.sh | sh
```

Then go to your project and type `owl`. The first run asks a few plain questions (sign in with Proton, or use your own key or a
model on your computer). Windows and building it yourself: see [docs/BUILD.md](docs/BUILD.md). Owl never updates itself:
`owl update --check` tells you if there is a newer one.

## Your settings

Everything lives in one plain file, `~/.lumo/config.json`. You never have to open it:

| Command | What it does |
|---|---|
| `owl config` | List every setting, its value, and what it does. |
| `owl config set effort high` | Change one setting. |
| `owl config unset effort` | Put it back to the default. |
| `owl config edit` | Open the file in your editor, then check Owl can still read it. |
| `/config` | The same, as a screen inside Owl. |

All settings: [docs/CONFIG.md](docs/CONFIG.md).

## What Owl adds

Type `/` for the menu. These are Owl's additions (Lumo Code's own commands are in `/help`). The long descriptions are in
[docs/COMMANDS.md](docs/COMMANDS.md).

### Sessions

| Command | What it does |
|---|---|
| `/new` | Start a fresh session. |
| `/fork [name]` | Branch this conversation; the original stays as it was. |
| `/btw <question>` | Ask a quick side question without interrupting the task. |
| `/dashboard` | One screen for every Owl session running here. |
| `/resume [source] [words \| id]` | Continue an earlier session, from Owl, Claude Code, Codex, Grok or OpenCode. |
| `/cd <folder>` | Work in another folder. |
| `/add-dir [folder]` | Let Owl use another folder too. |
| `/import [claude \| codex]` | Copy your skills, commands and notes from Claude Code or Codex. |

### Working with the model

| Command | What it does |
|---|---|
| `/rewind` | Go back to before one of your messages, undoing the code, the chat, or both. |
| `/plan [task]` | Plan first, read-only, then choose whether to start. |
| `/goal <goal>` | Keep working until a check says the goal is met. |
| `/grill-me [subject]` | Owl asks you questions, one at a time, until the task is clear. |
| `/loop [5m] <prompt>` | Send a prompt again every so often. |
| `/effort [level]` | How hard the model thinks. |
| `/model add\|remove\|restore` | Add your own model names to the list, or hide ones you don't want. |
| `/provider` | List the services Owl can use; remove one you added. |
| `/agents`, `/agent` | Show subagents (helpers that each do one job) and what they are doing. |
| `/tasks`, ctrl+b | Commands running in the background. |
| `/todos` | The model's task list. |
| `/recap` | A short summary of the session so far. |
| `/code-review`, `/security-review` | Have the model review your pending changes. Read only. |
| `/pr-comments [number]` | List what reviewers want changed on a pull request. |
| `/init` | Write an `AGENTS.md` for the project. |
| `/context` | What fills the model's memory right now. |
| `/autocompact [size]` | When Owl summarises a long chat by itself. |
| `/doctools` | Read and make PDF, Word, Excel and PowerPoint files. |
| `/plugins`, `/schedule` | Manage plugins; run a prompt on a timer. |
| `/login` | Sign in to Lumo from inside Owl. |

### Safety

| Command | What it does |
|---|---|
| `/sandbox [on \| off]` | Run commands inside a fence so a mistake can't reach the rest of your computer. |
| `/trust` | Choose whether a project's own instructions are read. |
| `/permissions` | See and change what is allowed, asked or blocked. |
| `/privacy report`, `/privacy deny` | See what was hidden; always hide certain words. |
| `/hooks` | List the scripts that run on events. |

### Prompt and screen

| Command | What it does |
|---|---|
| `/vim [on \| off]` | Vim keys in the prompt. |
| `/edit-prompt`, ctrl+g | Write the prompt in your own editor. |
| `/history` | Search prompts you sent before. |
| `/statusline [command]` | Use your own command as the status line. |
| `/keybindings` | List the shortcuts you can change. |
| `/terminal-setup` | Check shift+enter starts a new line in your terminal. |
| `/status`, `/memory`, `/verify` | Version and model; what Owl remembers; check the session's signature. |
| `/copy`, `/export`, ctrl+v | Copy a reply; save the chat to a file; paste text, images or files. |

## Permission modes

Press shift+tab to switch. **ask** asks before every change. **auto-edit** edits files freely and asks before commands.
**auto** lets a second AI check each command and asks you when it is unsure or would block it. **plan** looks but changes nothing.
**yolo** (`--yolo`, never saved in a file) asks nothing at all and turns off Owl's own safety checks: use it only in a throwaway
folder.

## Options

| Option | What it does |
|---|---|
| `--yolo`, `--full-auto` | Never ask; or edit freely and ask before commands. |
| `--permission-mode <mode>` | Pick a mode by name. |
| `--effort <level>` | How hard the model thinks. |
| `--add-dir <dir>` | Let Owl use another folder too. |
| `--system-prompt`, `--append-system-prompt` | Replace, or add to, the instructions Owl gives the model. |
| `--max-turns <n>` | Stop after this many model calls. |
| `--allowedTools`, `--disallowedTools` | Allow or refuse certain tools and commands for this run. |
| `--worktree [name]` | Work in a separate git copy so your files stay as they are. |
| `--sandbox` | Use the sandbox for this run. |
| `--subagent-model`, `--auto-model` | Which models helpers, and the auto-mode checker, use. |
| `--no-web-search` | Turn off Lumo's web search for this run (it is on by default). |

## Not done yet

- The sandbox is tested on Linux only; macOS and Windows are not.
- The privacy guard finds patterns (emails, cards, keys); names of people and places only with the optional English model.
- `/resume` does not read Cursor or Gemini CLI sessions.
- More in [docs/COMMANDS.md](docs/COMMANDS.md#not-done-yet).

## More

[Settings](docs/CONFIG.md) · [Every added command in full](docs/COMMANDS.md) · [Help articles](docs/kb/README.md) (Lumo Code's: say `owl`
where they say `lumo`) · [How it is built](ARCHITECTURE.md) · [Contributing](CONTRIBUTING.md) · [What changed](CHANGES.md)
