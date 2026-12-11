# Hooks, extensions and trusted project settings

## Hooks: run your own commands around the agent

A hook runs a command when something happens: when a session starts or ends, when you send a
prompt, before or after a tool call, when a turn ends, or before the conversation is compacted.
Use them to format files after edits, block commands you never want, run checks, or add context
to what the agent sees.

Put hooks in `~/.lumo/hooks.json` (all projects) or `.lumo/hooks.json` (this project). After
changing hooks or extensions, `/reload` picks them up in the running session.

```json
{
  "hooks": [
    { "event": "post_tool", "match": "filesystem__fs_*", "command": "cargo fmt" },
    { "event": "pre_tool", "match": "bash__run", "command": "./scripts/check-command.sh" },
    { "event": "turn_end", "command": "cargo clippy -q 2>&1 | head -50" }
  ]
}
```

- `event`: one of these.

  | Event | When | Its input also has |
  |---|---|---|
  | `session_start` | the session starts, or is resumed | `resumed`, `session_path` |
  | `user_prompt` | you send a prompt, before the agent sees it | `prompt` |
  | `pre_tool` | before a tool call, once it's approved | `tool`, `args` |
  | `post_tool` | after a tool call | `tool`, `args`, `output` |
  | `turn_end` | the agent has finished replying | `last_message` |
  | `pre_compact` | before older messages are [summarised](compaction.md) | `trigger`, `messages` |
  | `session_end` | you quit | `session_path`, `messages` |
  | `notification` | Owl is waiting for you: an approval to answer, or a question (it can't answer or block; use it for a desktop notification or a sound) | `kind` (`approval` or `question`), `message` |

- `match` (optional): which tools, by name, for `pre_tool` and `post_tool`. `*` matches
  anything and `|` separates alternatives, for example
  `filesystem__fs_write|filesystem__fs_edit`.
- `command` runs in the project folder. It gets the details as JSON on its input (always with
  `event` and `session_id`), and these environment variables: `LUMO_HOOK_EVENT`, `LUMO_TOOL`,
  `LUMO_ROOT`, and `LUMO_FILES` (the files a tool changed). In the interactive UI,
  `LUMO_SOCKET` is set too, so a hook can show a toast with `lumo ui toast "…"` (see
  [plugins](plugins.md#add-to-the-ui)).
- `env` (optional): more environment variables for the command.
- `timeout_ms` (optional): how long it may run; the default is 60 seconds.

`messages` is the conversation as a list of `{"role": …, "content": …}` objects, without the
system prompt or image data.

### The layout Cursor and Claude Code use

`hooks.json` can also key hooks by event, as Cursor and Claude Code do. That makes it easier
for tools that already write those files, such as memory-service installers, to write Lumo
Code's too:

```json
{
  "hooks": {
    "sessionStart": [{ "command": "node ~/ov/hook.mjs sessionStart lumo", "timeout": 30 }],
    "userPrompt":   [{ "command": "node ~/ov/hook.mjs userPrompt lumo", "timeout": 20 }],
    "preTool": [
      { "matcher": "bash__run", "hooks": [{ "type": "command", "command": "./check.sh" }] }
    ]
  }
}
```

- Events can be written `session_start`, `sessionStart` or `SessionStart`. Keys that aren't
  Lumo Code events, such as Cursor's `beforeReadFile` or Claude Code's `Stop`, are skipped
  with a warning. Other tools' hooks expect their own input, so Lumo Code doesn't run them
  under a similar-sounding event.
- `timeout` is in seconds; `timeout_ms` still works. `matcher` means the same as `match`.
- A Claude Code matcher group (`matcher` with a `hooks` list inside) applies its matcher to
  each hook in it. Only `"type": "command"` hooks run; other types are skipped with a warning.

What the exit code does:

| Exit code | `pre_tool`, `user_prompt` | `post_tool`, `turn_end` | the others |
|---|---|---|---|
| 0 | it goes ahead | nothing more | nothing more |
| 2 | the tool call or prompt is blocked | the command's output is sent to the agent, to act on | its output is shown to you |
| anything else | a warning is shown | a warning is shown | a warning is shown |

### Replying with JSON

When a hook exits with 0, it can print a JSON object to say more:

```json
{ "decision": "block", "reason": "not on the release branch" }
{ "additional_context": "The user prefers pnpm. Last time, the flaky test was auth.spec.ts." }
```

- `"decision": "block"` does what exit code 2 does, with `reason` as the message.
- `additional_context` is added for the agent to read, from `session_start` (with your first
  prompt) and `user_prompt` (with that prompt). For these two events, plain text printed on
  stdout counts as context too. Lumo Code tells you when a prompt got context from hooks, and
  saves it with the prompt, so a resumed session sees the same thing. Up to 32,768 characters
  per hook are kept.

Subagents run only the `pre_tool` and `post_tool` hooks.

To share a set of hooks with tools, MCP servers and options, make it a [plugin](plugins.md).

## Extensions: give the agent new tools

An extension adds tools that run your commands. Create a folder in `.lumo/extensions/` (or
`~/.lumo/extensions/`) with an `extension.json`:

```json
{
  "name": "jira",
  "description": "Our issue tracker",
  "tools": [
    {
      "name": "search",
      "description": "Search issues by text",
      "parameters": {
        "type": "object",
        "properties": { "query": { "type": "string" } },
        "required": ["query"]
      },
      "command": "python3 search.py"
    }
  ]
}
```

The tool is called `jira__search`. Its command runs in the project folder, gets the arguments
as JSON on its input, and whatever it prints is the result (the default time limit is 2
minutes; set `timeout_ms` to change it). `LUMO_EXTENSION_DIR` is the extension's folder.

Tools from a project's extensions always count as running commands, so Lumo Code asks before
using them unless your mode or a [rule](permissions.md) allows it. A project's extension waits
for `lumo trust` (below), and is ignored if one of yours or a plugin has its name, or if its
name starts with `mcp-` (MCP servers' tools are called `mcp-<server>__<tool>`). `/extensions`
lists what's loaded.

## Trusting a project's settings

Some project settings could make Lumo Code do things without asking: hooks run commands, and
`allow` rules skip approvals. So a project's `.lumo/hooks.json`, a `.lumo/permissions.json`
with `allow` rules, its [MCP servers](mcp.md) (`.lumo/mcp.json` or `.mcp.json`), and the
[plugins](plugins.md) its `.lumo/config.json` enables or turns off (and their `plugin.json`),
its extensions (`.lumo/extensions/*/extension.json`) and its
[harnesses](other-models.md#models-without-tool-calling-and-harnesses) (`.lumo/harnesses/*.json`)
are ignored until you trust them. Anyone could commit these files, so this
protects you when you open someone else's project.

When a project has such a file, Lumo Code says it's ignoring it. To review and trust it:

```sh
lumo trust
```

It shows each file and asks. Trust is for the file exactly as it is: if the file changes (after
a `git pull`, say), Lumo Code ignores it again until you trust it again. Your own files in
`~/.lumo` are always used.
