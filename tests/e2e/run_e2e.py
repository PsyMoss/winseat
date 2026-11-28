#!/usr/bin/env python3
"""Winseat end-to-end test: every key, button and input path, for 32-bit or 64-bit.

Starts winseatd (random port + token) and winseat-probe (a test window that logs every input
path it receives as JSON lines), attaches winseatd to the probe by pid, drives it through the
HTTP API and checks in the probe log that each input arrived through each path:

* window messages (WM_KEY*/WM_SYSKEY*, WM_CHAR, mouse messages)
* polling (GetAsyncKeyState, GetKeyState, GetKeyboardState, GetCursorPos)
* Raw Input (WM_INPUT)
* DirectInput 8 (buffered GetDeviceData and GetDeviceState)
* focus faking (GetForegroundWindow / GetFocus / GetActiveWindow, WM_ACTIVATEAPP after wake)

Python 3.8+ standard library only. Never touches the real cursor or focus.

    python tests/e2e/run_e2e.py --bits 64
    python tests/e2e/run_e2e.py --bits 32 --keys a,up,numenter --only keys

Exit code: 0 = no FAIL, 1 = at least one FAIL, 2 = setup problem (missing binaries).
"""

from __future__ import annotations

import argparse
import ctypes
import json
import math
import os
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import traceback
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
TRIPLES = {32: "i686-pc-windows-msvc", 64: "x86_64-pc-windows-msvc"}
PROTO_LIB = REPO / "crates" / "winseat-proto" / "src" / "lib.rs"

PASS, FAIL, UNSUP, SKIP = "PASS", "FAIL", "UNSUPPORTED", "SKIP"
CELL = {PASS: "PASS", FAIL: "FAIL", UNSUP: "UNSUP", SKIP: "SKIP"}

KEY_MSGS = {"WM_KEYDOWN", "WM_KEYUP", "WM_SYSKEYDOWN", "WM_SYSKEYUP"}
# Keys for which real Windows sends WM_SYSKEYDOWN/UP without Alt held: Alt itself and F10.
SYS_VKS = {0x12, 0xA4, 0xA5, 0x79}

# Bidi isolation for text shown in the report (Hebrew/Arabic next to English and digits).
FSI, PDI = "\u2068", "\u2069"


# ---------------------------------------------------------------------------------------------
# Small helpers


def hx(v) -> str:
    return "0x%02X" % v if isinstance(v, int) else str(v)


def iso(s: str) -> str:
    """Text for the report: bidi-isolated, plus code points for anything non-ASCII."""
    if all(ord(c) < 128 for c in s):
        return repr(s)
    cps = " ".join("U+%04X" % ord(c) for c in s)
    return "'" + FSI + s + PDI + "' [" + cps + "]"


def units_to_text(units) -> str:
    try:
        return b"".join(int(u).to_bytes(2, "little") for u in units).decode("utf-16-le", "replace")
    except (OverflowError, ValueError):
        return "?"


def grid_to_px(g: float, extent: int) -> int:
    """Same mapping as winseatd (registry.rs grid_to_px)."""
    if extent <= 0:
        return 0
    v = math.floor(min(max(g, 0.0), 1000.0) * extent / 1000.0)
    return min(v, extent - 1)


def ordered(recs, first, second) -> bool:
    """True if some record matches `first` and a later one matches `second`."""
    seen = False
    for r in recs:
        if seen and second(r):
            return True
        if not seen and first(r):
            seen = True
    return False


def summary(recs, fmt, limit=6) -> str:
    if not recs:
        return "nothing"
    parts = [fmt(r) for r in recs[:limit]]
    more = len(recs) - limit
    return "; ".join(parts) + (" (+%d more)" % more if more > 0 else "")


def verdict(ok: bool, want: str, arrived, fmt):
    if ok:
        return (PASS, "")
    return (FAIL, "expected %s; got %s" % (want, summary(arrived, fmt)))


def near(a, b, tol=1) -> bool:
    return a is not None and b is not None and abs(a - b) <= tol


def fmt_keymsg(r):
    return "%s vk=%s scan=%s ext=%d up=%d" % (
        r.get("msg"), hx(r.get("vk")), hx(r.get("scan")), int(bool(r.get("ext"))), int(bool(r.get("up"))))


def fmt_poll(r):
    return "vk=%s down=%s" % (hx(r.get("vk")), r.get("down"))


def fmt_rawkbd(r):
    return "vkey=%s make=%s e0=%d brk=%d" % (
        hx(r.get("vkey")), hx(r.get("make")), int(bool(r.get("e0"))), int(bool(r.get("brk"))))


def fmt_didata(r):
    return "ofs=%s data=%s" % (hx(r.get("ofs")), hx(r.get("data")))


def fmt_distate_kbd(r):
    return "dik=%s down=%s" % (hx(r.get("dik")), r.get("down"))


def fmt_mousemsg(r):
    return "%s (%s,%s) mk=%s" % (r.get("msg"), r.get("x"), r.get("y"), hx(r.get("mk")))


def fmt_rawmouse(r):
    return "dx=%s dy=%s btn=%s data=%s" % (r.get("dx"), r.get("dy"), hx(r.get("btnflags")), r.get("btndata"))


def fmt_distate_mouse(r):
    return "l=(%s,%s,%s) buttons=%s" % (r.get("lx"), r.get("ly"), r.get("lz"), r.get("buttons"))


def fmt_any(r):
    return json.dumps({k: v for k, v in r.items() if k != "t_ms"}, ensure_ascii=False)


# ---------------------------------------------------------------------------------------------
# Key table (from the protocol crate, the single source of truth)


