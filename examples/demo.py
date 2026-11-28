#!/usr/bin/env python3
"""Live demo: several editor windows typed into at the same time, while you keep using your PC.

Each window gets its own text (English, Russian, Hebrew, numbers) typed by its own thread,
one line at a time. Your cursor, keyboard and focused window are not used, so you can keep
working, or move the windows around, while it runs. Standard library only (Python 3.8+).

  macOS:   python3 examples/demo.py                  (needs Winseat.app with both permissions)
           python3 examples/demo.py --record demo.mov  (also records the screen; the app running
                                                        this script needs Screen Recording)
  Windows: python examples\\demo.py --winseatd target\\x86_64-pc-windows-msvc\\release\\winseatd.exe

Options: --windows N (default 4), --delay MS between characters (default 40), --keep (leave the
windows open at the end), --url/--token-file (use a winseatd that is already running).
"""

import argparse
import base64
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

TEXTS = [
    ["Agent 1: checking the build.", "Step 1/3 passed.", "Step 2/3 passed.", "Step 3/3 passed. Done."],
    ["Агент 2: проверяю перевод.", "Кнопка «Сохранить» на месте.", "Меню: 12 пунктов, все работают.", "Готово."],
    ["סוכן 3: בודק את הטופס.", "שם: דנה, גיל: 34.", "כפתור Send עובד.", "סיימתי."],
    ["Agent 4: release notes v0.2", "- launch skips helper windows", "- close: 0.6 s per window", "Ready to ship."],
]
MAC = sys.platform == "darwin"


