"""Start and stop a private winseatd.

    with winseat.Daemon.start(r"C:\\Winseat\\winseatd.exe") as d:
        c = d.client()
        print(c.list_windows())

winseatd is started with ``--port <port> --ready-file <tmp>`` (port 0 = any free port) and
announces itself with one line, on stdout and in the ready file::

    winseatd ready http://127.0.0.1:<port> pid=<pid> bits=<32|64> [token_file=<path>]

The ready file may also hold a JSON object with the same fields (``url``, ``port``, ``pid``,
``bits``, ``token_file``).
"""

import collections
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from typing import IO, Any, Deque, List, Optional, Sequence, Union

from .errors import Timeout, WinseatError
from .http import Client, read_token_file

__all__ = ["Daemon", "ReadyInfo", "parse_ready_line", "parse_ready_file_text"]

_PathLike = Union[str, "os.PathLike[str]"]

_READY_RE = re.compile(r"^\s*winseatd\s+ready\s+(?P<url>https?://\S+?)/?(?:\s+(?P<rest>.*))?$")
_URL_PORT_RE = re.compile(r"^https?://[^/\s]*:(?P<port>\d+)$")
_KV_RE = re.compile(r"(\w+)=(\S+)")


@dataclass
class ReadyInfo:
    """What winseatd reported when it became ready."""

    url: str
    port: int
    pid: Optional[int] = None
    bits: Optional[int] = None
    token_file: Optional[str] = None


def _to_int(v: Any) -> Optional[int]:
    try:
        return int(v)
    except (TypeError, ValueError):
        return None


def _strip_quotes(s: str) -> str:
    s = s.strip()
    if len(s) >= 2 and s[0] == s[-1] and s[0] in "\"'":
        return s[1:-1]
    return s


def parse_ready_line(line: str) -> Optional[ReadyInfo]:
    """Parse ``winseatd ready http://127.0.0.1:<port> pid=<pid> bits=<b> [token_file=<path>]``.

    Returns None when ``line`` is not a ready line. ``token_file`` is the rest of the line
    after ``token_file=`` (the path may contain spaces) and must be the last field.
    """
    m = _READY_RE.match(line.rstrip("\r\n"))
    if not m:
        return None
    url = m.group("url").rstrip("/")
    pm = _URL_PORT_RE.match(url)
    if not pm:
        return None
    rest = m.group("rest") or ""
    token_file: Optional[str] = None
    tf = rest.find("token_file=")
    if tf >= 0 and (tf == 0 or rest[tf - 1].isspace()):
        token_file = _strip_quotes(rest[tf + len("token_file="):]) or None
        rest = rest[:tf]
    kv = dict(_KV_RE.findall(rest))
    return ReadyInfo(
        url=url,
        port=int(pm.group("port")),
        pid=_to_int(kv.get("pid")),
        bits=_to_int(kv.get("bits")),
        token_file=token_file,
    )


def parse_ready_file_text(text: str) -> Optional[ReadyInfo]:
    """Parse the ready file: a ready line, or a JSON object with ``url``/``port`` etc.
    Returns None while the file is still incomplete."""
    text = text.lstrip("\ufeff").strip()
    if not text:
        return None
    if text.startswith("{"):
        try:
            obj = json.loads(text)
        except ValueError:
            return None  # partly written
        if not isinstance(obj, dict):
            return None
        port = _to_int(obj.get("port"))
        url = obj.get("url")
        if isinstance(url, str) and url:
            url = url.rstrip("/")
            if port is None:
                pm = _URL_PORT_RE.match(url)
                port = int(pm.group("port")) if pm else None
        elif port is not None:
            url = "http://127.0.0.1:%d" % port
        if port is None or not isinstance(url, str):
            return None
        tfile = obj.get("token_file")
        return ReadyInfo(
            url=url,
            port=port,
            pid=_to_int(obj.get("pid")),
            bits=_to_int(obj.get("bits")),
            token_file=tfile if isinstance(tfile, str) and tfile else None,
        )
    for line in text.splitlines():
        info = parse_ready_line(line)
        if info is not None:
            return info
    return None


