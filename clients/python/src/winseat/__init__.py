"""Python client for Winseat (winseatd HTTP API, hook pipe, daemon launcher). Stdlib only.

    import winseat

    with winseat.Daemon.start(r"C:\\Winseat\\winseatd.exe") as d:
        c = d.client()
        app = c.attach(exe="notepad.exe")["app_id"]
        c.type_text(app, "שלום, world 123")
        c.screenshot(app, max_side=1024).save("shot.png")
"""

from .daemon import Daemon, ReadyInfo, parse_ready_file_text, parse_ready_line
from .discover import Discovered, discover
from .errors import (
    BadRequest,
    BitnessMismatch,
    Denied,
    ForbiddenOrigin,
    InjectFailed,
    InternalError,
    NoWindow,
    NotFound,
    PermissionRequired,
    PipeFailed,
    Refused,
    Timeout,
    Unauthorized,
    UnknownTool,
    Unsupported,
    WinseatError,
    error_from_reply,
)
from .http import DEFAULT_URL, TOKEN_HEADER, Client, Screenshot
from .pipe import PipeClient

__version__ = "0.2.0"

__all__ = [
    "__version__",
    "Client",
    "Screenshot",
    "Daemon",
    "ReadyInfo",
    "PipeClient",
    "Discovered",
    "discover",
    "parse_ready_line",
    "parse_ready_file_text",
    "error_from_reply",
    "DEFAULT_URL",
    "TOKEN_HEADER",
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
]
