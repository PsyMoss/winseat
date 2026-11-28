"""Exceptions raised by the winseat client.

The reply's ``code`` picks the class (:data:`CODE_CLASSES`); unknown codes give WinseatError.
A reply without ``code`` (older winseatd) gets ``"unknown"``, or Unauthorized on HTTP 401.
"""

from typing import Any, Dict, Mapping, Optional, Type

__all__ = [
    "WinseatError",
    "Unauthorized",
    "Denied",
    "Refused",
    "NotFound",
    "Timeout",
    "Unsupported",
    "BitnessMismatch",
    "InjectFailed",
    "PermissionRequired",
    "PipeFailed",
    "NoWindow",
    "BadRequest",
    "UnknownTool",
    "ForbiddenOrigin",
    "InternalError",
    "CODE_CLASSES",
    "error_class_for",
    "error_from_reply",
]


class WinseatError(Exception):
    """Any winseat failure.

    Attributes:
        code: machine-readable error code from winseatd (``"unknown"`` when the reply had none;
            client-side failures use ``"connection"``, ``"bad_reply"``, ``"pipe"``,
            ``"daemon_exited"``, ...).
        message: human-readable message (passed through exactly as received).
        status: HTTP status of the reply, or ``None`` when there was no HTTP reply.
        reply: the parsed JSON reply, when there was one.
    """

    default_code = "unknown"

    def __init__(
        self,
        code: Optional[str] = None,
        message: str = "",
        status: Optional[int] = None,
        reply: Optional[Mapping[str, Any]] = None,
    ) -> None:
        self.code: str = code if code else self.default_code
        self.message: str = message
        self.status: Optional[int] = status
        self.reply: Optional[Dict[str, Any]] = dict(reply) if reply is not None else None
        super().__init__(code, message, status)

    def __str__(self) -> str:
        head = self.code if self.status is None else "HTTP %d %s" % (self.status, self.code)
        return "%s: %s" % (head, self.message) if self.message else head

    def __repr__(self) -> str:
        return "%s(code=%r, message=%r, status=%r)" % (
            type(self).__name__,
            self.code,
            self.message,
            self.status,
        )


class Unauthorized(WinseatError):
    """Missing or wrong ``X-Winseat-Token`` (HTTP 401)."""

    default_code = "unauthorized"


class Denied(WinseatError):
    """The target is not allowed (allow-list, denied key, anti-cheat game, ...)."""

    default_code = "denied"


class Refused(WinseatError):
    """winseatd refused the request (e.g. the human owns the app right now, protected game)."""

    default_code = "refused"


class NotFound(WinseatError):
    """Unknown app/window/process/device/lease/tool, or the hook pipe does not exist."""

    default_code = "not_found"


class Timeout(WinseatError):
    """The operation (or the HTTP request itself) took too long."""

    default_code = "timeout"


class Unsupported(WinseatError):
    """The tool, backend or option is not implemented (yet)."""

    default_code = "unsupported"


class BitnessMismatch(WinseatError):
    """Injection needs a winseatd of the same bitness (32/64-bit) as the target."""

    default_code = "bitness_mismatch"


class InjectFailed(WinseatError):
    """Injecting winseat_hook.dll into the target failed."""

    default_code = "inject_failed"


class PermissionRequired(WinseatError):
    """An OS permission is missing (macOS Accessibility / Screen Recording: run Winseat.app once)."""

    default_code = "permission"


class PipeFailed(WinseatError):
    """Talking to the hook's named pipe failed (Windows)."""

    default_code = "pipe_failed"


class NoWindow(WinseatError):
    """The app has no (visible) window, or it disappeared."""

    default_code = "no_window"


class BadRequest(WinseatError):
    """Bad or missing arguments, bad JSON, wrong method, or a call that would take too long."""

    default_code = "bad_request"


class UnknownTool(WinseatError):
    """No such tool or endpoint."""

    default_code = "unknown_tool"


class ForbiddenOrigin(WinseatError):
    """The request looked like it came from a web page (Origin header, foreign Host, non-JSON POST)."""

    default_code = "forbidden_origin"


class InternalError(WinseatError):
    """Something failed inside winseatd (its fault, not the request's)."""

    default_code = "internal"


CODE_CLASSES: Dict[str, Type[WinseatError]] = {
    "unauthorized": Unauthorized,
    "denied": Denied,
    "refused": Refused,
    "not_found": NotFound,
    "timeout": Timeout,
    "unsupported": Unsupported,
    "bitness_mismatch": BitnessMismatch,
    "inject_failed": InjectFailed,
    "permission": PermissionRequired,
    "pipe_failed": PipeFailed,
    "no_window": NoWindow,
    "bad_request": BadRequest,
    "unknown_tool": UnknownTool,
    "forbidden_origin": ForbiddenOrigin,
    "internal": InternalError,
}

# Lookup key ignores case, '_' and '-': "not_found", "NotFound" and "not-found" all match.
_BY_KEY: Dict[str, Type[WinseatError]] = {k.replace("_", ""): v for k, v in CODE_CLASSES.items()}


def error_class_for(code: Optional[str]) -> Type[WinseatError]:
    """Exception class for a winseatd error code (``WinseatError`` for unknown codes)."""
    if not code:
        return WinseatError
    key = code.strip().lower().replace("_", "").replace("-", "")
    return _BY_KEY.get(key, WinseatError)


def error_from_reply(
    reply: Optional[Mapping[str, Any]],
    status: Optional[int] = None,
    fallback_message: str = "",
) -> WinseatError:
    """Build the exception for an error reply ``{"ok": false, "error": ..., "code": ...}``.

    ``reply`` may be ``None`` (the body was not JSON); then ``fallback_message`` is used.
    """
    code: Optional[str] = None
    message = fallback_message
    if reply is not None:
        raw_code = reply.get("code")
        if isinstance(raw_code, str) and raw_code:
            code = raw_code
        raw_msg = reply.get("error")
        if raw_msg is not None:
            message = str(raw_msg)
    if code is None and status == 401:
        return Unauthorized("unauthorized", message, status, reply)
    return error_class_for(code)(code or "unknown", message, status, reply)
