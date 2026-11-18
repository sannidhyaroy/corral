<div align="center">
  <h1><img src="assets/brand/banner.svg" alt="Corral" width="640"></h1>
  <p><i>A home on the range, where the llamas can play.</i></p>
  <div style="margin-bottom: 1em">
  <a href="https://github.com/sannidhyaroy/corral/blob/main/LICENSE"><img src="https://img.shields.io/github/license/sannidhyaroy/corral.svg?color=C19A6B&style=flat-square" alt="AGPL Licensed"></a>
  <a href="https://github.com/sannidhyaroy/corral/issues"><img alt="GitHub issues" src="https://img.shields.io/github/issues/sannidhyaroy/corral?color=C19A6B&style=flat-square"></a>
  <a href="https://github.com/sannidhyaroy/corral/commits/main"><img src="https://img.shields.io/github/last-commit/sannidhyaroy/corral/main?color=C19A6B&style=flat-square" alt="Last Commit"></a>
  </div>
  <p>Herd and serve your <a href="https://github.com/ggml-org/llama.cpp">llama.cpp</a> models, on demand and behind one gate.</p>
</div>

---

## **Navigation**
- [Status](#status)
- [Features](#features)
- [How it works](#how-it-works)
- [Requirements](#requirements)
- [Installation](#installation)
- [Usage](#usage)
- [Configuration](#configuration)
- [Helpers](#helpers)
- [Thinking](#thinking)
- [Security](#security)
- [Limitations](#limitations)
- [FAQ](#faq)
- [Contributing](#contributing)
- [Get in touch](#get-in-touch)
- [Credits](#credits)
- [License](#license)

---

## Status

> [!IMPORTANT]
> Corral is in early development. I use it daily, and installing, upgrading and uninstalling are one command each, but expect things to change between versions.

---

## Features

### On demand
- [x] Off unless armed: `corral on` opens the gate, `corral off` closes it, and nothing is enabled at boot
- [x] Models start on the first request and stop after being idle, so memory is free whenever you aren't using them
- [x] One model at a time, switched automatically when an app asks for another one

### One gate
- [x] One address for every app: OpenAI-compatible API, Anthropic Messages API and llama.cpp's own endpoints
- [x] llama.cpp's web UI at `http://ai.localhost:24937`, renamed to Corral
- [x] Your own name with HTTPS, with a friendly page and an **Open the gate** button while Corral is off
- [x] Reachable from your own devices on the networks you allow, when you choose to
- [x] API keys for other devices, created and revoked with `corral key`; the router's tools stay on this machine unless a key allows them
- [x] One gate for every door, answering "Corral is off" instead of refusing connections
- [ ] Bring your own certificate or CA for that name, or let Corral create one

### Presets
- [x] Every model and its settings as a named preset in one `models.ini` (context size, speculative decoding, sampling, thinking on or off)
- [ ] **Corral · Auto**: a virtual model that answers with whatever is loaded, for side jobs like chat titles
- [x] [Thinking controls](#thinking) that mean the same thing on every model: apps send the standard `reasoning_effort`, and Corral turns it into what each model understands

### Helpers
- [x] Small models beside the router, each in its own server, for jobs that can't wait for a model swap (edit predictions, dictation, embeddings)
- [x] Armed with `corral on` when you want them, or once with `corral on --with <helper>`
- [x] They step aside for presets that need the whole GPU, and go first when GPU memory runs short
- [x] Any server, not just llama-server

### Guard
- [x] Watches GPU memory: a warning first, helpers stopped next, the model unloaded only as a last resort (AMD GPUs for now)
- [x] Frees cached model files when models switch, so the next one loads cleanly
- [x] Unloads the router's model when a helper that needs the whole GPU starts

### Staying awake
- [x] Optional: while Corral is on, closing the lid or leaving the desktop idle doesn't suspend the machine, so your other devices keep their models
- [x] On battery, the machine may sleep again after a grace period, or at once when the battery runs low; the model stays in memory while it sleeps
- [ ] A heat safeguard for closed-lid use, saving open chats before it rests the model

### Command line
- [x] `corral status`: a llama whose face tells you Corral's state, bars for GPU memory and RAM, temperatures and power; plain text in pipes, `--json` for scripts, `--watch` to keep it live on screen
- [x] Shell completions for bash, zsh, fish, elvish and PowerShell
- [x] `corral install` and `corral uninstall`, including upgrades and backups, with nothing hardcoded for one machine
- [ ] `corral pull`: download GGUFs from Hugging Face with pause, resume and retry, straight into a preset

---

## How it works

```mermaid
flowchart TD
    apps["Apps, editors, other devices<br/>ai.localhost:24937"] --> web["corral web: the gate<br/>keys · off page · renamed web UI"]
    browser["Browsers<br/>your own HTTPS name (optional)"] --> web
    web --> router["llama.cpp router<br/>internal port, this machine only"]
    router --> model["One model at a time<br/>presets from models.ini"]
    router -.- guard["corral guard<br/>GPU memory · cache · helpers"]
    editors["Editors and other tools<br/>e.g. sweep.localhost:8081"] --> helper["Helpers<br/>one small model each, from helpers.ini"]
```

Every request passes one gate, `corral web`, which decides who may do what before anything starts. systemd holds its ports; the gate starts when the first request arrives, starts the router while Corral is armed, stops the router after 15 idle minutes and then exits itself. An armed Corral that nobody uses costs nothing but a few open sockets. Corral is one program: the command line, the gate (`corral web`) and the guard (`corral guard`) are the same binary.

---

## Requirements

- Linux with systemd
- [llama.cpp](https://github.com/ggml-org/llama.cpp)'s `llama-server` with router mode (`--models-preset`), on your `PATH`
- A [Rust](https://rustup.rs) toolchain to build Corral
- Some GGUF models, and a working brain 🧠 to pick the presets

---

## Installation

- Clone this repo:

  ```bash
  git clone git@github.com:sannidhyaroy/corral.git Corral && cd Corral
  ```
  <details><summary>Clone using HTTPS? 👀</summary>

  Run this command, instead of the above one:
    ```bash
    git clone https://github.com/sannidhyaroy/corral.git Corral && cd Corral
    ```

  </details>

- Build:

  ```bash
  cargo build --release
  ```

- See what installing would change, without changing anything:

  ```bash
  ./target/release/corral install --dry-run
  ```

- Install:

  ```bash
  ./target/release/corral install
  ```

  This copies Corral to `~/.local/bin/corral`, generates its systemd units from your settings, writes commented starter settings where you have none, and installs the bash completion. Files it replaces are backed up first, and your own settings are never overwritten. With a custom name, it also sets up the web front's system units and an `/etc/hosts` entry through `sudo`, showing each command first.

> [!NOTE]
> `~/.local/bin` must be on your `PATH`. Most distributions add it once the folder exists; if `corral` isn't found, open a new terminal or add it yourself.

- **Upgrade:** pull, build, and run `corral install` again. It says what changed, and that it's up to date when nothing did.

- **Uninstall:** `corral uninstall` removes everything Corral installed and tells you what it left behind: your settings, your certificate and the backups. `corral uninstall --purge` removes those too. Your model files are never touched.

---

## Usage

| Command | What it does |
|---|---|
| `corral on` | Arm: open the gate. Servers start on their first request and stop after idle |
| `corral on --with <helpers>`, `--without <helpers>` | Arm with or without some helpers this time (comma-separated) |
| `corral on --awake`, `--no-awake` | Keep the machine awake this time (lid closed or idle), or let it sleep as usual, whatever `stay_awake` says |
| `corral on --battery-floor 40` | Keep it awake this time, on battery too, until the battery reaches 40% (no time limit) |
| `corral off` | Disarm: close the gate and stop everything, waiting until it has really stopped |
| `corral status`, `corral st`, or just `corral` | Armed or not, what is loaded, helpers, GPU memory, RAM, temperatures and power |
| `corral status --json` | The same, for scripts and status bars |
| `corral status --watch`, `corral st -w` | The same, redrawn in place every 2 seconds until you press `q` or Ctrl+C |
| `corral logs`, `corral lg` | Follow the logs of every Corral unit |
| `corral models` | List the presets, their names in apps, and how each one thinks |
| `corral install`, `--dry-run` | Install or upgrade; with `--dry-run`, only show what would change |
| `corral uninstall`, `--purge` | Remove Corral; with `--purge`, your settings and backups too |
| `corral key add <device>`, `--allow tools` | Make an API key for another device, shown once; `--allow tools` also lets it use the router's tools |
| `corral key list`, `rename <device> <new-name>`, `revoke <device>` | List the devices with keys, rename one (its key stays), or end one, effective on its next request |
| `corral completions <shell>` | Print the completion script for bash, zsh, fish, elvish or PowerShell |
| `corral help`, `-h`, `--help` | The same list, from the command line |

Point any OpenAI-compatible app at `http://ai.localhost:24937/v1` and pick a preset by its name. On other devices, use your machine's address and a key from `corral key add`, sent as the API key (`Authorization: Bearer <key>`).

---

## Configuration

Everything lives in `~/.config/corral/` (or `$XDG_CONFIG_HOME/corral/`):

| File | What it holds |
|---|---|
| `corral.conf` | Corral's own settings (below) |
| `models.ini` | The presets the router serves: one section per model, with llama-server options as keys |
| `helpers.ini` | The [helpers](#helpers) |
| `ui.json` | Default web UI settings for browsers that have none saved yet (optional) |
| `tls/` | `fullchain.pem` and `privkey.pem` for your custom name (optional) |
| `api-keys` | Your devices' API keys, as hashes only; managed with `corral key` |

The settings in `corral.conf`, one `key = value` per line:

| Setting | Default | What it does |
|---|---|---|
| `gate_port` | `24937` | Where apps reach Corral |
| `router_port` | `18080` | Where llama.cpp's router listens, on this machine only |
| `listen` | `local` | `all` lets every network your firewall allows reach the gate; other devices then need a key |
| `trusted` | | Addresses or ranges treated like this machine: no key needed, tools allowed (see [Security](#security)) |
| `models_max` | `1` | How many models the router keeps loaded at once |
| `router_options` | | Extra llama-server options for the router (`llama-server --help` lists them all) |
| `exclusive` | | Presets that need the whole GPU; helpers step aside while one loads |
| `gpu_warn`, `gpu_unload` | 90%, 95% | The guard's GPU memory limits in GiB |
| `stay_awake` | `no` | `yes` keeps the machine awake while Corral is on: closing the lid or sitting idle doesn't suspend it (see [Can I close the lid?](#can-i-close-the-lid)) |
| `battery_grace` | `5` | On battery, minutes the machine stays awake before it may sleep; `none` for no time limit, so only `battery_floor` ends it |
| `battery_floor` | `20` | On battery, the level in percent at or below which it may sleep at once |
| `battery_floor_min` | `5` | The lowest battery floor allowed, from `battery_floor` or `--battery-floor` |
| `keep_replies` | `no` | `yes` lets a chat reply finish when the app goes away and hands it back on a retry (see [My phone's chat app loses the reply](#my-phones-chat-app-loses-the-reply-when-i-switch-apps)) |
| `name` | | Your own HTTPS name for the web UI |
| `name_address` | `127.0.97.105` | The local address that name points to |
| `name_listen` | `local` | Who reaches that name: `local` (only this machine), `armed` (other devices too, while Corral is on) or `all` (always) |
| `thinking.<preset>` | from the model | How a preset thinks, for models whose template doesn't say: `switch`, `levels`, `always` or `none` (see [Thinking](#thinking)) |
| `effort-levels.<preset>` | from llama.cpp | The effort levels the model was trained on, lowest first, e.g. `low, medium, high` (see [Thinking](#thinking)) |

> [!IMPORTANT]
> After changing ports, `listen`, `name`, `name_listen`, `models_max`, `router_options` or `helpers.ini`, run `corral install` again, so the systemd units match your settings.

---

## Helpers

The router keeps one model loaded and swaps models on demand. Some jobs can't wait for a swap, and shouldn't push your chat model out of memory either: edit predictions on almost every keystroke, dictation, embeddings. Helpers are small models that run beside the router, each in its own server, started on demand and stopped when idle like everything else.

```ini
# ~/.config/corral/helpers.ini
[edits]
model = ~/Models/edit-model.gguf   # llama-server options, exactly as in models.ini
ctx-size = 8192
port = 8081                        # where your editor reaches it: http://edits.localhost:8081
armed = no                         # plain `corral on` leaves it out; `corral on --with edits` adds it

[speech]
type = custom                      # any other server; {port} is filled in by Corral
command = whisper-server --model ~/Models/ggml-large-v3-turbo.bin --host 127.0.0.1 --port {port}
port = 8082
```

| Key | What it does |
|---|---|
| `type` | `llama` (default): llama-server, with the other keys as its options. `custom`: runs `command` |
| `port` | Where clients reach it; the server itself listens on `port` + 10000 unless you set `internal-port` |
| `armed` | `yes`: plain `corral on` includes it |
| `yields` | `yes` (default): steps aside for presets that need the whole GPU, and goes first when GPU memory runs short |
| `claims` | `gpu`: the router's model is unloaded when this helper starts |

---

## Thinking

Apps ask for thinking with the standard `reasoning_effort` (`none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`), which llama.cpp mostly ignores, while every model family has its own control. Corral reads each preset's chat template straight from its GGUF file, without loading the model, and rewrites the request into what that model understands:

| The model has | `none` | Any other effort |
|---|---|---|
| An on/off switch | Thinking switched off | Thinking switched on |
| Effort levels | Thinking budget of 0 tokens | Its own level: `minimal` → low, `low`, `medium` and `high` as they are, `xhigh` and `max` → high |
| Thinking always | Thinking budget of 0 tokens | Unchanged |
| No thinking | The field is dropped | The field is dropped |

A model's own controls always win: a token budget only stands in for "off" when a model has no switch, never for a level. Requests that already set the model's own fields (`chat_template_kwargs`, `thinking_budget_tokens`), like the web UI's, pass through untouched apart from [effort levels](#effort-levels) a preset lists, and only chat completions are rewritten. Each rewrite shows up in `corral logs`.

`corral models` shows what Corral found for each preset. If a template hides its controls, tell Corral in `corral.conf`, using the preset's name from `models.ini`:

```ini
thinking.my-model = levels
```

### Effort levels

llama.cpp finds a model's effort levels by trying each one in its template, and offers apps every level that doesn't fail. A template that accepts any text, like gpt-oss's, passes all six, so the web UI offers `max` to a model trained on three. List the real ones in `corral.conf`:

```ini
effort-levels.my-model = low, medium, high
```

Corral then shows apps only those (the `/props` the web UI reads), and moves any other effort to the nearest listed one: the highest level below it, or the lowest one if none is. That applies to every request for the preset, the web UI's included, while `none` and the rest of the request stay as sent. List the levels exactly as the template spells them, lowest first. `corral models` shows them next to the preset, and both it and the log warn when the model's template names none of them, which usually means a typo or a setting left over from a different model file.

---

## Security

- By default, only this machine can reach the gate. With `listen = all`, every network your firewall allows can, and other devices need an API key for anything beyond the page itself. Keys are stored as hashes only, shown once when made, and revoked keys stop working on their next request.
- llama.cpp's built-in tools (`--tools` in `router_options`) act on the machine that serves them, whichever device asks. Only this machine, `trusted` addresses and keys made with `--allow tools` may use them, and a browser's first visit starts with them unchecked.
- `trusted` addresses skip the key. That's safe for Tailscale (`100.64.0.0/10`), whose addresses belong to each device's own key, and not for a home Wi-Fi, where any device that joins can get an address.
- Requests the gate refuses never start the router, so a stranger can't load a model or touch your GPU. Keys are taken off requests before they reach the router.
- The gate speaks plain HTTP. Over Tailscale that's encrypted; on a Wi-Fi network, a key travels as safely as the network itself, so use your HTTPS name where you can.
- The web UI defaults (`ui.json`) are sent to every visitor, so they must never contain API keys.
- With a custom name, `corral install` adds one line to `/etc/hosts`, marked `# Corral`, and only ever appends. Corral never removes lines from that file: `corral uninstall` tells you which line to remove yourself.

> [!CAUTION]
> If you give Corral your own name, pick one you control or a reserved one (`.internal`, `.home.arpa`). A real public domain only reaches your machine through your local overrides (`/etc/hosts`, your own DNS). A device that skips them, for example with a public Private DNS or Secure DNS provider, sends its requests and chats to whoever owns that domain.

---

## Limitations

- Linux with systemd only. Corral leans on systemd for every port and every start and stop.
- The guard reads GPU memory the way AMD reports it on Linux. On NVIDIA or Intel GPUs, Corral works, but the guard can't watch memory yet.
- The custom name needs a certificate you bring yourself, for now.

---

## FAQ

### Why not just run `llama-server`?

You can, and Corral does exactly that underneath. Corral adds what a single server doesn't: nothing running until it's needed, one address for every model, helpers beside the main model, a guard against running out of GPU memory, and a web UI that tells you when the gate is closed.

### Why is it off after every reboot?

Because a machine that isn't serving models shouldn't hold their memory. `corral on` takes a moment, and nothing loads until something asks.

### Can I close the lid?

Yes, with `stay_awake = yes`, or for one evening with `corral on --awake`. While Corral is on, it asks the system not to suspend when the lid closes or the desktop sits idle, so your phone or another computer can keep using the models. `corral off` hands the decision back, and so does a crash. Suspending from the desktop's menu is blocked too while Corral is on; turn Corral off first.

On battery you get a notification, and after `battery_grace` minutes, or at once at `battery_floor` percent or less, the machine follows its usual rules again and sleeps if the lid is closed. The model stays in memory while it sleeps, and plugging in keeps it awake again. Most machines don't wake by themselves when power comes back, though: open the lid or press a key.

To keep going on battery for longer, `battery_grace = none` drops the time limit, so only `battery_floor` ends it, and `corral on --battery-floor 40` does the same for one evening with its own level. No floor goes below `battery_floor_min`: a lower one in `corral.conf` is raised to it, and `--battery-floor` refuses it, since a machine sent to sleep with almost no charge can run out while it sleeps.

`corral status` shows an **Awake** line whenever Corral is keeping the machine awake, with the minutes left on battery, or the level it stays awake until.

Keep a closed laptop on a hard surface, not in a bag, so its vents can breathe.

### My phone's chat app loses the reply when I switch apps

Phones cut an app's connection when it goes to the background, and llama.cpp stops writing a reply once nobody is reading it. With `keep_replies = yes`, the reply keeps being written anyway and Corral holds on to it for half an hour. Come back and send the same message again: tap **retry** or **regenerate**, or, in apps that only let you edit (Maid shows "Revise" and an empty answer), open your message and send it unchanged. The finished answer arrives at once; if it's still being written, you get everything so far and then the rest. It works with any app, with nothing to set up on the phone. Replies sent this way carry an `X-Corral-Replay: interrupted-reply` header.

It's off by default for one reason: to Corral, an app's **stop** button looks exactly like switching away. With `keep_replies = yes`, a stopped reply is still written to the end, using the GPU, unless you send something else; any new message from that device cancels it at once, so it never makes you wait. A reply your app received in full is never replayed, so regenerating a complete answer still asks the model for a new one.

### Where are my backups?

In `~/.local/share/corral/backups/`, one folder per install or uninstall, named by date and time. Each file sits under its original path, so restoring one is a copy back.

### Why "Corral"?

It's where you keep your llamas.

### Why port 24937?

Write 24937 in hexadecimal and read it as two bytes: `0x61 0x69`. In ASCII, that's `ai`. The same trick gives the custom name its address, `127.0.97.105`, which reads `127.0.'a'.'i'`.

---

## Contributing

- Install [Rust](https://rustup.rs) and the [uv](https://docs.astral.sh/uv/) project manager by [Astral](https://astral.sh/).
- Clone this repo, then set up the git hooks once:

  ```bash
  uv run prek install
  ```

  This installs [prek](https://github.com/j178/prek), pinned in `uv.lock`, inside the project rather than globally, and wires it into `.git/hooks/`. Before each commit, `cargo fmt` and `cargo clippy` check exactly what you staged, and the commit message is checked too.

- Commits follow [Conventional Commits](https://www.conventionalcommits.org/) with a scope, like `feat(cli): add shell completions`, and titles of at most 72 characters. Fixes to commits that aren't pushed yet go in as `git commit --fixup=<commit>`, so they fold in with `git rebase -i --autosquash`.

> [!NOTE]
> Hooks live in `.git/`, which is never cloned, so `uv run prek install` is needed once in every clone.

---

## Get in touch
To ask a question, offer suggestions or share an idea, please use the [discussions tab](https://github.com/sannidhyaroy/corral/discussions) of this repository.

If you spot any bugs or vulnerabilities, please [create an issue](https://github.com/sannidhyaroy/corral/issues/). It's always a good idea to make sure there aren't any similar issues open, before creating a new one!

---

## Credits

Corral serves your models through [llama.cpp](https://github.com/ggml-org/llama.cpp) and its web UI, which are licensed under the MIT License.

---

## License

Corral is licensed under the [GNU Affero General Public License v3.0](https://github.com/sannidhyaroy/corral/blob/main/LICENSE).

<div align="center">
  <br>
  <img src="assets/brand/mascot-tile.svg" alt="Corral's llama" width="120">
  <p><i>Happy herding.</i></p>
</div>
