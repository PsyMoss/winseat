"""Winseat panel: a small window listing every attached app, who owns it and its counters.

    python -m winseat.panel [--top] [--port N] [--token-file PATH] [--interval-ms 1000]

tkinter only (stdlib). It finds winseatd like ``winseatd status`` does (:func:`winseat.discover`)
and asks ``status`` once a second. Clicking ``agent | auto | you`` on a row calls ``set_owner``.

Made to stay on screen for hours: black background, dim colours, nothing filled or animated.
Burn-in care: the content moves by 1-2 px every 3 minutes, and after a minute without any change
(and no mouse over the window) every colour is dimmed to about half until something changes.
"""

import argparse
import json
import os
import sys
import threading
import time
import unicodedata
from typing import Any, Dict, List, Optional, Sequence, Tuple

from .discover import Discovered, discover, token_dir
from .errors import WinseatError

__all__ = ["main"]

# Colours of the approved design.
BG = "#000000"
BORDER = "#141d20"
DIVIDER = "#1c2528"
NAME = "#8ea6a5"
FAINT = "#46595b"
VALUE = "#62797a"
ACCENT = "#3d6a5f"
YOU = "#7fa898"
YOU_LINE = "#4b7d70"
DOT = "#2f5d52"

WIDTH = 440
PAD = 12
SHIFT_EVERY_S = 180.0
# Small offsets the content cycles through (burn-in care).
OFFSETS: Sequence[Tuple[int, int]] = ((0, 0), (1, 0), (1, 1), (0, 1), (2, 1), (1, 2))
DIM_AFTER_S = 60.0
DIM_FACTOR = 0.5
GAP = "   "
# Switch label -> set_owner value.
OWNERS: Sequence[Tuple[str, str]] = (("agent", "agent"), ("auto", "auto"), ("you", "human"))
BACKENDS = {"hook": "hook", "seat": "off-screen seat", "cgevent": "CGEvent"}


# -- pure helpers (unit tested) --------------------------------------------------------------


def blend(color: str, factor: float) -> str:
    """``#rrggbb`` moved toward black: factor 1 = unchanged, 0 = black."""
    c = color.lstrip("#")
    rgb = [int(c[i:i + 2], 16) for i in (0, 2, 4)]
    return "#" + "".join("%02x" % max(0, min(255, round(v * factor))) for v in rgb)


def is_rtl(text: str) -> bool:
    """Does the text start (first strong character) right-to-left, as Hebrew or Arabic?"""
    for ch in text:
        d = unicodedata.bidirectional(ch)
        if d in ("R", "AL"):
            return True
        if d == "L":
            return False
    return False


def app_name(app: Dict[str, Any]) -> str:
    """Title, else the exe without ``.exe``, else the app_id."""
    title = (app.get("title") or "").strip()
    if title:
        return title
    exe = app.get("exe") or ""
    if exe:
        return exe[:-4] if exe.lower().endswith(".exe") else exe
    return str(app.get("app_id", "?"))


def file_line(app: Dict[str, Any]) -> str:
    """``exe · 32-bit · hook`` from whatever is known."""
    parts = []
    if app.get("exe"):
        parts.append(str(app["exe"]))
    if app.get("bits"):
        parts.append("%s-bit" % app["bits"])
    backend = app.get("backend")
    if backend:
        parts.append(BACKENDS.get(backend, str(backend)))
    return " · ".join(parts)


def counter_parts(app: Dict[str, Any]) -> List[Tuple[str, str]]:
    """``[(label, value)]`` of the counters line; the cursor only when the game reports it."""
    rate = app.get("actions_per_s") or 0
    parts = [
        ("act/s", "%.1f" % float(rate)),
        ("queue", str(app.get("queue", 0))),
        ("clicks", "%s/%s" % (app.get("clicks_delivered", 0), app.get("clicks", 0))),
    ]
    cur = app.get("game_cursor")
    if isinstance(cur, (list, tuple)) and len(cur) == 2:
        parts.append(("cursor", "%s %s" % (cur[0], cur[1])))
    return parts


def counters_text(parts: List[Tuple[str, str]]) -> str:
    return GAP.join("%s %s" % p for p in parts)


