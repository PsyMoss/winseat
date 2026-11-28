"""Low-level client for winseat_hook.dll's named pipe (no winseatd needed).

Protocol (SPEC.md): text over ``\\\\.\\pipe\\winseat-<pid>``, one command line out
(``"...\\n"``), one reply line in: ``ok``, ``ok <data>`` or ``err <reason>``. A hook from before
the VInput -> Winseat rename serves ``\\\\.\\pipe\\vinput-<pid>``; that name is tried when the
new one does not exist.

    from winseat.pipe import PipeClient
    with PipeClient(pid) as p:
        p.mode("bot"); p.wake()
        p.move(320, 240); p.click("left")
        p.type_text("Hi שלום")      # ASCII as key taps, the rest as WM_CHAR
        p.scroll(-2)

The connection is kept open between commands. If the server closed it after the previous
reply, the next write fails before anything is delivered, so the client reconnects once and
resends. A connection lost after the command was written is NOT retried (the command may
already have run) and raises :class:`~winseat.errors.WinseatError`.
"""

import io
import time
from typing import Dict, Optional, Tuple, Union

from .errors import NotFound, WinseatError

__all__ = ["PipeClient", "pipe_name", "legacy_pipe_name"]

ERROR_FILE_NOT_FOUND = 2
ERROR_PIPE_BUSY = 231

_MAX_REPLY = 65536


def pipe_name(pid: int) -> str:
    return r"\\.\pipe\winseat-%d" % int(pid)


def legacy_pipe_name(pid: int) -> str:
    return r"\\.\pipe\vinput-%d" % int(pid)


def _us_keys() -> Dict[str, Tuple[bool, str]]:
    """char -> (shift, key name) for what a US layout types with key presses."""
    m: Dict[str, Tuple[bool, str]] = {}
    for c in "abcdefghijklmnopqrstuvwxyz":
        m[c] = (False, c)
        m[c.upper()] = (True, c)
    for c in "0123456789":
        m[c] = (False, c)
    for c, k in zip("!@#$%^&*()", "1234567890"):
        m[c] = (True, k)
    plain = {" ": "space", "\n": "enter", "\t": "tab", "-": "minus", "=": "equals",
             "[": "lbracket", "]": "rbracket", ";": "semicolon", "'": "apostrophe",
             "`": "grave", "\\": "backslash", ",": "comma", ".": "period", "/": "slash"}
    shifted = {"_": "minus", "+": "equals", "{": "lbracket", "}": "rbracket", ":": "semicolon",
               '"': "apostrophe", "~": "grave", "|": "backslash", "<": "comma", ">": "period",
               "?": "slash"}
    for c, k in plain.items():
        m[c] = (False, k)
    for c, k in shifted.items():
        m[c] = (True, k)
    return m


_US_KEYS = _us_keys()


def _hold(hold_ms: Optional[int]) -> str:
    return "" if hold_ms is None else " %d" % int(hold_ms)


