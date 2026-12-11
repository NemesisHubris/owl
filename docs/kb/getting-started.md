# Install Owl and run it for the first time

Owl runs in your terminal. It is built for Linux (x86_64 and arm64), macOS (Apple silicon and
Intel) and Windows (x64 and arm64), but **there is no release yet**: the installers in the
repository (`install.sh`, `install.ps1`) are ready for the day there is one, and until then Owl
is built from source. Owl can talk to Proton's Lumo (a Proton plan that includes the Lumo API,
with the official sign-in), or to your own API key for Claude, OpenAI, OpenRouter, Gemini,
DeepSeek, Groq, xAI or Mistral, or a model on your computer (Ollama, LM Studio).

## Install

### Build from source

Build in a container, so the build scripts of the libraries never run on your computer. The
exact command is in the top-level README under "Build and run". The result is one program,
`owl`. Copy it somewhere on your PATH, for example `~/.local/bin`.

### When there is a release

On macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/NemesisHubris/owl/main/install.sh | sh
```

On Windows, in PowerShell: `irm https://raw.githubusercontent.com/NemesisHubris/owl/main/install.ps1 | iex`

The installer downloads the release for your computer, checks it against the checksum file next
to it, and puts `owl` in `~/.local/bin` (`%LOCALAPPDATA%\Programs\owl` on Windows). Options,
set before the command: `OWL_VERSION=0.7.0` for a particular release and `OWL_INSTALL_DIR` for
another folder. Owl does not update itself and never installs Proton's Lumo Code over itself.

Install [Git for Windows](https://git-scm.com/download/win) too on Windows: Owl runs commands in
Git Bash when it is there, and models write better bash than PowerShell.

## First run

1. Go to the root of a project: `cd ~/code/my-project`. Owl can only read and write inside
   the folder you start it in (or the one you pass with `-C <dir>`).
2. Run `owl`.
3. The first time, it asks how to reach a model:
   - **Sign in with Proton** opens your browser to sign in to your Proton account. Approve the
     sign-in, and Owl starts.
   - **Use your own API key** asks for the provider, your key and a model, and whether to turn
     on privacy mode, which is a good idea when requests go to another company.

   See [Sign in, plans and API keys](signing-in.md). `owl setup` asks again any time.
4. Type what you want done, for example `fix the failing test`, and press **Enter**.

The start screen shows the version, your account and plan, the model, whether requests are
encrypted, the project, and a few keys to remember.

![The Owl start screen](images/start-screen.png)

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
| ! | run a shell command yourself (on an empty prompt); Owl sees its output and replies |
| ctrl+v | paste an image |
| shift+tab | change permission mode |
| Esc | stop the agent; when it's idle, twice clears the prompt (↑ brings it back) |
| ctrl+r | review everything the session changed |
| ctrl+t | show a plugin's side pane, the next one, or none |
| ctrl+z | suspend to the shell; `fg` brings it back |
| ctrl+c twice, or ctrl+d | quit |

Owl sees a pasted image for the rest of that request. When you send the next message, the image
is no longer sent, so later requests stay fast. Paste it again if Owl should look at it again.

## Scrolling and copying

Owl uses the whole terminal window while it runs.
Smart mouse selection is the default.
Drag to select text, and Owl copies it when you release the mouse.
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

When you quit, the window goes back to how it was before you started Owl. To keep the
conversation in your terminal instead, run `owl --inline` (or set `LUMO_INLINE=1`). Owl
then writes into your terminal like any other command, and you scroll, search and copy with
your terminal. Those copies include the bars and borders.

## Tab title and progress bar

The terminal tab shows what Owl is doing, so you can tell from another tab:

- **✧ ✦ ✶ ✷ ✸** twinkling: working.
- **✱**: waiting for you to approve something or answer a question.
- **✺**: done while you were in another tab or app; it turns back into ✦ when you return.
- **✦**: done, your turn.

In terminals with a progress bar (Ghostty, Windows Terminal), a bar along the top
moves while it works and stays still while it waits for you. Set `LUMO_NO_PROGRESS=1` to turn
the bar off, or `LUMO_NO_TITLE=1` to leave the tab title alone.

When Owl needs you (an approval or a question) while you're in another tab or app, or
finishes while you're away, it rings the terminal's bell. Depending on the terminal, that marks
the tab, bounces the dock icon or plays a sound; tmux marks the window. If the terminal doesn't
say when it's in front, it rings for every approval. Set `LUMO_NO_BELL=1` to turn it off.

## Keep it up to date

Owl does not update itself, and `owl update` refuses to run: it would replace Owl with Proton's
Lumo Code. Rebuild Owl from its own source (`git pull`, then the build command in the README),
or, once there are releases, run the installer again: it replaces the `owl` on your PATH.