def parse_key_table(path: Path):
    src = path.read_text(encoding="utf-8")
    start = src.index("pub const KEY_TABLE")
    end = src.index("];", start)
    body = src[start:end]
    keys = []
    pat = re.compile(r'\(\s*"((?:[^"\\]|\\.)*)"\s*,\s*0x([0-9A-Fa-f]+)\s*,\s*0x([0-9A-Fa-f]+)\s*\)')
    for m in pat.finditer(body):
        name = re.sub(r"\\(.)", r"\1", m.group(1))
        keys.append((name, int(m.group(2), 16), int(m.group(3), 16)))
    if not keys:
        raise RuntimeError("no keys parsed from %s" % path)
    return keys


# ---------------------------------------------------------------------------------------------
# winseatd HTTP


class Api:
    def __init__(self, port: int, token: str):
        self.base = "http://127.0.0.1:%d" % port
        self.token = token
        # Never go through a system proxy for 127.0.0.1.
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def _send(self, req, timeout):
        try:
            with self.opener.open(req, timeout=timeout) as r:
                body = r.read()
        except urllib.error.HTTPError as e:
            body = e.read()
        try:
            return json.loads(body.decode("utf-8"))
        except ValueError:
            return {"ok": False, "error": "bad reply: %r" % body[:200]}

    def call(self, tool: str, args=None, timeout=120):
        data = json.dumps(args or {}).encode("utf-8")
        req = urllib.request.Request(
            self.base + "/v1/" + tool,
            data=data,
            method="POST",
            headers={"Content-Type": "application/json", "X-Winseat-Token": self.token},
        )
        try:
            return self._send(req, timeout)
        except (urllib.error.URLError, OSError) as e:
            return {"ok": False, "error": "HTTP error: %s" % e}

    def get(self, path: str, timeout=10):
        req = urllib.request.Request(self.base + path, method="GET", headers={"X-Winseat-Token": self.token})
        return self._send(req, timeout)

    def wait_health(self, seconds: float) -> bool:
        deadline = time.time() + seconds
        while time.time() < deadline:
            try:
                if self.get("/v1/health", timeout=2).get("ok"):
                    return True
            except (urllib.error.URLError, OSError):
                pass
            time.sleep(0.1)
        return False


def free_port() -> int:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]
    finally:
        s.close()


def pipe_command(pid: int, line: str, timeout=5.0) -> str:
    """One command straight to the hook pipe (for commands winseatd does not expose)."""
    names = [r"\\.\pipe\winseat-%d" % pid, r"\\.\pipe\vinput-%d" % pid]
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        for name in names:
            try:
                f = open(name, "r+b", buffering=0)
            except OSError as e:
                last = e
                continue
            with f:
                f.write((line + "\n").encode("utf-8"))
                reply = b""
                while not reply.endswith(b"\n"):
                    ch = f.read(1)
                    if not ch:
                        break
                    reply += ch
                return reply.decode("utf-8", "replace").strip()
        time.sleep(0.1)
    raise OSError("cannot open the hook pipe: %s" % last)


def real_foreground():
    """(hwnd, pid) of the real foreground window (read-only query from this process)."""
    try:
        user32 = ctypes.windll.user32
        user32.GetForegroundWindow.restype = ctypes.c_void_p
        h = user32.GetForegroundWindow()
        if not h:
            return 0, None
        pid = ctypes.c_ulong(0)
        user32.GetWindowThreadProcessId(ctypes.c_void_p(h), ctypes.byref(pid))
        return h, pid.value
    except (AttributeError, OSError):
        return None, None


# ---------------------------------------------------------------------------------------------
# Probe log


class ProbeLog:
    def __init__(self, path: Path):
        self.path = path
        self.pos = 0
        self.tail = b""
        self.recs = []
        self.bad = 0

    def update(self):
        try:
            with open(self.path, "rb") as f:
                f.seek(self.pos)
                data = f.read()
        except OSError:
            return
        self.pos += len(data)
        lines = (self.tail + data).split(b"\n")
        self.tail = lines.pop()
        for ln in lines:
            ln = ln.strip()
            if not ln:
                continue
            try:
                self.recs.append(json.loads(ln.decode("utf-8")))
            except ValueError:
                self.bad += 1

    def mark(self) -> int:
        self.update()
        return len(self.recs)

    def since(self, mark: int):
        self.update()
        return self.recs[mark:]

    def latest(self, pred):
        self.update()
        for r in reversed(self.recs):
            if pred(r):
                return r
        return None

    def wait_for(self, pred, seconds: float):
        deadline = time.time() + seconds
        while True:
            r = self.latest(pred)
            if r is not None or time.time() >= deadline:
                return r
            time.sleep(0.05)


# ---------------------------------------------------------------------------------------------
# Results


