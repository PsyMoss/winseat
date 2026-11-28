# Winseat quick start

Winseat gives one app its own mouse, keyboard and focus, so an AI agent can work in it while you
keep using your computer. No Rust needed: these are ready-made builds.

Every archive holds one folder named after itself, e.g. `winseat-v0.1.0-windows.zip` →
`winseat-v0.1.0-windows\`. Below, `<v>` is the version in the file name (`v0.1.0`).

## Windows

1. Unzip `winseat-<v>-windows.zip` to `C:\Winseat`. You get
   `C:\Winseat\winseat-<v>-windows\winseatd.exe`; keep the `x86` folder next to it: it lets one
   server drive 32-bit apps too.
2. Use it from Claude Code (any project):
   ```
   claude mcp add --scope user winseat -- C:\Winseat\winseat-<v>-windows\winseatd.exe mcp
   ```
   Then ask Claude, for example: "Open Chrome with a fresh profile, search YouTube for lofi and
   tell me the first title."
3. Or run the HTTP server for your own scripts:
   ```
   cd C:\Winseat\winseat-<v>-windows
   .\winseatd.exe serve --port 0
   ```
   It prints `winseatd ready http://127.0.0.1:<port> ...` and the token file. See API.md in the repo.

**Unsigned build.** The files are not code-signed yet. SmartScreen may say "Windows protected
your PC": click **More info → Run anyway**. If Defender or another antivirus blocks or deletes
`winseat_hook.dll` (it is injected into apps, which looks suspicious to scanners), allow it, or
build from source (BUILDING.md in the repo).

## Linux (Wayland or X11 desktop; tested on Pop!_OS)

1. Install the tools a seat needs:
   ```
   sudo apt install sway grim wtype xwayland
   sudo apt install wayvnc dbus      # optional: watch a seat (view); a private D-Bus per app
   ```
2. Unpack and start:
   ```
   tar xzf winseat-<v>-linux-x86_64.tar.gz
   cd winseat-<v>-linux-x86_64
   ./winseatd mcp                      # for Claude Code:
                                       #   claude mcp add --scope user winseat -- "$PWD/winseatd" mcp
   ./winseatd serve --port 0           # or HTTP for your own scripts
   ```
   Apps are started with `launch`; each gets its own invisible seat, your desktop is untouched.

The build runs on glibc 2.35 (Ubuntu 22.04) and newer.

## macOS

1. Unzip `winseat-<v>-macos.zip` and move `Winseat.app` to Applications.
2. The app is not notarized, so Gatekeeper blocks it ("cannot be opened" / "damaged"). Clear the
   quarantine flag once, then open it:
   ```
   xattr -dr com.apple.quarantine /Applications/Winseat.app
   open -a Winseat
   ```
3. macOS asks twice: allow Winseat in Accessibility and in Screen & System Audio Recording
   (the dialog's "Open System Settings" button goes straight to the switch).
4. Start the server through the app so it has those permissions:
   `open -a Winseat --args serve --port 0`.

After every update: run the `xattr` line again, open Winseat once and grant both permissions
again (an unsigned new build counts as a new app; System Settings shows Winseat already listed —
switch it off and on). Or build from source (BUILDING.md).

## Python

The wheel is `winseat-<version>-py3-none-any.whl`, `<version>` without the `v` (e.g.
`winseat-0.1.0-py3-none-any.whl`). Install it by its full name — `pip` does not expand `*` in
Windows shells:

```
pip install winseat-0.1.0-py3-none-any.whl
```

PowerShell, whatever the version: `pip install (Get-ChildItem winseat-*.whl).FullName`.
Linux/macOS shells expand the pattern: `pip install winseat-*.whl`. Then:

```python
import winseat
with winseat.Daemon.start(r"C:\Winseat\winseat-v0.1.0-windows\winseatd.exe") as d:
    c = d.client()
    app = c.launch([r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                    "--user-data-dir=C:\\Temp\\agent-profile", "https://www.youtube.com"],
                   find={"cmdline_contains": "agent-profile"})["app_id"]
    c.type_text(app, "hello שלום привет")
```

`Daemon.start` passes the token in a private temp file (never on the command line) and
`--parent-pid`, so winseatd exits when your script dies.

## Safety

Winseat refuses games with anti-cheat, password and UAC prompts, and anything you list in
`deny.txt`. Use a separate browser profile for agents, never your logged-in one.
