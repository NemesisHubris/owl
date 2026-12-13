# Install Lumo Code and run it for the first time

Lumo Code runs in your terminal on macOS (Apple silicon or Intel), Linux (x86_64 or arm64) and
Windows (x64). To use it with Lumo you need a Proton plan that includes the Lumo API: Lumo Ultra,
Lumo Professional, Proton Workspace Premium or Proton Visionary. Without one, use your own API
key for Claude, OpenAI or OpenRouter, or a model on your computer.

## Install

### macOS and Linux

1. In a terminal, run:

   ```sh
   curl -fsSL https://lumo.protondownload.com/code/latest/install.sh | sh
   ```

You don't need an account or a token for this.

The installer downloads the latest release for your computer, checks it against the release's
signed list of checksums (or, on a Mac without OpenSSL 3, Proton's signature on the app), and
puts `lumo` in `~/.local/bin`. If that folder isn't on your PATH, it tells you the line to add
to your shell profile.

Options, set before `sh`:

- `LUMO_VERSION=0.2.0` installs a particular release. Each release also has its own installer,
  for example `https://lumo.protondownload.com/code/0.2.0/install.sh`.
- `LUMO_INSTALL_DIR=/somewhere/bin` installs somewhere else.

### Homebrew

On macOS or Linux with [Homebrew](https://brew.sh), you can install it as a formula instead:

```sh
brew install protonlumo/tap/lumo
```

Use the full name, `protonlumo/tap/lumo`: a plain `lumo` is the Lumo desktop app's cask. The
formula installs the same signed release, and Homebrew updates it: run
`brew upgrade protonlumo/tap/lumo`. `lumo update` leaves it to Homebrew.

### Windows

Lumo Code runs on Windows x64, and on Windows on Arm through emulation:

1. Open PowerShell (you don't need to run it as administrator).
2. Run:

   ```powershell
   irm https://lumo.protondownload.com/code/latest/install.ps1 | iex
   ```

3. Open a new terminal, so it picks up the new PATH, and run `lumo`.

The installer downloads the latest signed release, checks its checksum and Proton's signature, puts `lumo.exe`
in `%LOCALAPPDATA%\Programs\lumo`, and adds that folder to your PATH. It takes the same options
as on macOS and Linux; set them first, for example `$env:LUMO_VERSION = '0.2.0'` or
`$env:LUMO_INSTALL_DIR = 'D:\tools\lumo'`.

### A build that isn't released yet

To try a branch's build before it's released, set `LUMO_REF=<branch>` for the installer or
`lumo update`. It comes from the builds on Proton's GitLab, which need a GitLab personal access
token with the `read_api` scope:

1. Open [Personal access tokens](https://gitlab.protontech.ch/-/user_settings/personal_access_tokens?name=lumo-install&scopes=read_api)
   (the name and scope are filled in), choose an expiry date and select **Create token**.
2. In a terminal, run:

   ```sh
   export GITLAB_TOKEN=<your token>
   curl -fsSL https://lumo.protondownload.com/code/latest/install.sh | LUMO_REF=<branch> sh
   ```

If you're signed in with the `glab` command-line tool, you can skip the token: the installer
uses glab's. `LUMO_REF=main` takes the latest build on main from the
[Pages site](https://lumo-code-8406bf.gitlab-pages.protontech.ch/), which needs no token.

If PowerShell says running scripts is disabled (this can happen with `.\install.ps1`, but not with
the `irm … | iex` line), run
`powershell -ExecutionPolicy Bypass -File .\install.ps1` instead.

Install
[Git for Windows](https://git-scm.com/download/win) too: Lumo Code runs commands in Git Bash when
it's there, and models write better bash than PowerShell.

### From source

With Rust 1.88 or newer (`rustup update stable`):

```sh
git clone git@gitlab.protontech.ch:lumo/lumo-code.git && cd lumo-code
cargo install --path crates/lumo-cli
```

## First run

1. Go to the root of a project: `cd ~/code/my-project`. Lumo Code can only read and write inside
   the folder you start it in (or the one you pass with `-C <dir>`).
2. Run `lumo`.
3. The first time, it asks how to reach a model:
   - **Sign in with Proton** opens your browser to sign in to your Proton account. Approve the
     sign-in, and Lumo Code starts.
   - **Use your own API key** asks for the provider, your key and a model, and whether to turn
     on privacy mode, which is a good idea when requests go to another company.

   See [Sign in, plans and API keys](signing-in.md). `lumo setup` asks again any time.
4. Type what you want done, for example `fix the failing test`, and press **Enter**.

The start screen shows the version, your account and plan, the model, whether requests are
encrypted, the project, and a few keys to remember.

![The Lumo Code start screen](images/start-screen.png)

Before the agent changes a file or runs a command, it asks you. Press **y** to allow it once,
**a** to allow that tool for the rest of the session, or **n** to say no. See
[Permission modes and approvals](permissions.md) to ask less often.

You see each step as it happens: the files it read, the changes it made, and the commands it
ran with their output.

![A finished turn: files read, an edit, and the tests passing](images/turn.png)

Type `/` to see every command, or `/help` for commands and keys.

![The command list](images/commands.png)

## Useful keys

| Key | What it does |
|---|---|
| Enter | send; while the agent works, add to what it's doing |
| alt+enter | queue a message for after the current turn |
| shift+enter or ctrl+j | new line |
| @ | attach a file or folder (tab completes) |
| ! | run a shell command yourself (on an empty prompt); Lumo sees its output and replies |
| ctrl+v | paste an image |
| shift+tab | change permission mode |
| Esc | stop the agent; when it's idle, twice clears the prompt (↑ brings it back) |
| ctrl+r | review everything the session changed |
| ctrl+t | show a plugin's side pane, the next one, or none |
| ctrl+z | suspend to the shell; `fg` brings it back |
| ctrl+c twice, or ctrl+d | quit |

With Lumo, a pasted image keeps being sent with the conversation, so you can ask about it again
later ("can you read the highlighted text?"). The 10 most recent images are kept, because a Lumo
request takes 10 at most; older ones are left out, with a note to the model saying so. With other
providers, an image is sent for the rest of its request only, which keeps later requests fast:
paste it again if the model should look at it again.

With Lumo, you can also ask for images: "make a 512px app icon of a cat", or "make the background
of this screenshot transparent" with an image pasted, and then "make it green". Lumo runs its image
tools on the server (`describe_image`, `edit_image` and `generate_image`), so models that can't see
images themselves can still read one. Each image it makes or edits is saved in the project as
`lumo-images/<id>.jpg` (or `.png`), and a notice says where. An image with the same name is never
replaced: the new one gets `-2`, `-3` and so on. In plan mode nothing is written to the project,
so the image goes to `~/.lumo/images/` instead. Images Lumo makes stay in the conversation too, so
it can keep changing them. A model that says it can't take images doesn't get the image tools,
and other providers never do.

## Scrolling and copying

Lumo Code uses the whole terminal window while it runs.
Smart mouse selection is the default.
Drag to select text, and Lumo copies it when you release the mouse.
Copies omit borders and join wrapped lines.
Double-clicking copies the word or link under the pointer.
On Windows, right-clicking pastes into the prompt.
Dragging over the prompt copies what you typed, with its line breaks; clicking in the prompt moves the cursor there.
Use the mouse wheel or **PgUp** and **PgDn** to scroll the conversation.

To let your terminal handle selection and copying, set `mouse_selection` to `classic` in `~/.lumo/config.json`:

```json
{
  "mouse_selection": "classic"
}
```

If the file already exists, add the field beside its existing fields.
`LUMO_HOME` changes the configuration directory.
The accepted values are `smart` and `classic`.
Omitting the field selects `smart`.
In classic mode, drag to select text in the conversation or prompt, then use your terminal's copy shortcut.
Use **PgUp** and **PgDn** to scroll the conversation in this mode.

In smart mode, hold **shift** while dragging for terminal selection (**option** in iTerm2).
Over SSH, smart copying asks your terminal to set the local clipboard.
In iTerm2, enable **Settings › General › Selection › Applications in terminal may access clipboard**.
In tmux, set `set -g set-clipboard on`.

When you quit, the window goes back to how it was before you started Lumo Code. To keep the
conversation in your terminal instead, run `lumo --inline` (or set `LUMO_INLINE=1`). Lumo Code
then writes into your terminal like any other command, and you scroll, search and copy with
your terminal. Those copies include the bars and borders.

## Tab title and progress bar

The terminal tab shows what Lumo Code is doing, so you can tell from another tab:

- **✧ ✦ ✶ ✷ ✸** twinkling: working.
- **✱**: waiting for you to approve something or answer a question.
- **✺**: done while you were in another tab or app; it turns back into ✦ when you return.
- **✦**: done, your turn.

In terminals with a progress bar (Ghostty, Windows Terminal), a bar along the top
moves while it works and stays still while it waits for you. Set `LUMO_NO_PROGRESS=1` to turn
the bar off, or `LUMO_NO_TITLE=1` to leave the tab title alone.

When Lumo Code needs you (an approval or a question) while you're in another tab or app, or
finishes while you're away, it rings the terminal's bell. Depending on the terminal, that marks
the tab, bounces the dock icon or plays a sound; tmux marks the window. If the terminal doesn't
say when it's in front, it rings for every approval. Set `LUMO_NO_BELL=1` to turn it off.

## Keep it up to date

Run `lumo update`. It downloads the latest release from the same place as the installer, which
needs no token, checks it, and replaces `lumo`. `lumo update --check` only says whether there's a
newer version, and `lumo update --force` reinstalls the latest release even when you already have
it. Rerunning the installer does the same: it replaces the `lumo`
on your PATH, where it is. Neither touches a binary something else owns -- Homebrew, cargo, or the
deb/rpm package in `/usr/bin`, which upgrades with `apt-get install --only-upgrade lumo` or
`dnf upgrade lumo`.

`lumo update --version 0.2.0` installs a particular release. `LUMO_REF=<branch>` installs a
branch's build instead, from GitLab, so it needs the same token as above.

`LUMO_CODE_SSH=1` reaches the repository over SSH with your key instead and builds it here, which
needs a Rust toolchain and takes a few minutes. A source build updates the same way, by commit
rather than version number, so `lumo update --check` says whether the ref moved:

```sh
LUMO_CODE_SSH=1 lumo update
```

### Updating a build from before the move

The repository moved from `msa/machine-learning/lumo-code` to `lumo/lumo-code`. Builds from
before the move look for updates in the old place, so `lumo update` there says it's up to date,
or can't find the builds. Update once with the update script; after that, `lumo update` works:

```sh
export GITLAB_TOKEN=<your token>   # or leave it out if glab is signed in
curl -fsSL -H "PRIVATE-TOKEN: $GITLAB_TOKEN" \
  "https://gitlab.protontech.ch/api/v4/projects/lumo%2Flumo-code/repository/files/update.sh/raw?ref=main" | sh
```

On Windows, in PowerShell:

```powershell
irm -Headers @{ 'PRIVATE-TOKEN' = $env:GITLAB_TOKEN } 'https://gitlab.protontech.ch/api/v4/projects/lumo%2Flumo-code/repository/files/update.ps1/raw?ref=main' | iex
```

To check which you have, run `lumo update --check`. If it doesn't offer the latest version, use
the script.