class Results:
    def __init__(self):
        self.rows = []  # (group, item, check, status, detail)

    def add(self, group, item, check, status, detail=""):
        self.rows.append((group, item, check, status, detail))

    def add_all(self, group, item, checks: dict):
        for check, (status, detail) in checks.items():
            self.add(group, item, check, status, detail)

    def count(self, status):
        return sum(1 for r in self.rows if r[3] == status)

    def print_report(self, out):
        groups = []
        for r in self.rows:
            if r[0] not in groups:
                groups.append(r[0])
        for g in groups:
            rows = [r for r in self.rows if r[0] == g]
            items, checks, cells = [], [], {}
            for _, item, check, status, _ in rows:
                if item not in items:
                    items.append(item)
                if check not in checks:
                    checks.append(check)
                cells[(item, check)] = status
            iw = max([len(g)] + [len(i) for i in items]) + 2
            widths = [max(len(c), 5) + 2 for c in checks]
            out.write("\n" + g.upper().ljust(iw) + "".join(c.ljust(w) for c, w in zip(checks, widths)) + "\n")
            out.write("-" * (iw + sum(widths)) + "\n")
            for item in items:
                line = item.ljust(iw)
                for c, w in zip(checks, widths):
                    st = cells.get((item, c))
                    line += (CELL.get(st, st) if st else "-").ljust(w)
                out.write(line.rstrip() + "\n")
            notes = [r for r in rows if r[3] != PASS and r[4]]
            for _, item, check, status, detail in notes:
                out.write("  %s %s/%s: %s\n" % (status, item, check, detail))
        out.write("\nTOTAL: %d checks: %d PASS, %d FAIL, %d UNSUPPORTED, %d SKIP\n" % (
            len(self.rows), self.count(PASS), self.count(FAIL), self.count(UNSUP), self.count(SKIP)))


# ---------------------------------------------------------------------------------------------
# Test context


class Ctx:
    def __init__(self, api: Api, log: ProbeLog, res: Results, app_id: str, pid: int, size, tools, args):
        self.api = api
        self.log = log
        self.res = res
        self.app_id = app_id
        self.pid = pid
        self.w, self.h = size
        self.tools = tools
        self.args = args

    def call(self, tool, **kw):
        a = {"app_id": self.app_id}
        a.update(kw)
        return self.api.call(tool, a)

    def cursor(self):
        st = self.call("state")
        if st.get("ok") and isinstance(st.get("cursor"), dict):
            return st["cursor"].get("x"), st["cursor"].get("y")
        return None, None

    def wait(self, mark, checker, timeout):
        """Re-run `checker(segment)` until no check is FAIL or the timeout passes."""
        deadline = time.time() + timeout
        while True:
            out = checker(self.log.since(mark))
            if all(s != FAIL for s, _ in out.values()) or time.time() >= deadline:
                return out
            time.sleep(0.03)


def seg_filter(seg, src, **kw):
    return [r for r in seg if r.get("src") == src and all(r.get(k) == v for k, v in kw.items())]


# ---------------------------------------------------------------------------------------------
# Keys


def key_checker(vk: int, dik: int):
    ext = bool(dik & 0x80)
    scan = dik & 0x7F
    sys_key = vk in SYS_VKS
    dmsg = "WM_SYSKEYDOWN" if sys_key else "WM_KEYDOWN"
    umsg = "WM_SYSKEYUP" if sys_key else "WM_KEYUP"

    def check(seg):
        out = {}
        km = [r for r in seg if r.get("src") == "msg" and r.get("msg") in KEY_MSGS]

        def is_msg(r, m, up):
            return (r.get("msg") == m and r.get("vk") == vk and r.get("scan") == scan
                    and r.get("ext") == ext and r.get("up") == up)

        ok = ordered(km, lambda r: is_msg(r, dmsg, False), lambda r: is_msg(r, umsg, True))
        want = "%s+%s vk=%s scan=%s ext=%d" % (dmsg, umsg, hx(vk), hx(scan), int(ext))
        if not ok and vk == 0x79:
            want += " (real Windows sends WM_SYSKEY* for F10)"
        out["msg"] = verdict(ok, want, km, fmt_keymsg)

        for what in ("async", "keystate", "kbstate"):
            pr = seg_filter(seg, "poll", what=what)
            ok = ordered(pr, lambda r: r.get("vk") == vk and r.get("down") is True,
                         lambda r: r.get("vk") == vk and r.get("down") is False)
            out[what] = verdict(ok, "vk=%s down then up" % hx(vk), pr, fmt_poll)

        raw = [r for r in seg_filter(seg, "raw", type="kbd") if r.get("vkey") != 0xFF]

        def is_raw(r, brk):
            return r.get("make") == scan and r.get("e0") == ext and r.get("brk") == brk and r.get("vkey") == vk

        ok = ordered(raw, lambda r: is_raw(r, False), lambda r: is_raw(r, True))
        out["raw"] = verdict(ok, "make=%s e0=%d vkey=%s make then break" % (hx(scan), int(ext), hx(vk)),
                             raw, fmt_rawkbd)

        dd = seg_filter(seg, "di", dev="kbd", what="data")
        ok = ordered(dd, lambda r: r.get("ofs") == dik and r.get("data", 0) & 0x80,
                     lambda r: r.get("ofs") == dik and not r.get("data", 0) & 0x80)
        out["di_buf"] = verdict(ok, "dwOfs=DIK %s 0x80 then 0" % hx(dik), dd, fmt_didata)

        ds = seg_filter(seg, "di", dev="kbd", what="state")
        ok = ordered(ds, lambda r: r.get("dik") == dik and r.get("down") is True,
                     lambda r: r.get("dik") == dik and r.get("down") is False)
        out["di_state"] = verdict(ok, "state[DIK %s] down then up" % hx(dik), ds, fmt_distate_kbd)
        return out

    return check


MENU_KEYS = ("alt", "lalt", "ralt", "f10")


def sec_keys(ctx: Ctx, keys):
    hold = ctx.args.hold
    # A lone Alt/F10 puts a real window into menu mode (exactly as with physical keys); the keys
    # after it would then drive the system menu (e.g. minimize the probe). Run them last and leave
    # menu mode with Esc afterwards.
    keys = [k for k in keys if k[0] not in MENU_KEYS] + [k for k in keys if k[0] in MENU_KEYS]
    try:
        _sec_keys(ctx, keys, hold)
    finally:
        for _ in range(2):
            ctx.call("tap", key="esc", hold_ms=hold)
        time.sleep(0.3)


