# winseat (Python client)

Python client for [Winseat](../../README.md): give one Windows app its own virtual mouse, keyboard
and focus, and drive it from Python while a person keeps using the same computer.

* `winseat.Client` — the winseatd HTTP/JSON API (`POST /v1/<tool>`), every tool from
  [API.md](../../API.md).
* `winseat.Daemon` — start a private `winseatd.exe` on a free port and stop it again.
* `winseat.pipe.PipeClient` — the low-level hook pipe (`\\.\pipe\winseat-<pid>`), no daemon.

Python 3.9+, standard library only, fully type-hinted (`py.typed`).

```
pip install ./clients/python
```

## Quick start

```python
import winseat

with winseat.Daemon.start(r"C:\Winseat\target\i686-pc-windows-msvc\release\winseatd.exe") as d:
    c = d.client()                         # URL and token taken from the daemon

    for w in c.list_windows(filter="notepad"):
        print(w["pid"], w["exe"], w["title"])

    app = c.attach(exe="notepad.exe")["app_id"]      # or pid=..., or title="..."

    shot = c.screenshot(app, max_side=1024)          # the window is never focused
    print(shot.width, shot.height, shot.scale, shot.mime_type)
    shot.save("notepad.png")

    c.click(app, 500, 500, space="grid")             # grid = 0..1000 of the client area
    c.type_text(app, "שלום, world! Привет 123\n")   # any language, logical order
    c.key(app, "ctrl+s")
    c.scroll(app, -3)                                # 3 notches down at the cursor
    c.scroll(app, 2, x=400, y=300, horizontal=True)  # move there, then 2 notches right
    print(c.state(app))
```

`Daemon.start(exe_path, port=0, token=None, ready_timeout=10)` runs
`winseatd --port 0 --ready-file <tmp>` without a console window, waits for the ready line
(`winseatd ready http://127.0.0.1:<port> pid=<pid> bits=<b> [token_file=<path>]`, on stdout or in
the ready file), reads the token file if winseatd made one, and returns a `Daemon` with `.port`,
`.url`, `.token`, `.bits`, `.client()` and `.stop()`. Use it as a context manager.

### Linux

The same client drives winseatd on Linux. There an app is not attached but **launched** into its
own invisible seat (a headless sway with its own cursor, keyboard and focus; your desktop is not
touched); everything after that is identical:

```python
with winseat.Daemon.start("/opt/winseat/winseatd") as d:
    c = d.client()
    app = c.launch(["foot"], width=1024, height=700)["app_id"]   # argv list, no shell
    c.type_text(app, "echo שלום Привет 42\n")
    c.screenshot(app).save("foot.png")
    print(c.view(app)["url"])        # optional: vnc://127.0.0.1:<port>, view-only, to watch it
    c.detach(app)                    # stops the app and its seat
```

A winseatd that is already running:

```python
c = winseat.Client("http://127.0.0.1:47800", token="s3cret")       # or token_file=...
```

## Text and languages

Strings are never transformed: `type_text`, titles, filters and error messages pass through
exactly as given (UTF-8 JSON, nothing escaped, reversed or normalized). Hebrew and other RTL text
stays in logical order — do not reverse it yourself. winseatd sends ASCII that a US layout can
type as key presses and every other character (Hebrew, Russian, emoji, …) as `WM_CHAR`.

## Coordinates

Every pointer call takes `space="px"` (client-area pixels, the default) or `space="grid"`
(0..1000 across the client area, what vision models output). Floats are fine.

## Tools