class PipeClient:
    """Direct connection to the hook inside process ``pid``."""

    def __init__(self, pid: int, timeout: float = 5.0) -> None:
        self._f: Optional[io.FileIO] = None
        self.pid: int = int(pid)
        self.path: str = pipe_name(self.pid)
        self.timeout: float = timeout

    def __repr__(self) -> str:
        return "PipeClient(pid=%d, path=%r)" % (self.pid, self.path)

    # -- connection --------------------------------------------------------------------------

    def _connect(self) -> None:
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                self._f = io.FileIO(self.path, "r+")
                return
            except OSError as e:
                win = getattr(e, "winerror", None)
                if win == ERROR_PIPE_BUSY and time.monotonic() < deadline:
                    time.sleep(0.05)
                    continue
                if win == ERROR_FILE_NOT_FOUND or isinstance(e, FileNotFoundError):
                    legacy = legacy_pipe_name(self.pid)
                    if self.path != legacy:
                        try:
                            self._f = io.FileIO(legacy, "r+")
                            self.path = legacy
                            return
                        except OSError:
                            pass
                    raise NotFound(
                        "not_found",
                        "%s not found: winseat_hook.dll is not injected into pid %d "
                        "(run: winseat inject --pid %d, or attach via winseatd)"
                        % (self.path, self.pid, self.pid),
                    ) from e
                raise WinseatError("pipe", "cannot open %s: %s" % (self.path, e)) from e

    def close(self) -> None:
        f = self._f
        self._f = None
        if f is not None:
            try:
                f.close()
            except OSError:
                pass

    def __enter__(self) -> "PipeClient":
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def __del__(self) -> None:
        try:
            self.close()
        except Exception:
            pass

    def _write_all(self, data: bytes) -> None:
        assert self._f is not None
        view = memoryview(data)
        while view:
            n = self._f.write(view)
            if n is None or n <= 0:
                raise OSError("short write to %s" % self.path)
            view = view[n:]

    def _read_line(self) -> str:
        assert self._f is not None
        buf = bytearray()
        while True:
            chunk = self._f.read(4096)
            if not chunk:  # server closed the pipe
                break
            buf += chunk
            nl = buf.find(b"\n")
            if nl >= 0:
                del buf[nl:]
                break
            if len(buf) > _MAX_REPLY:
                raise WinseatError("pipe", "reply longer than 64 KiB without a newline")
        if not buf:
            raise WinseatError("pipe", "%s closed without a reply" % self.path)
        return buf.decode("utf-8", "replace").rstrip("\r")

    # -- raw command -------------------------------------------------------------------------

    def command(self, line: str) -> str:
        """Send one raw command line, return the data after ``ok`` (``""`` for a bare ``ok``).
        An ``err ...`` reply raises ``WinseatError(code="hook_error")``."""
        line = str(line).rstrip("\r\n")
        if "\n" in line or "\r" in line:
            raise ValueError("command must be a single line")
        data = (line + "\n").encode("utf-8")

        for attempt in (0, 1):
            if self._f is None:
                self._connect()
            try:
                self._write_all(data)
                break
            except OSError as e:
                # Nothing was delivered: the server dropped the previous connection.
                self.close()
                if attempt == 1:
                    raise WinseatError("pipe", "write to %s failed: %s" % (self.path, e)) from e

        try:
            reply = self._read_line()
        except OSError as e:
            self.close()
            raise WinseatError("pipe", "read from %s failed: %s" % (self.path, e)) from e
        except WinseatError:
            self.close()
            raise

        if reply == "ok":
            return ""
        if reply.startswith("ok "):
            return reply[3:]
        if reply == "err" or reply.startswith("err "):
            raise WinseatError("hook_error", "%s -> %s" % (line, reply))
        raise WinseatError("bad_reply", "%s -> unexpected reply %r" % (line, reply))

    # -- protocol helpers --------------------------------------------------------------------

    def mode(self, m: str) -> str:
        """``bot``, ``human`` or ``auto``."""
        return self.command("mode %s" % m)

    def move(self, x: int, y: int) -> str:
        """Virtual cursor to client-area pixel (x, y)."""
        return self.command("move %d %d" % (int(x), int(y)))

    def down(self, button: str = "left") -> str:
        return self.command("down %s" % button)

    def up(self, button: str = "left") -> str:
        return self.command("up %s" % button)

    def click(self, button: str = "left", hold_ms: Optional[int] = None) -> str:
        return self.command("click %s%s" % (button, _hold(hold_ms)))

    def key_down(self, key: str) -> str:
        """key: name (a, f1, esc, shift, ...), ``vk:<n>`` or ``dik:<n>``."""
        return self.command("key_down %s" % key)

    def key_up(self, key: str) -> str:
        return self.command("key_up %s" % key)

    def tap(self, key: str, hold_ms: Optional[int] = None) -> str:
        return self.command("tap %s%s" % (key, _hold(hold_ms)))

    def char(self, cp: Union[int, str]) -> str:
        """One Unicode character as WM_CHAR: a code point (int) or a 1-character str.
        No key state changes (games that only poll keys will not see it)."""
        if isinstance(cp, str):
            if len(cp) != 1:
                raise ValueError("char() takes one character, got %r" % cp)
            cp = ord(cp)
        cp = int(cp)
        if not (1 <= cp <= 0x10FFFF) or 0xD800 <= cp <= 0xDFFF:
            raise ValueError("bad code point U+%04X" % cp)
        return self.command("char U+%04X" % cp)

    def type_text(self, s: str, hold_ms: Optional[int] = None, delay: float = 0.0) -> None:
        """Type text in logical order (never reordered): ASCII a US layout types with keys goes
        as key taps (Shift held for shifted characters), ``\\n`` = enter, ``\\t`` = tab, ``\\r``
        is skipped; every other character (Hebrew, Russian, emoji, ...) goes as
        ``char U+XXXX``. ``delay``: seconds between characters."""
        shift_down = False
        try:
            for i, c in enumerate(str(s)):
                if c == "\r":
                    continue
                if i and delay:
                    time.sleep(delay)
                stroke = _US_KEYS.get(c)
                want_shift = bool(stroke and stroke[0])
                if want_shift != shift_down:
                    (self.key_down if want_shift else self.key_up)("shift")
                    shift_down = want_shift
                if stroke:
                    self.tap(stroke[1], hold_ms)
                else:
                    self.char(c)
        finally:
            if shift_down:
                self.key_up("shift")

    def wheel(self, delta: int, horizontal: bool = False) -> str:
        """Raw wheel delta at the virtual cursor (120 = one notch; positive = up/away, or right
        when horizontal)."""
        return self.command("wheel %d%s" % (int(delta), " h" if horizontal else ""))

    def scroll(self, notches: int, horizontal: bool = False) -> str:
        """Scroll whole notches at the virtual cursor (positive = up/away)."""
        return self.wheel(int(notches) * 120, horizontal)

    def wake(self) -> str:
        return self.command("wake")

    def state(self) -> Dict[str, Union[int, str]]:
        """Parse ``ok mode=bot x=1 y=2 ...`` into a dict; numeric values become int
        (``hwnd`` is parsed as hex)."""
        out: Dict[str, Union[int, str]] = {}
        for tok in self.command("state").split():
            k, sep, v = tok.partition("=")
            if not sep:
                continue
            try:
                out[k] = int(v, 16) if k == "hwnd" else int(v)
            except ValueError:
                out[k] = v
        return out
