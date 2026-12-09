# Winseat on Windows — hook and pipe protocol

An agent drives one app while a person keeps using the same PC. The app gets its own virtual
cursor, keys and "always focused" state; the person's real mouse, keyboard and foreground window
are not touched. Same idea as Proto Input (Nucleus Co-op), in Rust. The hook is generic: no
app-specific code, per-app behaviour only through options.

## Layout (cargo workspace)

| crate | kind | what |
|---|---|---|
| `crates/winseat-proto` | lib | pipe protocol: commands, parse/format of text lines |
| `crates/winseat-hook` | cdylib `winseat_hook.dll` | lives inside the app: hooks, virtual input state, pipe server |
| `crates/winseat-core` | lib | window search, bitness checks, injection, pipe client |
| `crates/winseat` | bin `winseat.exe` | injects the DLL (by pid or title) or launches an app and injects |
| `crates/winseatd` | bin `winseatd` | agent daemon: HTTP + MCP doors, screenshots without focus (API.md) |
| `crates/winseat-probe` | bin | test window that logs every input path (end-to-end test) |
| `clients/python` | python | `winseat` package; `clients/winseat_client.py` is the tiny pipe client |

Hooks use MinHook (`minhook-sys`); injection is CreateRemoteThread + LoadLibraryW. The release
profile must keep unwinding: every hook runs inside `catch_unwind`.

## Pipe protocol (text, one command per line, UTF-8, `\n`)

Pipe `\\.\pipe\winseat-<pid>` (also the pre-rename `vinput-<pid>`), created by the DLL. Every
command gets one reply line: `ok`, `ok <data>` or `err <reason>`. Several clients may connect at
once; commands from all clients run one at a time, so a hold is never interleaved. When the last
client disconnects (its winseatd exited, was killed or crashed), the hook releases the keys and
buttons it still holds (key/button ups to the app in bot mode; in human mode only the virtual
state is cleared) and switches to `mode human`; it stays loaded unless a `detach` was deferred
(see below), which is then done. So a one-shot client (`winseat send mode bot`) leaves the app in
human mode when it exits, unless another client stays connected.

```
mode bot|human|auto          # see Modes
move <x> <y>                 # virtual cursor to client-area pixel x,y (see Game coordinates)
down|up left|right|middle    # button at the current virtual position
click left|right [hold_ms]   # down, hold (default 120 ms), up; `ok delivered` = the game read it
gclick left|right [hold_ms]  # same as click (after gmove)
key_down|key_up <key>        # name (a..z, 0..9, f1..f12, esc, enter, shift, ...), vk:<n> or dik:<n>
tap <key> [hold_ms]          # key_down, hold (default 120 ms), key_up
char U+<hex>                 # one Unicode character as WM_CHAR (surrogate pairs for non-BMP)
wheel <delta> [h]            # wheel at the virtual cursor, ±120 per notch, h = horizontal
wake                         # post WM_ACTIVATEAPP/WM_ACTIVATE so a paused app resumes
state                        # ok mode=<m> x=<x> y=<y> buttons=<bits> focus_lock=<0|1> hwnd=<hex>
                             #   clients=<n> (pipe clients connected, the asking one included;
                             #   missing on older hooks)
set <name> 0|1               # options: post_messages, post_char, raw_input
detach | attach              # restore / re-enable all hooks and the window proc; a detach while
                             # other clients are connected is deferred (ok, nothing changes yet):
                             # it is done when the last client leaves, and cancelled by an
                             # `attach` or `mode bot|auto` from any client meanwhile
focus_to <hex hwnd>          # if this process owns the real foreground, activate hwnd (another
                             # process's window) with the original SetForegroundWindow: ok gave=1|0
map <game_w> <game_h> [gain] # game's logical size (e.g. 640 480) and mouse speed in % (default 100)
map | map off                # show the mapping / drop it: ok <gw> <gh> <cw> <ch> <scale> <ox> <oy> <gain>
gmove <x> <y>                # virtual cursor to GAME pixel x,y
gcursor                      # where the game's cursor is, in game pixels: ok <x> <y>
gsync <x> <y>                # the game's cursor is really at x,y (e.g. read by a game script)
```

Newer commands answer `err unknown command` on older hooks, so clients can detect them.
Text is never reordered: characters are sent in logical order; bidi is the display's job.

Holds matter: many games poll input once per frame, so presses shorter than ~100 ms get lost.
Features that work "while a key is held" need `key_down`, a wait, the screenshot, then `key_up`.

## Modes

* `bot` — the app sees only virtual input; real mouse/keyboard are hidden; focus is faked.
* `human` — everything passes through, as if Winseat were not there.
* `auto` (default) — `bot`, but a person clicking into the app while it is foreground takes it
  (`human`); when it stops being foreground it goes back to `bot`.

Guarantee in `bot` (and in `auto` while the agent has the app): the person's physical mouse and
keyboard never reach the app (window messages, Raw Input and DirectInput all carry only virtual
input), and the real cursor is never moved, also when the app's window has focus.

