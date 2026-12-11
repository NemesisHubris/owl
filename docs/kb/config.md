# Lumo Code startup preferences

User preferences live in `~/.lumo/config.json`.
If `LUMO_HOME` is set, use `$LUMO_HOME/config.json` instead.
These startup preferences are user settings, not project `.lumo/config.json` settings.
Keep existing fields when changing the file.

```json
{
  "model": "lumo-max",
  "mouse_selection": "smart",
  "theme": "auto",
  "updates": "ask"
}
```

## Theme

`theme` accepts `auto`, `light` or `dark`. The default is `auto`: Lumo asks the terminal for its
background colour (or reads `COLORFGBG`), and if the terminal doesn't answer, on macOS it follows
whether the system is in light or dark mode. `/theme light`, `/theme dark` and `/theme auto`
switch it during a session and save it here. `LUMO_THEME=light` or `LUMO_THEME=dark` wins over
the saved setting.

## Mouse selection

`mouse_selection` accepts `smart` or `classic`.
The default is `smart`, including when the configuration file does not exist.
In smart mode, Lumo handles mouse scrolling and selection, copies selected text on release, and omits borders from copies.
Double-clicking copies a word or link.
On Windows, right-clicking pastes into the prompt.
Dragging over the prompt copies the typed text, and clicking in it moves the cursor.

Set `"mouse_selection": "classic"` to let the terminal emulator handle mouse selection and copying, including text in the prompt.
In classic mode, use PgUp and PgDn to scroll Lumo's conversation.
In smart mode, hold Shift while dragging for terminal selection, or Option in iTerm2.
Mouse selection has no CLI flag or environment override.
Restart Lumo after changing this setting.
`/reload` does not reread startup preferences.

## Updates

`updates` accepts `ask`, `auto` or `off`. The default is `ask`.
At most once a day, an interactive session checks in the background for a newer release on
`https://lumo.protondownload.com/code/`; the check sends only Lumo Code's version, in its user agent.
The next session acts on what it found, so starting never waits on the network.
With `ask`, it asks before installing: `y` installs now, `n` asks again next time, `a` installs
and switches to `auto`, and `s` skips that release until a newer one comes out.
With `auto`, it installs without asking.
Either way it installs as `lumo update` would, then restarts into the new version with the same
arguments (on Windows, the new version starts next time).
`off` never checks; setting `LUMO_NO_UPDATE_CHECK=1` does the same for one run.
Installs that Homebrew, cargo or the system package manager own are never replaced: the session
shows a notice with the command that updates them instead.
Builds from source, and runs with `LUMO_REF` or `LUMO_CODE_SSH`, don't check; use `lumo update`.
`-p`/`--print` runs and `lumo acp` don't check either.

**Owl:** the paragraphs above describe Lumo Code's updater, which Owl has switched off for good (it
would replace Owl with Proton's release). Owl has its own, much smaller check. `owl update --check`
asks GitHub, once, for the newest release of Owl and tells you whether it is newer than yours,
with the install line to run. Setting `"update_check": true` in `~/.lumo/config.json` also makes an
interactive session look once a day in the background and say so at the start when a newer release
exists. It is off unless you set it, because the request shows your address to GitHub, and
`LUMO_NO_UPDATE_CHECK=1` turns it off whatever the config says. It never downloads or installs
anything: Owl's releases aren't signed, so installing stays with `install.sh`, which checks the
file's checksum. A new beta of the version you already have isn't offered (the check compares
version numbers only).

## Preferred model and provider

`model` sets the preferred startup model, for example `lumo-max`.
`--model` overrides `LUMO_MODEL`, which overrides the saved preference.
Without a saved model, Lumo uses the selected provider's default model.

`provider` sets the preferred provider.
The default is `lumo`.
`--provider` overrides `LUMO_PROVIDER`, which overrides the saved provider.
The saved model belongs to the saved provider, or to `lumo` when no provider is saved.
Choosing a different provider does not carry that saved model across.

Run `lumo models` to discover the selected provider's models.
For scripts, `lumo models --json` returns a JSON array of available model metadata.
Use `lumo providers` to list configured providers.
Restart Lumo after changing saved preferences.
During a session, `/model` lists models and `/model <name>` changes the current model.

Plugin configuration also uses `config.json`.
Read `plugins.md` before changing plugins or their options.
