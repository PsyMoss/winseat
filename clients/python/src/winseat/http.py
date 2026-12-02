"""HTTP/JSON client for winseatd (``POST /v1/<tool>``), stdlib only.

    import winseat
    c = winseat.Client(token="s3cret")
    app = c.attach(exe="notepad.exe")["app_id"]
    c.type_text(app, "Hello שלום Привет")

Strings are sent exactly as given (UTF-8 JSON, nothing escaped, reordered or normalized).
"""

import base64
import json
import os
import socket
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import Any, Dict, List, Mapping, Optional, Union

from .errors import Timeout, WinseatError, error_from_reply

__all__ = ["Client", "Screenshot", "DEFAULT_URL", "TOKEN_HEADER", "read_token_file"]

DEFAULT_URL = "http://127.0.0.1:47800"
TOKEN_HEADER = "X-Winseat-Token"

_PathLike = Union[str, "os.PathLike[str]"]
Number = Union[int, float]


@dataclass
class Screenshot:
    """A window picture returned by :meth:`Client.screenshot`."""

    width: int
    height: int
    scale: float
    mime_type: str
    data: bytes = field(repr=False)
    info: Dict[str, Any] = field(default_factory=dict, repr=False)
    """The rest of the reply (``client_width``, ``client_height``, ``format``, ...)."""

    def save(self, path: _PathLike) -> None:
        """Write the image bytes to ``path``."""
        with open(path, "wb") as f:
            f.write(self.data)


def read_token_file(path: _PathLike) -> Optional[str]:
    """The token in a token file: its first non-empty line, trimmed (as winseatd reads it).
    None when the file has no such line."""
    with open(path, "r", encoding="utf-8-sig") as f:
        for line in f:
            line = line.strip()
            if line:
                return line
    return None


def _check_space(space: str) -> str:
    if space not in ("px", "grid"):
        raise ValueError("space must be 'px' or 'grid', got %r" % (space,))
    return space