## Beacon (Winseat says what it is)

Winseat does not hide. While the hook is loaded, it keeps a small named shared-memory block that
any program can open read-only to learn that this process is driven by Winseat and that its
input may be synthetic. Nothing is sent to the app's windows, so the beacon cannot disturb it. A
game, a launcher or an anti-cheat can read it and decide what to do.

`Local\WinseatSynthetic-<pid>`, 32 bytes, little endian, refreshed once a second:

| offset | type | meaning |
|---|---|---|
| 0 | u32 | magic `"WSYN"` |
| 4 | u32 | version, 1 |
| 8 | u32 | flags: bit 0 = the agent drives the app right now (virtual input); bit 1 = the hook is attached (0 after `detach`) |
| 12 | u32 | pid of the app |
| 16 | u64 | `GetTickCount64` at the last beat, ms (a block older than a few seconds is stale) |
| 24 | u64 | number of beats since the hook loaded |

The block is also a plain marker: its mere existence means "Winseat is in this process". It lives
in the `Local\` namespace, visible to programs of the same logon session.

## Game coordinates (DirectInput mouse motion)

Old games read the mouse through DirectInput as motion ("moved 5 right") and add it up to their
own cursor. The hook keeps a copy of that cursor: it adds every motion the game reads, the
agent's and, while the person has the game, the person's. A virtual move sends the game the
difference between the target and that cursor, so:

* hand-overs between the person and the agent never make the cursor jump: each continues from
  where the game's cursor really is; real motion made while the agent had the game is dropped,
  not delivered later in one burst;
* with `map <game_w> <game_h>`, a picture stretched into a bigger window (or onto a 150 %
  monitor) is handled by winseat: `move` takes client pixels of the visible picture, `gmove`
  takes game pixels, and the game's cursor lands where the person's real mouse would put it.
  The picture is fitted into the client area keeping its aspect (bars are skipped). `gain` is the
  game's own mouse speed, if it is not 100 %.

While the person has the game and `map` is set, the game's cursor follows their real pointer
exactly (its position mapped into the game), not the raw mouse motion: Windows pointer
acceleration and monitor scaling would otherwise let the game's cursor and the pointer drift
apart, and the person would see two cursors.

`map` starts the tracked cursor at the picture's center; `gsync` corrects it when the game's
real cursor is known. Without `map`, `move` works in client pixels 1:1, as before. `click`
waits (up to 300 ms per step) until a DirectInput game has read the press and the release, so a
click is not lost while the game is busy, and answers `ok delivered`.

## What the hook intercepts (in `bot` mode; pass-through in `human`)

* Cursor: `GetCursorPos`, `SetCursorPos` (virtual only), `ClipCursor` (ignored),
  `GetCursorInfo`, `GetPhysicalCursorPos`.
* Keyboard state: `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState` from the virtual table.
  `TranslateMessage` skips the hook's own posted key-downs (their `WM_CHAR` is already posted).
* DirectInput 7/8: `GetDeviceState`, `GetDeviceData` (virtual state and buffered events),
  `SetCooperativeLevel` (forced background, non-exclusive), `Acquire`/`Poll` (succeed unfocused).
* Raw Input: `GetRawInputData`, `GetRawInputBuffer` feed virtual events; real device data dropped.
* Focus queries: `GetForegroundWindow`, `GetActiveWindow`, `GetFocus` → the app window.
* Focus stealing: `SetForegroundWindow`, `BringWindowToTop`, `SwitchToThisWindow` are swallowed;
  activating `ShowWindow`/`SetWindowPos` calls become their no-activate forms.
* Window messages: the app's top-level window is subclassed. Deactivation messages
  (`WM_ACTIVATEAPP` 0, `WM_ACTIVATE` inactive, `WM_KILLFOCUS`, `WM_NCACTIVATE` FALSE) are turned
  into "active"; real mouse/keyboard messages are swallowed. Virtual input is also posted as
  messages (`WM_MOUSEMOVE`, buttons, double clicks, wheel, `WM_KEYDOWN/UP`, `WM_CHAR`).

Startup hooks are created first and enabled in one batch (MinHook freezes all threads per
enable, which is slow in apps with many threads).

## Injector (`winseat.exe`)

```
winseat inject --pid <pid> | --title <substring>   [--dll <path>]
winseat launch [--dll <path>] <exe> [args…]
winseat send --pid <pid> <command…>                # one-shot pipe client (`mode bot` ends with it)
```

Prints `pipe=\\.\pipe\winseat-<pid>`. Refuses a process of the other bitness with a clear
message (winseatd handles that through the other build). Never touches other processes.

## Rules

* The DLL must never crash the app: every hook falls back to the original on error.
* Log to `%TEMP%\winseat-<pid>.log`: hook installs, mode switches, pipe clients and commands.
* English in code, comments and docs.
