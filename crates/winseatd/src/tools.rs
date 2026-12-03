//! Tool catalogue: names, descriptions and JSON input schemas. Shared by the MCP door
//! (`tools/list`) and the HTTP door (`GET /v1/tools`, unknown-tool check).

use serde_json::{Map, Value, json};

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false,
        }
    })
}

fn merge(a: Value, b: Value) -> Value {
    let mut m: Map<String, Value> = a.as_object().cloned().unwrap_or_default();
    if let Some(b) = b.as_object() {
        for (k, v) in b {
            m.insert(k.clone(), v.clone());
        }
    }
    Value::Object(m)
}

fn app() -> Value {
    json!({ "app_id": { "type": "string", "description": "App id from attach, e.g. \"app-1234\"." } })
}

fn input_common() -> Value {
    let common = merge(
        app(),
        json!({
            "space": {
                "type": "string", "enum": ["px", "grid"], "default": "px",
                "description": "px = client-area pixels of the app window; grid = 0..1000 of the client area (what vision models output)."
            },
            "device_id": {
                "type": "string",
                "description": "Optional device bound to this app (bind_device). Routing is not implemented yet: every app has one virtual mouse+keyboard; the id is only checked."
            }
        }),
    );
    merge(common, force())
}

/// `force`: send even while the human owns the app (otherwise the call fails with code `refused`).
fn force() -> Value {
    json!({ "force": { "type": "boolean", "default": false,
        "description": "Send even while the human owns the app. Without it the call fails with code 'refused' and nothing is sent." } })
}

fn xy(prefix: &str) -> Value {
    let mut m = Map::new();
    m.insert(format!("x{prefix}"), json!({ "type": "number" }));
    m.insert(format!("y{prefix}"), json!({ "type": "number" }));
    Value::Object(m)
}

fn button() -> Value {
    json!({ "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" } })
}

fn hold() -> Value {
    json!({ "hold_ms": { "type": "integer", "minimum": 0, "maximum": winseat_proto::MAX_HOLD_MS, "default": winseat_proto::DEFAULT_HOLD_MS,
        "description": "How long the button/key stays down. Games polling once per frame lose presses shorter than ~100 ms." } })
}

fn key_prop(name: &str, what: &str) -> Value {
    let mut m = Map::new();
    m.insert(
        name.to_string(),
        json!({ "type": "string", "description": what }),
    );
    Value::Object(m)
}