def yours_until_leave(app: Dict[str, Any]) -> bool:
    """An auto window the person has right now (the agent gets it back when they leave)."""
    return app.get("owner") == "auto" and app.get("owner_now") == "human"


def windows_label(n: int) -> str:
    return "1 window" if n == 1 else "%d windows" % n


def burn_offset(elapsed_s: float) -> Tuple[int, int]:
    """Offset of the content after ``elapsed_s`` seconds: the next one every 3 minutes."""
    return OFFSETS[int(max(0.0, elapsed_s) // SHIFT_EVERY_S) % len(OFFSETS)]


def should_dim(now: float, last_change: float, mouse_over: bool) -> bool:
    return not mouse_over and now - last_change >= DIM_AFTER_S


def signature(status: Optional[Dict[str, Any]]) -> str:
    """Compares two replies: any difference counts as a change (wakes the panel up)."""
    return json.dumps(status, sort_keys=True, ensure_ascii=False)


def position_file() -> str:
    """``panel.json`` next to the token files."""
    return os.path.join(token_dir() or os.path.expanduser("~"), "panel.json")


def load_position(path: str) -> Optional[Tuple[int, int]]:
    try:
        with open(path, "r", encoding="utf-8") as f:
            v = json.load(f)
        x, y = v["x"], v["y"]
        if isinstance(x, int) and isinstance(y, int) and not isinstance(x, bool) and not isinstance(y, bool):
            return x, y
    except (OSError, ValueError, KeyError, TypeError):
        pass
    return None


def save_position(path: str, x: int, y: int) -> None:
    try:
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
        tmp = path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump({"x": int(x), "y": int(y)}, f)
        os.replace(tmp, path)
    except OSError:
        pass  # Only a convenience: the panel works without it.


# -- the window ------------------------------------------------------------------------------


class Panel:
    def __init__(self, tk: Any, root: Any, args: argparse.Namespace) -> None:
        import tkinter.font as tkfont

        self.tk = tk
        self.root = root
        self.args = args
        root.title("Winseat")
        root.configure(bg=BORDER)  # 1 px frame around the canvas = the outer border
        root.resizable(False, False)
        if args.top:
            root.attributes("-topmost", True)
        self.canvas = tk.Canvas(root, width=WIDTH - 2, height=100, bg=BG, highlightthickness=0, bd=0)
        self.canvas.pack(padx=1, pady=1)

        sans = "Segoe UI" if sys.platform == "win32" else tkfont.nametofont("TkDefaultFont").actual("family")
        mono = "Consolas" if sys.platform == "win32" else tkfont.nametofont("TkFixedFont").actual("family")
        # Negative sizes are pixels.
        self.f_name = tkfont.Font(family=sans, size=-13)
        self.f_small = tkfont.Font(family=sans, size=-11)
        self.f_mono = tkfont.Font(family=mono, size=-11)

        self.lock = threading.Lock()
        self.status: Optional[Dict[str, Any]] = None
        self.port: Optional[int] = None
        self.found: Optional[Discovered] = None
        self.wake = threading.Event()

        now = time.monotonic()
        self.started = now
        self.last_change = now
        self.last_sig: Optional[str] = None
        self.drawn: Optional[Tuple[Any, ...]] = None
        self.mouse_over = False
        self.height = 0

        self.pos_path = position_file()
        pos = load_position(self.pos_path)
        if pos is not None:
            root.geometry("+%d+%d" % pos)
        root.bind("<Enter>", self.on_enter)
        root.bind("<Leave>", self.on_leave)
        root.protocol("WM_DELETE_WINDOW", self.on_close)

        threading.Thread(target=self.poll_loop, name="winseat-panel-poll", daemon=True).start()
        root.after(100, self.tick)

    # -- data (background thread) --

    def poll_loop(self) -> None:
        interval = max(0.2, self.args.interval_ms / 1000.0)
        while True:
            status, port = None, None
            try:
                if self.found is not None:
                    try:
                        status, port = self.found.client.status(), self.found.port
                    except WinseatError:
                        self.found = None
                if status is None:
                    self.found = discover(port=self.args.port, token_file=self.args.token_file)
                    status, port = self.found.status, self.found.port
            except WinseatError:
                status, port = None, None
            with self.lock:
                self.status, self.port = status, port
            self.wake.wait(interval)
            self.wake.clear()

    def set_owner(self, app_id: str, owner: str) -> None:
        found = self.found
        if found is None:
            return

        def run() -> None:
            try:
                found.client.set_owner(app_id, owner)
            except WinseatError as e:
                print("winseat panel: set_owner %s %s: %s" % (app_id, owner, e), file=sys.stderr)
            self.wake.set()

        threading.Thread(target=run, daemon=True).start()

    # -- events (Tk thread) --

    def on_enter(self, _e: Any = None) -> None:
        self.mouse_over = True
        self.last_change = time.monotonic()

    def on_leave(self, _e: Any = None) -> None:
        self.mouse_over = False
        self.last_change = time.monotonic()

    def on_close(self) -> None:
        save_position(self.pos_path, self.root.winfo_x(), self.root.winfo_y())
        self.root.destroy()

    def tick(self) -> None:
        with self.lock:
            status, port = self.status, self.port
        now = time.monotonic()
        sig = signature(status)
        if sig != self.last_sig:
            self.last_sig = sig
            self.last_change = now
        dim = should_dim(now, self.last_change, self.mouse_over)
        offset = burn_offset(now - self.started)
        key = (sig, port, dim, offset)
        if key != self.drawn:
            self.drawn = key
            self.draw(status, port, dim, offset)
        self.root.after(250, self.tick)

    # -- drawing --

    def draw(self, status: Optional[Dict[str, Any]], port: Optional[int], dim: bool, offset: Tuple[int, int]) -> None:
        c = self.canvas
        c.delete("all")
        col = (lambda h: blend(h, DIM_FACTOR)) if dim else (lambda h: h)
        ox, oy = offset
        # The canvas is WIDTH - 2 wide (1 px border on each side).
        left, right = PAD + ox, WIDTH - 2 - PAD + ox
        name_ls = self.f_name.metrics("linespace")
        small_ls = self.f_small.metrics("linespace")

        y = PAD + oy
        apps = list((status or {}).get("apps") or [])
        c.create_text(left, y, text="Winseat", anchor="nw", fill=col(NAME), font=self.f_name)
        dx = left + self.f_name.measure("Winseat") + 8
        cy = y + name_ls // 2
        c.create_oval(dx, cy - 3, dx + 6, cy + 3, fill=col(DOT), outline="")
        if status is not None:
            c.create_text(right, y + (name_ls - small_ls) // 2, text=windows_label(len(apps)),
                          anchor="ne", fill=col(FAINT), font=self.f_small)
        y += name_ls + 10
        c.create_line(0, y, WIDTH, y, fill=col(DIVIDER))

        if status is None:
            y += 12
            c.create_text(left, y, text="winseatd not running", anchor="nw", fill=col(FAINT), font=self.f_small)
            y += small_ls + 12
        else:
            for app in apps:
                y = self.draw_row(app, left, right, y, col)
                c.create_line(0, y, WIDTH, y, fill=col(DIVIDER))

        y += 8
        dev = (status or {}).get("devices") or {}
        if status is not None:
            c.create_text(left, y, text="mice %s%skeyboards %s" % (dev.get("mice", 0), GAP, dev.get("keyboards", 0)),
                          anchor="nw", fill=col(FAINT), font=self.f_small)
            c.create_text(right, y, text="127.0.0.1:%s" % port, anchor="ne", fill=col(FAINT), font=self.f_small)
        y += small_ls + PAD - oy

        h = y + 2
        if h != self.height:
            self.height = h
            c.configure(height=h - 2)
            self.root.geometry("%dx%d" % (WIDTH, h))

    def draw_row(self, app: Dict[str, Any], left: int, right: int, y: int, col: Any) -> int:
        c = self.canvas
        name_ls = self.f_name.metrics("linespace")
        small_ls = self.f_small.metrics("linespace")
        mono_ls = self.f_mono.metrics("linespace")
        y0 = y + 10

        # Owner switch on the right: "agent | auto | you", plain text, the chosen one underlined.
        owner = app.get("owner")
        app_id = str(app.get("app_id", ""))
        sep = " | "
        labels = [label for label, _ in OWNERS]
        total = sum(self.f_small.measure(t) for t in labels) + 2 * self.f_small.measure(sep)
        x = right - total
        sy = y0 + (name_ls - small_ls) // 2
        switch_left = x
        for i, (label, value) in enumerate(OWNERS):
            if i:
                c.create_text(x, sy, text=sep, anchor="nw", fill=col(FAINT), font=self.f_small)
                x += self.f_small.measure(sep)
            w = self.f_small.measure(label)
            chosen = owner == value
            you = value == "human"
            fill = (YOU if you else NAME) if chosen else FAINT
            tag = "own-%s-%s" % (app_id, value)
            # Click area a little larger than the word (black on black: invisible, but clickable).
            c.create_rectangle(x - 2, sy - 2, x + w + 2, sy + small_ls + 3, outline="", fill=BG, tags=(tag,))
            c.create_text(x, sy, text=label, anchor="nw", fill=col(fill), font=self.f_small, tags=(tag,))
            if chosen:
                uy = sy + small_ls + 1
                c.create_line(x, uy, x + w, uy, fill=col(YOU_LINE if you else ACCENT))
            c.tag_bind(tag, "<Button-1>", lambda _e, a=app_id, v=value: self.set_owner(a, v))
            x += w
        if owner == "agent":
            c.create_text(switch_left - 10, sy, text="■", anchor="ne", fill=col(ACCENT), font=self.f_small)

        # Name: per-paragraph direction, so a Hebrew title sits at the right end of its column.
        name_w = switch_left - 24 - left
        name = self.fit(app_name(app), self.f_name, name_w)
        if is_rtl(name):
            c.create_text(left + name_w, y0, text=name, anchor="ne", fill=col(NAME), font=self.f_name)
        else:
            c.create_text(left, y0, text=name, anchor="nw", fill=col(NAME), font=self.f_name)

        y1 = y0 + name_ls + 4
        c.create_text(left, y1, text=self.fit(file_line(app), self.f_small, right - left),
                      anchor="nw", fill=col(FAINT), font=self.f_small)

        y2 = y1 + small_ls + 2
        parts = counter_parts(app)
        hint = "yours until you leave" if yours_until_leave(app) else ""
        width = right - left
        line = lambda p: counters_text(p) + (GAP + hint if hint else "")  # noqa: E731
        # Too wide for the row: the cursor goes first.
        if self.f_mono.measure(line(parts)) > width and parts and parts[-1][0] == "cursor":
            parts = parts[:-1]
        x = left
        for i, (label, value) in enumerate(parts):
            if i:
                x += self.f_mono.measure(GAP)
            c.create_text(x, y2, text=label, anchor="nw", fill=col(FAINT), font=self.f_mono)
            x += self.f_mono.measure(label + " ")
            c.create_text(x, y2, text=value, anchor="nw", fill=col(VALUE), font=self.f_mono)
            x += self.f_mono.measure(value)
        if hint:
            x += self.f_mono.measure(GAP)
            c.create_text(x, y2, text=hint, anchor="nw", fill=col(ACCENT), font=self.f_mono)
        return y2 + mono_ls + 10

    @staticmethod
    def fit(text: str, font: Any, width: int) -> str:
        """Cut ``text`` (logical order, never reordered) with an ellipsis to fit ``width`` px."""
        if font.measure(text) <= width:
            return text
        while text and font.measure(text + "…") > width:
            text = text[:-1]
        return text + "…"


def main(argv: Optional[Sequence[str]] = None) -> int:
    p = argparse.ArgumentParser(prog="python -m winseat.panel", description="Winseat status panel")
    p.add_argument("--top", action="store_true", help="keep the panel above other windows")
    p.add_argument("--port", type=int, help="port of the winseatd to show (default: found)")
    p.add_argument("--token-file", help="token file of that winseatd")
    p.add_argument("--interval-ms", type=int, default=1000, help="refresh interval (default 1000)")
    args = p.parse_args(argv)
    import tkinter as tk

    root = tk.Tk()
    Panel(tk, root, args)
    root.mainloop()
    return 0


if __name__ == "__main__":
    sys.exit(main())
