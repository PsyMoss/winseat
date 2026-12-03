---
description: Find winseatd, connect it to OpenCode as the winseat MCP server, and check that it works
---

Set up Winseat for this user. Explain each step in one short sentence, and do not run anything
with sudo or administrator rights yourself.

1. **Already connected?** If the winseat `list_windows` tool is available, call it. If it answers,
   say that Winseat is ready and stop.

2. **Find winseatd.** Try, in this order, and use the first one that runs `--version`:
   - `winseatd` on PATH (`winseatd --version`);
   - Windows: `target\x86_64-pc-windows-msvc\release\winseatd.exe` or `target\release\winseatd.exe`
     in a Winseat checkout the user names, or `winseatd.exe` in the folder where they unpacked
     the release; always the 64-bit one, it serves 32-bit apps too;
   - Linux and macOS: `target/release/winseatd` in a Winseat checkout the user names; macOS also
     `~/Applications/Winseat.app/Contents/MacOS/winseatd`.

   Not found: tell the user the two ways to get it, and stop until they have it:
   - download the build for their OS from https://github.com/PsyMoss/winseat/releases (unsigned,
     so Windows and macOS may warn once);
   - or build it: `git clone https://github.com/PsyMoss/winseat`, then `cargo build --release`
     (Rust 1.85 or newer).

3. **Connect it.** If the `opencode` command is available, run (full path in quotes):

   ```
   opencode mcp add winseat --global -- "<full path to winseatd>" mcp
   ```

   Otherwise add this to the global OpenCode config (`~/.config/opencode/opencode.json`), keeping
   everything already there; on Windows write the path with doubled backslashes:

   ```json
   {
     "mcp": {
       "servers": {
         "winseat": { "type": "local", "command": ["<full path to winseatd>", "mcp"] }
       }
     }
   }
   ```

   If a server named `winseat` already exists with another path, show both paths and ask the user
   which one to keep before changing it.

4. **OS prerequisites.**
   - Linux: `sway`, `grim`, `wtype` and `Xwayland` must be installed. If one is missing, give the
     user `sudo apt install sway grim wtype xwayland` (or their distribution's equivalent).
   - macOS: input needs Accessibility and screenshots need Screen Recording. The MCP server runs
     inside the app that runs OpenCode, so that app needs both permissions in System Settings →
     Privacy & Security. Missing ones show up as errors with code `permission`.
   - Windows: nothing else is needed. Elevated (administrator) apps, anti-cheat games and
     password or UAC prompts are refused by design.

5. **Finish.** OpenCode loads MCP servers when it starts, so tell the user to restart OpenCode and
   then run `/winseat-setup` once more: step 1 then confirms that it works.
