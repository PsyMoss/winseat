# Changelog

All notable changes. Versions follow [Semantic Versioning](https://semver.org); before 1.0 the API
may still change between minor versions.

## Unreleased

- Beacon: while the hook is loaded it keeps `Local\WinseatSynthetic-<pid>` (shared memory,
  refreshed every second) saying that the process is driven by Winseat and whether the agent has
  the input right now. Any program, a game or an anti-cheat included, can read it (SPEC.md,
  "Beacon"). Winseat does not hide.

- While the person has a DirectInput game with `map` set, its cursor follows their real pointer
  exactly, so the pointer and the game cursor no longer drift apart (one cursor on screen).

- `status` tool (HTTP `POST /v1/status` and MCP): every attached app with exe, title, bits,
  backend, the configured owner (`agent` / `auto` / `human`) and who has it right now, input
  calls per second, calls waiting, clicks and clicks the game read (`ok delivered`), and the
  game's cursor (`gcursor`); plus the device pool and the daemon's port, pid and version. Cheap:
  it never waits behind an input call (`busy: true` with the last known owner instead).
- Command line: `winseatd status [--json]` prints one table of the apps, `winseatd watch`
  refreshes it in place, `winseatd owner <app_id|pid|title> <agent|auto|you>` hands an app over.
  They find the running winseatd on their own (port 47800, then the other token files, newest
  first).
- Panel: `python -m winseat.panel [--top]`, a small tkinter window with every app, its owner
  switch (`agent | auto | you`) and counters. Dim colours on black for a panel that stays on
  screen for hours: the content shifts by 1-2 px every 3 minutes and dims after a quiet minute.
  The Python package gets `winseat.discover()` (same daemon discovery as the command line) and
  `Client.status()`.

## 0.1.1 (2026-12-03)

Patch: old DirectInput games.

- `launch {early: true}` (Windows): the app starts suspended and the hook loads before its first
  instruction, so old games that set up DirectInput at start run without the
  foreground and read only virtual input. Anti-cheat files next to the exe are refused before
  injection; the app is ended if the full check denies it after start.
- Hand-over without jumps: the hook tracks the game's own cursor (DirectInput motion), so the
  person and the agent each continue from where it really is; real motion made while the agent
  had the game is dropped instead of arriving in one burst.
- Game coordinates on the hook pipe: `map <game_w> <game_h> [gain]` for stretched windows and
  150 % monitors, `gmove`, `gcursor`, `gsync`, `gclick`. `click` waits until a DirectInput game
  has read it and answers `ok delivered`.
- `launch` skips empty helper windows; `detach {close: true}` no longer waits for windowless
  helpers; no "keeps running" note after a close.
- Claude Code plugin 0.2.0: `/winseat-setup` connects winseatd as the MCP server; Chrome first,
  test windows off-screen. OpenCode port and setup for Codex CLI, VS Code and Cline.
- `examples/demo.py`: YouTube mode, grid layout, throwaway profiles removed afterwards.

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