def _sec_keys(ctx: Ctx, keys, hold):
    for name, vk, dik in keys:
        time.sleep(0.1)  # keep two identical taps (rbracket, "]") apart in the probe log
        mark = ctx.log.mark()
        r = ctx.call("tap", key=name, hold_ms=hold)
        if not r.get("ok"):
            ctx.res.add("keys", name, "msg", FAIL, "tap refused: %s" % r.get("error"))
            continue
        out = ctx.wait(mark, key_checker(vk, dik), timeout=1.0)
        ctx.res.add_all("keys", name, out)


# ---------------------------------------------------------------------------------------------
# Mouse

BUTTONS = [("left", 0, 0x01, "WM_LBUTTON"), ("right", 1, 0x02, "WM_RBUTTON"), ("middle", 2, 0x04, "WM_MBUTTON")]


def raw_mouse(seg):
    return seg_filter(seg, "raw", type="mouse")


def motion_checks(seg, dx, dy, out, prefix=""):
    """Raw Input / DirectInput relative motion summed over the segment equals (dx, dy)."""
    if dx is None or dy is None:
        for c in ("raw", "di_buf", "di_state"):
            out[prefix + c] = (SKIP, "previous virtual cursor unknown (state failed)")
        return
    rm = raw_mouse(seg)
    sx, sy = sum(r.get("dx", 0) for r in rm), sum(r.get("dy", 0) for r in rm)
    out[prefix + "raw"] = verdict((sx, sy) == (dx, dy), "raw lLastX/Y sum (%d,%d)" % (dx, dy),
                                  [{"dx": sx, "dy": sy, "btnflags": 0, "btndata": "sum"}], fmt_rawmouse)
    dd = seg_filter(seg, "di", dev="mouse", what="data")
    bx = sum(r.get("data_i", 0) for r in dd if r.get("ofs") == 0)
    by = sum(r.get("data_i", 0) for r in dd if r.get("ofs") == 4)
    out[prefix + "di_buf"] = verdict((bx, by) == (dx, dy), "DIMOFS_X/Y sum (%d,%d)" % (dx, dy),
                                     [{"ofs": "X+Y sum", "data": "(%d,%d)" % (bx, by)}], fmt_didata)
    ds = seg_filter(seg, "di", dev="mouse", what="state")
    lx, ly = sum(r.get("lx", 0) for r in ds), sum(r.get("ly", 0) for r in ds)
    out[prefix + "di_state"] = verdict((lx, ly) == (dx, dy), "lX/lY sum (%d,%d)" % (dx, dy),
                                       [{"lx": lx, "ly": ly, "lz": "-", "buttons": "-"}], fmt_distate_mouse)


def cursor_check(ctx: Ctx, ex, ey):
    c = ctx.log.latest(lambda r: r.get("src") == "poll" and r.get("what") == "cursor")
    ok = c is not None and near(c.get("x"), ex) and near(c.get("y"), ey)
    got = "nothing" if c is None else "(%s,%s)" % (c.get("x"), c.get("y"))
    return (PASS, "") if ok else (FAIL, "expected GetCursorPos (%d,%d) client; got %s" % (ex, ey, got))


def restore_probe_if_minimized(pid: int) -> None:
    """The probe has been found minimized a few times after the key section (cause not found:
    no single key group reproduces it). Restore it without activating, and say so."""
    user32 = ctypes.windll.user32
    found = []

    @ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)
    def cb(hwnd, _):
        p = ctypes.c_ulong()
        user32.GetWindowThreadProcessId(ctypes.c_void_p(hwnd), ctypes.byref(p))
        if p.value == pid and user32.IsWindowVisible(ctypes.c_void_p(hwnd)):
            found.append(hwnd)
        return True

    user32.EnumWindows(cb, None)
    for hwnd in found:
        if user32.IsIconic(ctypes.c_void_p(hwnd)):
            print("WARN: probe window was minimized; restoring it (SW_SHOWNOACTIVATE)")
            user32.ShowWindow(ctypes.c_void_p(hwnd), 4)  # SW_SHOWNOACTIVATE
            time.sleep(0.5)