/// All tools, in a stable order.
pub fn specs() -> Vec<Value> {
    let key_names = "Key name (a..z, 0..9, f1..f12, esc, enter, space, tab, shift, ctrl, alt, up, down, left, right, home, ...), vk:<n> or dik:<n>.";
    vec![
        tool(
            "list_windows",
            "List visible top-level windows: hwnd, pid, title (Unicode, as-is), exe, bits, client size, app_id if attached.",
            json!({
                "filter": { "type": "string", "description": "Case-insensitive substring of the title or exe name." },
                "exe": { "type": "string", "description": "Only windows of this executable: file name (\"notepad.exe\" or \"notepad\") or full path, case-insensitive." }
            }),
            &[],
        ),
        tool(
            "attach",
            "Attach to a process by pid, window title, exe, command line or parent: injects winseat_hook.dll if its pipe does not exist yet, then connects. Returns app_id. Anti-cheat protected games, credential/UAC prompts, elevated processes and exes in %LOCALAPPDATA%\\Winseat\\deny.txt are refused with code 'denied'. macOS: by pid, title or exe (app name, bundle or executable); input is posted to the process (backend \"cgevent\"), nothing is injected; missing Accessibility/Screen Recording permissions give code 'permission'.",
            json!({
                "pid": { "type": "integer", "minimum": 1 },
                "title": { "type": "string", "description": "Case-insensitive substring of a visible top-level window title; must match exactly one process." },
                "exe": { "type": "string", "description": "Executable file name (\"notepad.exe\", case-insensitive) or full path; must match exactly one process with a visible window." },
                "cmdline_contains": { "type": "string", "description": "Case-insensitive substring of the command line of a process with a visible window. Several: the one without \" --type=\" (Chromium browser process), else the largest window; still tied → bad_request listing the pids." },
                "child_of": { "type": "integer", "minimum": 1, "description": "Any descendant of this pid with a visible window (same tie-break). With cmdline_contains: both must hold." },
                "backend": { "type": "string", "enum": ["hook", "sandbox", "cgevent"], "description": "Windows: 'hook' (default; the only one implemented). macOS: 'cgevent' (default; the only one there)." }
            }),
            &[],
        ),
        tool(
            "launch",
            "Linux: start an app in its own invisible seat (a headless sway: own cursor, keyboard and focus; the owner's desktop is untouched). The app runs fullscreen at width x height; no shell is used (argv goes to execve). Returns app_id (\"app-<pid>\"), backend \"seat\", wayland_display, size, sway_pid and the first window (waits up to 10 s). Programs on the deny-list (sudo, pkexec, anti-cheat, deny.txt) are refused with code 'denied'. Windows: starts the exe without activating it (SW_SHOWNOACTIVATE, foreground locked meanwhile), waits for a visible window of it, a descendant, or a process matching find.cmdline_contains, then attaches (same reply as attach plus launched_pid). For Chromium/Edge pass a throwaway --user-data-dir and use it as find.cmdline_contains. macOS: command[0] is an app name or .app path (\"TextEdit\", \"/Applications/Safari.app\"); it is opened in the background as a new instance (open -g -n), the frontmost app stays yours; then attached like attach (backend \"cgevent\", plus launched_pid).",
            json!({
                "command": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "argv, e.g. [\"foot\", \"-e\", \"htop\"] or [\"notepad.exe\", \"a.txt\"]. No shell." },
                "width": { "type": "integer", "minimum": 64, "maximum": 8192, "default": 1280, "description": "Linux only." },
                "height": { "type": "integer", "minimum": 64, "maximum": 8192, "default": 800, "description": "Linux only." },
                "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Extra environment variables (Linux: WAYLAND_DISPLAY, DISPLAY, XDG_RUNTIME_DIR and the like are set by winseatd and refused here)." },
                "cwd": { "type": "string", "description": "Windows only: working directory." },
                "early": { "type": "boolean", "default": false, "description": "Windows only: start the app suspended and load the hook before its first instruction, then let it run. For old DirectInput games that set up input at start (their cooperative level is forced to background, non-exclusive, so they need no focus and read only the virtual devices). Not for games with old copy protection that rejects threads started before the entry point. Anti-cheat files next to the exe are refused before injection, and the app is ended if the full check denies it after start." },
                "find": {
                    "type": "object",
                    "description": "Windows only: how to find the window.",
                    "properties": {
                        "cmdline_contains": { "type": "string", "description": "Also accept any process whose command line contains this (case-insensitive), for apps that relaunch into another process tree (Edge)." },
                        "timeout_ms": { "type": "integer", "minimum": 0, "maximum": 60000, "default": 15000, "description": "How long to wait for the window." }
                    },
                    "additionalProperties": false
                }
            }),
            &["command"],
        ),
        tool(
            "detach",
            "Forget an app. Windows: closes winseatd's pipe connection; the hook stays loaded in the app (other clients may use it). Linux: stops the app and its seat. close:true also ends an app winseatd started with launch (refused with bad_request for an app that was only attached).",
            merge(
                app(),
                json!({
                    "close": { "type": "boolean", "default": false, "description": "Also end the app; only for apps started with launch. Windows: WM_CLOSE to its windows, up to 3 s, then terminate what is left of the launched process tree (never a process that existed before the launch). macOS: terminate, up to 3 s, then forceTerminate. Linux: detach already stops the app. Reply adds closed and killed." }
                }),
            ),
            &["app_id"],
        ),
        tool("list_apps", "Apps attached in this winseatd.", json!({}), &[]),
        tool(
            "status",
            "Overview for people and panels: every attached app with exe, title, bits, backend, owner (configured: agent, auto or human), owner_now (who has it right now: agent or human), actions_per_s (input calls over the last 5 s), queue (calls waiting for the app), clicks and clicks_delivered (clicks the game is known to have read), game_cursor ([x, y] or null) and busy (the app was in the middle of a command: owner is the last known one); plus devices {mice, keyboards} and daemon {port, pid, version}. Cheap: never waits behind an input call.",
            json!({}),
            &[],
        ),
        tool(
            "screenshot",
            "Picture of the app's client area, taken WITHOUT focusing the window (Windows: PrintWindow; Linux: grim of the seat; macOS: ScreenCaptureKit of the window, background windows too, scaled to points). PNG.",
            merge(
                app(),
                json!({
                    "max_side": { "type": "integer", "minimum": 16, "description": "Downscale so the longer side is at most this (scale is returned)." },
                    "format": { "type": "string", "enum": ["png"], "default": "png", "description": "Only png for now." }
                }),
            ),
            &["app_id"],
        ),
        tool(
            "wait_idle",
            "Wait until the app's window stops changing (animations, loading) and the agent owns the app. Polls a small PrintWindow thumbnail every 100 ms; ok after quiet_ms without change, else code 'timeout' with the last owner.",
            merge(
                app(),
                json!({
                    "timeout_ms": { "type": "integer", "minimum": 0, "maximum": 60000, "default": 10000 },
                    "quiet_ms": { "type": "integer", "minimum": 0, "maximum": 60000, "default": 500, "description": "How long the picture must stay unchanged." }
                }),
            ),
            &["app_id"],
        ),
        tool(
            "move",
            "Move the app's virtual cursor (the real cursor is never moved).",
            merge(input_common(), xy("")),
            &["app_id", "x", "y"],
        ),
        tool(
            "click",
            "Click at x,y (or at the current virtual position when x,y are omitted).",
            merge(
                merge(merge(input_common(), xy("")), button()),
                merge(hold(), json!({ "double": { "type": "boolean", "default": false } })),
            ),
            &["app_id"],
        ),
        tool(
            "drag",
            "Press at x1,y1, move in steps to x2,y2, release.",
            merge(
                merge(merge(input_common(), xy("1")), xy("2")),
                merge(button(), json!({ "steps": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10 } })),
            ),
            &["app_id", "x1", "y1", "x2", "y2"],
        ),
        tool(
            "scroll",
            "Mouse wheel at x,y (or at the current virtual position when x,y are omitted): moves there, then scrolls `amount` notches (WM_MOUSEWHEEL/WM_MOUSEHWHEEL, Raw Input, DirectInput lZ).",
            merge(
                merge(input_common(), xy("")),
                json!({
                    "amount": {
                        "type": "integer", "minimum": -100, "maximum": 100,
                        "description": "Notches (120 wheel units each), not 0. Positive = up/away from the user; negative = down. With horizontal: positive = right."
                    },
                    "horizontal": { "type": "boolean", "default": false, "description": "Horizontal wheel (tilt). Window messages and Raw Input only; DirectInput has no horizontal axis." }
                }),
            ),
            &["app_id", "amount"],
        ),
        tool(
            "key",
            "Press a key or combo: \"i\", \"ctrl+s\", \"shift+f1\". Modifiers go down first, the last key is tapped, modifiers go up.",
            merge(
                merge(app(), key_prop("keys", "Key names joined with '+'.")),
                merge(merge(hold(), json!({ "device_id": { "type": "string" } })), force()),
            ),
            &["app_id", "keys"],
        ),
        tool(
            "tap",
            "Tap one key (down, hold, up).",
            merge(
                merge(app(), key_prop("key", key_names)),
                merge(merge(hold(), json!({ "device_id": { "type": "string" } })), force()),
            ),
            &["app_id", "key"],
        ),
        tool(
            "key_down",
            "Hold a key down until key_up (e.g. Shift for 'highlight while held').",
            merge(merge(app(), key_prop("key", key_names)), merge(json!({ "device_id": { "type": "string" } }), force())),
            &["app_id", "key"],
        ),
        tool(
            "key_up",
            "Release a key pressed with key_down. Never refused, even while the human owns the app.",
            merge(merge(app(), key_prop("key", key_names)), json!({ "device_id": { "type": "string" } })),
            &["app_id", "key"],
        ),
        tool(
            "type_text",
            "Type Unicode text in logical order (never reordered). ASCII letters, digits, punctuation, space, newline (Enter) and tab are key presses on a US layout (games reading key state see them); every other character (Hebrew, Russian, emoji, ...) is sent as WM_CHAR.",
            merge(
                merge(app(), json!({
                    "text": { "type": "string", "maxLength": 2000 },
                    "delay_ms": { "type": "integer", "minimum": 0, "maximum": 1000, "default": 0, "description": "Pause between characters." }
                })),
                merge(merge(hold(), json!({ "device_id": { "type": "string" } })), force()),
            ),
            &["app_id", "text"],
        ),
        tool(
            "set_owner",
            "Who drives the app: agent (hook mode bot), human (pass-through) or auto (agent until the person clicks into the foreground window). Linux and macOS: always agent (human/auto → 'unsupported').",
            merge(app(), json!({ "owner": { "type": "string", "enum": ["agent", "human", "auto"] } })),
            &["app_id", "owner"],
        ),
        tool(
            "state",
            "Owner/mode, virtual cursor, buttons, faked focus, window and client size.",
            app(),
            &["app_id"],
        ),
        tool(
            "view",
            "Linux: let the owner watch a seat — starts a view-only VNC server (wayvnc) on 127.0.0.1 and returns its port; enable:false stops it. Windows and macOS: code 'unsupported' (the window is on the desktop).",
            merge(app(), json!({ "enable": { "type": "boolean", "default": true } })),
            &["app_id"],
        ),
        tool(
            "list_devices",
            "Device pool. Only virtual devices exist for now; physical (Raw Input) devices are not implemented.",
            json!({
                "kind": { "type": "string", "enum": ["mouse", "keyboard"] },
                "free_only": { "type": "boolean", "default": false }
            }),
            &[],
        ),
        tool(
            "claim_device",
            "Lease a device by device_id or any free one of a kind (a new virtual one is created if needed). The lease expires 30 s after the last heartbeat.",
            json!({
                "device_id": { "type": "string" },
                "kind": { "type": "string", "enum": ["mouse", "keyboard"] },
                "agent": { "type": "string", "description": "Who holds the lease (free text)." }
            }),
            &[],
        ),
        tool("release_device", "Give a leased device back to the pool.", json!({ "lease_id": { "type": "string" } }), &["lease_id"]),
        tool(
            "bind_device",
            "Bind a leased device to an app.",
            merge(app(), json!({ "lease_id": { "type": "string" } })),
            &["lease_id", "app_id"],
        ),
        tool("heartbeat", "Renew a lease for another 30 s.", json!({ "lease_id": { "type": "string" } }), &["lease_id"]),
    ]
}

