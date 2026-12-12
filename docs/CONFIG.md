# Owl's settings file

Owl keeps your own settings in one file: `$LUMO_HOME/config.json` (`~/.lumo/config.json` unless you moved it). It is plain JSON. A project cannot set any of these: only this file in your own home is read, so a repository can't change how Owl behaves by shipping its own copy. The settings panel (`/config`) and the commands below write to it for you and keep every key they don't know about. If the file isn't valid JSON, Owl says so and leaves it alone.

**The easy way:** `owl config` lists every setting with its value and what it does. `owl config set effort high` changes one, `owl config unset effort` puts it back, `owl config edit` opens the file in your editor and checks afterwards that Owl can still read it, and `owl config path` prints where it is. Inside Owl, `/config` is the same as a screen.

| Key | Values | What it does | Easier way to set it |
|---|---|---|---|
| `provider`, `model` | provider name, model name | The default provider and model for a new session. | `/model` |
| `subagent_model` | model name | The model subagents use: helpers Owl hands one job (the built-in `agent__explore`, or an agent from a file), each working alone in a fresh context and reporting back. | the `/config` panel, or `--subagent-model` |
| `auto_model` | model name | The model that checks each command in auto mode, for the session and for its subagents. | the `/config` panel, or `--auto-model` |
| `custom_models` | a list of model names | Models you added to the `/model` list, for a service that does not list its own. | `/model add <name>` |
| `hidden_models` | a list of model names | Models left out of the `/model` list. The one in use always shows. | `/model remove <name>`, `/model restore` |
| `mode` | `"ask"` (default), `"auto-edit"`, `"auto"` or `"plan"` (`"yolo"` is never read from here) | The permission mode a new session starts in. `--mode` wins. | the `/config` panel |
| `terse` | `true` (default) or `false` | Ask the model for short replies. | `/terse`, or the `/config` panel |
| `details` | `"compact"` (default), `"regular"` or `"full"` | How much of each tool call shows. | `/details`, or the `/config` panel |
| `context_window` | a number of tokens such as `200000` | The model's context size, for a provider that does not report it. `--context-window` wins. | the `/config` panel |
| `web_search` | `true` (default) or `false` | Lumo's server-side web search (Lumo only). After a search the session counts as having read the web, so shell commands and file changes are confirmed from then on. `--no-web-search` turns it off for a run. | the `/config` panel |
| `past_sessions` | `true` (default) or `false` | Let the model search and read this project's earlier sessions (tools `sessions__search` and `sessions__read`). Off: it can only look back in the current session. | `owl config set past_sessions false` |
| `effort` | `off`, `low`, `medium`, `high`, `xhigh`, `max` | How hard the model thinks, for new sessions. | `/effort` |
| `compact_at` | a share between 10% and 95% such as `"70%"`, or a token count such as `"100k"`; `""` for the default | When the conversation is summarised on its own. | `/autocompact` |
| `mouse_selection` | `"smart"` (default) or `"classic"` | How dragging with the mouse selects text. | the `/config` panel |
| `statusLine` | a command string, or `{"type": "command", "command": "…"}` | A command whose first output line replaces the status line. | `/statusline` |
| `editorMode` | `"vim"` | Vim keys in the prompt. | `/vim`, or the `/config` panel |
| `git` | `{"co_author": true}` | End commits Owl makes with a `Co-authored-by` line. Off by default. | `/sign`, or the `/config` panel |
| `sandbox` | `true`, or `{"enabled": true, "network": false, "writable": ["~/scratch"]}` | Run the commands the model starts inside the operating system's sandbox. `writable` lists extra folders it may write to. `network` is `false` (none), `true` (everything), or a list of hosts such as `["github.com", "*.crates.io"]` (Linux): commands then reach only those names, over HTTP and HTTPS, through a filtering proxy that also refuses addresses on your own machine and network. | `/sandbox`, or the `/config` panel |
| `shell` | `{"pass_env": ["GH_TOKEN"], "keep_secrets": false}` | Commands the model runs do not get variables whose names look like secrets (a word such as KEY, TOKEN, SECRET, PASSWORD, CREDENTIAL, AUTH in the name; `SSH_AUTH_SOCK` is always passed). `pass_env` names ones to let through; `keep_secrets: true` turns this off. Read from your own config only. | edit the file |
| `trust` | `{"all_folders": true}` | Treat every folder as trusted, so a project's `AGENTS.md`, memory and skills are always read. | `/trust` for one folder |
| `memory` | `{"builtin": false}` | Turn the built-in memory off. | edit the file |
| `plugins` | one entry per plugin | Which plugins are enabled and where they come from. | `owl plugin …` |
| `keybindings` | an object such as `{"editor": "ctrl+h"}` | Your own shortcuts. `/keybindings` lists the names. | `/keybindings` shows them; edit the file to change |
| `update_check` | `true` or `false` (default) | Once a day, ask GitHub whether a newer Owl exists. | `owl config set update_check true` |
| `onboarded` | `true` or `false` | Whether the first-run questions were answered. Remove it to be asked again. | `owl config unset onboarded` |
| `telemetry` | `false` | Nothing is sent. (Owl never sends usage data, so this changes nothing in Owl.) | – |