def sec_mouse(ctx: Ctx):
    restore_probe_if_minimized(ctx.pid)
    points =[("grid", 0, 0), ("grid", 500, 500), ("grid", 999, 999),
              ("px", 123, 45), ("px", 400, 300), ("px", 799, 599)]
    for space, x, y in points:
        item = "move %s(%d,%d)" % (space, x, y)
        if space == "grid":
            ex, ey = grid_to_px(x, ctx.w), grid_to_px(y, ctx.h)
        else:
            ex, ey = x, y
        px0, py0 = ctx.cursor()
        mark = ctx.log.mark()
        r = ctx.call("move", x=x, y=y, space=space)
        if not r.get("ok"):
            ctx.res.add("mouse", item, "msg", FAIL, "move refused: %s" % r.get("error"))
            continue
        sx, sy = r.get("x"), r.get("y")
        conv = (PASS, "") if (sx, sy) == (ex, ey) else (
            FAIL, "winseatd sent (%s,%s), the app's client area %dx%d needs (%d,%d)" % (sx, sy, ctx.w, ctx.h, ex, ey))
        dx = None if px0 is None or sx is None else sx - px0
        dy = None if py0 is None or sy is None else sy - py0

        def check(seg, ex=ex, ey=ey, dx=dx, dy=dy, conv=conv):
            out = {"coords": conv}
            mm = seg_filter(seg, "msg", msg="WM_MOUSEMOVE")
            ok = any(near(m.get("x"), ex) and near(m.get("y"), ey) for m in mm)
            out["msg"] = verdict(ok, "WM_MOUSEMOVE at (%d,%d)" % (ex, ey), mm, fmt_mousemsg)
            out["cursor"] = cursor_check(ctx, ex, ey)
            if dx == 0 and dy == 0:
                for c in ("raw", "di_buf", "di_state"):
                    out[c] = (SKIP, "no motion (already there)")
            else:
                motion_checks(seg, dx, dy, out)
            return out

        ctx.res.add_all("mouse", item, ctx.wait(mark, check, timeout=1.0))

    # Clicks.
    cx, cy = 200, 150
    for bname, idx, vk, prefix in BUTTONS:
        item = "click %s" % bname
        mark = ctx.log.mark()
        r = ctx.call("click", x=cx, y=cy, button=bname, hold_ms=150, space="px")
        if not r.get("ok"):
            ctx.res.add("mouse", item, "msg", FAIL, "click refused: %s" % r.get("error"))
            continue
        ctx.res.add_all("mouse", item, ctx.wait(mark, button_checker(ctx, idx, vk, prefix, cx, cy, 1), 1.0))

    # Double click.
    item = "double left"
    mark = ctx.log.mark()
    r = ctx.call("click", x=300, y=200, button="left", double=True, hold_ms=50, space="px")
    if not r.get("ok"):
        ctx.res.add("mouse", item, "msg", FAIL, "click refused: %s" % r.get("error"))
    else:
        def dbl(seg):
            out = button_checker(ctx, 0, 0x01, "WM_LBUTTON", 300, 200, 2)(seg)
            d = seg_filter(seg, "msg", msg="WM_LBUTTONDBLCLK")
            out["dblclk"] = verdict(bool(d), "WM_LBUTTONDBLCLK (class has CS_DBLCLKS; posted button "
                                    "messages are not turned into DBLCLK by Windows, the hook must post it)",
                                    seg_filter(seg, "msg", msg="WM_LBUTTONDOWN"), fmt_mousemsg)
            return out

        ctx.res.add_all("mouse", item, ctx.wait(mark, dbl, 1.5))

    # Drag.
    item = "drag left"
    x1, y1, x2, y2 = 100, 100, 300, 200
    px0, py0 = ctx.cursor()
    mark = ctx.log.mark()
    r = ctx.call("drag", x1=x1, y1=y1, x2=x2, y2=y2, button="left", steps=10, space="px")
    if not r.get("ok"):
        ctx.res.add("mouse", item, "msg", FAIL, "drag refused: %s" % r.get("error"))
    else:
        def drag(seg):
            out = {}
            ms = [m for m in seg if m.get("src") == "msg" and str(m.get("msg", "")).startswith("WM_")
                  and m.get("msg") in ("WM_LBUTTONDOWN", "WM_MOUSEMOVE", "WM_LBUTTONUP")]
            ok = ordered(ms, lambda m: m.get("msg") == "WM_LBUTTONDOWN" and near(m.get("x"), x1) and near(m.get("y"), y1),
                         lambda m: m.get("msg") == "WM_MOUSEMOVE" and (m.get("mk", 0) & 1) and near(m.get("x"), x2)
                         and near(m.get("y"), y2))
            ok = ok and any(m.get("msg") == "WM_LBUTTONUP" and near(m.get("x"), x2) and near(m.get("y"), y2) for m in ms)
            out["msg"] = verdict(ok, "LBUTTONDOWN (%d,%d), MOUSEMOVE+MK_LBUTTON (%d,%d), LBUTTONUP (%d,%d)"
                                 % (x1, y1, x2, y2, x2, y2), ms[-6:], fmt_mousemsg)
            out["cursor"] = cursor_check(ctx, x2, y2)
            pr = seg_filter(seg, "poll", what="async")
            ok = ordered(pr, lambda p: p.get("vk") == 1 and p.get("down") is True,
                         lambda p: p.get("vk") == 1 and p.get("down") is False)
            out["async"] = verdict(ok, "VK_LBUTTON down then up", pr, fmt_poll)
            dx = None if px0 is None else x2 - px0
            dy = None if py0 is None else y2 - py0
            motion_checks(seg, dx, dy, out)
            rm = raw_mouse(seg)
            ok = ordered(rm, lambda m: m.get("btnflags", 0) & 0x0001, lambda m: m.get("btnflags", 0) & 0x0002)
            out["raw_btn"] = verdict(ok, "RI_MOUSE_LEFT_BUTTON_DOWN then UP", [m for m in rm if m.get("btnflags")],
                                     fmt_rawmouse)
            dd = seg_filter(seg, "di", dev="mouse", what="data")
            ok = ordered(dd, lambda e: e.get("ofs") == 12 and e.get("data", 0) & 0x80,
                         lambda e: e.get("ofs") == 12 and not e.get("data", 0) & 0x80)
            out["di_btn"] = verdict(ok, "DIMOFS_BUTTON0 0x80 then 0", [e for e in dd if e.get("ofs", 0) >= 12],
                                    fmt_didata)
            return out

        ctx.res.add_all("mouse", item, ctx.wait(mark, drag, 1.5))

    # Scroll.
    item = "scroll"
    mark = ctx.log.mark()
    r = ctx.call("scroll", x=400, y=300, amount=1, space="px")
    checks = ("msg", "raw", "di_buf", "di_state")
    if not r.get("ok"):
        err = str(r.get("error", ""))
        if "not supported" in err.lower() or "not implemented" in err.lower():
            for c in checks:
                ctx.res.add("mouse", item, c, UNSUP, "winseatd: %s" % err)
        else:
            ctx.res.add("mouse", item, "msg", FAIL, "scroll refused: %s" % err)
    else:
        def wheel(seg):
            out = {}
            w = seg_filter(seg, "msg", msg="WM_MOUSEWHEEL")
            out["msg"] = verdict(any(m.get("delta") for m in w), "WM_MOUSEWHEEL with a delta", w, fmt_any)
            rm = raw_mouse(seg)
            out["raw"] = verdict(any(m.get("btnflags", 0) & 0x0400 for m in rm), "RI_MOUSE_WHEEL", rm, fmt_rawmouse)
            dd = seg_filter(seg, "di", dev="mouse", what="data")
            out["di_buf"] = verdict(any(e.get("ofs") == 8 for e in dd), "DIMOFS_Z event", dd, fmt_didata)
            ds = seg_filter(seg, "di", dev="mouse", what="state")
            out["di_state"] = verdict(any(e.get("lz") for e in ds), "lZ != 0", ds, fmt_distate_mouse)
            return out

        ctx.res.add_all("mouse", item, ctx.wait(mark, wheel, 1.0))