class Client:
    """Client for the winseatd HTTP door.

    Args:
        base_url: ``http://127.0.0.1:<port>`` (winseatd listens on loopback only).
        token: value for the ``X-Winseat-Token`` header.
        token_file: file holding the token (used when ``token`` is None).
        timeout: seconds per HTTP request.

    Every tool method returns the reply dict (``{"ok": true, ...}``) unless documented
    otherwise, and raises a :class:`~winseat.errors.WinseatError` subclass on failure.

    Input methods take ``force``: send even while the human owns the app (Windows hook; without
    it such calls raise :class:`~winseat.errors.Refused`, also when the human takes over
    mid-call). ``force=False`` is not sent at all.
    """

    def __init__(
        self,
        base_url: str = DEFAULT_URL,
        token: Optional[str] = None,
        token_file: Optional[_PathLike] = None,
        timeout: float = 10.0,
    ) -> None:
        self.base_url: str = base_url.rstrip("/")
        if token is None and token_file is not None:
            token = read_token_file(token_file)
        self.token: Optional[str] = token or None
        self.timeout: float = timeout
        # No proxies: winseatd is on loopback, and HTTP_PROXY must never see the token.
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def __repr__(self) -> str:
        return "Client(%r, token=%s)" % (self.base_url, "***" if self.token else None)

    def _url(self, tool: str) -> str:
        return "%s/v1/%s" % (self.base_url, urllib.parse.quote(tool, safe=""))

    def _send(self, req: urllib.request.Request, timeout: Optional[float]) -> Dict[str, Any]:
        if self.token:
            req.add_header(TOKEN_HEADER, self.token)
        req.add_header("Accept", "application/json")
        t = self.timeout if timeout is None else timeout
        status: Optional[int] = None
        try:
            with self._opener.open(req, timeout=t) as resp:
                status = resp.status
                body = resp.read()
        except urllib.error.HTTPError as e:
            status = e.code
            try:
                body = e.read()
            finally:
                e.close()
        except OSError as e:  # URLError, socket.timeout and TimeoutError are all OSError
            reason = e.reason if isinstance(e, urllib.error.URLError) else e
            if isinstance(reason, (socket.timeout, TimeoutError)):
                raise Timeout("timeout", "no reply from %s within %.1f s" % (req.full_url, t)) from e
            raise WinseatError("connection", "cannot reach %s: %s" % (req.full_url, reason)) from e

        text = body.decode("utf-8", "replace")
        try:
            reply = json.loads(text) if text.strip() else None
        except ValueError:
            reply = None
        if not isinstance(reply, dict):
            if status is not None and status >= 400:
                raise error_from_reply(None, status, text.strip() or "HTTP %d" % status)
            raise WinseatError("bad_reply", "not a JSON object: %r" % text[:200], status)
        if status is not None and status >= 400:
            raise error_from_reply(reply, status, "HTTP %d" % status)
        if reply.get("ok") is False:
            raise error_from_reply(reply, status)
        return reply

    def call(
        self,
        tool: str,
        args: Optional[Mapping[str, Any]] = None,
        /,
        *,
        timeout: Optional[float] = None,
        **kwargs: Any,
    ) -> Dict[str, Any]:
        """``POST /v1/<tool>`` with the given arguments; returns the reply dict.

        Arguments whose value is ``None`` are left out. ``args`` (a mapping) and keyword
        arguments are merged, so tools with any argument name can be called::

            c.call("set_owner", app_id="app-1", owner="human")
        """
        body: Dict[str, Any] = dict(args or {})
        body.update(kwargs)
        body = {k: v for k, v in body.items() if v is not None}
        data = json.dumps(body, ensure_ascii=False).encode("utf-8")
        req = urllib.request.Request(
            self._url(tool),
            data=data,
            method="POST",
            headers={"Content-Type": "application/json"},
        )
        return self._send(req, timeout)

    def tools(self) -> Dict[str, Any]:
        """``GET /v1/tools``: the tool list with argument schemas."""
        req = urllib.request.Request(self._url("tools"), method="GET")
        return self._send(req, None)

    # -- windows and apps --------------------------------------------------------------------

    def list_windows(
        self, filter: Optional[str] = None, exe: Optional[str] = None
    ) -> List[Dict[str, Any]]:
        """Top-level windows: ``[{hwnd, pid, title, exe, exe_path, bits, size, app_id}]``.

        ``filter``: case-insensitive substring of the title or exe name; ``exe``: exe name.
        """
        reply = self.call("list_windows", filter=filter, exe=exe)
        return list(reply.get("windows", []))

    def list_apps(self) -> List[Dict[str, Any]]:
        """Apps attached to this winseatd."""
        reply = self.call("list_apps")
        return list(reply.get("apps", []))

    def status(self) -> Dict[str, Any]:
        """Overview: ``{apps: [{app_id, pid, exe, title, bits, backend, owner, owner_now,
        actions_per_s, queue, clicks, clicks_delivered, game_cursor, busy}], devices: {mice,
        keyboards}, daemon: {port, pid, version}}``."""
        return self.call("status")

    def attach(
        self,
        pid: Optional[int] = None,
        title: Optional[str] = None,
        exe: Optional[str] = None,
        backend: Optional[str] = None,
        cmdline_contains: Optional[str] = None,
        child_of: Optional[int] = None,
    ) -> Dict[str, Any]:
        """Attach to a process (injects the hook if needed). Returns ``{app_id, backend, size, ...}``.

        Give exactly one of ``pid``, ``title`` (substring of a window title), ``exe``, or
        ``cmdline_contains`` / ``child_of`` (these two may be combined: both must hold).
        Games with anti-cheat are refused (a :class:`~winseat.errors.WinseatError` subclass).
        """
        identity = cmdline_contains is not None or child_of is not None
        if sum(v is not None for v in (pid, title, exe)) + identity != 1:
            raise ValueError(
                "attach() needs exactly one of pid, title, exe, cmdline_contains/child_of"
            )
        return self.call(
            "attach",
            pid=pid,
            title=title,
            exe=exe,
            backend=backend,
            cmdline_contains=cmdline_contains,
            child_of=child_of,
        )

    def launch(
        self,
        command: List[str],
        width: Optional[int] = None,
        height: Optional[int] = None,
        env: Optional[Mapping[str, str]] = None,
        timeout: Optional[float] = None,
        cwd: Optional[str] = None,
        find: Optional[Mapping[str, Any]] = None,
    ) -> Dict[str, Any]:
        """Start ``command`` (an argv list, no shell).

        Linux: in its own invisible seat (a headless sway with its own cursor, keyboard and
        focus). Returns ``{app_id, backend: "seat", pid, sway_pid, wayland_display, size,
        window, ...}``. Default size 1280x800.

        Windows: without activating it, then attach to its window (its own, a child's, or one
        whose command line contains ``find["cmdline_contains"]``; wait up to
        ``find["timeout_ms"]``, default 15000). Returns the :meth:`attach` reply plus
        ``launched_pid``. ``width``/``height`` are Linux-only; ``cwd``/``find`` Windows-only.
        """
        if isinstance(command, (str, bytes)) or not isinstance(command, (list, tuple)):
            raise TypeError("command must be a list of strings (argv), e.g. ['foot', '-e', 'htop']")
        argv = list(command)
        if not argv or not all(isinstance(a, str) for a in argv):
            raise ValueError("command must be a non-empty list of strings")
        if env is not None:
            if not all(isinstance(k, str) and isinstance(v, str) for k, v in env.items()):
                raise TypeError("env must map str to str")
            env = dict(env)
        if cwd is not None and not isinstance(cwd, str):
            raise TypeError("cwd must be str")
        wait_s = 15.0
        if find is not None:
            find = dict(find)
            unknown = set(find) - {"cmdline_contains", "timeout_ms"}
            if unknown:
                raise ValueError("find: unknown keys %s" % sorted(unknown))
            if find.get("cmdline_contains") is not None and not isinstance(
                find["cmdline_contains"], str
            ):
                raise TypeError("find['cmdline_contains'] must be str")
            t_ms = find.get("timeout_ms")
            if t_ms is not None:
                if isinstance(t_ms, bool) or not isinstance(t_ms, int):
                    raise TypeError("find['timeout_ms'] must be int")
                wait_s = t_ms / 1000.0
        # Linux: up to 10 s for sway + 10 s for the window. Windows: the find wait + injection.
        t = timeout if timeout is not None else max(self.timeout, 30.0, wait_s + 20.0)
        return self.call(
            "launch",
            command=argv,
            width=width,
            height=height,
            env=env,
            cwd=cwd,
            find=find,
            timeout=t,
        )

    def view(self, app_id: str, enable: Optional[bool] = None) -> Dict[str, Any]:
        """Linux: start (or with ``enable=False`` stop) a view-only VNC server on the app's
        seat, on 127.0.0.1. Returns ``{port, url, viewing}``."""
        return self.call("view", app_id=app_id, enable=enable)

    def detach(self, app_id: str, close: bool = False) -> Dict[str, Any]:
        """Forget the app. Windows: the hook stays loaded. Linux: stops the app and its seat.

        ``close=True`` also ends an app started with :meth:`launch` (Windows: WM_CLOSE, up to
        3 s, then the rest of the launched process tree is terminated; macOS: terminate, then
        forceTerminate) and adds ``{closed, killed}`` to the reply. For an app that was only
        attached the server answers ``bad_request``."""
        if not close:
            return self.call("detach", app_id=app_id)
        # Up to 3 s of grace + the terminate wait on top of the normal detach.
        return self.call("detach", app_id=app_id, close=True, timeout=max(self.timeout, 20.0))

    def state(self, app_id: str) -> Dict[str, Any]:
        """``{mode, owner, cursor, buttons, focus_faked, alive, backend, hwnd, size}``."""
        return self.call("state", app_id=app_id)

    def set_owner(self, app_id: str, owner: str) -> Dict[str, Any]:
        """``owner``: ``"agent"``, ``"human"`` or ``"auto"``."""
        return self.call("set_owner", app_id=app_id, owner=owner)

    def screenshot(
        self,
        app_id: str,
        max_side: Optional[int] = None,
        format: str = "png",
        grid: Optional[bool] = None,
    ) -> Screenshot:
        """Picture of the window's client area, taken without focusing it."""
        reply = self.call("screenshot", app_id=app_id, max_side=max_side, format=format, grid=grid)
        b64 = reply.get("data")
        if not isinstance(b64, str):
            raise WinseatError("bad_reply", "screenshot reply has no base64 'data'", reply=reply)
        try:
            data = base64.b64decode(b64, validate=False)
        except (ValueError, TypeError) as e:
            raise WinseatError("bad_reply", "screenshot data is not base64: %s" % e, reply=reply) from e
        info = {k: v for k, v in reply.items() if k not in ("ok", "data")}
        mime = reply.get("mime_type") or ("image/jpeg" if format == "jpeg" else "image/png")
        return Screenshot(
            width=int(reply.get("width", 0)),
            height=int(reply.get("height", 0)),
            scale=float(reply.get("scale", 1.0)),
            mime_type=str(mime),
            data=data,
            info=info,
        )

    def wait_idle(
        self,
        app_id: str,
        timeout_ms: Optional[int] = None,
        quiet_ms: Optional[int] = None,
    ) -> Dict[str, Any]:
        """Wait until the window stopped changing for ``quiet_ms`` (at most ``timeout_ms``)."""
        http_timeout = None
        if timeout_ms is not None:
            http_timeout = max(self.timeout, timeout_ms / 1000.0 + 5.0)
        return self.call(
            "wait_idle",
            app_id=app_id,
            timeout_ms=timeout_ms,
            quiet_ms=quiet_ms,
            timeout=http_timeout,
        )

    # -- mouse -------------------------------------------------------------------------------

    def move(
        self,
        app_id: str,
        x: Number,
        y: Number,
        space: str = "px",
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        """Move the virtual cursor. ``space``: ``"px"`` (client pixels) or ``"grid"`` (0..1000)."""
        return self.call(
            "move",
            app_id=app_id,
            x=x,
            y=y,
            space=_check_space(space),
            device_id=device_id,
            force=force or None,
        )

    def click(
        self,
        app_id: str,
        x: Optional[Number] = None,
        y: Optional[Number] = None,
        button: str = "left",
        double: bool = False,
        hold_ms: Optional[int] = None,
        space: str = "px",
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        """Click at ``(x, y)`` (or at the current virtual cursor when both are None)."""
        if (x is None) != (y is None):
            raise ValueError("give both x and y, or neither")
        return self.call(
            "click",
            app_id=app_id,
            x=x,
            y=y,
            button=button,
            double=double,
            hold_ms=hold_ms,
            space=_check_space(space),
            device_id=device_id,
            force=force or None,
        )

    def drag(
        self,
        app_id: str,
        x1: Number,
        y1: Number,
        x2: Number,
        y2: Number,
        button: str = "left",
        space: str = "px",
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        return self.call(
            "drag",
            app_id=app_id,
            x1=x1,
            y1=y1,
            x2=x2,
            y2=y2,
            button=button,
            space=_check_space(space),
            device_id=device_id,
            force=force or None,
        )

    def scroll(
        self,
        app_id: str,
        amount: int,
        x: Optional[Number] = None,
        y: Optional[Number] = None,
        horizontal: bool = False,
        space: str = "px",
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        """Scroll ``amount`` wheel notches (positive = up/away, or right when horizontal),
        optionally after moving to ``(x, y)``."""
        if (x is None) != (y is None):
            raise ValueError("give both x and y, or neither")
        return self.call(
            "scroll",
            app_id=app_id,
            amount=amount,
            x=x,
            y=y,
            horizontal=horizontal,
            space=_check_space(space),
            device_id=device_id,
            force=force or None,
        )

    # -- keyboard ----------------------------------------------------------------------------

    def key(
        self,
        app_id: str,
        keys: str,
        hold_ms: Optional[int] = None,
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        """Press a key or combo: ``"i"``, ``"ctrl+s"``, ``"shift"``, ..."""
        return self.call(
            "key", app_id=app_id, keys=keys, hold_ms=hold_ms, device_id=device_id, force=force or None
        )

    def tap(
        self,
        app_id: str,
        key: str,
        hold_ms: Optional[int] = None,
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        """Tap one key (name, ``vk:<n>`` or ``dik:<n>``)."""
        return self.call(
            "tap", app_id=app_id, key=key, hold_ms=hold_ms, device_id=device_id, force=force or None
        )

    def key_down(
        self, app_id: str, key: str, device_id: Optional[str] = None, force: bool = False
    ) -> Dict[str, Any]:
        return self.call("key_down", app_id=app_id, key=key, device_id=device_id, force=force or None)

    def key_up(self, app_id: str, key: str, device_id: Optional[str] = None) -> Dict[str, Any]:
        """Release a key. Never refused, so held keys can always be released (no ``force``)."""
        return self.call("key_up", app_id=app_id, key=key, device_id=device_id)

    def type_text(
        self,
        app_id: str,
        text: str,
        hold_ms: Optional[int] = None,
        delay_ms: Optional[int] = None,
        device_id: Optional[str] = None,
        force: bool = False,
    ) -> Dict[str, Any]:
        """Type Unicode text in logical order (Hebrew, Russian, emoji, ...). The string is
        sent exactly as given. Returns ``{typed, keys, chars}``. At most 2000 characters and
        60 s of key holds + pauses per call (else :class:`~winseat.errors.BadRequest`)."""
        if not isinstance(text, str):
            raise TypeError("text must be str, got %s" % type(text).__name__)
        return self.call(
            "type_text",
            app_id=app_id,
            text=text,
            hold_ms=hold_ms,
            delay_ms=delay_ms,
            device_id=device_id,
            force=force or None,
        )

    # -- device pool -------------------------------------------------------------------------

    def list_devices(
        self, kind: Optional[str] = None, free_only: Optional[bool] = None
    ) -> List[Dict[str, Any]]:
        """``[{device_id, kind, source, name, holder, bound_app}]``; ``kind``: mouse/keyboard."""
        reply = self.call("list_devices", kind=kind, free_only=free_only)
        return list(reply.get("devices", []))

    def claim_device(
        self,
        device_id: Optional[str] = None,
        kind: Optional[str] = None,
        agent: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Lease a device (by id, or any free one of ``kind``). Returns ``{device_id, lease_id,
        expires_in}``; keep it with :meth:`heartbeat`."""
        if device_id is None and kind is None:
            raise ValueError("claim_device() needs device_id or kind")
        return self.call("claim_device", device_id=device_id, kind=kind, agent=agent)

    def release_device(self, lease_id: str) -> Dict[str, Any]:
        return self.call("release_device", lease_id=lease_id)

    def bind_device(self, lease_id: str, app_id: str) -> Dict[str, Any]:
        return self.call("bind_device", lease_id=lease_id, app_id=app_id)

    def heartbeat(self, lease_id: str) -> Dict[str, Any]:
        return self.call("heartbeat", lease_id=lease_id)
