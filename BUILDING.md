# Building Winseat

Windows 10/11 (everything), Linux (`winseatd` with the seat backend only; see [Linux](#linux))
and macOS (`winseatd` with the cgevent backend only; see [macOS](#macos) at the end).

## Prerequisites
* Rust stable via [rustup](https://rustup.rs) (edition 2024, so Rust 1.85 or newer).
* Visual Studio Build Tools with the "Desktop development with C++" workload (MSVC linker and
  Windows SDK). `minhook-sys` compiles MinHook's C sources with it.
* Both targets:
  ```
  rustup target add i686-pc-windows-msvc x86_64-pc-windows-msvc
  ```

## Build
The hook DLL must match the bitness of the app it goes into, and the injector (`winseat.exe`,
`winseatd.exe`) must match the DLL. Build the target you need:

```
cargo build --release --target i686-pc-windows-msvc     # 32-bit apps
cargo build --release --target x86_64-pc-windows-msvc   # 64-bit apps
```

Outputs, side by side in `target\<triple>\release\`:

| file | what |
|---|---|
| `winseat_hook.dll` | the hook that lives inside the app |
| `winseat.exe` | CLI: `inject`, `launch`, `send` |
| `winseatd.exe` | agent server: HTTP on 127.0.0.1 and MCP over stdio (see API.md) |
| `winseat-probe.exe` | test window for the end-to-end test (records every input path) |

`winseat.exe`/`winseatd.exe` load `winseat_hook.dll` from their own folder unless `--dll` is given;
a bitness mismatch is reported, not silently injected. `winseatd.exe` serves both bitnesses when
the other build's `winseat.exe` + `winseat_hook.dll` sit in `x86\` (or `x64\`) next to it, or in
the sibling cargo target folder (build both targets), or are given with `--helper`.

Keep the release profile unwinding (no `panic = "abort"`): every hook runs inside
`catch_unwind` so a bug falls back to the real API instead of crashing the app.

## Test
```
cargo test --release
```
Unit tests cover the pipe protocol and `winseatd` (routing, MCP, device leases, coordinates).
Live tests need a real window: e.g. start `C:\Windows\SysWOW64\charmap.exe` (32-bit), then
`winseat inject --pid <pid>` and `winseat send --pid <pid> state`. Each `send` is its own pipe
client: `send ... mode bot` lasts only until it exits (with no other client connected the hook
goes back to human mode), so test bot-mode input from a client that stays connected (winseatd,
or the `Winseat` class in `clients/winseat_client.py`).

## End-to-end test
`tests/e2e/run_e2e.py` (Python 3.8+, standard library only) proves that every key, button and
input path reaches an app, for one bitness at a time:

```
cargo build --release --target x86_64-pc-windows-msvc
python tests/e2e/run_e2e.py --bits 64

cargo build --release --target i686-pc-windows-msvc
python tests/e2e/run_e2e.py --bits 32
```

It starts `winseatd` on a free port with a random token, starts `winseat-probe.exe` (a test
window, "Winseat Probe", 800x600, shown without taking focus) and attaches to it by pid, sets the
owner to `agent`, then:

| section | what is driven | what must arrive in the probe |
|---|---|---|
| `keys` | `tap` (hold 150 ms) for **every** name in `KEY_TABLE` (parsed from `crates/winseat-proto/src/lib.rs`) | `WM_KEYDOWN/UP` (`WM_SYSKEY*` for Alt and F10) with the right VK, scan code and extended bit; `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState` down→up; Raw Input make code + E0 flag; DirectInput buffered event and `GetDeviceState` for the DIK |
| `mouse` | `move` to grid (0,0) (500,500) (999,999) and px points; `click` left/right/middle; double click; `drag`; `scroll` | `WM_MOUSEMOVE` / button messages at the point (±1 px), `GetCursorPos` (client coords), Raw Input deltas and button flags, DirectInput deltas and buttons, `WM_LBUTTONDBLCLK`; scroll: `WM_MOUSEWHEEL` with a delta, Raw Input `RI_MOUSE_WHEEL`, DirectInput `DIMOFS_Z` event and `lZ` (an older winseatd that refuses scroll as not supported is reported `UNSUPPORTED`) |
| `focus` | nothing (and `wake` through the hook pipe, winseatd has no wake tool) | `GetForegroundWindow` / `GetFocus` / `GetActiveWindow` return the probe while another window is foreground; `WM_ACTIVATEAPP(TRUE)` + `WM_ACTIVATE` after wake |
| `text` | `type_text` ASCII, Russian, Hebrew, mixed `abc 123 שלום` | `WM_CHAR` UTF-16 code units equal to the string, in logical order (ASCII via key taps, the rest via the pipe `char` command) |

Output: one table per section (PASS / FAIL / UNSUPPORTED / SKIP per path), details for everything
that did not pass (expected vs. what arrived), totals. Exit code 1 if any check FAILs, 2 if the
binaries are missing. Logs stay in `%TEMP%\winseat-e2e-<bits>-*` (`probe.jsonl`, `winseatd.log`);
the hook log is `%TEMP%\winseat-<probe pid>.log`.

Options: `--bin-dir <dir>` (default `target\<triple>\release`), `--keep` (leave winseatd and the
probe running), `--only keys,mouse` (sections), `--keys a,up,numenter` (subset), `--hold <ms>`.

The test never moves the real cursor and never changes focus (no `SetForegroundWindow`, no
`SendInput`); it only reads which window is really foreground. If the probe ends up being the real
foreground window (someone clicked it), the focus checks are `SKIP`ped — click another window and
rerun. Keep hands off the probe window while the test runs; real input elsewhere is fine.

`winseat-probe --out <file.jsonl>` can also be used alone: it appends one JSON object per line
for every window message (keys, chars, mouse, wheel, activation, focus), every `WM_INPUT`,
changes seen by a 60 Hz poll (cursor, key states, foreground/focus/active window) and DirectInput 8
keyboard/mouse data (foreground/non-exclusive cooperative level, buffered + device state).
XInput is not probed yet (the hook does not fake it either).

## Developing next to a running user
If an app already has `winseat_hook.dll` loaded from `target\`, the file is locked and the build
cannot overwrite it. Build into another folder instead (`CARGO_TARGET_DIR` is ignored by git):

```
$env:CARGO_TARGET_DIR = "target-dev"   # PowerShell (cmd: set CARGO_TARGET_DIR=target-dev)
cargo build --release --target i686-pc-windows-msvc
```

The hook log is `%TEMP%\winseat-<pid>.log`.

## Linux
Only `winseat-proto` and `winseatd` build on Linux; `winseat-hook`, `winseat`, `winseat-core` and
`winseat-probe` are Windows-only (winseatd's Windows dependencies are target-specific). Always
name the packages, a plain `cargo build` would try the Windows crates too:

```
cargo build --release -p winseatd -p winseat-proto
cargo test --release -p winseatd -p winseat-proto
```

Runtime tools (Debian/Ubuntu/Pop!_OS):

```
sudo apt install sway grim wtype xwayland # sway + swaymsg, screenshots, keyboard, X11 apps
sudo apt install wayvnc dbus              # optional: the `view` tool, a private D-Bus per app
```

`wlrctl` is not needed: the pointer is a Wayland virtual pointer inside winseatd. The unit tests
do not start sway; a live check by hand:

```
./target/release/winseatd --port 0 --no-token &
curl -s -X POST http://127.0.0.1:<port>/v1/launch -H "Content-Type: application/json" -d '{"command":["foot"]}'
curl -s -X POST http://127.0.0.1:<port>/v1/type_text -H "Content-Type: application/json" -d '{"app_id":"app-<pid>","text":"echo שלום Привет 42\n"}'
curl -s -X POST http://127.0.0.1:<port>/v1/screenshot -H "Content-Type: application/json" -d '{"app_id":"app-<pid>"}'
```

Each seat's logs (`sway.log`, `app.log`, `wayvnc.log`) are in `$TMPDIR/winseat-seat-<winseatd pid>-<n>/`
while it runs (removed on detach).

## macOS
macOS 12 or newer, Apple silicon (`aarch64-apple-darwin`) or Intel (`x86_64-apple-darwin`). Needs
Rust and the Xcode command line tools (`xcode-select --install`: linker, SDK, `swiftc`,
`codesign`). As on Linux, only `winseat-proto` and `winseatd` build:

```
cargo build --release -p winseatd -p winseat-proto
cargo test --release -p winseatd -p winseat-proto
# both architectures:
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release -p winseatd --target aarch64-apple-darwin
cargo build --release -p winseatd --target x86_64-apple-darwin
lipo -create -output winseatd target/aarch64-apple-darwin/release/winseatd target/x86_64-apple-darwin/release/winseatd
```

winseatd uses no extra crates on macOS: CoreGraphics, CoreFoundation and ApplicationServices
are called through a few hand-written `extern "C"` declarations (`crates/winseatd/src/macos/sys.rs`),
and ScreenCaptureKit through `objc_msgSend` and a hand-built completion block
(`crates/winseatd/src/macos/sck.rs`, loaded with dlopen on the first screenshot), so `Cargo.lock`
is the same on every OS and `--locked` builds work.

**Permissions.** Input needs Accessibility, screenshots (and window titles) need Screen
Recording. macOS grants them to an app bundle, so build the small launcher and run winseatd
through it:

```
cargo build --release -p winseatd
packaging/macos/build.sh                 # swiftc + Info.plist + winseatd inside + ad-hoc codesign
                                         # (hardened runtime) → ~/Applications/Winseat.app
open -a Winseat                          # asks for both; grant them in System Settings → Privacy & Security
cat ~/.winseat-status                    # {"accessibility":true,"screen_recording":true,...}
open -a Winseat --args serve --port 0 --ready-file /tmp/winseatd.json
cat /tmp/winseatd.json                   # {"port":…,"pid":…,"bits":64,"token_file":"…"}
```

`UNIVERSAL=1 packaging/macos/build.sh` builds the launcher for both architectures. The grant is
tied to the launcher's signature, and an ad-hoc signature changes with every build: after a
rebuild (and so after every winseatd update, which lives inside the signed bundle), open
Winseat and grant both again. The launcher runs only its bundled winseatd, passes its own
arguments to it, refuses a first argument that looks like a path, refuses to start with
`DYLD_*`/`LD_*` set and drops them from winseatd's environment. winseatd started
any other way (e.g. from Terminal) gets the permissions of that app instead; missing ones give
code `permission` on the tools that need them. A live check (TextEdit, Hebrew text, screenshot):

```
T=$(cat ~/.local/state/winseat/token-<port>.txt); H=(-H "X-Winseat-Token: $T" -H "Content-Type: application/json")
curl -s "${H[@]}" -X POST http://127.0.0.1:<port>/v1/launch -d '{"command":["TextEdit"]}'
curl -s "${H[@]}" -X POST http://127.0.0.1:<port>/v1/type_text -d '{"app_id":"app-<pid>","text":"abc 123 שלום Привет\n"}'
curl -s "${H[@]}" -X POST http://127.0.0.1:<port>/v1/screenshot -d '{"app_id":"app-<pid>"}'
```
