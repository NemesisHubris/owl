# Install on Windows, or build Owl yourself

## Windows

In PowerShell: `irm https://raw.githubusercontent.com/NemesisHubris/owl/main/install.ps1 | iex`. To install a particular version
instead of the newest, set `$env:OWL_VERSION = '0.6.2-beta.1'` first (on Linux and macOS: `OWL_VERSION=0.6.2-beta.1 sh install.sh`).
Each release has a checksum beside each file on the [Releases page](https://github.com/NemesisHubris/owl/releases).

## Build it yourself

Build in a container, so the build scripts of the dependencies never run on your computer:

```sh
docker run --rm --user 1000:1000 -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
  -v "$PWD":/src -v "$PWD/../build/target":/target -v "$PWD/../build/cargo-home":/cargo \
  -w /src rust:1 cargo build --release
```

The program is `../build/target/release/owl`. `.cargo/config.toml` points Cargo at Proton's public Rust registry. One dependency
differs from Lumo Code: it pins a pre-release build of `proton-foundation-search` that is not in that registry, so Owl uses the
published `3.0.0`.

## Run it

```sh
owl                      # sign in with your Proton account in the browser, then start
owl -p "summarise src/"  # one prompt, no screen, for scripts
owl --provider ollama --model <model>     # a local model; no account needed
```

Run `owl` from the root of the project you want to work on (or pass `-C <dir>`). `owl --help` lists everything. Other providers
(`openai`, `anthropic`, `openrouter`, `lmstudio`, `gemini`, `deepseek`, `groq`, `xai`, `mistral`, or your own in
`~/.lumo/providers.json`) take a key from their environment variable (`OPENAI_API_KEY` and so on); `owl providers` lists them.