class _Drain(threading.Thread):
    """Reads a child's stream to the end (so the child never blocks on a full pipe), keeps
    the last lines and reports the first ready line."""

    def __init__(self, stream: IO[str], name: str, watch_ready: bool) -> None:
        super().__init__(name=name, daemon=True)
        self.stream = stream
        self.watch_ready = watch_ready
        self.tail: Deque[str] = collections.deque(maxlen=50)
        self.ready: Optional[ReadyInfo] = None
        self.ready_event = threading.Event()
        self._lock = threading.Lock()

    def run(self) -> None:
        try:
            for line in self.stream:
                line = line.rstrip("\r\n")
                with self._lock:
                    self.tail.append(line)
                if self.watch_ready and self.ready is None:
                    info = parse_ready_line(line)
                    if info is not None:
                        self.ready = info
                        self.ready_event.set()
        except (OSError, ValueError):
            pass

    def text(self) -> str:
        with self._lock:
            return "\n".join(self.tail)


class Daemon:
    """A winseatd process started by this Python process. Use :meth:`start`."""

    def __init__(
        self,
        proc: "subprocess.Popen[str]",
        info: ReadyInfo,
        token: Optional[str],
        tmpdir: Optional[str],
        stdout: _Drain,
        stderr: _Drain,
    ) -> None:
        self.proc = proc
        self.info = info
        self.url: str = info.url
        self.port: int = info.port
        self.pid: int = info.pid if info.pid is not None else proc.pid
        self.bits: Optional[int] = info.bits
        self.token: Optional[str] = token
        self._tmpdir = tmpdir
        self._token_path: Optional[str] = None
        self._stdout = stdout
        self._stderr = stderr

    @classmethod
    def start(
        cls,
        exe_path: Union[_PathLike, Sequence[str]],
        port: int = 0,
        token: Optional[str] = None,
        ready_timeout: float = 10.0,
        extra_args: Sequence[str] = (),
        watch_parent: bool = True,
    ) -> "Daemon":
        """Start winseatd and wait until it is ready.

        Args:
            exe_path: path to ``winseatd.exe`` (or an argv prefix list, e.g. for tests).
            port: TCP port, 0 = any free port.
            token: token to require; passed in a private (0600) temp file via ``--token-file``,
                never on the command line, and deleted by :meth:`stop`. When None, the token
                file announced by winseatd is read.
            ready_timeout: seconds to wait for the ready line / ready file.
            extra_args: more command-line arguments for winseatd.
            watch_parent: pass ``--parent-pid <this process>`` so winseatd exits (and stops
                what it started) when this Python process dies without calling :meth:`stop`.

        Raises :class:`~winseat.errors.Timeout` if it does not get ready in time (the process
        is killed) and ``WinseatError(code="daemon_exited")`` if it exits first.
        """
        if isinstance(exe_path, (str, os.PathLike)):
            argv: List[str] = [os.fspath(exe_path)]
        else:
            argv = [os.fspath(a) for a in exe_path]
        tmpdir = tempfile.mkdtemp(prefix="winseat-")  # 0700 on Unix
        ready_file = os.path.join(tmpdir, "ready.txt")
        argv += ["--port", str(int(port)), "--ready-file", ready_file]
        if watch_parent:
            argv += ["--parent-pid", str(os.getpid())]
        token_path: Optional[str] = None
        if token is not None:
            # Never on the command line (other local users can read it there).
            token_path = os.path.join(tmpdir, "token.txt")
            try:
                _write_private(token_path, token + "\n")
            except OSError:
                shutil.rmtree(tmpdir, ignore_errors=True)
                raise
            argv += ["--token-file", token_path]
        argv += list(extra_args)

        creationflags = 0
        if sys.platform == "win32":
            creationflags = getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000)
        try:
            proc = subprocess.Popen(
                argv,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                encoding="utf-8",
                errors="replace",
                creationflags=creationflags,
            )
        except OSError:
            shutil.rmtree(tmpdir, ignore_errors=True)
            raise
        assert proc.stdout is not None and proc.stderr is not None
        out = _Drain(proc.stdout, "winseatd-stdout", watch_ready=True)
        err = _Drain(proc.stderr, "winseatd-stderr", watch_ready=False)
        out.start()
        err.start()

        def fail(exc: WinseatError) -> WinseatError:
            try:
                if proc.poll() is None:
                    proc.kill()
                proc.wait(5.0)
            except (OSError, subprocess.TimeoutExpired):
                pass
            shutil.rmtree(tmpdir, ignore_errors=True)
            return exc

        deadline = time.monotonic() + ready_timeout
        while True:
            info = out.ready or _read_ready_file(ready_file)
            if info is not None:
                break
            code = proc.poll()
            if code is not None:
                out.join(1.0)
                err.join(1.0)
                info = out.ready  # it may have printed the line and exited at once
                if info is not None:
                    break
                raise fail(
                    WinseatError(
                        "daemon_exited",
                        "winseatd exited with code %s before it was ready\n%s"
                        % (code, (err.text() or out.text()).strip()),
                    )
                )
            if time.monotonic() >= deadline:
                raise fail(
                    Timeout(
                        "timeout",
                        "winseatd was not ready within %.1f s\n%s"
                        % (ready_timeout, (err.text() or out.text()).strip()),
                    )
                )
            out.ready_event.wait(0.05)

        if token is None and info.token_file:
            try:
                token = read_token_file(info.token_file)
            except OSError as e:
                raise fail(
                    WinseatError("token_file", "cannot read %s: %s" % (info.token_file, e))
                ) from e
        d = cls(proc, info, token, tmpdir, out, err)
        d._token_path = token_path
        return d

    def client(self, timeout: float = 10.0) -> Client:
        """An HTTP client for this daemon (with its token)."""
        return Client(self.url, token=self.token, timeout=timeout)

    @property
    def running(self) -> bool:
        return self.proc.poll() is None

    def output(self) -> str:
        """Last lines of winseatd's stdout and stderr (for diagnostics)."""
        return "\n".join(t for t in (self._stdout.text(), self._stderr.text()) if t)

    def stop(self, timeout: float = 5.0) -> Optional[int]:
        """Terminate winseatd and wait for it; returns its exit code."""
        try:
            if self.proc.poll() is None:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    self.proc.wait(timeout)
        except OSError:
            pass
        self._stdout.join(1.0)
        self._stderr.join(1.0)
        for s in (self.proc.stdout, self.proc.stderr):
            try:
                if s is not None:
                    s.close()
            except OSError:
                pass
        if self._token_path is not None:
            try:
                os.remove(self._token_path)
            except OSError:
                pass
            self._token_path = None
        if self._tmpdir is not None:
            shutil.rmtree(self._tmpdir, ignore_errors=True)
            self._tmpdir = None
        return self.proc.returncode

    def __enter__(self) -> "Daemon":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.stop()

    def __repr__(self) -> str:
        return "Daemon(url=%r, pid=%r, bits=%r, running=%r)" % (
            self.url,
            self.pid,
            self.bits,
            self.running,
        )


def _write_private(path: str, text: str) -> None:
    """Create ``path`` (it must not exist) readable by the owner only (0600 on Unix)."""
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
    fd = os.open(path, flags, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(text.encode("utf-8"))


def _read_text(path: str) -> Optional[str]:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return None


def _read_ready_file(path: str) -> Optional[ReadyInfo]:
    text = _read_text(path)
    if not text or not text.strip():
        return None
    if not text.endswith("\n") and not text.rstrip().endswith("}"):
        # Maybe still being written (a cut-off port or path would parse): accept an
        # unterminated line only once it stopped changing.
        time.sleep(0.05)
        if _read_text(path) != text:
            return None
    return parse_ready_file_text(text)
