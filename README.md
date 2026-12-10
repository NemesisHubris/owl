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
> **Install commands below:** the install instructions in the rest of this README are Proton's original text and install Proton's official
> `lumo` program, not Owl. To build Owl, see "About Owl" below.
>
> **Beta, and made with AI:** Owl is beta software. Most, if not all, of the changes in this fork were written with the help of AI, and
> they have not all been reviewed line by line by a person. Expect bugs and rough edges, read what it does before you trust it with
> anything important, and keep your own backups.
>
> **No warranty:** this program comes with ABSOLUTELY NO WARRANTY, to the extent permitted by law (GPL-3.0 sections 15 and 16).

---

## About Owl

Owl is Lumo Code with extra features on top. It runs as `owl`, keeps `~/.lumo` (or `$LUMO_HOME`) as its data folder, and
keeps every Lumo plugin, hook, skill, MCP file and extension working unchanged.

**What Owl adds** (the full dated list is in [CHANGES.md](CHANGES.md)):

| Area | What you get |
|---|---|
| Permission modes | `auto`: a second model call reviews each action before it runs and sees only what you typed, never what the agent read. Also `--yolo`, `--full-auto`, `--permission-mode` |
| Commands | `/sessions` (`/resume`), `/new`, `/skills`, `/plugins`, `/extensions`, `/hooks`, `/permissions`, `/plan`, `/status`, `/diff`, `/branch`, `/cost`, `/copy`, `/export`, `/init`, `/goal`, `/recap`, `/config`, `/music` |
| Screens | A fuzzy slash-command menu, argument menus under the prompt, short pickers and a settings panel at the bottom, a pixel-art start screen with clickable buttons |
| Models | `--subagent-model` and `--auto-model` (or `"subagent_model"` and `"auto_model"` in `config.json`) |
| Privacy | No telemetry, ever. No self-update. The installer scripts in this repository install Proton's `lumo`, not Owl |

**Build Owl** (in a container, so build scripts of dependencies never run on your computer):

```sh
docker run --rm --user 1000:1000 -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
  -v "$PWD":/src -v "$PWD/../build/target":/target -v "$PWD/../build/cargo-home":/cargo \
  -w /src rust:1 cargo build --release
```

The program ends up in `../build/target/release/owl`. `.cargo/config.toml` points Cargo at Proton's public Rust registry.
One dependency differs from upstream: Lumo Code pins a pre-release build of `proton-foundation-search` that is not in that
public registry, so Owl uses the published `3.0.0`.

---

![Splash Screen](docs/img/splash.png)

# Lumo Code

A privacy-first coding agent for your terminal, built on [Proton Lumo](https://lumo.proton.me).
It reads your code, edits files and runs commands, asking you first before it does anything
risky.

- **Private by design.** With Lumo, every request (prompts, code, tool calls, pasted images) is
  encrypted on your machine for Lumo's inference servers, so nothing in between can read it. The
  inference servers keep no logs. Sign in with `lumo login` and each session is also saved to
  your Lumo account with zero-access encryption. See
  [Lumo's security model](https://proton.me/blog/lumo-security-model).
- **Privacy mode masks personal data.** With `/privacy on`, emails, phone numbers, cards, keys
  and the terms you list are swapped for placeholders before a request leaves your computer
  ([more](docs/kb/privacy.md)).
- **You can see what changed.** **ctrl+r** opens a review of everything the session changed,
  with diffs and line comments that go back to the agent.
- **You can prove what happened.** Every session is a hash-chained, signed trace that
  `lumo verify` checks ([more](docs/kb/verify-and-review.md)).
- **It connects to your tools.** [MCP servers](docs/kb/mcp.md) for Slack, Jira, GitHub, Sentry,
  Proton Mail and more, plus skills, hooks and [plugins](docs/kb/plugins.md).

A minute of it, from approving an edit to a 2 a.m. crash that Sentry and Grafana both report,
grouped into one alert and a draft merge request by morning:

[![Lumo Code in a minute: click to watch](docs/img/lumo-code-video.png)](docs/video/lumo-code.mp4)

It also works with any OpenAI-compatible endpoint (OpenAI, OpenRouter, Ollama, LM Studio, …);
see [other models](docs/kb/other-models.md).

## Install

On macOS (Apple silicon or Intel) and Linux (x86_64 or arm64):

```sh
curl -fsSL https://lumo.protondownload.com/code/latest/install.sh | sh
```

On Windows (x64, or Arm through emulation), in PowerShell:

```powershell
irm https://lumo.protondownload.com/code/latest/install.ps1 | iex
```

The installers download the latest release for your platform, check its SHA-256 checksum, and
put `lumo` in `~/.local/bin`, or `%LOCALAPPDATA%\Programs\lumo` on Windows. `LUMO_VERSION=0.2.0`
installs a particular release, and `LUMO_INSTALL_DIR` changes where it goes. The Linux builds are
static, so they run on any distribution.

To update, run `lumo update` (`--check` only says whether there's a newer version).

## Quick start

```sh
# The first `lumo` signs you in with your Proton account in the browser, then starts.
lumo

# One-shot, for scripts and CI, with an API key made with `lumo keys create`.
export LUMO_API_KEY=...
lumo -p "summarise src/"
```

Run `lumo` from the root of the project you want to work on (or pass `-C <dir>`). The agent can
only read and write inside that directory. `lumo --help` lists every command and option.

## Documentation

The [help articles](docs/kb/README.md) cover installing, signing in, permissions, sessions and
sync, privacy, verifying, customising, other models and troubleshooting.

## Building from source

It isn't possible to build Lumo Code from this repository yet. It depends on crates from
Proton's internal Rust registry (`spedri`, `proton-foundation-search` and Proton's crypto
crates), which can't be reached from outside Proton. We plan to release them soon, and this
section will then say how to build. Until then, install a release with the installers above.
