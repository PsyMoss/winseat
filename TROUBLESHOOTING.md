# Troubleshooting

## The panel or `winseatd status` does not show an app

`winseat-panel` and `winseatd status` try, in order: the `--port` / `--token-file` you give them
(then only that one); port 47800 with its token file; the other `token-<port>.txt` files in the
token folder (`%LOCALAPPDATA%\Winseat`, `~/.local/state/winseat` on Linux and macOS), newest
first. `winseatd status` shows the apps of the first winseatd that answers; the panel asks all of
them and shows the apps of every one that answers.

Quick checks (PowerShell):

```powershell
winseatd status                      # the first winseatd found (the panel shows them all)
Get-CimInstance Win32_Process -Filter "Name='winseatd.exe'" | Select ProcessId,CommandLine
Get-ChildItem $env:LOCALAPPDATA\Winseat\token-*.txt | Sort LastWriteTime -Desc | Select -First 5
```

| What you see | Cause | Fix |
|---|---|---|
| "winseatd not running", but a `winseatd.exe ... mcp` is running | An AI tool (Claude Code, OpenCode, ...) started winseatd as its **MCP server**. That door talks over the tool's stdin/stdout and has no HTTP port, so nothing else can ask it. | The panel cannot show these apps yet. To watch an agent's apps, have it use a `winseatd serve` instead (HTTP API). |
| "winseatd not running", and the running winseatd has `--token-file <path>` outside the token folder | The panel only reads token files in the token folder. A random port (`--port 0`) plus a token elsewhere cannot be found. | Start winseatd without `--token-file` (the token goes to the token folder; read its path from `token_file` in `--ready-file` or the ready line), or start the panel with `--port N --token-file <path>`. |
| `winseatd status` shows apps of another program, not the ones you expected | Several winseatd run at once; `status` shows the first that answers (47800 first, then the newest token file). The panel shows all of them (their ports in the full view's footer). | `winseatd status --port N` (and `--token-file` if that token is not in the token folder). |
| The same app twice in the panel | Two winseatd are attached to it (each lists it, often with the same `app-<pid>`). Each row's `agent \| auto \| you` goes to the winseatd that listed it. | `detach` it from the winseatd that should not drive it. |
| "winseatd on 127.0.0.1:N rejected the token (stale token file?)" | A winseatd runs on that port, but `token-N.txt` holds another token (left over from an earlier winseatd on the same port, or written by hand). | Restart that winseatd (it rewrites its token file), or start the panel with `--port N --token-file <the right file>`. |
| A row with no title, owner `?`, or `"error": "...the app exited..."` in `status --json` | The app was closed or restarted; winseatd still lists its old `app_id`. | Attach again (`attach` / `launch`); `detach` the old `app_id`. |
| It takes a moment to find winseatd | Old `token-<port>.txt` files of winseatd that were killed or crashed (a clean exit removes its own file; the next start clears those older than 10 minutes). A dead port refuses at once (and the panel asks all ports at the same time), so this is slow only with very many files. | Safe to delete `token-*.txt` while no winseatd runs. |
| `status` → `unknown tool`, or the panel shows no counters | winseatd is older than 0.2.0 (`status` arrived in 0.2.0). | `winseatd --version`; update winseatd and the hook together (same folder). |

### For programs that start their own winseatd

To make your winseatd visible in the panel without extra flags: `winseatd serve --port 0
--ready-file <your file>`, no `--token-file`. Read `port` and `token_file` from the ready file.
The person can then run `winseat-panel` and see your apps, take one over (`you`) and give it back.
