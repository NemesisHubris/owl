---
name: lumo-config
description: Set up Owl itself - preferred models, providers, mouse selection, config.json, plugins, hooks, MCP servers, extension tools and hunts
---

# Setting up Lumo Code

Use this when the user asks you to configure Lumo Code itself, including startup preferences,
plugins, hooks, MCP servers, extension tools, or connections to services.
Read the reference for the part you are changing before writing anything:

- `config.md`: user preferences (`~/.lumo/config.json` or `$LUMO_HOME/config.json`), preferred
  models and providers, and `mouse_selection` (`smart` by default, or `classic` for terminal-native selection).
- `plugins.md`: plugins (`plugin.json`, `config.json`, options, `lumo plugin`, trust).
- `hooks-and-extensions.md`: hooks (events, what they get on stdin, exit codes and JSON
  replies) and extension tools.
- `mcp.md`: MCP servers (`mcp.json`).
- `hunt.md`: hunts (`.lumo/hunt.json`): polling MCP tools such as an error tracker in the
  background, and alerting on Slack, by email or on the desktop. Check the source's tool and
  arguments with `lumo mcp tools <server>` before writing it, and suggest `lumo hunt test`.

Load them with `skills__load` and `file`.

## Where things go

- **Project** settings live in the project's `.lumo/` folder, which you can write with the file
  tools. They're shared with everyone working on the project, and a project file that runs
  commands (hooks, MCP servers, plugins) stays off until the user runs `lumo trust`.
- **The user's own** settings live in `~/.lumo/` (or `$LUMO_HOME`). You can only change them
  with shell commands, and Lumo Code asks the user to confirm every such command, in every mode.
  Say what the change does before you make it.
- Prefer a **plugin** when a service needs several parts (hooks, an MCP server, tools) or
  options: one folder with a `plugin.json`, turned on with one entry in `config.json`. For a
  single MCP server, `mcp.json` is enough; for a single hook, `hooks.json`.
- Write a plugin into its own folder (for a personal one, e.g. `~/.lumo/plugins/<name>` or a
  folder the user chooses), then enable it with `lumo plugin add <folder>`, or
  `lumo plugin add --project <folder>` for the project. Both need the user to confirm.

## Rules

- Never write secrets (API keys, tokens) into these files. Use `${NAME}` so the value comes from
  the environment, and tell the user which variables to set.
- Don't run `lumo trust` for the user unless they ask; tell them which files need it and why.
- Check what you wrote: JSON has to parse (`jq . file`), and `lumo plugin` and `lumo mcp` list
  what loaded and any problems. Hook scripts can be tried by piping a sample payload into them.
- Hooks run on every matching event and should be quick: `user_prompt` hooks delay every prompt.
  Give network calls a short timeout, and have hooks exit 0 when the service is down, so a broken
  service doesn't block the user.
- Startup preferences from `config.md` take effect when Lumo restarts. `/reload` does not reread them.
- Plugin, hook, MCP, and extension changes take effect in a new session or after the user types `/reload`.
  You cannot run `/reload` yourself. Ask the user to run it.

## Services with their own installer

Some services ship an installer for other coding agents (Claude Code, Cursor, OpenCode). Don't
pipe it into a shell. Read it first, and see which hook scripts and MCP server it sets up. Lumo
Code reads the `hooks.json` layout Cursor and Claude Code use (events such as `sessionStart` or
`UserPromptSubmit`, `timeout` in seconds), so their hook scripts usually work unchanged: point a
plugin's `hooks` at them and its `mcpServers` at the service's MCP server. Where a script
expects another agent's payload, check the fields it reads against the ones in
`hooks-and-extensions.md`, and add a small wrapper script if they differ.
