# Winseat agent API (M4 design)

One process, `winseatd.exe`, owns everything; agents talk to it. Two front doors over the same core:

* **MCP server** (stdio only: `winseatd mcp`) — any MCP-capable agent (Claude, others) gets the
  tools below with no glue code. There is no MCP over HTTP.
* **HTTP/JSON** on `127.0.0.1:<port>` — the same calls for plain scripts and our own bots.

Never listens on other interfaces. The HTTP door requires a token in a header by default
(`--no-token` turns that off); MCP over stdio needs none.

## Per OS

One API, three backends. Tools, replies, error codes and the Python package are the same; only
how an app gets in differs.

| | Windows | Linux | macOS |
|---|---|---|---|
| backend | `hook` — `winseat_hook.dll` inside the process, driven over `\\.\pipe\winseat-<pid>` | `seat` — the app's window fills the output of its own headless sway (own seat, cursor, keyboard, focus); the owner's desktop is untouched | `cgevent` — events posted to the process (`CGEventPostToPid`); nothing injected, the real cursor and the frontmost app untouched |
| getting an app | `attach {pid \| title \| exe \| cmdline_contains \| child_of}` (inject if needed), or `launch {command, env?, cwd?, find?}` (start without focus, then attach) | `launch {command: [argv…], width?, height?, env?}` (default 1280x800) | `attach {pid \| title \| exe}`, or `launch {command: [app, args…], env?}` (`open -g -n`: new instance in the background, then attach) |
| the other one | — | `attach` → `unsupported` ("start the app with launch") | `attach {cmdline_contains \| child_of}` → `unsupported` |
| `list_windows` | visible top-level windows of the desktop | the seats' windows only | every app's normal (layer 0) windows, on and off screen |
| owner | `agent` / `human` / `auto` (`set_owner`) | always `agent` (`set_owner human\|auto` → `unsupported`); `focus_faked: true` | always `agent` (`set_owner human\|auto` → `unsupported`); `focus_faked: false` |
| screenshot | PrintWindow, no focus | `grim` of the seat's output (= the app) | ScreenCaptureKit of the window (background too), no focus, scaled to points |
| pointer | hook virtual cursor | a Wayland virtual pointer per seat (absolute pixels, real press/release) | mouse CGEvents at the window's global point (window origin + x,y), routed to that window |
| keys / text | pipe `tap`/`char` (WM_CHAR for non-ASCII) | `wtype` (keys by xkb keysym; any Unicode text via its own keymap) | keyboard CGEvents (`kVK_*` codes + flags); text as the event's Unicode string (any layout) |
| `view` | `unsupported` (the window is on the desktop) | view-only VNC (wayvnc) on 127.0.0.1 | `unsupported` (the window is on the desktop) |
| permissions | — | — | Accessibility (input) and Screen Recording (screenshots, titles) of the app winseatd runs under — `Winseat.app`; missing → `permission` |
| token / deny.txt | `%LOCALAPPDATA%\Winseat\` | `$XDG_STATE_HOME/winseat/` (default `~/.local/state/winseat/`), token file mode 0600 | same as Linux |
| `detach` | releases held keys/buttons, `mode human`, drops the pipe connection; the hook stays loaded. While another client (another winseatd) still uses the hook, mode and hook are left alone; the hook finishes the detach when its last client leaves | stops the app and its sway | releases held keys/buttons; the app keeps running |
| `detach {close: true}` | launched apps only: `WM_CLOSE` to the launched tree's windows, up to 3 s, then `TerminateProcess` on what is left of the tree | same as `detach` (the flag is accepted) | launched apps only: `terminate`, up to 3 s, then `forceTerminate` |

## Concepts
* **app** — one attached process/window (`app_id`). Attaching injects the hook DLL (M1) or,
  when injection is impossible, uses a fallback backend (Sandbox box, later hardware HID).
* **owner** — who drives the app now: `agent` or `human` (auto: a human click takes it, leaving gives it back).
* **coordinates** — client-area pixels of the app window, or `grid` 0..1000 (what vision models output);
  every call says which (`"space": "px" | "grid"`).

## Device pool
Mice and keyboards are a shared resource, like ports. Each device has an id, a kind and a holder:

* **virtual** devices — created on demand (`vmouse-1`, `vkbd-1`, …); what agents normally use.
* **physical** devices — every real mouse/keyboard seen through Raw Input (each USB/Bluetooth
  device has its own handle), so a spare real mouse or keyboard can be given to one app
  (Proto Input style) — e.g. a person plays in one window with a second mouse while an agent
  works in another, and the main mouse stays with the desktop.
* The owner's main mouse and keyboard are marked `reserved` and are never handed out.

An agent picks a free device from the list and **leases** it (with a heartbeat; a dead agent's
lease expires and the device goes back to the pool). Planned: an app receives input only from
the devices bound to it. **Today per-device input routing is a no-op**: leases and bindings are
kept and checked, but each app has exactly one virtual mouse and keyboard, and physical devices
are not offered yet.

| tool | args | returns |
|---|---|---|
| `list_devices` | `kind?` (`mouse`/`keyboard`), `free_only?` | `[{device_id, kind, source: virtual/physical, name, holder, bound_app}]` |
| `claim_device` | `device_id` \| `kind` (any free one), `agent` | `{device_id, lease_id, expires_in}` |
| `release_device` | `lease_id` | ok |
| `bind_device` | `lease_id, app_id` | ok — this device now drives that app |
| `heartbeat` | `lease_id` | ok (renews the lease) |

Input calls below take an optional `device_id`. It is only checked (it must be bound to that
app, else an error); it does not change where the input goes (see above).

## Tools / endpoints

| tool | args | returns |
|---|---|---|
| `list_windows` | `filter?`, `exe?` | `[{hwnd, pid, title, exe, bits, size}]` |
| `attach` | exactly one of `pid` \| `title` \| `exe` \| `cmdline_contains` \| `child_of` (more → `bad_request`), `backend?` (`hook` default, `sandbox`) | `{app_id, backend, size}` (Windows); plus `warning` (text) when the hook already has another client (another winseatd drives the same app) |
| `launch` | `command` (argv array), `env?`; Linux: `width?`, `height?`; Windows: `cwd?`, `find?: {cmdline_contains?, timeout_ms?}` | Linux: `{app_id, backend:"seat", pid, sway_pid, wayland_display, display, size, window}`; Windows: the `attach` reply + `launched_pid`, `focus_returned` |
| `view` | `app_id`, `enable?` | `{port, url, viewing}` — view-only VNC on 127.0.0.1 (Linux) |
| `detach` | `app_id`, `close?` (default false) | ok; with `close: true` also `{closed, killed}` (see [Closing a launched app](#closing-a-launched-app)) |
| `screenshot` | `app_id`, `max_side?`, `format?` (`png`; `jpeg` → `unsupported`), `grid?` (→ `unsupported`) | image of the window **without focusing it** (Windows: PrintWindow; Linux: grim; macOS: ScreenCaptureKit) + `{width,height,scale}` |
| `move` | `app_id, x, y, space` | ok |
| `click` | `app_id, x, y, button?, double?, hold_ms?, space` | ok |
| `drag` | `app_id, x1, y1, x2, y2, button?, space` | ok |
| `scroll` | `app_id, x, y, amount, space` | ok |
| `key` | `app_id, keys` (`"i"`, `"ctrl+s"`, `"shift"` …), `hold_ms?` | ok |
| `key_down` / `key_up` | `app_id, key` | ok |
| `type_text` | `app_id, text` | ok (Unicode, Hebrew/Russian included, via WM_CHAR) |
| `set_owner` | `app_id, owner` (`agent`/`human`/`auto`) | ok |
| `state` | `app_id` | `{owner, cursor, buttons, focus_faked, alive, backend}` |
| `wait_idle` | `app_id, timeout_ms?, quiet_ms?` | ok when the window stopped changing (for animations) and the agent owns the app |
| `status` | — | every app with owner and counters, the device pool, the daemon (see [status](#status)) |

Every input call returns after the app had time to see it (one frame, ~50 ms) and reports
`refused` if the human currently owns the app — agents never fight the person.

* **Several winseatd on one app (Windows).** Each keeps its own pipe connection to the hook.
  `detach` (or exit) of one leaves the mode and the hook alone while another is still connected.
  A deferred `detach` is completed by the hook when its last client leaves, unless a remaining
  one attaches again or sets the owner to `agent` / `auto` first (hook `attach`, `mode
  bot|auto`). When the last client is gone for any reason (exit, crash, kill), the hook goes back
  to human mode and releases the keys and buttons it still holds.

* **One call at a time per app.** Input calls on the same `app_id` are serialized: a second
  call waits until the first has finished, so the keys of two `type_text` calls never
  interleave. Calls on different apps run in parallel.
* **Human takes over mid-call.** Where the human can own an app (Windows hook), the owner is
  checked again between the steps of a long call — before every piece of `type_text`, before
  each step of `drag`, before each key of a `key` combo, before the second click of a double
  click. When the human took over, the call stops with `refused` (extra fields tell how far it
  got, e.g. `typed`, `steps_done`); held buttons and modifiers are released. `force: true`
  skips these checks.
* **Limits per call.** `type_text`: at most 2000 characters and at most 60 s of key holds +
  pauses (Windows: `hold_ms` per typed key + `delay_ms` between characters; Linux/macOS: only
  `delay_ms`); a double `click` at most 60 s of holds. Longer → `bad_request` (split the call or
  lower `hold_ms`/`delay_ms`).

### status

An overview for people and panels (`winseatd status`, `python -m winseat.panel`). No arguments.

```json
{"ok": true,
 "apps": [{"app_id": "app-4321", "pid": 4321, "exe": "retro3.exe", "title": "Retro III", "bits": 32,
           "backend": "hook", "owner": "auto", "owner_now": "human", "actions_per_s": 4.2, "queue": 0,
           "clicks": 128, "clicks_delivered": 128, "game_cursor": [320, 240], "busy": false}],
 "devices": {"mice": 1, "keyboards": 1},
 "daemon": {"port": 47800, "pid": 5120, "version": "0.2.1"}}