pub fn is_tool(name: &str) -> bool {
    specs().iter().any(|t| t["name"] == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_unique_and_schemas_are_objects() {
        let s = specs();
        for (i, a) in s.iter().enumerate() {
            assert_eq!(a["inputSchema"]["type"], "object");
            assert!(a["description"].as_str().is_some_and(|d| !d.is_empty()));
            for req in a["inputSchema"]["required"].as_array().unwrap() {
                let r = req.as_str().unwrap();
                assert!(a["inputSchema"]["properties"].get(r).is_some(), "{} requires unknown {r}", a["name"]);
            }
            for b in &s[i + 1..] {
                assert_ne!(a["name"], b["name"]);
            }
        }
        assert!(is_tool("screenshot"));
        assert!(is_tool("wait_idle"));
        assert!(is_tool("launch"));
        assert!(is_tool("view"));
        assert!(is_tool("status"));
        assert!(!is_tool("format_disk"));
    }

    #[test]
    fn input_tools_take_force() {
        let s = specs();
        let props = |n: &str| s.iter().find(|t| t["name"] == n).unwrap()["inputSchema"]["properties"].clone();
        for n in ["move", "click", "drag", "scroll", "key", "tap", "key_down", "type_text"] {
            assert_eq!(props(n)["force"]["type"], "boolean", "{n}");
        }
        assert!(props("key_up").get("force").is_none());
        assert!(props("attach").get("exe").is_some());
        assert_eq!(props("attach")["cmdline_contains"]["type"], "string");
        assert_eq!(props("attach")["child_of"]["type"], "integer");
        assert_eq!(props("launch")["cwd"]["type"], "string");
        assert_eq!(props("launch")["find"]["properties"]["timeout_ms"]["maximum"], 60000);
        assert!(props("list_windows").get("exe").is_some());
        assert_eq!(props("detach")["close"]["type"], "boolean");
        assert_eq!(props("detach")["close"]["default"], false);
        assert_eq!(props("status"), json!({}));
    }
}
