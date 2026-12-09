# Winseat

[![Windows](https://img.shields.io/badge/Windows-tested-2ea44f?logo=windows&logoColor=white)](#)
[![Linux](https://img.shields.io/badge/Linux-in%20testing-6e7681?logo=linux&logoColor=white)](#linux)
[![macOS](https://img.shields.io/badge/macOS-in%20testing-6e7681?logo=apple&logoColor=white)](#macos)
[![CI](https://github.com/PsyMoss/winseat/actions/workflows/ci.yml/badge.svg)](https://github.com/PsyMoss/winseat/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-AGPL--3.0%20core%20%2F%20MIT%20clients-blue)](LICENSING.md)

![Before Winseat: a desk full of keyboards and mice, one per agent](docs/assets/before.webp)

How it works, in one page: [docs/index.html](docs/index.html).

**Give one application its own mouse, keyboard and focus — so an AI agent can work in it
while a person keeps using the same computer.**

Windows has one cursor, one foreground window and one input queue per session. Winseat puts a
small layer inside a chosen process: the app sees a virtual cursor, virtual keys and "always
focused", driven by an agent over a pipe. The person's real mouse and keyboard stay theirs.
Click into the app yourself and it is yours; leave it and the agent takes over again.

Built and maintained together with AI agents. (Formerly VInput: the hook still answers the old
pipe name `\\.\pipe\vinput-<pid>` and the Python client keeps `VInput` as an alias.)

## Install

Winseat is a tool for developers and enthusiasts. Two ways:

**1. From source (recommended).** Needs [Rust](https://rustup.rs). Nothing you build yourself
triggers SmartScreen or Gatekeeper warnings.

```
git clone https://github.com/PsyMoss/winseat && cd winseat
cargo build --release                      # Windows 64-bit; for 32-bit apps also:
cargo build --release --target i686-pc-windows-msvc
cargo build --release -p winseatd          # Linux / macOS
packaging/macos/build.sh                   # macOS: builds Winseat.app (holds the permissions)
```

Details per OS: [BUILDING.md](BUILDING.md).

**2. Ready-made builds.** Download the zip / tarball for your OS from
[Releases](https://github.com/PsyMoss/winseat/releases) and follow
[QUICKSTART.md](packaging/QUICKSTART.md). These builds are **not code-signed**: Windows may show
SmartScreen ("More info → Run anyway") and macOS Gatekeeper (`xattr -dr com.apple.quarantine
Winseat.app`). Some antivirus programs may also flag the hook, because it works by loading a DLL
into another app, which is exactly what Winseat is for. To check a download, compare its SHA256 with
`SHA256SUMS` in the release (`Get-FileHash <file>` in PowerShell); the builds come from this
repository's public release workflow. Signed builds will be added if enough users want them.

## How it works

```mermaid
flowchart LR
    subgraph You["You"]
        RM["real mouse + keyboard"]
    end
    subgraph Agent["AI agent / bot"]
        A["decides what to do"]
    end
    subgraph Win["Windows"]
        D["your desktop, your windows"]
    end
    subgraph App["the app (e.g. a game)"]
        H["winseat_hook.dll<br/>virtual cursor · virtual keys · 'always focused'"]
        G["app code reads input<br/>(cursor, keys, DirectInput, Raw Input, focus)"]
    end
    RM --> D
    RM -. "you click into the app:<br/>it is yours" .-> H
    A -- "move / click / key<br/>(pipe or API)" --> H
    H -- "answers every input question<br/>with the virtual state" --> G
    App -- "window picture,<br/>taken without focus" --> A
```

* `winseat.exe` puts `winseat_hook.dll` into the chosen app.
* Inside the app the DLL answers every "where is the mouse / is this key down / am I focused?"
  question with the agent's virtual state, so the app works in the background and never touches
  your real cursor.
* The agent sends simple text commands (`move 320 200`, `click left`, `tap i`) and reads the
  window picture back.

## Languages

Winseat types characters, not key codes. Each character reaches the app as itself, in the order
it was written, so the keyboard layout and the language do not matter. Winseat never reverses,
reorders or reshapes text: the app lays it out exactly as it would for a person typing.

| Writing system | Direction | Tested with |
|---|---|---|
| Latin | left to right | English; accents and combining marks (é, ñ) |
| Cyrillic | left to right | Russian |
| Hebrew | right to left | Hebrew, also mixed with English and numbers |
| Arabic | right to left | Arabic with vowel marks, Arabic-Indic digits, Persian with zero-width non-joiner |
| Chinese, Japanese, Korean | left to right | Hanzi, hiragana and katakana, Hangul |
| Thai, Devanagari | left to right | Thai, Hindi |
| Emoji | — | skin tones and joined sequences (👩‍💻) |

A mixed line such as `abc عربي 123 שלום` arrives in its logical order and the app's own bidi
rendering places each run. On Windows every row above is part of the end-to-end test (32- and
64-bit); Linux (`wtype`) and macOS (Unicode key events) use the same character-based path.

Two limits: a game that reads raw key presses instead of characters only sees what a US keyboard
can type (a hardware keyboard path is planned, see [Open and detectable](#open-and-detectable)), and Chinese, Japanese and Korean text arrives as finished characters, without an input
method (IME) window.

## winseatd — agent API (HTTP + MCP)

`winseatd.exe` attaches to apps (injecting the hook if needed), takes screenshots **without
focusing** the window and sends input. Full tool list and status: [API.md](API.md).

One winseatd serves 32-bit and 64-bit apps: for an app of the other bitness it runs the other
build's `winseat.exe inject` (looked up in `x86\` or `x64\` next to winseatd.exe, the sibling
cargo `target\<triple>\release`, or `--helper <path>`). Put `winseat_hook.dll` next to each exe:

```
cargo build --release --target i686-pc-windows-msvc     # 32-bit apps
```

**HTTP/JSON** (binds to 127.0.0.1 only, exclusively — a busy port is an error, exit code 1):

```
winseatd --port 0
winseatd ready http://127.0.0.1:51234 pid=4242 bits=32 token_file=C:\Users\me\AppData\Local\Winseat\token-51234.txt
```

The one stdout line says where it listens; logs go to stderr. A token is **required by
default**: without `--token T` / `--token-file PATH`, winseatd generates one and writes it to
`%LOCALAPPDATA%\Winseat\token-<port>.txt` (named in the ready line; `token_file=` is the last
field and may contain spaces; removed again on a clean exit, and token files of daemons that are
gone are cleared at the next start). `--no-token` restores the old open behaviour (with a warning).
A persistent `--token-file` is for single-user machines: while winseatd is stopped, another local
user could listen on its port and receive the token from clients that read the file; the default
per-run token avoids this.
`--ready-file PATH` also writes `{"port","pid","bits","token_file"}` as JSON. With a fixed port
and token:

```
winseatd --port 47800 --token s3cret
curl -s -X POST http://127.0.0.1:47800/v1/attach -H "X-Winseat-Token: s3cret" -H "Content-Type: application/json" -d "{\"exe\":\"notepad.exe\"}"
curl -s -X POST http://127.0.0.1:47800/v1/attach -H "X-Winseat-Token: s3cret" -H "Content-Type: application/json" -d "{\"title\":\"Notepad\"}"
curl -s -X POST http://127.0.0.1:47800/v1/click  -H "X-Winseat-Token: s3cret" -H "Content-Type: application/json" -d "{\"app_id\":\"app-1234\",\"x\":500,\"y\":500,\"space\":\"grid\"}"
curl -s -X POST http://127.0.0.1:47800/v1/screenshot -H "X-Winseat-Token: s3cret" -H "Content-Type: application/json" -d "{\"app_id\":\"app-1234\",\"max_side\":1024}"
curl -s http://127.0.0.1:47800/v1/tools -H "X-Winseat-Token: s3cret"
```

Every reply is `{"ok":true,...}` or `{"ok":false,"code":"...","error":"..."}` with a stable
`code` (`not_found`, `refused`, `denied`, `timeout`, … — table in [API.md](API.md#error-codes)).
Requests from web pages are refused (any `Origin` header, a `Host` other than
`127.0.0.1`/`localhost` on the port, a POST without `Content-Type: application/json`), so a site
open in your browser cannot drive your apps.

Agents never fight the person: while the human owns an app (owner `auto` and they clicked into
it, or `set_owner human`), input calls fail with `refused` unless they pass `"force": true`;
`wait_idle` waits until the window stops changing and the agent owns it again. `attach` never
touches anti-cheat protected games (EAC, BattlEye, Vanguard, ACE, …), World of Warcraft, UAC and
credential prompts, elevated processes, or anything listed in `%LOCALAPPDATA%\Winseat\deny.txt`
(code `denied`; the list cannot be turned off).

**MCP** (stdio, JSON-RPC 2.0, one message per line): `winseatd mcp`.

### Use it from Claude Code
This repo ships a `.mcp.json`, so Claude Code opened in the repo offers the `winseat` tools after
you approve the server once (run `claude` here and accept it). To have them in every project:

```
claude mcp add --scope user winseat -- C:\path\to\winseatd.exe mcp
```

Then just ask, for example: *"Open Edge with a fresh profile, search YouTube for lofi and tell me
the first title"* — Claude calls `list_windows`, `attach`, `click`, `type_text`, `screenshot` itself.
Use the 64-bit `winseatd.exe`; it serves 32-bit apps too. Your own mouse, keyboard and focus are
never used.

### Use it from other AI tools
Any tool that runs local (stdio) MCP servers can use winseatd. The command is always
`<path to winseatd> mcp`; on Windows use the 64-bit `winseatd.exe`.

| Tool | Add it with | Or in the config file |
|---|---|---|
| [OpenCode](https://opencode.ai/docs/mcp-servers/) | `opencode mcp add winseat --global -- "C:\path\winseatd.exe" mcp` | `~/.config/opencode/opencode.json`: `"mcp": {"servers": {"winseat": {"type": "local", "command": ["C:\\path\\winseatd.exe", "mcp"]}}}` |
| [Codex CLI](https://learn.chatgpt.com/docs/extend/mcp?surface=cli) | `codex mcp add winseat -- "C:\path\winseatd.exe" mcp` | `~/.codex/config.toml`: `[mcp_servers.winseat]` `command = "C:\\path\\winseatd.exe"` `args = ["mcp"]` |
| [VS Code (Copilot)](https://code.visualstudio.com/docs/copilot/chat/mcp-servers) | | `~/.copilot/mcp-config.json`: `{"mcpServers": {"winseat": {"type": "stdio", "command": "C:\\path\\winseatd.exe", "args": ["mcp"], "tools": ["*"]}}}` |
| [Cline](https://docs.cline.bot/mcp/configuring-mcp-servers) | `cline mcp add winseat --yes -- "C:\path\winseatd.exe" mcp` | `cline_mcp_settings.json`: `{"mcpServers": {"winseat": {"command": "C:\\path\\winseatd.exe", "args": ["mcp"]}}}` |

For OpenCode there is also a ready port of the skill and the `/winseat-test` and
`/winseat-setup` commands: see [integrations/opencode](integrations/opencode). ChatGPT in the
browser cannot start local programs; it needs a remote MCP server, which Winseat does not offer yet.

Window titles are passed through as Unicode exactly as Windows reports them (Hebrew and other
RTL titles keep their logical order; nothing is reversed). `type_text` takes any Unicode text
(Hebrew, Russian, emoji, mixed with English and digits) and sends it in logical order: ASCII as
key presses, everything else as `WM_CHAR`. `scroll` drives the mouse wheel.

### Command line

Three commands ask a winseatd that is already running (`winseatd serve`) what it is doing:

```
winseatd status            # one table of the attached apps
winseatd status --json     # the raw `status` reply (API.md, "status")
winseatd watch             # the same table, refreshed every second until Ctrl+C (--interval-ms N)
winseatd owner Chrome you  # hand an app over: agent, auto or you
```

On a terminal the table uses the panel's dim blue-green colours (lost clicks in a warm tone);
piped or redirected output stays plain text. `NO_COLOR` turns colours off, `--color
auto|always|never` picks by hand.

![winseatd status in a terminal: three windows, their owners, counters and delivered clicks](docs/img/terminal-status.png)

OWNER is the configured owner (`agent`, `auto`, `you`); `*` means the person has the app right
now. ACT/S counts input calls per second over the last 5 s, QUEUE the calls waiting for that app,
CLICKS the clicks the game is known to have read / all clicks, CURSOR the game's own cursor
(when the hook knows it). `owner` takes an app_id, a pid or part of the title; when the title
matches several apps it lists them and changes nothing.

No flags needed to find winseatd: `--port` / `--token-file` (or `--token`, `--no-token`) when
given; else port 47800 with its token file; else the other `token-<port>.txt` files in the token
folder (`%LOCALAPPDATA%\Winseat`, `~/.local/state/winseat` on Linux and macOS), newest first.
The first that answers wins; otherwise "winseatd on 127.0.0.1:PORT rejected the token (stale
token file?)" when one runs but refused the token from its file, else "no running winseatd found;
start it with `winseatd serve`". With several winseatd running, `status`, `watch` and `owner`
talk only to that first one (47800 when it answers, else the one with the newest token file that
answers; `watch` stays with it until it stops answering); pass `--port N` for another. The panel
asks all of them and shows their apps together. When an app is missing from the table or the panel, see
[TROUBLESHOOTING.md](TROUBLESHOOTING.md).

### Panel

![The panel in its compact view: one line per window with the agent | auto | you switch, and w 3  m 1  k 1 below](docs/img/panel-compact.png)
![The same panel, full view: file, bits and counters per window](docs/img/panel-full.png)

The same overview as a small window that can stay on screen: `winseat-panel [--top] [--full]`, a binary
next to winseatd (in the release zip / tarball; from source `cargo build --release -p
winseat-panel`). It opens compact (one line per window); the arrow in the title strip switches
to the full view, `--full` starts there. `pin` keeps it above other windows; `–` collapses it to
the mouse icon, a click on the icon opens it again. Click `agent | auto | you` on a row to hand
that app over. It finds winseatd the
same way (`--port`, `--token-file`, `--token` only together with `--port`), but without those
flags it asks every running winseatd and lists the apps of all of them (their ports in the
full view's footer); it shows "winseatd not running" while there is none. Made to stay on screen for hours: dim colours on black, the content
shifts by 1-2 px every 3 minutes and dims to 70 % after a quiet minute (back at once on a change
or when the pointer is over it). Drag its title strip to move it; the position is remembered in
`panel.json` next to the token files. `--top` starts it pinned. On Windows it also puts an icon in
the system tray: click it to show or hide the panel, right-click for Quit; `x` hides to the tray.

The panel is built with [Slint](https://slint.dev) under the Slint Royalty-free Desktop license;
its About view (the "i" in the title strip) shows the version, "Made with Slint" and the license.

## Linux

The same winseatd, HTTP/MCP API, error codes and Python package run on Linux (Wayland), so an
agent does not care which OS it drives. Instead of a hook inside the process, every app gets its
**own seat**: winseatd starts a private, invisible sway (headless backend, no screen, no real
input devices) and runs the app fullscreen on it. That sway has its own cursor, keyboard and
focus; the owner's desktop (GNOME, KDE, COSMIC, …) is never touched.

```
winseatd --port 0                                       # same ready line, token in ~/.local/state/winseat/
curl -s -X POST http://127.0.0.1:<port>/v1/launch -H "X-Winseat-Token: $T" -H "Content-Type: application/json" \
     -d '{"command":["foot"],"width":1024,"height":700}'
# → {"ok":true,"app_id":"app-4242","backend":"seat","wayland_display":"wayland-3","size":{...},"window":{...}}
```

Then `screenshot`, `click`, `type_text` (Hebrew/Russian/emoji too), `key`, `scroll`, `drag`,
`wait_idle`, `state`, `detach` work exactly as on Windows. Differences: `attach` →
`unsupported` (use `launch {command: [argv…]}`; no shell is involved); the owner is always the
agent (nobody can reach an invisible seat); `list_windows` lists the seats' windows only; `view`
starts a view-only VNC server on 127.0.0.1 so you can watch a seat. Needs
`sudo apt install sway grim wtype xwayland` (optional `wayvnc` for `view`, `dbus` for a
private D-Bus session per app).
Build: [BUILDING.md](BUILDING.md#linux).

## macOS

The same winseatd, HTTP/MCP API, error codes and Python package run on macOS (Apple silicon and
Intel). Nothing is injected: winseatd posts keyboard and mouse events to the app's process only
(`CGEventPostToPid`), so the real cursor never moves and the frontmost app stays yours. Mouse
events carry the window's own position, so a click lands in the app even while it is in the
background. Screenshots are taken with ScreenCaptureKit (macOS 14+; background windows too, no
focus, no cursor, no shadow) and scaled to points, so screenshot pixels and input coordinates
match on Retina screens.

```
cargo build --release -p winseatd
packaging/macos/build.sh                  # Winseat.app (with winseatd inside) → ~/Applications
open -a Winseat                           # once: grant Accessibility + Screen Recording
open -a Winseat --args serve --port 0 --ready-file /tmp/winseatd.json
curl -s -X POST http://127.0.0.1:<port>/v1/launch -H "X-Winseat-Token: $T" -H "Content-Type: application/json" \
     -d '{"command":["TextEdit"]}'
# → {"ok":true,"app_id":"app-4242","backend":"cgevent","window_id":812,"size":{...},"launched_pid":4242,...}
```

macOS grants Accessibility (input) and Screen Recording (screenshots, window titles) to an app,
and a program the app starts is covered too — hence the tiny `Winseat.app` that asks for both and
runs winseatd as its child (state in `~/.winseat-status`). Winseat runs nothing else: only the
winseatd sealed inside its own signed bundle (hardened runtime), so swapping it breaks the
signature and macOS withholds the grants; it refuses to start with `DYLD_*`/`LD_*` set. Until
the app is signed with a Developer ID, every new build is a new ad-hoc signature: open Winseat
once after installing it and grant both permissions again.
Without a permission the tools that need it fail with code `permission` (HTTP 403) and a message
saying what to do. An attached app is remembered by pid plus process start time and executable:
if the app exits (even if its pid is reused), its tools answer `not_found`. Differences from
Windows: `attach` takes `pid`, `title` or `exe` (app name such as `TextEdit`, bundle, executable
or path); `launch {command: [app, args…], env?}` opens the app in the background as a new
instance; the owner is always the agent (winseatd cannot see your own clicks in the app);
`focus_faked` is false; use `key "cmd+s"` (`cmd`/`command` = the Command key, `option` = alt).
Build: [BUILDING.md](BUILDING.md#macos).

## Why
* Several agents / developments on one PC, each in its own window, without fighting over the cursor.
* Game and app bots that run in the background.
* Accessibility and testing tools that should not steal the user's input.

## Roadmap
| step | what | status |
|---|---|---|
| M1 | Windows hook: DirectInput, Raw Input, cursor, fake focus; one app driven while the owner works | **done** — verified with a 32-bit DirectInput game and the end-to-end test (1030/1030) |
| M2 | browsers and more apps (Edge/Chromium first) | started — Edge + YouTube in 4 windows at once, no focus stealing |
| M3 | ordinary desktop apps (Win32 messages, UI Automation where possible), per-app profiles | planned |
| M4 | agent API (MCP + HTTP): frames out without focus, input in — see API.md | done for Windows and Linux; macOS in testing |
| M5 | packaging: one exe, tray switch human ↔ agent, signed builds | planned |

Fallbacks when injection is not possible: a Windows Sandbox (`.wsb`) box with its own input
(tested: works, the host cursor is untouched), and a hardware Bluetooth HID device.

Not for games with anti-cheat (injection is forbidden there).

## Open and detectable

Winseat does not hide. It is open source, and every app it drives carries clear marks: the
module `winseat_hook.dll`, the named pipe `\\.\pipe\winseat-<pid>`, and on macOS the app
`dev.winseat.Winseat`. A developer who does not want automated input in their game or app can
detect these and refuse it; one who wants agents and tests to work can support it on purpose.
Winseat itself refuses anti-cheat processes, elevated apps and password or UAC prompts.

It also says what it is. While the hook is loaded it keeps a small shared-memory block,
`Local\WinseatSynthetic-<pid>`, refreshed once a second: "this process is driven by Winseat, its
input may be synthetic, the agent has it now (or not)". Any program can read it, nothing is sent
to the app's windows (SPEC.md, "Beacon").

For games that read raw key presses, a hardware path is planned: a small USB or Bluetooth device
that the PC sees as a real keyboard, named as a Winseat device, so it is just as easy to recognise.
Use it, build on it, or block it.

See [SPEC.md](SPEC.md) for the M1 design.

## Building
See [BUILDING.md](BUILDING.md). Short version: Rust (stable) + MSVC build tools, then
`cargo build --release --target i686-pc-windows-msvc` for 32-bit apps and
`cargo build --release --target x86_64-pc-windows-msvc` for 64-bit apps. Linux and macOS:
`cargo build --release -p winseatd -p winseat-proto` (macOS also `packaging/macos/build.sh`).

## License
Free for developers and enthusiasts; companies that ship it in a closed product buy a license.

- **Core** (the hook, `winseat`, `winseatd`, the macOS launcher): [AGPL-3.0](LICENSE-AGPL).
- **Everything that talks to it** (protocol, Python client, `winseat-panel`, Claude Code plugin,
  docs, tests): [MIT](LICENSE-MIT), so you can embed a Winseat client in any program. The panel
  uses [Slint](https://slint.dev) under the Slint Royalty-free Desktop license (attribution in
  its About view).
- **Commercial license** for using the core in a closed product without the AGPL terms:
  see [COMMERCIAL.md](COMMERCIAL.md).

Details: [LICENSING.md](LICENSING.md). Contributions need a one-time CLA ([CLA.md](CLA.md)).

If Winseat helped you, you can support the next project on [Ko-fi](https://ko-fi.com/alexyp). Thank you!
