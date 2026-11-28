# Changelog

All notable changes. Versions follow [Semantic Versioning](https://semver.org); before 1.0 the API
may still change between minor versions.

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
