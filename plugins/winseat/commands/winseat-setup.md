---
description: Check that winseatd is installed and reachable, and help install it
---

Check the Winseat setup and fix what is missing, explaining each step briefly:

1. Is `winseatd` on PATH? Run `winseatd --version`.
   - If not: Winseat is built from source with Rust (`git clone https://github.com/PsyMoss/winseat`,
     then `cargo build --release`; on Windows also `cargo build --release --target
     i686-pc-windows-msvc` for 32-bit apps), or downloaded from the GitHub Releases page. Then
     put the folder with `winseatd` on PATH, or tell the user how to point this plugin at it.
2. Linux: are `sway`, `grim`, `wtype` and `Xwayland` installed? If not, give the user the
   `apt install` line (`sway grim wtype xwayland`); do not run sudo yourself.
3. macOS: does `~/.winseat-status` show `"accessibility":true` and `"screen_recording":true`?
   If not, the user must open Winseat.app once and allow both in System Settings.
4. Call the winseat `list_windows` tool. If it answers, say that Winseat is ready.