| method | tool |
|---|---|
| `list_windows(filter=None, exe=None)` → list | `list_windows` |
| `attach(pid=None, title=None, exe=None, backend=None, cmdline_contains=None, child_of=None)` | `attach` (Windows) |
| `launch(command, width=None, height=None, env=None, cwd=None, find=None)` | `launch` (Linux: `width`/`height`; Windows: `cwd`, `find={"cmdline_contains": ..., "timeout_ms": ...}`) |
| `view(app_id, enable=None)` | `view` (Linux: VNC port to watch a seat) |
| `detach(app_id, close=False)` (`close=True` also ends an app started with `launch`), `state(app_id)`, `set_owner(app_id, owner)`, `list_apps()` | |
| `screenshot(app_id, max_side=None, format="png")` → `Screenshot` | `screenshot` |
| `move(app_id, x, y, space)` | `move` |
| `click(app_id, x=None, y=None, button="left", double=False, hold_ms=None, space="px")` | `click` |
| `drag(app_id, x1, y1, x2, y2, button="left", space="px")` | `drag` |
| `scroll(app_id, amount, x=None, y=None, horizontal=False, space="px")` | `scroll` |
| `key(app_id, keys)`, `tap(app_id, key)`, `key_down` / `key_up(app_id, key)` | |
| `type_text(app_id, text, hold_ms=None, delay_ms=None)` | `type_text` |
| `wait_idle(app_id, timeout_ms=None, quiet_ms=None)` | `wait_idle` |
| `list_devices(kind=None, free_only=None)`, `claim_device(device_id=None, kind=None, agent=None)` | device pool |
| `release_device(lease_id)`, `bind_device(lease_id, app_id)`, `heartbeat(lease_id)` | device pool |
| `status()` → dict | `status` (every app with owner and counters, devices, daemon) |
| `tools()` | `GET /v1/tools` |
| `call(tool, args=None, **kwargs)` → dict | anything else / newer tools |

Input calls also take `device_id=`. Arguments that are `None` are not sent.

## Finding a running winseatd

```python
found = winseat.discover()          # like `winseatd status`: 47800, then token files, newest first
print(found.port, found.status["apps"])
found.client.set_owner("app-1234", "auto")
```

`discover(port=None, token=None, token_file=None)`; raises `WinseatError` with code
`not_running` when no winseatd answers.

## Panel

```
python -m winseat.panel [--top] [--port N] [--token-file PATH]
```

A small window (tkinter, stdlib) with every attached app: name, exe and bitness, counters
(`act/s`, `queue`, `clicks` read/sent, game `cursor`) and an `agent | auto | you` switch per app
that calls `set_owner`. Refreshes every second; shows "winseatd not running" and keeps trying when
there is none. Made to stay on screen: dim colours on black, the content shifts by 1-2 px every 3
minutes, and everything dims to half after a minute without changes (back at once on any change
or when the mouse is over it). `--top` keeps it above other windows; its position is remembered
in `panel.json` next to the token files.

## Errors

Every failure raises `winseat.WinseatError` (`.code`, `.message`, `.status`, `.reply`). The
`code` in winseatd's reply picks a subclass:

| code | class |
|---|---|
| `unauthorized` (or HTTP 401) | `Unauthorized` |
| `denied` | `Denied` |
| `refused` | `Refused` |
| `not_found` | `NotFound` |
| `timeout` | `Timeout` (also when the HTTP request itself times out) |
| `unsupported` | `Unsupported` |
| `bitness_mismatch` | `BitnessMismatch` |
| `inject_failed` | `InjectFailed` |
| `permission` | `PermissionRequired` (macOS: Accessibility / Screen Recording not granted — run Winseat.app once) |

An unknown code gives a plain `WinseatError` with that code; a reply without a code gives
`code == "unknown"`. Client-side failures use `connection`, `bad_reply`, `daemon_exited`, `pipe`.

**Games with anti-cheat (World of Warcraft and the like) are refused**: winseatd will not inject
into them, and `attach` raises an error instead of touching the game:

```python
try:
    c.attach(exe="Wow.exe")
except (winseat.Denied, winseat.Refused) as e:
    print("not allowed:", e.message)
except winseat.BitnessMismatch:
    print("use the winseatd build with the game's bitness (32/64-bit)")
```

## Low-level pipe

```python
from winseat.pipe import PipeClient

with PipeClient(pid) as p:          # \\.\pipe\winseat-<pid>, falls back to \\.\pipe\vinput-<pid>
    p.mode("bot"); p.wake()
    p.move(320, 240); p.click("left")
    p.type_text("Hi שלום")
    p.scroll(-2)
    print(p.state())
```

## Tests

```
cd clients/python
python -m unittest discover -s tests -v
```

The tests use a fake winseatd (an `http.server` in a thread, and a small script for
`Daemon.start`); no real winseatd or game is needed.
