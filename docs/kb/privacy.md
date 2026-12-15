# Privacy and encryption

## Requests to Lumo

Every request Lumo Code sends to Lumo is encrypted on your computer for Lumo's inference servers:
your messages, the code the agent reads, tool calls and their results, and images. This is
**user-to-Lumo (U2L) encryption**. Nothing in between can read the requests, including Proton's
internal network.

The model has to read your request to answer it, so this isn't end-to-end encryption, and Lumo
doesn't call it that. Lumo's inference servers keep no logs of your conversations. See
[Lumo's security model](https://proton.me/blog/lumo-security-model).

The start screen shows **U2L-encrypted to Lumo** when this is on. `--no-u2l` turns it off, for
debugging only; the start screen then warns you.

Requests to other providers, such as Anthropic, OpenAI or Ollama, aren't U2L-encrypted. They
follow that provider's terms, which decide what's kept and whether it's used for training. When
you set one up with `lumo setup`, it suggests turning on the [privacy guard](#privacy-guard);
either way, be careful what you share.

## Sessions saved to your account

Sessions saved to your Lumo account use **zero-access encryption**, the same as your Lumo chats:
they're encrypted on your computer with a key only your account can unlock, before they're sent.
Proton can see only IDs, which message follows which, who wrote each one (you or Lumo), and
timestamps. Proton can't see what the messages say, or your project's name.

## What stays on your computer, unencrypted

- Session files in `~/.lumo/sessions/`, and copies of files from before the agent changed them in
  `~/.lumo/blobs/`. These are plain text, protected only by your computer's file permissions.
- On Linux and Windows, your sign-in in `~/.lumo/credentials.json`, readable only by you. On
  macOS it's in the Keychain.

## What the agent can reach

The agent can only read and write inside the folder you started Lumo Code in. Commands it runs,
though, run as you, with your permissions, which is why Lumo Code asks before running them (see
[Permission modes and approvals](permissions.md)).

## Privacy guard

Inside Owl, `/privacy report` counts what the guard has hidden so far in the session, by kind (never
the values), and `/privacy deny add <word or phrase>` adds to the words that are always hidden
(they apply from the next session).

The guard is on unless you turn it off. It masks personal data on your computer before a request
goes to any model, even a U2L-encrypted one. Each value becomes a placeholder such as
`<EMAIL_ADDRESS_1>`, the same one every time it appears in a session. When the model's reply or a
tool call comes back, the placeholders are swapped for the real values, so you see the real
text and tools (edits, commands) run on the real values.

It recognises emails, phone numbers (international, and national ones written with their leading
0), payment card numbers (Luhn-checked), IBANs, US SSNs, IP addresses (v4 and v6), and common
credentials: private keys, JWTs, AWS, GitHub, GitLab, Slack, Stripe, Google, Hugging Face, npm and
OpenAI-style keys, the password in a URL, Bearer tokens, and values set under keys named like
secrets (`password = "…"`, `DB_PASSWORD=…`). Owl also masks a date written after "born", "date of birth" or "DOB" (`BIRTH_DATE`), street addresses such as `221 Baker Street` or `Hauptstraße 12` (`STREET_ADDRESS`), and the account name in a home folder path such as `/home/ada/…` (`OS_USER`; shared names like `runner` and `root` are left alone).

### When the model needs to see a value

A model rarely needs a hidden value: the tools it calls get the real one. When it has to read one,
to check its format for instance, it asks with the `privacy__reveal` tool, naming one placeholder
and a reason. It is not put to you first. The model sees the value in that one request, and the
value is not saved in the session. The reason shows in the chat.

Keys, passwords, secrets and your `deny` words are never shown. To narrow it further, set
`reveal_allow_kinds` (only these may be asked for) or `reveal_deny_kinds` (never these) in
`~/.lumo/privacy.json`. A project's file can only add to `reveal_deny_kinds`.

Every request is logged to `~/.lumo/privacy-audit.jsonl`: time, kind, number, the masked reason
and the outcome, never the value.

Values in your environment are read once, when the program starts. A key you export later in the
same shell is not hidden until you start `owl` again.

To keep code readable, Owl leaves these alone:

- A US SSN unless "SSN", "social security", "tax ID", "ITIN" or "TIN" is within 60 characters.
- A phone number written like `212-867-5309` unless a word such as "phone", "call", "tel" or
  "number" is within 80 characters. Numbers starting with `+` are always masked.
- Numbers in the 555 area code.
- Role and example mailboxes such as `info@`, `admin@`, `support@`, `noreply@` or `test@`, on any domain.
- Private network addresses (`10.x`, `172.16-31.x`, `192.168.x`).
- Addresses at `example.com`, `example.org`, `example.net` and `localhost`, which are reserved
  for examples.
- Hex of eight characters or fewer, or hex under a name ending `_sha`, `_commit` or `_color`.

A table with "SSN" or "phone" only in its header is therefore not masked further down. Add values
that must always be hidden to `deny`.

**What it does not hide:** names of people, places and companies unless the optional name-finding model is on (it reads English only); a birth date with no word before it; addresses in other formats; user names and handles on their own; and a secret with no known shape and no name that says it is one. Use `deny` for terms you always want masked.
The start screen and the status line under the input show **🛡️ Privacy mode on** while it's on,
or **🛡️ Advanced Privacy mode on** when the name-finding model (below) is in use.

Switch it during a session with `/privacy on`, `/privacy off`, or `/privacy` to flip it. Turning
it on masks the whole conversation from the next request, but anything already sent stays sent.
Turning it off sends text as written. Placeholders are kept, so turning it back on reuses them,
and replies are always restored. The change is recorded in the session.

The switch is remembered: `/privacy on` and `/privacy off` save `"enabled": true` or `false` in
`~/.lumo/privacy.json`, and new sessions start that way. A project's `.lumo/privacy.json` can
switch it on for that project, but not off. `--privacy` (or `LUMO_PRIVACY=1`) forces the guard on for
one run without saving anything. A resumed session starts from these, not from how it was left.
If `~/.lumo/privacy.json` can't be read (bad JSON, an unknown entity name), the guard starts on
with the default settings and a warning names the file and the problem; with `--privacy` the run
stops instead. A project's file that doesn't parse is ignored, and your own settings apply.
The start screen says "off" with the command to turn it on when it's off.

To tune it, add `privacy.json` to `~/.lumo/` or `<project>/.lumo/` (both are used):

```json
{
  "entities": ["EMAIL_ADDRESS", "SECRET"],
  "deny": ["Jane Doe", "Acme Corp"],
  "allow": ["support@acme.example"]
}
```

`entities` limits what's looked for (default: all of `EMAIL_ADDRESS`, `PHONE_NUMBER`,
`CREDIT_CARD`, `US_SSN`, `IBAN_CODE`, `IP_ADDRESS`, `SECRET`, `BIRTH_DATE`, `STREET_ADDRESS`, `OS_USER`). `deny` lists terms to always mask
(case-insensitive), and `allow` lists exact strings to leave alone.

A project's file comes with the repo, so it can only add to your settings: `"enabled": true`,
`deny` terms, and `entities` when your own file already narrows them. Its `"enabled": false`,
`allow`, `ml` and `never_ask_about_model`, and `entities` when yours looks for everything, are
ignored with a warning. A project's deny terms are looked for last, so they add to what's masked
but never cut a match short. A project file that doesn't parse is ignored too, and your settings
apply.

`lumo privacy` shows what's in effect, and `lumo privacy check "text"` (or text on stdin) prints
what the guard would send, which is the quickest way to try a configuration.

### Finding names and places with a model

Patterns can't tell that `Ada Lovelace` is a person. For that, an optional ONNX token-
classification (NER) model can run alongside the patterns, entirely on your computer. The model
isn't part of Lumo Code's download, so installs and updates stay small. It's fetched once:

- **When you turn the guard on.** `lumo --privacy` in a terminal, with no model set up yet,
  asks whether to download it. `y` downloads and enables it, `n` asks again next time, and
  `never` stops the question (`"never_ask_about_model": true` in `~/.lumo/privacy.json`).
- **Or any time:** `lumo privacy download-model`. It also turns the model on, by adding
  `{ "ml": {} }` to `~/.lumo/privacy.json` (unless there's an `ml` section already). Remove that
  section to turn it off.

Two things are downloaded into `~/.lumo/models/`: the model, `bert-base-ner` (English, MIT licence,
109 MB, from Hugging Face), and ONNX Runtime 1.22 (5 to 11 MB depending on your system, the one
file for it out of Microsoft's NuGet package), which runs it. Both are pinned: the model to one
commit and every file to a SHA-256 built into Lumo Code, so a changed or corrupt file is refused.
This is the only network use of the feature, and only when you run it. Updating Lumo Code leaves
`~/.lumo/models/` alone. To use your own copy of the runtime, set `ORT_DYLIB_PATH` to it.

The model doesn't run on the Linux release: it's a static binary, which can't load ONNX Runtime,
so `download-model` says so instead of downloading, and setup doesn't offer it. The patterns
still work there. A build from source on a glibc system (`x86_64-unknown-linux-gnu`) can run it.

```json
{ "ml": { "entities": ["PERSON", "LOCATION"], "min_score": 0.85 } }
```

`entities` can include `PERSON`, `LOCATION` and `ORGANIZATION`. Organisations are off by default,
because in code and docs they're mostly tool and product names (Jira, Grafana). `min_score` (0 to
1) ignores guesses the model is less sure of. `model` can be a catalogue name or a directory with
`model.onnx`, `tokenizer.json` and `config.json`, for your own model.

What to expect, from trying it on this repository's source (1.6 MB):

- It found people and places in comments and tests, and never flagged a source identifier. About
  one hit per 40 KB of code, mostly prose words such as `Lumo` or `Clone` read as names. Raise
  `min_score` or use `allow` to quiet those.
- It reads about 20 KB per second on a laptop CPU. Each message is only scanned once per session
  (results are cached), but a large file the agent reads takes a few seconds the first time.
- It's trained on English news text. Other languages, and names that look like ordinary words,
  are missed more often.

If the model is configured but missing (or the runtime can't load), requests fail with a message
instead of sending unmasked text. `/privacy off` sends without masking.

### Limits

Detection isn't a guarantee. Patterns miss unusual formats, and the model misses names,
especially lowercase ones (`@sarah`, `cc priya`). A street address is masked when the model finds
the street or town, together with the house number before it and a postcode after it; otherwise
list it in `deny`. Images aren't scanned. It covers every request the agents send: the
interactive session, `--print`, ACP, `lumo insights --apply`, and `lumo hunt` (triage, fixes and
the setup page's preview). Tool calls in the history are masked value by value as JSON, and a
value masked once in a session is masked wherever it appears again, even where the patterns
wouldn't find it. Tool descriptions and parameter schemas (from MCP servers too) are masked;
tool and parameter names aren't. In [Discover](hunt.md#discover-hunting-for-what-to-build),
`discover.privacy` masks signals items even with the guard off, with the patterns and `deny`
terms but not the name-finding model. Session files on disk keep the real text.

## Keeping things private

- `lumo --no-sync` keeps a session off your account.
- Put secrets in files the agent doesn't need, and don't paste them into messages.
- `lumo logout` signs out and revokes this computer's API key.
