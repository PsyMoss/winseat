# Changelog

All notable changes. Versions follow [Semantic Versioning](https://semver.org); before 1.0 the API
may still change between minor versions.

## 0.2.1 (2026-12-09)

A tray icon and one panel for every winseatd; apps are handed back when winseatd dies.

- `winseat-panel` lists the apps of every running winseatd, not only the first that answers;
  each row's owner switch goes to that row's daemon. `--port` / `--token-file` still mean one.
- winseatd removes its own default token file on a clean exit, and at start removes other
  `token-<port>.txt` files older than 10 minutes whose port refuses connections.
- `winseat-panel` (Windows): a system-tray icon. Click shows or hides the panel, the menu has Quit,
  and `x` hides the panel to the tray.
- `winseat-panel` runs once: starting it again shows the panel that is already running (from
  the tray, too) instead of opening a second window and tray icon.
- `winseat.discover()` asks all candidate ports at once (the first in candidate order that
  answers still wins), so dead ports no longer add up their timeouts.
- Release archives (Windows, Linux) also carry TROUBLESHOOTING.md; a release tag must match the
  version of every crate. CI also builds and tests `winseat-panel` on Linux and runs the hook,
  core and proto tests on 32-bit Windows (full CI).

### Changed

- A one-shot `winseat send --pid <pid> mode bot` no longer lasts after the client exits: with no
  other pipe client connected the hook goes back to human mode (send the input from a client that
  stays connected).

### Fixed

- winseatd's `attach` to a hook that was detached earlier (`winseat send detach`, or a detach
  that waited for other clients) turns it back on instead of failing with `detached`.
- `winseat-panel`: with two winseatd attached to the same app (both report `app-<pid>`), the
  owner switch of each row goes to the daemon that listed that row, not always the first one.
- The hook releases keys and buttons still held when its last client leaves in human mode too
  (only the virtual state is cleared there; in bot mode the app gets the key/button ups).
- A `detach` deferred because other hook clients were connected is now completed when the last
  of them leaves (human mode, hooks off, window proc restored); an `attach` or `mode bot|auto`
  from a remaining client cancels it.
- winseatd removes its token file on exit only while it still holds its own token (a winseatd
  restarted on the same port may have written a new one).
- `winseat.discover(token_file=...)` with a missing or unreadable file no longer falls back to
  the folder's `token-<port>.txt` (as `winseatd status` and the panel already did).

- The hook no longer stays in bot mode when winseatd dies (killed, crashed, or
  `Daemon.stop()`): when its last pipe client disconnects without `detach`, it releases the keys
  and buttons it holds and switches to `mode human` (it stays loaded).
- Two winseatd on one app no longer take it from each other: a `detach` from one hook client
  waits while others are connected, winseatd's own detach/exit leaves the mode alone while
  another client uses the hook, and `attach` warns (`warning` in the reply, and the log) when the
  hook already has another client. The hook's `state` reply reports `clients=<n>`.
- `winseat-panel`, `winseatd status` and `winseat.discover()` say "winseatd on 127.0.0.1:<port>
  rejected the token (stale token file?)" instead of "not running" when a daemon answered with
  HTTP 401 and none accepted the token.
- winseatd finds the other-bitness `winseat.exe` in a plain `cargo build` layout
  (`target\release` → `target\<other triple>\release`).

## 0.2.0 (2026-12-03)

Old DirectInput games, a status view, a panel and a beacon.

- `launch {early: true}` (Windows): the app starts suspended and the hook loads before its first
  instruction, so old games that set up DirectInput at start run without the foreground and read
  only virtual input. Anti-cheat files next to the exe are refused before injection; the app is
  ended if the full check denies it after start.
- Hand-over without jumps: the hook tracks the game's own cursor (DirectInput motion), so the
  person and the agent each continue from where it really is; real motion made while the agent
  had the game is dropped instead of arriving in one burst. While the person has the game and
  `map` is set, the game cursor follows their real pointer exactly (one cursor on screen).
- Game coordinates on the hook pipe: `map <game_w> <game_h> [gain]` for stretched windows and
  150 % monitors, `gmove`, `gcursor`, `gsync`, `gclick`. `click` waits until a DirectInput game
  has read it and answers `ok delivered`.
- `status` tool (HTTP `POST /v1/status` and MCP): every attached app with exe, title, bits,
  backend, the configured owner (`agent` / `auto` / `human`) and who has it right now, input
  calls per second, calls waiting, clicks and clicks the game read, and the game's cursor; plus
  the device pool and the daemon's version. It never waits behind an input call.
- Command line: `winseatd status [--json]`, `winseatd watch` and
  `winseatd owner <app_id|pid|title> <agent|auto|you>`; they find the running winseatd on their own.
  Output uses the panel's colours on a terminal (`--color`, `NO_COLOR`).
- `winseat-panel`: a small native window (Slint) with every app, its owner switch
  (`agent | auto | you`) and counters. Compact by default (`--full`, `--top`), collapses to the
  mouse icon, pin, rounded and 90 % opaque; dim colours on black for a panel that stays on screen
  for hours (1-2 px shift every 3 minutes, dims after a quiet minute). Shipped next to winseatd.
  The Python package gets `winseat.discover()` and `Client.status()`.
- Beacon: while the hook is loaded it keeps `Local\WinseatSynthetic-<pid>` (shared memory,
  refreshed every second) saying that the process is driven by Winseat and whether the agent has
  the input right now. Any program, a game or an anti-cheat included, can read it (SPEC.md,
  "Beacon"). Winseat does not hide.
- `launch` skips empty helper windows; `detach {close: true}` no longer waits for windowless
  helpers.
- OpenCode port and setup snippets for Codex CLI, VS Code and Cline; the plugin skill prefers
  Chrome and keeps test windows off-screen. `examples/demo.py` gets a YouTube mode.

## 0.1.0 (2026-11-28)

First release.

- Windows: hook DLL gives one app its own virtual cursor, keys and focus (Win32 messages, Raw
  Input, DirectInput); blocks the app from taking the foreground; 32- and 64-bit from one daemon.
- Linux: each app runs on its own headless sway seat (`launch`).
- macOS: input posted to the app's process, window capture without activation; `Winseat.app`
  holds the permissions and runs only its signed `winseatd`.
- `winseatd`: HTTP (127.0.0.1, token) and MCP; launch/attach (by pid, title, exe, command line,
  parent), click, drag, scroll, keys, Unicode text, screenshots, wait_idle, deny list.
- `launch` skips empty helper windows (tray apps); `detach {close: true}` closes only apps that
  winseatd launched, without waiting for windowless helpers.
- Text in any script: Latin, Cyrillic, Hebrew, Arabic, Chinese, Japanese, Korean, Thai,
  Devanagari, emoji; checked by the end-to-end test (1030 checks, 32- and 64-bit).
- Python client package and a Claude Code plugin (`parallel-ui-tests` skill, `/winseat-test`,
  `/winseat-setup` connects winseatd as an MCP server).
- `examples/demo.py`: several windows typed into, or browsing YouTube, at the same time.
- Release builds for Windows, Linux and macOS (not code-signed).