def button_checker(ctx: Ctx, idx, vk, prefix, x, y, times):
    down_flag = 1 << (idx * 2)
    up_flag = 1 << (idx * 2 + 1)
    down_msgs = (prefix + "DOWN", prefix + "DBLCLK")

    def check(seg):
        out = {}
        ms = [m for m in seg if m.get("src") == "msg" and str(m.get("msg", "")).startswith(prefix)]
        downs = [m for m in ms if m.get("msg") in down_msgs and near(m.get("x"), x) and near(m.get("y"), y)]
        ups = [m for m in ms if m.get("msg") == prefix + "UP" and near(m.get("x"), x) and near(m.get("y"), y)]
        ok = len(downs) >= times and len(ups) >= times and ordered(
            ms, lambda m: m in downs, lambda m: m in ups)
        out["msg"] = verdict(ok, "%dx %sDOWN+UP at (%d,%d)" % (times, prefix, x, y), ms, fmt_mousemsg)
        out["cursor"] = cursor_check(ctx, x, y)
        pr = seg_filter(seg, "poll", what="async")
        n = sum(1 for p in pr if p.get("vk") == vk and p.get("down") is True)
        ok = n >= times and ordered(pr, lambda p: p.get("vk") == vk and p.get("down") is True,
                                    lambda p: p.get("vk") == vk and p.get("down") is False)
        out["async"] = verdict(ok, "VK %s down then up (%dx)" % (hx(vk), times), pr, fmt_poll)
        rm = [m for m in raw_mouse(seg) if m.get("btnflags")]
        n = sum(1 for m in rm if m.get("btnflags", 0) & down_flag)
        ok = n >= times and ordered(rm, lambda m: m.get("btnflags", 0) & down_flag,
                                    lambda m: m.get("btnflags", 0) & up_flag)
        out["raw"] = verdict(ok, "usButtonFlags %s then %s (%dx)" % (hx(down_flag), hx(up_flag), times), rm,
                             fmt_rawmouse)
        ofs = 12 + idx
        dd = seg_filter(seg, "di", dev="mouse", what="data")
        n = sum(1 for e in dd if e.get("ofs") == ofs and e.get("data", 0) & 0x80)
        ok = n >= times and ordered(dd, lambda e: e.get("ofs") == ofs and e.get("data", 0) & 0x80,
                                    lambda e: e.get("ofs") == ofs and not e.get("data", 0) & 0x80)
        out["di_buf"] = verdict(ok, "DIMOFS_BUTTON%d 0x80 then 0 (%dx)" % (idx, times),
                                [e for e in dd if e.get("ofs", 0) >= 12], fmt_didata)
        ds = seg_filter(seg, "di", dev="mouse", what="state")

        def bdown(e, v):
            b = e.get("buttons") or []
            return len(b) > idx and bool(b[idx]) == v

        n = sum(1 for e in ds if bdown(e, True))
        ok = n >= 1 and ordered(ds, lambda e: bdown(e, True), lambda e: bdown(e, False))
        out["di_state"] = verdict(ok, "rgbButtons[%d] down then up" % idx, ds, fmt_distate_mouse)
        return out

    return check


# ---------------------------------------------------------------------------------------------
# Focus


def sec_focus(ctx: Ctx):
    h, fg_pid = real_foreground()
    other = fg_pid is not None and fg_pid != ctx.pid
    where = "real foreground hwnd=%s pid=%s" % (hx(h) if h else h, fg_pid)
    latest = ctx.log.wait_for(lambda r: r.get("src") == "poll" and r.get("what") == "focus", 2.0)
    for key, fn in (("foreground", "GetForegroundWindow"), ("focus", "GetFocus"), ("active", "GetActiveWindow")):
        if fg_pid is None:
            ctx.res.add("focus", fn, "self", SKIP, "cannot read the real foreground window")
        elif not other:
            ctx.res.add("focus", fn, "self", SKIP,
                        "the probe IS the real foreground window (%s); click another window and rerun "
                        "(the test never changes focus itself)" % where)
        elif latest is None:
            ctx.res.add("focus", fn, "self", FAIL, "no focus record from the probe")
        elif latest.get(key) is True:
            ctx.res.add("focus", fn, "self", PASS)
        else:
            ctx.res.add("focus", fn, "self", FAIL, "%s returned %s, not the probe window (%s)"
                        % (fn, hx(latest.get(key + "_hwnd")), where))

    # wake -> WM_ACTIVATEAPP(TRUE) + WM_ACTIVATE(WA_ACTIVE).
    mark = ctx.log.mark()
    if "wake" in ctx.tools:
        via = "winseatd tool"
        r = ctx.call("wake")
        ok, err = bool(r.get("ok")), r.get("error")
    else:
        via = "hook pipe (winseatd has no wake tool)"
        try:
            reply = pipe_command(ctx.pid, "wake")
            ok, err = reply.startswith("ok"), reply
        except OSError as e:
            ok, err = False, str(e)
    if not ok:
        ctx.res.add("focus", "wake", "activateapp", FAIL, "wake via %s failed: %s" % (via, err))
        return

    def check(seg):
        out = {}
        a = seg_filter(seg, "msg", msg="WM_ACTIVATEAPP")
        out["activateapp"] = verdict(any(m.get("active") is True for m in a),
                                     "WM_ACTIVATEAPP(TRUE) after wake via %s" % via, a, fmt_any)
        b = seg_filter(seg, "msg", msg="WM_ACTIVATE")
        out["activate"] = verdict(any(m.get("state") in (1, 2) for m in b), "WM_ACTIVATE(WA_ACTIVE)", b, fmt_any)
        kf = seg_filter(seg, "msg", msg="WM_KILLFOCUS")
        out["no_killfocus"] = verdict(not kf, "no WM_KILLFOCUS", kf, fmt_any)
        return out

    ctx.res.add_all("focus", "wake", ctx.wait(mark, check, 1.0))