```

| field | meaning |
|---|---|
| `exe`, `title`, `bits` | executable file name, main window title (as-is, never reordered), 32/64; `null` when not known (Linux and macOS report none of them yet) |
| `owner` | the configured owner, named as `set_owner` takes it: `agent` (hook mode `bot`), `auto` or `human`. Linux and macOS: always `agent` |
| `owner_now` | who has the app right now: `agent` or `human`. In `auto` it is `human` while the person has the window (the same rule that makes input calls `refused`) |
| `actions_per_s` | input calls (`move`, `click`, `drag`, `scroll`, `key`, `tap`, `key_down`, `key_up`, `type_text`) started in the last 5 s, per second, one decimal |
| `queue` | input calls waiting for this app's call lock (calls in flight minus the one running) |
| `clicks`, `clicks_delivered` | `click` presses sent (a double click counts 2), and those the hook answered `ok delivered` (a DirectInput game read the press and the release). Elsewhere `clicks_delivered` stays 0 |
| `game_cursor` | `[x, y]` from the hook's `gcursor` (the game's own cursor, game pixels); `null` when the hook does not know it yet, or is older and answers `err unknown command` |
| `busy` | the app's pipe was in the middle of a command (say a click with a long hold), so `owner`, `owner_now` and `game_cursor` are the last values seen instead of fresh ones; `status` never waits behind an input call |
| `error` | only when the app could not be asked (it exited, the pipe broke): `owner`, `owner_now` and `game_cursor` are then `null` |
| `devices` | how many virtual mice and keyboards the pool has |
| `daemon` | `port` of the HTTP door (`null` under `winseatd mcp`), `pid`, `version` |

The counters live in winseatd (per app, reset on `detach`), not in the hook. Cost per call: one
`state` and one `gcursor` round trip per Windows app; nothing for Linux and macOS apps.

### Closing a launched app

`detach {app_id, close: true}` also ends the app, but **only an app winseatd itself started with
`launch`**. For an app that was only attached the call fails with `bad_request` "close only works
for apps started with launch", and nothing is released or forgotten. Without `close` (or with
`close: false`) `detach` behaves as before.

At `launch` winseatd records the started pid, the pids alive just before the spawn, and the
processes of the launched tree seen while waiting for the window (the attached one included),
each with its creation time. A process may be ended only if:

* it is the launched pid with its recorded creation time, or a recorded process with its
  recorded creation time, or a process created at or after the launched one;
* it did not exist before the launch (its pid is not in the snapshot) — never, whatever its time;
* its creation time can be read (otherwise it is left alone).

| | what `close: true` does | reply adds |
|---|---|---|
| Windows | after the normal detach: `WM_CLOSE` posted to every visible top-level window of the launched tree (the recorded processes that are still the same process, and their descendants created no earlier than their parent), up to 3 s for it to exit, then `TerminateProcess` on what is left of the tree (children started meanwhile included). Each process is checked once more by creation time on the very handle that terminates it, so a reused pid is never ended | `closed` (nothing of the tree left running), `killed` (processes terminated after the 3 s), `left` (only when some could not be terminated) |
| Linux | `detach` already stops the app and its seat; the flag is accepted | `closed: true` |
| macOS | after the normal detach: `NSRunningApplication terminate` for the launched pid, up to 3 s, then `forceTerminate` (SIGTERM / SIGKILL when the process has no `NSRunningApplication`); only while the pid still has the start time and executable recorded at launch | `closed`, `killed` (1 when it had to be forced) |

### HTTP door

* `POST /v1/<tool>` with a JSON object body (`Content-Type: application/json`) → the tool's reply.
* `GET /v1/tools` → `{ok, tools, error_codes}`: every tool with its JSON schema, and every error code.
* `GET /v1/health` → `{ok: true, name: "winseatd", version}`. Needs the token like everything
  else (no token → `unauthorized`), so it also checks that the token is right.
* One request per connection (`Connection: close`); bodies by `Content-Length` only (chunked →
  411), at most 1 MiB (413); request head at most 16 KiB (431).
* The token is checked as soon as the headers are in, **before** the body is read. Each socket
  has a 10 s read timeout (the head, then the body, each have 10 s in total → 408) and a 10 s
  write timeout, so a slow or silent client cannot hold one of the 8 workers.

## Starting winseatd

```
winseatd [serve] [--port 47800|0] [--token T | --token-file PATH | --no-token] [--ready-file PATH] [--dll PATH]
winseatd mcp [--dll PATH]
winseatd status [--json] | watch [--interval-ms 1000] | owner <app_id|pid|title> <agent|auto|you>
```

The last line are clients of a winseatd that already runs (see README, "Command line"); they
find it on their own, or take `--port` / `--token-file` / `--token` / `--no-token`.

| flag | meaning |
|---|---|
| `--port N` | HTTP port on 127.0.0.1 (default 47800). `--port 0` = any free port; read it from the ready line. |
| *(no token flag)* | **Token required by default**: winseatd generates 32 random bytes (BCryptGenRandom), writes them as 64 lowercase hex characters to `%LOCALAPPDATA%\Winseat\token-<port>.txt` (directory created) and names the file in the ready line. Send the token in `X-Winseat-Token`. |
| `--token T` | Use this token (not written anywhere). |
| `--token-file PATH` | Read the token from PATH (first non-empty line, trimmed); if PATH is missing or empty, generate one and write it there. A persistent token file is for single-user machines: while winseatd is stopped, another local user could listen on its port and receive the token from clients; the default per-run token avoids this. |
| `--no-token` | Old behaviour, no token; a warning is logged. Any local process can then drive the attached apps. |
| `--ready-file PATH` | When ready, also write `{"port":…, "pid":…, "bits":32\|64, "token_file":"…"}` (`token_file` only when a token file is used) to PATH atomically (temp file + rename). |
| `--dll PATH` | Hook DLL to inject (default `winseat_hook.dll` next to winseatd.exe). |
| `--helper PATH` | `winseat.exe` of the other bitness, used to inject into 32-bit apps from a 64-bit winseatd (or the reverse). Default: `x86` / `x64` next to winseatd.exe, or the sibling cargo target folder. |
| `--parent-pid PID` | Exit as soon as process PID exits (the app that started winseatd crashed or quit without stopping it). |

**Ready line.** After the listener is bound (and the token/ready files are written), exactly one
line goes to **stdout** and is flushed; every human message and log goes to stderr:

```
winseatd ready http://127.0.0.1:51234 pid=4242 bits=32 token_file=C:\Users\Jo Doe\AppData\Local\Winseat\token-51234.txt
```

`token_file=` appears only when a token file is used and is always the last field: the path runs
to the end of the line (it may contain spaces). A launcher starts `winseatd --port 0`, reads one
line, and is done.

On Linux the default token file is `$XDG_STATE_HOME/winseat/token-<port>.txt` (default
`~/.local/state/winseat/`), written with mode 0600, and the RNG is `/dev/urandom`.

**Busy port.** On Linux winseatd binds with `std::net::TcpListener` (std sets `SO_REUSEADDR`,
which on Linux does not allow a second listener on a live port; `SO_REUSEPORT` is never set), so a
busy port fails the same way. On Windows winseatd creates the listening socket itself with `SO_EXCLUSIVEADDRUSE` and never
sets `SO_REUSEADDR`, so nobody can share or hijack the port. If the port is taken, winseatd prints
`winseatd: error: cannot listen on 127.0.0.1:<port>: the port is already in use …` on stderr and
exits with code 1 (no ready line). (A plain `std::net::TcpListener::bind` on Windows sets
neither option, so it would fail on a busy port too but leave the port shareable; winseatd
therefore creates the socket itself and serves on it.)

The MCP door (`winseatd mcp`) talks over stdin/stdout of the launching process and needs no token;
it prints no ready line (stdout is the protocol).

## Error codes

Every failure is `{"ok":false, "code":"<code>", "error":"<human text>"}` (sometimes with extra
fields, e.g. `owner`). Branch on `code`, never on `error`. MCP tool failures are `isError: true`
results whose text content is the same JSON object. `GET /v1/tools` also lists `error_codes`.

| code | HTTP | when |
|---|---|---|
| `bad_request` | 400 (405 wrong method, 408 client too slow, 411 chunked body, 413 body too big, 431 head too big) | bad/missing arguments, bad JSON, a call over the per-call limits (2000 characters, 60 s), the hook rejected a command, several processes match `title`/`exe`/`cmdline_contains`/`child_of` (or the `launch` search) after the tie-break |
| `unknown_tool` | 404 | no such tool / endpoint |
| `unauthorized` | 401 | missing or wrong `X-Winseat-Token` |
| `forbidden_origin` | 403 | browser-looking request: `Origin` header, foreign `Host`, POST without `Content-Type: application/json` |
| `not_found` | 404 | unknown `app_id`, no process/window for `pid`/`title`/`exe`/`cmdline_contains`/`child_of`, process cannot be opened, `launch` exe not found (Windows) |
| `no_window` | 404 | the app has no visible window, or it disappeared |
| `bitness_mismatch` | 400 | the target has the other bitness and no other-bitness `winseat.exe` helper was found (see `--helper`) |
| `inject_failed` | 500 | DLL missing/wrong, injection failed, the hook's pipe never appeared |
| `pipe_failed` | 500 | talking to the hook's pipe failed (app exited, pipe busy too long, …) |
| `denied` | 422 | deny-list (see Safety): anti-cheat, credential/UAC UI, elevated process, `deny.txt`, winseatd itself; `launch` of an exe that requires elevation (Windows) |
| `refused` | 409 | the human owns the app; nothing was sent — or the human took it over during a long call and the rest was not sent (extra progress fields such as `typed`, `steps_done`, `keys_down`, `clicks`). Extra fields `owner`, `mode`. Pass `force: true` to override |
| `timeout` | 409 | `wait_idle` ran out of time (extra fields `owner`, `waited_ms`, `still_ms`); Windows `launch` found no window within `find.timeout_ms` (extra field `launched_pid`) |
| `unsupported` | 501 | recognised but not implemented: `backend: sandbox`, `format: jpeg`, `grid`, minimized window for screenshots; `view` on Windows and macOS; `attach`, `set_owner human\|auto`, unnamed `vk:`/`dik:` keys and missing sway/grim/wtype/wayvnc on Linux; `set_owner human\|auto`, unnamed keys, `attach {cmdline_contains \| child_of}`, `backend: hook` on macOS |
| `permission` | 403 | macOS: the Accessibility (input tools) or Screen Recording (`screenshot`, `wait_idle`) permission is missing for the app winseatd runs under; the message says to run winseatd through `Winseat.app` |
| `internal` | 500 | anything else on our side (capture/PNG failures, malformed hook reply) |

## Status: implemented in winseatd v0.1.0 (M4 step 1)

Both doors exist: HTTP/JSON (`winseatd [serve] --port 47800`, `POST /v1/<tool>`, token required
by default) and MCP over **stdio** only (`winseatd mcp`; there is no MCP over HTTP). Errors:
see [Error codes](#error-codes); MCP protocol errors (unknown method/tool, bad JSON-RPC) stay
JSON-RPC errors.

Log lines (stderr, one per event): `winseatd: attach app-<pid> exe=<name> title=⁨<title>⁩
backend=hook injected=<bool>[ already_attached=true]`, `winseatd: detach app-<pid>[ close=true]`,
`winseatd: close app-<pid>: wm_close=<n> killed=<n> left=<n>`,
`winseatd: denied pid=<pid> exe=<name> reason=<text>`, `winseatd: refused <tool> app-<pid>
owner=human mode=<mode>`. Titles are wrapped in U+2068 FIRST STRONG ISOLATE … U+2069 POP
DIRECTIONAL ISOLATE so a Hebrew title cannot reorder the rest of the line; they are never
reversed (control characters become spaces).

| tool | status |
|---|---|
| `list_windows` | done — `{windows:[{hwnd, pid, title, exe, exe_path, bits, size, app_id}]}`; titles are UTF-16 → UTF-8 as-is (Hebrew/RTL never reordered). `exe` filter: file name (`notepad.exe`, `notepad`) or full path, case-insensitive |
| `attach` | done for `backend: hook` — by `pid`, `title` (substring, one process) or `exe` (file name or full path, case-insensitive; the one process with a visible window running it — several → `bad_request` listing the pids; the app window is the largest visible one unless the hook reports its own). Deny-list checked first, always. Injects only if `\\.\pipe\winseat-<pid>` is missing (other bitness: via the helper `winseat.exe inject`, see `--helper`), then keeps one pipe connection; `app_id = "app-<pid>"`. `sandbox`: not implemented. By identity (see below): `cmdline_contains`, `child_of` |
| `launch` | done — see [Windows launch](#windows-launch-and-attach-by-identity) |
| `detach` | done — releases what the agent holds (keys pressed with `key_down`, buttons down per `state`), sets `mode human`, then drops winseatd's connection and device bindings; the hook stays loaded (other clients may use it). While another client (a second winseatd) is connected to the hook, only winseatd's own keys are released and the mode is left to that client; when the last client goes away without detaching (winseatd killed or crashed), the hook releases what it holds and switches to `mode human` on its own. The same release runs for every app when winseatd exits (normal exit, `--parent-pid`, Ctrl+C / console close). `close: true` also ends a launched app, see [Closing a launched app](#closing-a-launched-app) |
| process identity | `attach` records the process creation time (`GetProcessTimes`); every pipe command and every screenshot checks it first; a mismatch (the app exited, its pid reused) → `not_found` "the app exited". Attaching the same pid again replaces such an entry. The pipe is opened only if `GetNamedPipeServerProcessId` is the app's pid ("pipe is not served by pid N" otherwise); the hook creates it for the current user and SYSTEM only, local clients only, and does not serve a name another process already owns |
| `list_apps` | done (extra) |
| `status` | done — see [status](#status). Windows: the pipe is only used when it is free (`try_lock`); otherwise the last owner seen (every `state` round trip updates it) with `busy: true` |
| `screenshot` | done — `PrintWindow(PW_RENDERFULLCONTENT)` of the window, client area cut out; never focuses. PNG only (`jpeg` → error), `max_side` downscale, returns `{width,height,scale,client_width,client_height}`; HTTP adds `mime_type` + `data` (base64), MCP returns `image` content. `grid` overlay: not yet. Minimized windows → error |
| `move` / `click` / `drag` | done — `space: px` (default) or `grid` (0..1000 of the client area, converted in winseatd). `click`: `x,y` optional, `button`, `double`, `hold_ms`. A move is followed by a 50 ms settle before pressing |
| `scroll` | done — `app_id, x?, y?, space, amount, horizontal?`: moves to `x,y` (both or neither; 50 ms settle), then one pipe `wheel amount*120` (`h` when horizontal). `amount` = notches, non-zero, -100..100; positive = up/away (horizontal: right). Delivered as `WM_MOUSEWHEEL`/`WM_MOUSEHWHEEL`, Raw Input `RI_MOUSE_(H)WHEEL`, DirectInput `lZ` + `DIMOFS_Z` (vertical only). Returns `{amount, delta, horizontal, x, y}` |
| `key` | done — combos `ctrl+s` = key_down modifiers, tap, key_up (modifiers always released) |
| `tap`, `key_down` / `key_up` | done (direct pipe commands) |
| `type_text` | done — `app_id, text` (≤ 2000 chars), `hold_ms?`, `delay_ms?` (pause between characters, ≤ 1000); the whole call ≤ 60 s of holds + pauses (else `bad_request`). Sent one character at a time (non-ASCII runs stay together), the owner checked before each, see "Human takes over mid-call". Logical order, never reordered. ASCII a US layout types (letters, digits, punctuation, space; `\n` → Enter, `\t` → Tab, `\r` skipped) goes as key taps, Shift held for shifted characters; every other character (Hebrew, Russian, emoji, …) goes as pipe `char U+XXXX` → `WM_CHAR` (surrogate pairs outside the BMP). Returns `{typed, keys, chars}`. U+0000 is refused |
| `set_owner` | done — `agent`→`mode bot`, `human`, `auto` |
| `state` | done — `{mode, owner, cursor, buttons, focus_faked, alive, backend, hwnd, size}` |
| `wait_idle` | done — `app_id, timeout_ms?` (default 10000, max 60000), `quiet_ms?` (default 500, max 60000). Every 100 ms: `state` (owner) + PrintWindow of the client area downscaled to 64 px, FNV-1a over the pixels with the 3 low bits dropped. Ok `{owner:"agent", waited_ms, quiet_ms, changes}` once the fingerprint stayed the same for `quiet_ms` and the agent owns the app; else `timeout` with `owner`. Limits: a blinking caret, video or an animated background can keep it busy until the timeout; changes smaller than one thumbnail pixel's worth may go unseen; minimized windows fail (`unsupported`); it blocks one HTTP worker (of 8) for up to 60 s |
| `list_devices` / `claim_device` / `release_device` / `bind_device` / `heartbeat` | done for **virtual** devices (`vmouse-N`, `vkbd-N`; one of each pre-created, more on demand); leases expire 30 s after the last claim/heartbeat/bind. Physical devices: not implemented (claiming one → error) |
| `device_id` on input calls | checked only (must be bound to that app); **routing is a no-op** — each app has one virtual mouse + keyboard (the hook's) |
| `refused` when the human owns the app | done — before `move`, `click`, `drag`, `scroll`, `key`, `tap`, `key_down`, `type_text` winseatd asks the hook for `state`; if the owner is the human (mode `human`, or mode `auto` after the person took the window) the call fails with `refused` and nothing is sent, unless the call has `"force": true`. Long calls check again between steps (`type_text` per character, `drag` per step, `key` per key, double click) and stop with `refused` when the human took over. `key_up` is never refused (held keys must always be releasable). Auto mode before the hook has found the game window is not the human's. Costs one extra pipe round trip per check |

Not yet: allow-list (`winseat.toml`), per-app key deny list, per-app call log (planned).

### Windows launch and attach by identity

**`attach {cmdline_contains}`** — among processes with a visible top-level window, those whose
command line contains the text (case-insensitive; read with `NtQueryInformationProcess`,
`ProcessCommandLineInformation`; a process whose command line cannot be read does not match).
**`attach {child_of: pid}`** — any descendant of `pid` with a visible window (Toolhelp parent
links; a child whose own parent already exited breaks the chain, unless the pair was seen
earlier, as during `launch`). `attach` takes exactly one of `pid`, `title`, `exe`,
`cmdline_contains`, `child_of`; more than one → `bad_request`. Tie-break when several processes
match: the ones **without** ` --type=` in the command line (a Chromium browser process, not its
renderer/GPU children), then the largest window; still tied → `bad_request` listing the pids.
Windows' pid reuse means a very old process whose parent pid was later reused can look like a
child; `launch` excludes pids that existed before the spawn.

**`launch {command: [exe, args…], env?: {k: v}, cwd?, find?: {cmdline_contains?, timeout_ms?}, early?}`**:

1. `width`/`height` → `bad_request` (Linux only). Name deny-list on the exe (`.exe` added when
   missing) → `denied`; the process finally attached gets the full attach deny check too.
2. `LockSetForegroundWindow(LSFW_LOCK)` (best effort: it only works while winseatd may set the
   foreground itself; a failure is logged), then `CreateProcessW` with `STARTF_USESHOWWINDOW` +
   `SW_SHOWNOACTIVATE`, `CREATE_NO_WINDOW` (no console window), no shell. The command line is
   built with the MSVC quoting rules. `env` is merged into winseatd's environment (names
   case-insensitive); `cwd` must be an existing directory. Exe not found → `not_found`.
3. Every 200 ms, up to `find.timeout_ms` (default 15000, max 60000): a visible top-level window
   of the spawned pid, of any descendant (parent links are remembered across polls, so a
   grandchild still counts after its parent exits), or — with `find.cmdline_contains` — of any
   process started after the spawn whose command line contains it (for apps such as Edge that
   hand over to another process tree and exit; processes that already ran before the spawn
   never match). Same tie-break as above; several → `bad_request`, none in time →
   `timeout`; both carry `launched_pid`.
4. Inject and attach exactly like `attach` (other-bitness helper included). The foreground lock
   is released (`LSFW_UNLOCK`) on every path, success or error.
5. Give the foreground back. The lock does not cover everything: a process started by the
   foreground process may activate its first window before the hook is in (seen once with
   Edge). The foreground window is recorded before the lock is taken. After the attach and a
   2 s settle the lock is released; if the foreground window then belongs to the attached
   process, the spawned pid or a process started by it, winseatd sends the hook
   `focus_to <recorded hwnd>`: the hook, if its process owns the real foreground, activates the
   recorded window with the original `SetForegroundWindow` (never one of its own windows). The
   same check runs once more 1 s later (some apps activate late). An older hook answers
   `err unknown command`, which is ignored. Focus is not touched otherwise.
6. Reply: the `attach` reply plus `launched_pid` and `focus_returned` (true when the foreground
   was given back in either check). One `launch` runs at a time. On an error after the spawn
   the started process keeps running (the error names `launched_pid`).

**`early: true`** — for old DirectInput games that set up input in their first instructions
(many late-1990s games). With the default launch they configure DirectInput before the hook is in:
a foreground-only device then fails to acquire without the foreground ("Failure initializing
input devices"), or a background one reads the owner's real mouse. With `early`:

1. `CreateProcessW` also gets `CREATE_SUSPENDED`, and `WINSEAT_EARLY=1` is added to the app's
   environment.
2. Before the app's first instruction the hook is injected (same bitness directly, the other
   through `winseat.exe inject --pid <pid> --early`). No module is loaded yet, so the deny check
   here covers the exe name, elevation and the files that ship with the exe (its folder and one
   level below, against the anti-cheat list). The full check runs again on attach; if it denies,
   winseatd ends the app it started (the hook is already inside).
3. The hook sees `WINSEAT_EARLY`, loads `dinput.dll` and `dinput8.dll` itself and hooks them, then
   opens its pipe. winseatd waits for the pipe (all hooks in), then resumes the app — always,
   also when injection failed (then the error names `launched_pid`).
4. The app's `SetCooperativeLevel` is forced to background + non-exclusive, so it acquires its
   devices without the foreground, and in agent mode it reads only the virtual mouse and
   keyboard. Steps 3–6 above follow as usual (the attach finds the pipe and does not inject
   again).

Limits: process start-up (static imports, TLS callbacks) runs on the injecting thread, so old
copy protection that rejects threads started before the entry point may quit after the resume.
If winseatd dies between the start and the resume, the app stays frozen (end it in Task
Manager).

**Chromium / Edge.** Always pass a throwaway profile, so the launch cannot hand over to the
owner's running browser, and use that profile dir as `find.cmdline_contains`. Flags that keep a
background (occluded, never focused) window rendering:

```json
{"command": ["C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "--user-data-dir=C:\\Temp\\winseat-edge-1", "--inprivate", "--disable-sync",
  "--no-first-run", "--no-default-browser-check",
  "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding",
  "--disable-background-timer-throttling",
  "--disable-features=CalculateNativeWinOcclusion,msImplicitSignin,msEdgeAutoSignIn",
  "https://example.com"],
 "find": {"cmdline_contains": "C:\\Temp\\winseat-edge-1"}}