Other files in the same folder: `providers.json` (the services you added: `/setup` adds one, `/provider` lists and removes them), `mcp.json` (MCP servers), `permissions.json` (what is allowed and blocked), `AGENTS.md` (instructions for every project), `memory.md`, and the `skills/` and `prompts/` folders.

Environment variables win over the file where both exist (`LUMO_HOME`, `LUMO_SUBAGENT_MODEL`, `LUMO_AUTO_MODEL`, `OWL_SANDBOX`).

## Every file Owl keeps

All in `~/.lumo/` (or `$LUMO_HOME`) unless it says "in a project". A project's `.lumo/` folder can hold its own copy of some of them; a project can never switch off a protection your own file turns on.

| File or folder | What it holds | Edit it? |
|---|---|---|
| `config.json` | Your settings: model, helper models, effort, starting mode, summarise threshold, context size, display, sandbox, plugins. The `/config` screen is the picture version. | Use `/config` |
| `permissions.json` (also in a project) | Your allow, ask and deny rules for tools and commands. | Rarely; `a` at a prompt adds to it |
| `privacy.json` (also in a project) | Whether the privacy guard is on, terms to always mask (`deny`), strings to leave alone (`allow`), the name-finding model choice. | `/privacy`, or by hand for `deny` |
| `mcp.json` (also in a project) | The MCP servers you added. Secrets in it are `${secret:NAME}` references; the values are in your system keychain. | `/mcp` |
| `providers.json` | Your own model providers (address, key variable, context size). | By hand, or `owl setup` |
| `memory.md` (also in a project) | Notes Owl remembers for you and for the project. | `/memory <note>`, or by hand |
| `hooks.json`, `skills/`, `plugins`, `extensions` | Things that run or add to Owl. Owl only reads them from your own folder, or from a project you trusted. | By hand |
| `trusted.json` | The project folders you said to trust. | `/trust` |
| `sessions/` | Your saved conversations, each a signed chain you can verify. | No |
| `keys/` | The key that signs your sessions. Never share it. | No |
| `models/` | The downloaded name-finding model for the privacy guard. | `owl privacy download-model` |
| `command-usage.json` | How often you run each command, so the menu lists your favourites first. | No |
| `run/` | One small file per open session, so sessions can see each other (`/peers`, `/dashboard`). | No |
| `images/` | Pictures you pasted. | No |
| `account.json`, `credentials.json` | Your sign-in, if you use one, and keys saved without a keychain. | No; `owl logout` removes them |
| `update-check.json`, `telemetry.json` | Left by Lumo Code; Owl does not check for updates or send telemetry. | No |

In a project (not in `~/.lumo`): `AGENTS.md` (instructions for the agent), `.lumo/skills/`, `.lumo/mcp.json`, `.lumo/permissions.json`, `.lumo/privacy.json`. Owl adds the personal ones of these to the repository's local exclude list so they are not committed by accident.