# ---------------------------------------------------------------------------------------------
# Text

TEXTS = [
    ("ascii", "Hello, World! 123"),
    ("russian", "Привет"),
    ("hebrew", "שלום"),
    ("mixed", "abc 123 שלום"),
    ("arabic", "مرحبا بالعالم"),
    ("arabic_harakat", "مَرْحَبًا"),
    ("arabic_digits", "رقم ٤٢ و 42"),
    ("persian_zwnj", "می‌خواهم"),
    ("mixed_rtl", "abc عربي 123 שלום"),
    ("chinese", "你好世界"),
    ("japanese", "こんにちは、カタカナ"),
    ("korean", "안녕하세요"),
    ("thai", "สวัสดีครับ"),
    ("hindi", "नमस्ते दुनिया"),
    ("combining", "é ñ"),
    ("emoji_zwj", "👩‍💻 👍🏽"),
]


def utf16_units(s: str):
    b = s.encode("utf-16-le")
    return [int.from_bytes(b[i:i + 2], "little") for i in range(0, len(b), 2)]


def sec_text(ctx: Ctx):
    for name, text in TEXTS:
        want = utf16_units(text)
        mark = ctx.log.mark()
        r = ctx.call("type_text", text=text, hold_ms=40)
        if not r.get("ok"):
            ctx.res.add("text", name, "wm_char", FAIL, "type_text %s refused by winseatd: %s"
                        % (iso(text), r.get("error")))
            continue

        def check(seg, want=want, text=text):
            got = [c.get("cu") for c in seg_filter(seg, "msg", msg="WM_CHAR")]
            if got == want:
                return {"wm_char": (PASS, "")}
            return {"wm_char": (FAIL, "expected WM_CHAR %s; got %s" % (iso(text), iso(units_to_text(got))))}

        ctx.res.add_all("text", name, ctx.wait(mark, check, 3.0))


# ---------------------------------------------------------------------------------------------
# Main


def check_init(res: Results, log: ProbeLog, bits: int):
    win = log.latest(lambda r: r.get("src") == "init" and r.get("what") == "window")
    if win is None:
        res.add("setup", "probe", "window", FAIL, "no init record")
        return None
    res.add("setup", "probe", "window", PASS)
    res.add("setup", "probe", "bits", PASS if win.get("bits") == bits else FAIL,
            "" if win.get("bits") == bits else "probe is %s-bit" % win.get("bits"))
    cw, ch = win.get("client_w"), win.get("client_h")
    res.add("setup", "probe", "client 800x600", PASS if (cw, ch) == (800, 600) else FAIL,
            "" if (cw, ch) == (800, 600) else "client area is %sx%s (DPI scaling?)" % (cw, ch))
    ri = log.latest(lambda r: r.get("src") == "init" and r.get("what") == "raw_input")
    ok = ri is not None and ri.get("ok") is True
    res.add("setup", "probe", "raw_input", PASS if ok else FAIL, "" if ok else "RegisterRawInputDevices: %s" % ri)
    for dev in ("kbd", "mouse"):
        d = log.latest(lambda r, dev=dev: r.get("src") == "di" and r.get("what") == "init" and r.get("dev") == dev)
        good = d is not None and all(str(d.get(k, "0x8")).startswith("0x0") for k in ("create", "format", "bufsize"))
        res.add("setup", "probe", "dinput " + dev, PASS if good else FAIL, "" if good else fmt_any(d) if d else "no record")
    return win


