# Sign in, plans and API keys

Lumo Code works two ways:

- **With Lumo**, through your Proton account. Requests are encrypted to Lumo, and sessions are
  saved to your account. This needs a plan that includes the Lumo API (see
  [Which plans work](#which-plans-work)).
- **With your own API key** for another provider (Claude, OpenAI or OpenRouter), or a model on
  your computer (Ollama or LM Studio). No Proton account is needed.

The first time you run `lumo` in a terminal, it asks which you want. To choose again later, run
`lumo setup`.

## Sign in

Run `lumo login`, or `lumo setup` and choose **Sign in with Proton**.

1. Your browser opens a Proton page asking you to approve the sign-in.
2. Approve it. The terminal shows who you're signed in as, and Lumo Code is ready.

Working over SSH, or on a machine without a browser? Run `lumo login --no-browser`. It prints
the address to open on another device.

To sign in or sign in again without leaving Owl, type `/login`. To check who you're signed in as, run `lumo whoami` (or `/whoami` inside Lumo Code). To sign
out, run `lumo logout` (or `/logout`). Signing out also revokes this computer's API key.

## Which plans work

Lumo Code uses the Lumo API, which comes with these plans:

- **Lumo Ultra**
- **Lumo Professional**
- **Proton Workspace Premium**
- **Proton Visionary**

A Lumo seat from your organisation works too. Your plan is shown on the start screen next to your
email address.

Lumo Plus, on its own or as an add-on to another plan, doesn't include the API. If your plan
doesn't, Lumo Code stops and says what to do:

- On the free plan or Lumo Plus, it links to Lumo Ultra.
- If you're a member of an organisation without a seat, ask your organisation's admin for one.
- Or use your own API key for another provider instead: in a terminal, signing in offers this
  straight away, and `lumo setup` does it any time.

If Lumo Code can't check your plan (you're offline, for example), it starts anyway.

## Without a Proton account: your own API key

Run `lumo setup` (or just `lumo` the first time), choose **Use your own API key**, then:

1. Choose the provider: Claude (Anthropic), OpenAI, OpenRouter, or Ollama or LM Studio on your
   computer.
2. Paste your API key. It isn't shown as you type. On macOS it's saved in the Keychain; on Linux
   and Windows in `~/.lumo/secrets.json`, readable only by you. If the provider's variable
   (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `OPENROUTER_API_KEY`) is set, that's used instead
   and nothing is saved. Local models need no key.
3. Choose a model from the provider's list. Lumo Code checks the key by fetching the list.
4. Decide whether to turn on privacy mode (below).

The provider and model are saved in `~/.lumo/config.json`, and `lumo` uses them from then on.
`/model` changes the model; `lumo setup` switches provider. `lumo --provider` picks one for a
single run.

**Privacy.** Requests to these providers go straight to them. They aren't encrypted to Lumo, and
the provider's terms decide what's kept, for how long, and whether it's used for training. Every
request carries your messages and the code and files the agent reads. That's why setup suggests
turning on [privacy mode](privacy.md#privacy-guard), which masks email addresses, phone numbers,
card and bank numbers, IP addresses and secrets before anything is sent. It can't catch
everything, so be careful what you share. Sessions stay on your computer, since there's no
account to save them to.

## Where your sign-in is kept

- On macOS, in the Keychain (as `me.proton.lumo-code`).
- On Linux and Windows, in `~/.lumo/credentials.json`, readable only by you.

Your email and which of these holds your credentials are in `~/.lumo/account.json`.

## This computer's API key

When you sign in, Lumo Code makes an API key for this computer, named "Lumo Code on
<computer name>", and uses it for requests to Lumo. It lasts a year, is replaced a month before
it expires, and is revoked when you sign out. You don't need to do anything with it.

## API keys for CI and scripts

Where you can't sign in, such as a CI job, use an API key instead:

1. On your own computer, run `lumo keys create ci --days 90`. The key is shown once; copy it.
2. In the CI job, set `LUMO_API_KEY` to it, and run Lumo Code one-shot:

   ```sh
   export LUMO_API_KEY=...
   lumo -p "summarise the changes in this branch" --output json
   ```

Sessions run with an API key stay on that machine; they aren't saved to your account.

To see your keys and how much they've been used in the last 30 days, run `lumo keys`. To
revoke one, run `lumo keys delete <name>`. Inside Lumo Code, `/keys`, `/keys create <name>` and
`/keys delete <name>` do the same.
