"""Find a running winseatd the way ``winseatd status`` does.

    found = winseat.discover()
    print(found.port, len(found.status["apps"]))
    found.client.set_owner("app-1234", "auto")

Order: an explicit ``port`` / ``token_file`` is the only candidate; otherwise port 47800 with
its token file, then the other ``token-<port>.txt`` files in the token folder, newest first.
All candidates are asked at once; the first one in that order that answers ``status`` wins.
"""

import os
import sys
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from typing import Any, Callable, Dict, Iterable, List, Optional, Tuple

from .errors import Unauthorized, WinseatError
from .http import Client, read_token_file

__all__ = [
    "DEFAULT_PORT",
    "Discovered",
    "discover",
    "token_dir",
    "port_of_token_file",
    "ports_to_try",
    "token_files",
]

DEFAULT_PORT = 47800
NOT_RUNNING = "no running winseatd found; start it with `winseatd serve`"


@dataclass
class Discovered:
    """A winseatd that answered ``status``."""

    port: int
    token: Optional[str] = field(repr=False)
    client: Client = field(repr=False)
    status: Dict[str, Any] = field(repr=False)
    """The ``status`` reply that proved it runs."""


def token_dir() -> Optional[str]:
    """Where ``winseatd serve`` keeps its token files: ``%LOCALAPPDATA%\\Winseat`` on Windows,
    ``$XDG_STATE_HOME/winseat`` or ``~/.local/state/winseat`` elsewhere."""
    if sys.platform == "win32":
        base = os.environ.get("LOCALAPPDATA")
        return os.path.join(base, "Winseat") if base else None
    state = os.environ.get("XDG_STATE_HOME")
    if state and os.path.isabs(state):
        return os.path.join(state, "winseat")
    home = os.environ.get("HOME")
    return os.path.join(home, ".local", "state", "winseat") if home else None


def port_of_token_file(name: str) -> Optional[int]:
    """``token-<port>.txt`` → port (None for any other name)."""
    if not (name.startswith("token-") and name.endswith(".txt")):
        return None
    digits = name[len("token-"):-len(".txt")]
    if not digits.isdigit():
        return None
    port = int(digits)
    return port if 0 < port < 65536 else None


def ports_to_try(
    port: Optional[int] = None,
    token_file: Optional[str] = None,
    files: Iterable[Tuple[int, float]] = (),
) -> List[int]:
    """Ports in the order they are tried. ``files``: ``(port, mtime)`` of the token files."""
    if port is not None:
        return [int(port)]
    if token_file is not None:
        named = port_of_token_file(os.path.basename(os.fspath(token_file)))
        return [named if named is not None else DEFAULT_PORT]
    out = [DEFAULT_PORT]
    for p, _ in sorted(files, key=lambda f: f[1], reverse=True):
        if p not in out:
            out.append(p)
    return out


def token_files(folder: Optional[str]) -> List[Tuple[int, float]]:
    """``(port, mtime)`` of every ``token-<port>.txt`` in ``folder``."""
    if not folder:
        return []
    try:
        names = os.listdir(folder)
    except OSError:
        return []
    out = []
    for name in names:
        p = port_of_token_file(name)
        if p is None:
            continue
        try:
            out.append((p, os.path.getmtime(os.path.join(folder, name))))
        except OSError:
            pass
    return out


def _read_token(path: str) -> Optional[str]:
    try:
        return read_token_file(path)
    except OSError:
        return None


def discover(
    port: Optional[int] = None,
    token: Optional[str] = None,
    token_file: Optional[str] = None,
    timeout: float = 2.0,
    folder: Optional[str] = None,
    probe: Optional[Callable[[Client], Dict[str, Any]]] = None,
) -> Discovered:
    """The first winseatd (in candidate order) that answers ``status``; all are asked at once.

    ``token`` needs ``port``; ``token_file`` goes to one port only (missing or unreadable: no
    token); otherwise each port's own token file in ``folder`` (default :func:`token_dir`) is
    used. ``probe`` replaces the ``status`` call (tests; it may run on several threads at once). Raises ``WinseatError("not_running")`` when none answers, or
    :class:`~winseat.errors.Unauthorized` when one refused its token (a stale token file);
    with an explicit ``port`` / ``token_file`` the error of that one port is raised instead.
    """
    folder = folder if folder is not None else token_dir()
    ask = probe or (lambda c: c.call("status"))
    # A token the caller gave goes to the port they named, never to ports found by scanning.
    if token is not None and port is None:
        raise ValueError("token needs port (without them each port gets only its own token file)")
    explicit = port is not None or token_file is not None
    clients = [
        (p, t, Client("http://127.0.0.1:%d" % p, token=t, timeout=timeout))
        for p, t in _candidates(port, token, token_file, folder)
    ]
    # All candidates are asked at once (a dead port can take the whole timeout); the answers are
    # then read in candidate order, so the result is the same as asking one after another.
    pool = ThreadPoolExecutor(max_workers=len(clients), thread_name_prefix="winseat-discover")
    try:
        futures = [pool.submit(ask, c) for _, _, c in clients]
        last: Optional[WinseatError] = None
        rejected: Optional[int] = None
        for (p, t, c), fut in zip(clients, futures):
            try:
                status = fut.result()
            except WinseatError as e:
                last = e
                if rejected is None and _refused_token(e):
                    rejected = p
                continue
            return Discovered(port=p, token=t, client=c, status=status)
    finally:
        # Do not wait for slower candidates once the answer is known.
        pool.shutdown(wait=False)
    if explicit and last is not None:
        raise last
    if rejected is not None:
        # Something runs there, but the token file is not its token.
        raise Unauthorized("unauthorized", rejected_token(rejected), 401)
    raise WinseatError("not_running", NOT_RUNNING)


def _candidates(
    port: Optional[int],
    token: Optional[str],
    token_file: Optional[str],
    folder: Optional[str],
) -> List[Tuple[int, Optional[str]]]:
    """``(port, token)`` of every daemon to try, in order. A ``token_file`` that is missing or
    unreadable gives no token: never the folder's ``token-<port>.txt`` instead."""
    out: List[Tuple[int, Optional[str]]] = []
    for p in ports_to_try(port, token_file, token_files(folder)):
        if token is not None:
            t: Optional[str] = token
        elif token_file is not None:
            t = _read_token(os.fspath(token_file))
        elif folder:
            t = _read_token(os.path.join(folder, "token-%d.txt" % p))
        else:
            t = None
        out.append((p, t))
    return out


def rejected_token(port: int) -> str:
    """Message for a daemon that answered but refused the token."""
    return "winseatd on 127.0.0.1:%d rejected the token (stale token file?)" % port


def _refused_token(e: WinseatError) -> bool:
    return isinstance(e, Unauthorized) or e.status == 401