```

**Edge signs new profiles in.** A new Edge profile signs itself in to the Windows Microsoft
account and starts syncing (extensions and their welcome tabs). To keep a throwaway profile
signed out, write `<profile>\Default\Preferences` before the launch with
`{"signin": {"allowed": false, "allowed_on_next_startup": false}, "sync": {"requested": false}}`
and keep `--inprivate`, `--disable-sync` and the two `ms…` features above; delete the profile
afterwards. The same flags work for Chrome (`C:\Program Files\Google\Chrome\Application\chrome.exe`)
without the Edge-only ones (`--inprivate`, the `ms…` features). On a
Linux seat add `--ozone-platform=wayland --password-store=basic` (a seat has its own D-Bus session, so without the second flag Chrome asks for the keyring password inside the seat).

**Firefox.** Use a throwaway profile folder with `-no-remote -profile <dir>` (Linux: also
`env: {"MOZ_ENABLE_WAYLAND": "1"}`) and put a `user.js` in it, so first-run screens do not cover
the page:

```js
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.preonboarding.enabled", false);
user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.translations.automaticallyPopup", false);
user_pref("widget.windows.window_occlusion_tracking.enabled", false);  // Windows
```

Tested with Edge, Chrome and Firefox on Windows and Linux: YouTube search in English, Russian and
Hebrew, video, scroll, tabs, screenshots, and the owner's foreground never taken.

### Linux seat backend (`backend: "seat"`)

| tool | status |
|---|---|
| `launch` | (`cwd`/`find` are Windows-only → `bad_request`.) `command` = argv array (no shell: it goes to execve as is; Hebrew/Russian arguments pass unchanged), `width`/`height` 64..8192 (default 1280x800), `env` = object of strings (`WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, `DISPLAY`, `XDG_RUNTIME_DIR`, `SWAYSOCK`, `I3SOCK`, `XAUTHORITY`, `DBUS_SESSION_BUS_ADDRESS` are refused: the app must stay on its seat). Deny-list on `argv[0]`'s basename first. Then: a temp dir (0700) with a sway config (`output HEADLESS-1 resolution WxH`, `default_border none`, `seat * hide_cursor 0`, `xwayland enable`; the single tiled window fills the output, no forced fullscreen); `sway -c` with `WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman`, `WAYLAND_DISPLAY`/`DISPLAY` removed. The IPC socket is `sway-ipc.<uid>.<sway pid>.sock`; once it answers, winseatd asks **that** sway for its `WAYLAND_DISPLAY` and (only when `Xwayland` is installed) `DISPLAY`: over the IPC socket it execs a fixed `echo "$WAYLAND_DISPLAY"` / `echo "$DISPLAY"` into the temp dir. Nothing is guessed from `$XDG_RUNTIME_DIR`, so launches run in parallel. **The app** is winseatd's own child, started with its own D-Bus session (`dbus-run-session -- <command>` when `dbus-run-session` is installed; `DBUS_SESSION_BUS_ADDRESS` is always removed) and a private `XDG_RUNTIME_DIR` (`xdg-runtime`, 0700, inside the seat's temp dir, removed with it); `WAYLAND_DISPLAY` is the absolute path of the seat's socket (sway itself keeps the real runtime dir for its sockets), `DISPLAY` that of the seat's Xwayland. So the app finds none of the user's session sockets (D-Bus, an already running browser), and Chrome/Firefox cannot hand the launch over to the user's own browser. With the wrapper, `pid` and `app_id` are those of `dbus-run-session` (the app is its child, in the same process group); the reply says `dbus_session: true\|false`. Waits up to 10 s for a window in `swaymsg -t get_tree` (an app that exits non-zero without one → `no_window`; still none after 10 s → ok with `window: null`). `app_id = "app-<app pid>"`. Missing tools → `unsupported` naming the apt packages |
| `attach` | `unsupported`: "start the app with launch" |
| `list_windows` | the seats' views: `{pid, title, exe, exe_path, size, app_id, wayland_display, wayland_app_id, shell, focused}` (`hwnd`, `bits` null). `filter`/`exe` as on Windows |
| `screenshot` / `wait_idle` | `grim -t png -` on the seat (whole output = the app), decoded and scaled with the same code as Windows; same reply shape |
| `move` / `click` / `drag` / `scroll` | one persistent `zwlr_virtual_pointer_v1` per seat (a tiny std-only Wayland client in winseatd, created before the app starts so the seat always has a pointer): `motion_absolute` with the output size as extent = exact pixels (clamped to the output), real button press/release (`hold_ms`, drag), wheel = `axis_source wheel` + `axis_discrete` (15 units per notch; our positive = up is sent as Wayland negative) |
| `key` / `tap` | one `wtype` run: modifiers `-M ctrl -P Control_L …`, last key `-P <keysym> -s <hold_ms> -p <keysym>`, modifiers released in reverse. Names map to xkb keysyms (`enter`→`Return`, `pageup`→`Prior`, `num7`→`KP_7`, …); `vk:`/`dik:` codes without a name → `unsupported` |
| `key_down` / `key_up` | `key_down` keeps a `wtype -P <keysym> -s 3600000` running (its own virtual keyboard holds the key, at most 1 h); `key_up` kills it (wlroots releases a destroyed keyboard's keys) and sends an explicit release. A modifier held this way is seen by apps reading key state; text typed by later calls comes from another virtual keyboard, so use `key "ctrl+s"` for combos |
| `type_text` | runs of text → `wtype [-d delay_ms] -- <text>` (any Unicode: wtype builds a keymap for it; logical order, never reordered), `\n` → Return, `\t` → Tab, `\r` dropped. `hold_ms` does not apply. Same `{typed, keys, chars}` reply |
| `set_owner` | `agent` ok; `human`/`auto` → `unsupported` |
| `state` | `owner: "agent"`, `mode: "seat"`, `focus_faked: true`, `alive` = sway alive and (app alive or a window exists), last cursor position (null before the first move), held buttons, `size`, `wayland_display`, `display`, `sway_pid`, `windows` |
| `view` | `wayvnc --disable-input 127.0.0.1 <free port>` on the seat → `{port, url: "vnc://127.0.0.1:<port>", viewing, input:false}`; again → same port; `enable:false` stops it. Any local user can connect to that port while it runs (view only) |
| `detach` | SIGTERM to the app's and sway's process groups (only while the group leader is still unreaped, so a reused pid is never signalled), SIGKILL after 1–2 s, temp dir removed |
| exit | SIGTERM/SIGINT/SIGHUP and `--parent-pid` stop every seat first; the children also get `PR_SET_PDEATHSIG` (SIGTERM) so a SIGKILLed winseatd does not leave seats behind |

`--dll` and `--helper` are ignored on Linux. Startup prints a warning naming the apt packages
when `sway`, `swaymsg`, `grim` or `wtype` is missing (and the optional `Xwayland`, `wayvnc`,
`dbus-run-session`).

### macOS backend (`backend: "cgevent"`)

| tool | status |
|---|---|
| permissions | Accessibility for every input tool (`AXIsProcessTrusted`), Screen Recording for `screenshot`/`wait_idle` (`CGPreflightScreenCaptureAccess`); checked on every call, missing → `permission` (403). Startup warns on stderr. macOS grants both to an app bundle, and a child process is covered by its parent app's grant: `packaging/macos/build.sh` builds `Winseat.app` (bundle id `dev.winseat.Winseat`, `LSUIElement`), which asks for both, writes `~/.winseat-status` and, for `open -a Winseat --args serve …`, runs winseatd with those arguments as its child (signals passed on, exits with the child). The launcher runs nothing but the winseatd sealed in its own signed bundle (hardened runtime); a first argument that looks like a path is refused; it refuses to start with `DYLD_*`/`LD_*` set and drops them from the child's environment. Each new ad-hoc build resets both grants (open Winseat once and grant again) until the app is signed with a Developer ID |
| process identity | `attach`/`launch` record the process start time (`proc_pidinfo` `PROC_PIDTBSDINFO`: `pbi_start_tvsec`/`pbi_start_tvusec`) and executable path (`proc_pidpath`). Every input event and every screenshot checks them first; a mismatch (the app exited, its pid reused) marks the app dead and answers `not_found` ("the app exited") from then on — attach or launch again (attaching the same pid replaces the dead entry). Whenever a new window has to be picked, the deny-list check runs again |
| `list_windows` | `CGWindowListCopyWindowInfo` (all windows, desktop elements excluded), layer 0 and at least 1x1 only, winseatd's own excluded: `{hwnd: null, window_id, pid, title, app_name, exe, exe_path, bits: 64, size, position, on_screen, app_id}`. Titles are empty without Screen Recording. `filter` = substring of title, exe or app name; `exe` as in `attach` |
| `attach` | `pid`, `title` (substring, one process) or `exe` (app name = window owner, bundle name with or without `.app`, executable name, or full bundle/executable path; case-insensitive; one process). `backend` absent or `cgevent`; `hook`/`sandbox`, `cmdline_contains`, `child_of` → `unsupported`. Deny-list first (below). The app's window = the largest visible layer-0 window (else the largest); none → `no_window`. Reply `{app_id, pid, backend, window_id, title, app_name, exe_path, size, on_screen, already_attached, permissions}` |
| `launch` | `command: [app, args…]`, `env?` (`width`/`height`/`cwd`/`find` → `bad_request`). Deny-list on the name/path first. `open -g -n -a <app> [--env K=V…] [--args …]` (LaunchServices, not activated, always a new instance), then up to 15 s every 200 ms: a window of a process that did not exist before `open` and matches the app (as `attach exe`); none → `timeout`. Then attach; reply + `launched_pid`. `open` failing to find the app → `not_found`. One `launch` at a time |
| `screenshot` / `wait_idle` | ScreenCaptureKit (macOS 14+; older → `unsupported`): `SCShareableContent` (off-screen windows included) → the `SCWindow` with the app's window id (not offered → the app's largest window, after the identity and deny checks; input then follows that window) → `SCContentFilter(desktopIndependentWindow:)` → `SCStreamConfiguration` (window size × `pointPixelScale`, no cursor, shadow ignored) → `SCScreenshotManager captureImage` → CGImage → RGB. Works for background (not frontmost) windows; nothing is raised or focused. Each completion handler is awaited up to 5 s (→ `timeout`); declined permission → `permission`. Then scaled from Retina pixels to the window size in points, so screenshot pixels = input coordinates |
| `move` / `click` / `drag` / `scroll` | mouse CGEvents (no event source; flags = keys held with `key_down`) at window origin + x,y (points; the whole window incl. title bar is the "client area"), posted with `CGEventPostToPid`, with the window id in the "window under pointer" fields so a background window gets them. Moves while a button is held are drag events; the click count goes up for presses of the same button within 500 ms and 4 points (double click). Wheel: line units, one line per notch (horizontal sign flipped to CoreGraphics' left-positive). The real cursor is never moved (no `CGWarpMouseCursorPosition`, nothing posted to the HID tap) |
| `key` / `tap` / `key_down` / `key_up` | keyboard CGEvents with `kVK_*` codes (ANSI positions; Insert → Help, PrintScreen/ScrollLock/Pause → F13/F14/F15, NumLock → keypad Clear); modifiers (shift, ctrl, alt/`option`, lwin/`cmd`/`command` = Command) are sent as flags-changed events and kept in the flags of every later event until released. Unnamed `vk:`/`dik:` codes → `unsupported` |
| `type_text` | per character a key down/up pair 8 ms apart whose Unicode string is the character (so the keyboard layout does not matter: Hebrew, Russian, emoji); ASCII also carries its US key code and Shift, others key code 0; `\n` → Return, `\t` → Tab, `\r` dropped; logical order, never reordered. `hold_ms` does not apply; `delay_ms` is added between characters. Same `{typed, keys, chars}` reply |
| `set_owner` | `agent` ok; `human`/`auto` → `unsupported` (without hooks winseatd cannot see the user's own clicks in the app) |
| `state` | `owner: "agent"`, `mode: "cgevent"`, `focus_faked: false`, `alive` (process alive and has a window), last cursor (null before the first move), held buttons, `window_id`, `title`, `size`, `on_screen`, `permissions` |
| `detach` | releases keys and buttons still held; the app keeps running (`close: true` ends a launched app, see [Closing a launched app](#closing-a-launched-app)) |
| deny-list | names of the executable and of its `.app` bundle: the built-in and anti-cheat names, World of Warcraft, SecurityAgent, coreautha, loginwindow, System Settings / System Preferences (where permissions are granted), Keychain Access, Passwords, sudo, su, osascript, winseatd, Winseat; `deny.txt` as on Linux; processes of another user (root) and winseatd's own pid |

`--dll` and `--helper` are ignored on macOS.

## Deny-list (always on)

`attach` refuses with code `denied` (reason in `error`, one stderr line) — there is no switch to
turn it off:

* World of Warcraft: `Wow.exe`, `WowClassic.exe`, `Wow-64.exe`, `WowT.exe`.
* Anti-cheat — the target's exe or any module loaded in it (`EnumProcessModulesEx`
  `LIST_MODULES_ALL` + `GetModuleBaseNameW`) matching: `EasyAntiCheat*` (incl. `EasyAntiCheat_EOS`),
  `BEClient*`, `BEService*`, `BEDaisy*` (BattlEye), `vgk.*`, `vgc.*` (Vanguard), `ACE-*`, `SGuard*`
  (Tencent ACE), `EAAntiCheat*`, `FACEIT*`, `mhyprot*`, `xhunter*`, `npgg*`, `GameMon*`, `nProtect*`,
  `GameGuard*` (nProtect GameGuard). Case-insensitive; `*` = prefix.
* Credential/elevation UIs: `consent.exe`, `CredentialUIBroker.exe`, `LogonUI.exe`, `LockApp.exe`.
* Any process running elevated while winseatd is not (or whose token cannot be read).
* A process whose modules cannot be listed, for any reason (access denied: a protected process;
  a 64-bit process seen from a 32-bit winseatd; an exit race): anti-cheat cannot be ruled out, so
  it is denied, with the reason. If its exe name alone is on the list, that reason is given instead.
* winseatd itself (its own pid, any `winseatd.exe`).
* User list `%LOCALAPPDATA%\Winseat\deny.txt`: one exe name (or path; only the file name counts)
  per line, `#` starts a comment, trailing `*` = prefix. Re-read on every attach. An app that drives Winseat
  can list its own exes there.

Limits: anti-cheat drivers/services are recognised by names in the *target* process only. A
resident driver such as `vgk.sys` is not checked system-wide (it stays loaded for every app;
denying everything while it is installed would make winseatd useless). A 32-bit winseatd cannot
list the modules of a 64-bit process, so it denies every 64-bit target: use the 64-bit winseatd
(it lists the modules of 32-bit processes too).

The same check (one implementation, `winseat_core::deny`) runs in `winseat.exe inject` and
`winseat.exe launch`, and in the other-bitness helper. It is made through the one process
handle that is then used to inject, so the pid cannot change hands in between.

## Safety
* Planned: attach only to processes the user allowed in `winseat.toml` (`allow = ["app.exe", …]`).
* Planned: per-app deny list of keys/combos (e.g. save/quit shortcuts) enforced in the core, not in the agent.
* Planned: a log of every call per app. Today winseatd logs attach/detach, launch, refusals and
  failed HTTP requests to stderr only.


### Linux seats: what is and is not isolated
* `launch` runs any program the caller names, as the user who runs winseatd. The token is the
  security boundary: whoever holds it can run programs. The deny-list check on `argv[0]` is a
  safety net against mistakes, not a sandbox (a wrapper such as `sh -c` passes it).
* A seat has its own compositor, cursor, keyboard and focus, and the app is told to use it
  (`WAYLAND_DISPLAY`, `DISPLAY`). It also gets its own D-Bus session (with `dbus-run-session`)
  and a private `XDG_RUNTIME_DIR`, so well-behaved apps do not find the user's session. The app
  still runs as the user, though, so a program that wants to can reach the user's session anyway
  (the real `/run/user/<uid>`, the user's files). Sound (PipeWire/PulseAudio sockets live in the
  real runtime dir) is not available to seat apps. Running seats in a sandbox (bubblewrap) is
  planned.
* `view` starts `wayvnc` on 127.0.0.1, view-only (`--disable-input`) and without a password:
  any local user can watch that seat while the view is on. It is off unless you ask for it.
* Token and ready files are created owner-only (0600) in owner-only folders (0700).

## Order of work
1. M1 core (hook + pipe) — done.
2. `winseatd` with the HTTP door + `screenshot` (no focus) — done.
3. MCP door (same handlers) → any agent can drive any attached app — done (stdio).