def main() -> int:
    ap = argparse.ArgumentParser(description="Winseat end-to-end test (winseatd + winseat-probe).")
    ap.add_argument("--bits", type=int, choices=(32, 64), required=True)
    ap.add_argument("--bin-dir", type=Path, help="default: target/<triple>/release")
    ap.add_argument("--keep", action="store_true", help="leave winseatd and the probe running")
    ap.add_argument("--only", default="keys,mouse,focus,text", help="comma list of sections")
    ap.add_argument("--keys", default="", help="comma list of key names (default: the whole key table)")
    ap.add_argument("--hold", type=int, default=150, help="tap hold in ms (default 150)")
    args = ap.parse_args()

    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    except (AttributeError, ValueError):
        pass

    bin_dir = args.bin_dir or (REPO / "target" / TRIPLES[args.bits] / "release")
    exes = {n: bin_dir / n for n in ("winseatd.exe", "winseat-probe.exe", "winseat_hook.dll")}
    missing = [str(p) for p in exes.values() if not p.is_file()]
    if missing:
        print("missing: %s\nbuild first: cargo build --release --target %s" % (", ".join(missing), TRIPLES[args.bits]))
        return 2

    keys = parse_key_table(PROTO_LIB)
    if args.keys:
        wanted = [k.strip().lower() for k in args.keys.split(",") if k.strip()]
        table = {k[0]: k for k in keys}
        unknown = [k for k in wanted if k not in table]
        if unknown:
            print("unknown key names: %s" % ", ".join(unknown))
            return 2
        keys = [table[k] for k in wanted]
    sections = [s.strip() for s in args.only.split(",") if s.strip()]

    res = Results()
    work = Path(tempfile.mkdtemp(prefix="winseat-e2e-%d-" % args.bits))
    procs = []
    files = []
    pid = None
    port, token = free_port(), secrets.token_hex(16)
    try:
        d_log = open(work / "winseatd.log", "wb")
        files.append(d_log)
        wd = subprocess.Popen([str(exes["winseatd.exe"]), "serve", "--port", str(port), "--token", token],
                              stdout=d_log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        procs.append(wd)
        api = Api(port, token)
        if not api.wait_health(15):
            res.add("setup", "winseatd", "health", FAIL, "no answer on port %d (see %s)" % (port, work / "winseatd.log"))
            return finish(res, work, procs, files, args, port, token, pid)
        res.add("setup", "winseatd", "health", PASS)
        tl = api.get("/v1/tools")
        tools = set()
        for t in tl.get("tools", []) if isinstance(tl.get("tools"), list) else []:
            if isinstance(t, dict) and "name" in t:
                tools.add(t["name"])

        log_path = work / "probe.jsonl"
        p_log = open(work / "probe.stderr.txt", "wb")
        files.append(p_log)
        pr = subprocess.Popen([str(exes["winseat-probe.exe"]), "--out", str(log_path)],
                              stdout=p_log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        procs.append(pr)
        pid = pr.pid
        log = ProbeLog(log_path)
        if log.wait_for(lambda r: r.get("src") == "init" and r.get("what") == "ready", 15) is None:
            res.add("setup", "probe", "window", FAIL, "probe did not start (see %s)" % work)
            return finish(res, work, procs, files, args, port, token, pid)
        win = check_init(res, log, args.bits)
        size = (win.get("client_w", 800), win.get("client_h", 600)) if win else (800, 600)

        att = api.call("attach", {"pid": pid})
        if not att.get("ok"):
            res.add("setup", "winseatd", "attach", FAIL, str(att.get("error")))
            return finish(res, work, procs, files, args, port, token, pid)
        res.add("setup", "winseatd", "attach", PASS, "")
        app_id = att["app_id"]
        sz = att.get("size") or {}
        same = (sz.get("width"), sz.get("height")) == size
        res.add("setup", "winseatd", "size", PASS if same else FAIL,
                "" if same else "winseatd sees client %sx%s, the app %dx%d (DPI awareness differs?)"
                % (sz.get("width"), sz.get("height"), size[0], size[1]))
        so = api.call("set_owner", {"app_id": app_id, "owner": "agent"})
        res.add("setup", "winseatd", "set_owner agent", PASS if so.get("ok") else FAIL, str(so.get("error") or ""))
        time.sleep(1.0)
        st = api.call("state", {"app_id": app_id})
        ff = st.get("focus_faked") is True
        res.add("setup", "winseatd", "focus_faked", PASS if ff else FAIL, "" if ff else fmt_any(st))

        ctx = Ctx(api, log, res, app_id, pid, size, tools, args)
        runners = {
            "keys": lambda: sec_keys(ctx, keys),
            "mouse": lambda: sec_mouse(ctx),
            "focus": lambda: sec_focus(ctx),
            "text": lambda: sec_text(ctx),
        }
        for s in sections:
            fn = runners.get(s)
            if fn is None:
                res.add("setup", "args", "section " + s, FAIL, "unknown section")
                continue
            print("running %s ..." % s, flush=True)
            try:
                fn()
            except Exception as e:  # report, never crash half-way
                res.add(s, "(exception)", "run", FAIL, "%s: %s | %s" % (
                    type(e).__name__, e, traceback.format_exc().strip().splitlines()[-2:]))
        if log.bad:
            res.add("setup", "probe", "log lines parse", FAIL, "%d unparsable lines in %s" % (log.bad, log_path))
        return finish(res, work, procs, files, args, port, token, pid)
    except Exception:
        traceback.print_exc()
        res.add("setup", "runner", "exception", FAIL, traceback.format_exc().strip().splitlines()[-1])
        return finish(res, work, procs, files, args, port, token, pid)


def finish(res: Results, work: Path, procs, files, args, port, token, pid) -> int:
    if args.keep:
        print("\n--keep: left running: winseatd on 127.0.0.1:%d (token %s), probe pid %s" % (port, token, pid))
    else:
        for p in reversed(procs):
            try:
                p.terminate()
                p.wait(timeout=5)
            except (OSError, subprocess.TimeoutExpired):
                pass
    for f in files:
        try:
            f.close()
        except OSError:
            pass
    res.print_report(sys.stdout)
    hook_log = Path(os.environ.get("TEMP", tempfile.gettempdir())) / ("winseat-%s.log" % pid)
    print("logs: %s (probe.jsonl, winseatd.log); hook log: %s" % (work, hook_log))
    return 1 if res.count(FAIL) else 0


if __name__ == "__main__":
    sys.exit(main())