class Winseat:
    """Tiny HTTP client for winseatd."""

    def __init__(self, url, token):
        self.url, self.token = url.rstrip("/"), token

    def call(self, tool, **args):
        req = urllib.request.Request(
            f"{self.url}/v1/{tool}",
            json.dumps(args).encode(),
            {"X-Winseat-Token": self.token, "Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(req, timeout=120) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            raise RuntimeError(f"{tool} failed: {e.code} {e.read().decode(errors='replace')}") from None


def start_daemon(winseatd):
    """Starts winseatd on a free port; returns (client, stop function)."""
    ready = os.path.join(tempfile.mkdtemp(), "ready.json")
    args = ["serve", "--port", "0", "--ready-file", ready]
    if MAC:
        subprocess.run(["open", "-n", "-a", "Winseat", "--args", *args], check=True)
        proc = None
    else:
        if not winseatd:
            raise SystemExit("give --winseatd PATH (winseatd.exe or winseatd)")
        proc = subprocess.Popen([winseatd, *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(150):
        if os.path.exists(ready):
            break
        time.sleep(0.1)
    else:
        raise SystemExit("winseatd did not start (on macOS: open Winseat once and grant both permissions)")
    info = json.load(open(ready, encoding="utf-8"))
    token = open(info["token_file"], encoding="utf-8").read().strip()

    def stop():
        if proc:
            proc.terminate()
        else:
            try:
                os.kill(info["pid"], 15)
            except OSError:
                pass

    return Winseat(f"http://127.0.0.1:{info['port']}", token), stop


PAGE = (
    "data:text/html;charset=utf-8,<title>Winseat demo</title>"
    "<textarea autofocus dir=auto style='width:100%25;height:95vh;font:20px sans-serif'></textarea>"
)
EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"


def editor(a):
    """(command, find) for one window: --app, else TextEdit on macOS, else Edge with a throwaway
    profile showing a text box (Windows 11 notepad.exe hands the start over to a Store app that
    is not its child, so launch cannot follow it)."""
    if a.app:
        return a.app.split(), None
    if MAC:
        # No restored old windows, no autocorrect (it rewrites the demo text), no red underlines.
        return ["TextEdit", "-ApplePersistenceIgnoreState", "YES",
                "-NSAutomaticSpellingCorrectionEnabled", "NO", "-CorrectSpellingAutomatically", "NO",
                "-CheckSpellingWhileTyping", "NO"], None
    profile = tempfile.mkdtemp(prefix="winseat-demo-")
    # A new Edge profile signs itself in to the Windows Microsoft account and syncs; these
    # preferences, flags and InPrivate keep the throwaway profile signed out.
    os.makedirs(os.path.join(profile, "Default"))
    with open(os.path.join(profile, "Default", "Preferences"), "w", encoding="utf-8") as f:
        json.dump({"signin": {"allowed": False, "allowed_on_next_startup": False},
                   "sync": {"requested": False}}, f)
    cmd = [EDGE, f"--user-data-dir={profile}", "--inprivate", "--disable-sync", "--no-first-run",
           "--no-default-browser-check", "--disable-backgrounding-occluded-windows",
           "--disable-renderer-backgrounding", "--disable-background-timer-throttling",
           "--disable-features=CalculateNativeWinOcclusion,msImplicitSignin,msEdgeAutoSignIn",
           "--window-size=700,500", "--new-window", PAGE]
    return cmd, {"cmdline_contains": profile}


def worker(ws, app_id, lines, delay, done):
    try:
        for line in lines:
            ws.call("type_text", app_id=app_id, text=line + "\n", delay_ms=delay)
            time.sleep(0.4)
        done.append(app_id)
    except RuntimeError as e:
        print(f"{app_id}: {e}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--windows", type=int, default=4)
    ap.add_argument("--delay", type=int, default=40, help="ms between characters")
    ap.add_argument("--keep", action="store_true", help="leave the windows open")
    ap.add_argument("--record", metavar="FILE.mov", help="macOS: record the screen while the demo runs")
    ap.add_argument("--winseatd", help="path to winseatd (Windows, Linux)")
    ap.add_argument("--app", help="command to run in each window (default: TextEdit on macOS, Edge on Windows)")
    ap.add_argument("--url", help="use a running winseatd, e.g. http://127.0.0.1:47800")
    ap.add_argument("--token-file")
    a = ap.parse_args()

    if a.url:
        ws, stop = Winseat(a.url, open(a.token_file, encoding="utf-8").read().strip()), (lambda: None)
    else:
        ws, stop = start_daemon(a.winseatd)

    apps = []
    try:
        for i in range(a.windows):
            cmd, find = editor(a)
            r = ws.call("launch", command=cmd, **({"find": find} if find else {}))
            apps.append(r["app_id"])
            if MAC and not a.app:
                # TextEdit may open its file panel instead of a document; Cmd+N makes a new one.
                time.sleep(1.5)
                ws.call("key", app_id=r["app_id"], keys="cmd+n")
            print(f"window {i + 1}: {r['app_id']}")
        input("Arrange the windows the way you want them on screen, then press Enter to start... ")

        rec = None
        if a.record:
            if not MAC:
                raise SystemExit("--record is macOS only; use your own screen recorder elsewhere")
            rec = subprocess.Popen(["screencapture", "-v", "-k", a.record])
            time.sleep(1.5)

        done = []
        threads = [
            threading.Thread(target=worker, args=(ws, app, TEXTS[i % len(TEXTS)], a.delay, done))
            for i, app in enumerate(apps)
        ]
        t0 = time.time()
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        print(f"{len(done)} windows typed in parallel in {time.time() - t0:.1f} s")

        os.makedirs("demo-shots", exist_ok=True)
        for app in apps:
            try:
                shot = ws.call("screenshot", app_id=app)
            except RuntimeError as e:
                print(e)
                continue
            if shot.get("data"):
                path = os.path.join("demo-shots", f"{app}.png")
                with open(path, "wb") as f:
                    f.write(base64.b64decode(shot["data"]))
                print(f"screenshot: {path}")

        if rec:
            time.sleep(2)
            rec.send_signal(2)  # screencapture stops and saves on Ctrl-C
            rec.wait()
            print(f"recording: {a.record}")
    finally:
        if not a.keep:
            for app in apps:
                try:
                    ws.call("detach", app_id=app, close=True)
                except RuntimeError as e:
                    print(e)
        stop()


if __name__ == "__main__":
    main()
