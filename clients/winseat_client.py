"""Tiny client for winseat_hook.dll (stdlib only).

Protocol (SPEC.md): text over \\\\.\\pipe\\winseat-<pid>, one command line out ("...\\n"),
one reply line in: "ok", "ok <data>" or "err <reason>".

    from winseat_client import Winseat
    vi = Winseat(pid)
    vi.mode("bot"); vi.wake()
    vi.move(320, 240); vi.click("left")
    vi.tap("i")
    vi.type_text("Hi שלום")         # ASCII as key taps, the rest as WM_CHAR
    vi.scroll(-2)                    # two wheel notches down at the virtual cursor
    print(vi.state())

The connection is kept open between commands. If the server closed it after the previous
reply, the next write fails before anything is delivered, so the client reconnects once and
resends. A connection lost after the command was written is NOT retried (the command may
already have run) and raises WinseatError.
"""

import sys
import time

ERROR_FILE_NOT_FOUND = 2
ERROR_PIPE_BUSY = 231
ERROR_NO_DATA = 232          # pipe is being closed
ERROR_BROKEN_PIPE = 109
ERROR_PIPE_NOT_CONNECTED = 233


class WinseatError(Exception):
    """Raised on an 'err ...' reply or when the pipe cannot be used."""


def _us_keys():
    """char -> (shift, key name) for what a US layout types with key presses."""
    m = {}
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


