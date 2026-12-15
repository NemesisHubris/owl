# Troubleshooting

## Installing

**"need a GitLab token to download the CI builds"**
You asked for a branch's build (`LUMO_REF`), which comes from GitLab rather than the published
releases, so the installer needs a GitLab personal access token with `read_api`. Make one (the link in the
message fills in the details), then `export GITLAB_TOKEN=<token>` (in PowerShell,
`$env:GITLAB_TOKEN = '<token>'`) and run the installer again. Or sign in with
`glab auth login --hostname gitlab.protontech.ch`.

**"couldn't download lumo-….tar.gz" (or `.zip` on Windows)**
Without `LUMO_REF`, the installer downloads a release from `https://lumo.protondownload.com/code/`
with no token, so check that you can open
[the latest version number](https://lumo.protondownload.com/code/latest/VERSION) in a browser.
With `LUMO_VERSION`, check that the release exists: each has a folder such as
`https://lumo.protondownload.com/code/0.5.13/`. For a branch (`LUMO_REF`), the token may be wrong
or expired (curl says `error: 401`), it may have no access to
the project (`error: 403`; this happens with `glab` signed in with a token for other work), or
there's no finished `dist` job yet for that branch in the project's pipelines.

**"`~/.local/bin` isn't on your PATH"**
Add the line the installer printed to your shell profile (`~/.zshrc`, `~/.bashrc`, …) and open
a new terminal.

**Windows: "run install.ps1 in PowerShell instead"**
`install.sh` is for macOS and Linux, so it stops in Git Bash. Open PowerShell and use the
Windows command in [Install Lumo Code](getting-started.md#windows).

**Windows: `irm` fails with "401 Unauthorized" or "404 Not Found"**
GitLab didn't accept the token, or it has no `read_api` scope. Check that `$env:GITLAB_TOKEN`
is set in the same PowerShell window, then run the command again.

**Windows: "running scripts is disabled on this system"**
Run `powershell -ExecutionPolicy Bypass -File .\install.ps1`, or use the `irm … | iex` command,
which isn't affected.

## Signing in

**"… is on the free plan" or "… has Lumo Plus, which doesn't include the Lumo API"**
Lumo Code uses the Lumo API, which comes with Lumo Ultra, Lumo Professional, Proton Workspace
Premium and Proton Visionary. Follow the link in the message to get Lumo Ultra, then run `lumo`
again. Or run `lumo setup` to use your own API key for another provider. See
[Sign in, plans and API keys](signing-in.md).

**"… doesn't have a Lumo seat. Ask your organisation's admin"**
Your organisation manages Lumo seats. Ask your admin to assign you one.

**"Lumo Code with Lumo needs your Lumo account: run `lumo login` first"**
You ran Lumo Code one-shot (`-p`) or without a terminal, where it can't sign you in or ask
questions. Run `lumo login` or `lumo setup` first, or for CI use an API key: `export
LUMO_API_KEY=…` (make one with `lumo keys create`).

**"provider `anthropic` needs an API key"** (or `openai`, `openrouter`)
No key is saved for that provider. Run `lumo setup`, or set the variable the message names.

**The browser doesn't open**
Run `lumo login --no-browser` and open the printed address yourself.

## Running

**"the interactive UI needs a terminal"**
You ran `lumo` with its input or output redirected. Use `lumo -p "…"` for scripts.

**"Couldn't save this session to Lumo (…); will retry as the session goes on"**
Lumo couldn't be reached. Your session is safe on your computer, and Lumo Code keeps trying. To
catch up later, run `lumo sync` in the project.

**The project's hooks or permissions are being ignored**
They haven't been trusted, or they changed since you trusted them. Run `lumo trust`. See
[Hooks, extensions and trusted project settings](hooks-and-extensions.md).

**An MCP server's tools are missing**
Run `lumo mcp` to see what's wrong with each server:

- For a local server that won't start, look in `~/.lumo/mcp/logs/<name>.log`.
- "needs you to sign in": run `lumo mcp login <name>`.
- A project's servers are off until you run `lumo trust`.

See [Connect other tools with MCP](mcp.md).

**macOS asks whether "security" may use Lumo Desktop's saved secrets**
That's Lumo Code reading the tokens and keys of the MCP servers you set up in Lumo Desktop.
Choose **Always Allow**. To avoid this altogether, add `"lumoDesktop": false` to
`~/.lumo/mcp.json`.

**Owl keeps asking about a command**
In ask, auto-edit and auto mode, some commands, such as `rm -rf` and `git push --force`, are always
checked, and so is anything after the agent has read from the web. In auto mode a second model
decides first. Yolo mode never asks. See [Permission modes and approvals](permissions.md).

**"no model “…”"**
Type `/model` to see the models available, and pick one of those.

**The agent forgets things in a long session**
Older parts of the conversation are summarised to fit the model's window. Press **ctrl+o**
for the transcript, which shows the summary of what was kept, or use `/compact` with what to keep. See
[Long sessions and compaction](compaction.md).

**A session won't resume**
Its record has been changed or damaged. `lumo verify <id>` says what's wrong. You can still read
the file in `~/.lumo/sessions/`.

**Colours are hard to read (diffs, code, status)**
Lumo Code picks a light or dark palette when it starts, by asking your terminal for its
background colour (or reading `COLORFGBG`). If the terminal doesn't answer, or you're in a
multiplexer that blocks the question, it follows macOS's light or dark mode, and otherwise
assumes dark. When it guesses wrong, type `/theme light` or `/theme dark`: it switches now and
is saved in `~/.lumo/config.json` for next time. `LUMO_THEME=light` or `dark` also works.

**Windows: commands fail or look odd**
Install [Git for Windows](https://git-scm.com/download/win). Without it, commands run in
PowerShell, and models write better bash.

## Updating

**`lumo update` says it needs a GitLab token, or that GitLab refused it**
`lumo update` normally takes the latest release from `https://lumo.protondownload.com/code/`,
which needs no token. It asks for one when you ask for a branch's build with `LUMO_REF=<branch>`,
which is only on GitLab. Set `GITLAB_TOKEN` to a personal access token with the `read_api` scope,
or sign in with `glab auth login --hostname gitlab.protontech.ch`.

**`lumo update` says it's up to date, or can't find the builds, on an older install**
Builds from before the repository moved to `lumo/lumo-code` still look in the old place. Run
the update script once (see [Updating a build from before the move](getting-started.md#updating-a-build-from-before-the-move)),
and `lumo update` works again.

**`lumo update` says it's up to date, but main has changed**
`lumo update` installs releases, and main's changes reach it with the next release. To try main
now, run `LUMO_REF=main lumo update --force`: builds on main often keep the same version number.

**"…is managed by Homebrew" / "…installed with cargo" / "…system package manager"**
Update it the same way you installed it: `brew upgrade protonlumo/tap/lumo`, `cargo install`
again, or for the deb/rpm package in `/usr/bin` run `apt-get install --only-upgrade lumo`
(Debian/Ubuntu) or `dnf upgrade lumo` (Fedora/RHEL). `lumo update` refuses these deliberately: putting a binary of
your own over `/usr/bin/lumo` leaves it disagreeing with the package database.

## Getting help

Include the output of `lumo --version` and `lumo whoami`, and what you ran. For a session
problem, `lumo verify --json <id>` helps. Don't share session files without checking them: they
contain your code and conversation in plain text.

To see exactly what a provider sends back, set `LUMO_DEBUG_SSE=<file>`: the raw response stream is
appended to that file. It holds whole replies, so treat it like a session file.