class Winseat:
    def __init__(self, pid, timeout=5.0):
        self._f = None
        self.pid = int(pid)
        self.path = r"\\.\pipe\winseat-%d" % self.pid
        self.timeout = timeout

    # -- connection --------------------------------------------------------------------------

    def _connect(self):
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                self._f = open(self.path, "r+b", buffering=0)
                return
            except OSError as e:
                win = getattr(e, "winerror", None)
                if win == ERROR_PIPE_BUSY and time.monotonic() < deadline:
                    time.sleep(0.05)
                    continue
                if win == ERROR_FILE_NOT_FOUND or isinstance(e, FileNotFoundError):
                    # A hook from before the VInput -> Winseat rename serves only the old name.
                    legacy = r"\\.\pipe\vinput-%d" % self.pid
                    if self.path != legacy:
                        try:
                            self._f = open(legacy, "r+b", buffering=0)
                            self.path = legacy
                            return
                        except OSError:
                            pass
                    raise WinseatError(
                        "%s not found: winseat_hook.dll is not injected into pid %d "
                        "(run: winseat inject --pid %d)" % (self.path, self.pid, self.pid)
                    ) from e
                raise WinseatError("cannot open %s: %s" % (self.path, e)) from e

    def close(self):
        if self._f is not None:
            try:
                self._f.close()
            except OSError:
                pass
            self._f = None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def __del__(self):
        self.close()

    def _write_all(self, data):
        view = memoryview(data)
        while view:
            n = self._f.write(view)
            if n is None or n <= 0:
                raise OSError("short write to %s" % self.path)
            view = view[n:]

    def _read_line(self):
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
            if len(buf) > 65536:
                raise WinseatError("reply longer than 64 KiB without a newline")
        if not buf:
            raise WinseatError("%s closed without a reply" % self.path)
        return buf.decode("utf-8", "replace").rstrip("\r")

    # -- raw command -------------------------------------------------------------------------

    def command(self, line):
        """Send one raw command line, return the data after 'ok' ('' for a bare 'ok')."""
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
            except (BrokenPipeError, OSError) as e:
                # Nothing was delivered: the server dropped the previous connection.
                self.close()
                if attempt == 1:
                    raise WinseatError("write to %s failed: %s" % (self.path, e)) from e

        try:
            reply = self._read_line()
        except OSError as e:
            self.close()
            raise WinseatError("read from %s failed: %s" % (self.path, e)) from e
        except WinseatError:
            self.close()
            raise

        if reply == "ok":
            return ""
        if reply.startswith("ok "):
            return reply[3:]
        if reply == "err" or reply.startswith("err "):
            raise WinseatError("%s -> %s" % (line, reply))
        raise WinseatError("%s -> unexpected reply %r" % (line, reply))

    # -- protocol helpers --------------------------------------------------------------------

    def mode(self, m):
        """'bot', 'human' or 'auto'."""
        return self.command("mode %s" % m)

    def move(self, x, y):
        """Virtual cursor to client-area pixel (x, y)."""
        return self.command("move %d %d" % (int(x), int(y)))

    def down(self, button="left"):
        return self.command("down %s" % button)

    def up(self, button="left"):
        return self.command("up %s" % button)

    def click(self, button="left", hold_ms=None):
        if hold_ms is None:
            return self.command("click %s" % button)
        return self.command("click %s %d" % (button, int(hold_ms)))

    def key_down(self, key):
        """key: name (a, f1, esc, shift, ...), 'vk:<n>' or 'dik:<n>'."""
        return self.command("key_down %s" % key)

    def key_up(self, key):
        return self.command("key_up %s" % key)

    def tap(self, key, hold_ms=None):
        if hold_ms is None:
            return self.command("tap %s" % key)
        return self.command("tap %s %d" % (key, int(hold_ms)))

    def char(self, cp):
        """One Unicode character as WM_CHAR: cp is a code point (int) or a 1-character str.
        No key state changes (games that only poll keys will not see it)."""
        if isinstance(cp, str):
            if len(cp) != 1:
                raise ValueError("char() takes one character, got %r" % cp)
            cp = ord(cp)
        cp = int(cp)
        if not (1 <= cp <= 0x10FFFF) or 0xD800 <= cp <= 0xDFFF:
            raise ValueError("bad code point U+%04X" % cp)
        return self.command("char U+%04X" % cp)

    def type_text(self, s, hold_ms=None, delay=0.0):
        """Type text in logical order (never reordered): ASCII a US layout types with keys goes
        as key taps (Shift held for shifted characters), '\\n' = enter, '\\t' = tab, '\\r' is
        skipped; every other character (Hebrew, Russian, emoji, ...) goes as char U+XXXX.
        delay: seconds between characters."""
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

    def wheel(self, delta, horizontal=False):
        """Raw wheel delta at the virtual cursor (120 = one notch; positive = up/away, or right
        when horizontal)."""
        return self.command("wheel %d%s" % (int(delta), " h" if horizontal else ""))

    def scroll(self, notches, horizontal=False):
        """Scroll whole notches at the virtual cursor (positive = up/away)."""
        return self.wheel(int(notches) * 120, horizontal)

    def wake(self):
        return self.command("wake")

    def state(self):
        """Parse 'ok mode=bot x=1 y=2 ...' into a dict; numeric values become int
        (hwnd is parsed as hex)."""
        out = {}
        for tok in self.command("state").split():
            k, sep, v = tok.partition("=")
            if not sep:
                continue
            try:
                if k == "hwnd":
                    out[k] = int(v, 16)
                else:
                    out[k] = int(v)
            except ValueError:
                out[k] = v
        return out


# Names from before the VInput -> Winseat rename.
VInput = Winseat
VInputError = WinseatError


def _demo(argv):
    if len(argv) < 2:
        print("usage: python winseat_client.py <pid> [x y]")
        print("  inject first: winseat inject --title \"My App\"  (prints pipe=...winseat-<pid>)")
        return 2
    pid = int(argv[1])
    x, y = (int(argv[2]), int(argv[3])) if len(argv) >= 4 else (320, 240)
    with Winseat(pid) as vi:
        print("state :", vi.state())
        vi.mode("bot")
        vi.wake()
        print("move  :", x, y)
        vi.move(x, y)
        time.sleep(0.2)
        vi.click("left", 120)
        time.sleep(0.5)
        print("tap i (inventory), then esc")
        vi.tap("i")
        time.sleep(1.0)
        vi.tap("esc")
        print("state :", vi.state())
    return 0


if __name__ == "__main__":
    sys.exit(_demo(sys.argv))
