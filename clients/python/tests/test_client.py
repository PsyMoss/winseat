"""winseat.Client against a fake winseatd (http.server in a thread)."""

import base64
import json
import os
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from typing import Any, Dict, List, Optional, Tuple

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src"))

import winseat  # noqa: E402
from winseat import errors  # noqa: E402

HEBREW = "שלום עולם 123"
RUSSIAN = "Привет, мир"
MIXED = "Hello שלום Привет 42 🙂"


class _Recorded:
    def __init__(self, method: str, path: str, headers: Dict[str, str], body: bytes) -> None:
        self.method = method
        self.path = path
        self.headers = headers
        self.body = body

    def json(self) -> Any:
        return json.loads(self.body.decode("utf-8"))


class FakeWinseatd:
    """Records every request; replies with the next queued (status, body) or {"ok": true}."""

    def __init__(self) -> None:
        self.requests: List[_Recorded] = []
        self.replies: List[Tuple[int, Any]] = []
        self.lock = threading.Lock()
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args: Any) -> None:  # keep test output clean
                pass

            def _handle(self) -> None:
                n = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(n) if n else b""
                with fake.lock:
                    fake.requests.append(
                        _Recorded(self.command, self.path, dict(self.headers.items()), body)
                    )
                    status, reply = fake.replies.pop(0) if fake.replies else (200, {"ok": True})
                if isinstance(reply, (bytes, str)):
                    data = reply.encode("utf-8") if isinstance(reply, str) else reply
                    ctype = "text/plain"
                else:
                    data = json.dumps(reply, ensure_ascii=False).encode("utf-8")
                    ctype = "application/json"
                self.send_response(status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            do_POST = _handle
            do_GET = _handle

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.url = "http://127.0.0.1:%d" % self.port
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def reply(self, status: int, body: Any) -> None:
        with self.lock:
            self.replies.append((status, body))

    @property
    def last(self) -> _Recorded:
        return self.requests[-1]

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(5)


def header(rec: _Recorded, name: str) -> Optional[str]:
    for k, v in rec.headers.items():
        if k.lower() == name.lower():
            return v
    return None


class ClientTestBase(unittest.TestCase):
    def setUp(self) -> None:
        self.fake = FakeWinseatd()
        self.client = winseat.Client(self.fake.url, token="s3cret", timeout=5)

    def tearDown(self) -> None:
        self.fake.close()


class RequestShapeTests(ClientTestBase):
    def test_post_path_headers_and_body(self) -> None:
        self.fake.reply(200, {"ok": True, "app_id": "app-42", "backend": "hook"})
        r = self.client.attach(exe="notepad.exe")
        self.assertEqual(r["app_id"], "app-42")
        rec = self.fake.last
        self.assertEqual(rec.method, "POST")
        self.assertEqual(rec.path, "/v1/attach")
        self.assertEqual(header(rec, "Content-Type"), "application/json")
        self.assertEqual(header(rec, "X-Winseat-Token"), "s3cret")
        self.assertIsNone(header(rec, "Origin"))
        self.assertEqual(header(rec, "Host"), "127.0.0.1:%d" % self.fake.port)
        self.assertEqual(rec.json(), {"exe": "notepad.exe"})

    def test_no_token_no_header(self) -> None:
        c = winseat.Client(self.fake.url)
        c.call("list_apps")
        self.assertIsNone(header(self.fake.last, "X-Winseat-Token"))

    def test_token_file(self) -> None:
        d = tempfile.mkdtemp()
        path = os.path.join(d, "token")
        with open(path, "w", encoding="utf-8") as f:
            f.write("from-file\r\n")
        c = winseat.Client(self.fake.url, token_file=path)
        c.call("list_apps")
        self.assertEqual(header(self.fake.last, "X-Winseat-Token"), "from-file")
        # Only the first non-empty line counts (as in winseatd).
        with open(path, "w", encoding="utf-8") as f:
            f.write("\n  first-line  \r\nsecond line\n")
        c = winseat.Client(self.fake.url, token_file=path)
        c.call("list_apps")
        self.assertEqual(header(self.fake.last, "X-Winseat-Token"), "first-line")

    def test_force_sent_only_when_true(self) -> None:
        self.client.type_text("app-1", "x")
        self.assertNotIn("force", self.fake.last.json())
        self.client.type_text("app-1", "x", force=True)
        self.assertIs(self.fake.last.json()["force"], True)
        self.client.key("app-1", "ctrl+s", force=True)
        self.assertIs(self.fake.last.json()["force"], True)
        self.client.click("app-1", 1, 2, force=True)
        self.assertIs(self.fake.last.json()["force"], True)

    def test_none_args_left_out(self) -> None:
        self.fake.reply(200, {"ok": True, "windows": [{"pid": 1, "title": "x"}]})
        wins = self.client.list_windows()
        self.assertEqual(wins, [{"pid": 1, "title": "x"}])
        self.assertEqual(self.fake.last.json(), {})

    def test_unicode_passes_through_unchanged(self) -> None:
        self.fake.reply(200, {"ok": True, "windows": [{"title": "מחשבון — Calculator"}]})
        wins = self.client.list_windows(filter=HEBREW)
        self.assertEqual(wins[0]["title"], "מחשבון — Calculator")
        rec = self.fake.last
        self.assertEqual(rec.json(), {"filter": HEBREW})
        self.assertIn(HEBREW.encode("utf-8"), rec.body)  # raw UTF-8, not \\u escapes

        for text in (HEBREW, RUSSIAN, MIXED, "‏RTL mark‪"):
            self.client.type_text("app-1", text)
            body = self.fake.last.json()
            self.assertEqual(self.fake.last.path, "/v1/type_text")
            self.assertEqual(body, {"app_id": "app-1", "text": text})

    def test_type_text_rejects_non_str(self) -> None:
        with self.assertRaises(TypeError):
            self.client.type_text("app-1", b"bytes")  # type: ignore[arg-type]

    def test_click_grid(self) -> None:
        self.client.click("app-1", 500, 250.5, space="grid", double=True)
        self.assertEqual(self.fake.last.path, "/v1/click")
        self.assertEqual(
            self.fake.last.json(),
            {"app_id": "app-1", "x": 500, "y": 250.5, "button": "left", "double": True,
             "space": "grid"},
        )

    def test_click_at_cursor(self) -> None:
        self.client.click("app-1", button="right", hold_ms=80)
        self.assertEqual(
            self.fake.last.json(),
            {"app_id": "app-1", "button": "right", "double": False, "hold_ms": 80, "space": "px"},
        )

    def test_bad_space(self) -> None:
        with self.assertRaises(ValueError):
            self.client.move("app-1", 1, 2, space="pt")
        with self.assertRaises(ValueError):
            self.client.click("app-1", x=1)
        self.assertEqual(self.fake.requests, [])

    def test_scroll(self) -> None:
        self.client.scroll("app-1", -3)
        self.assertEqual(
            self.fake.last.json(),
            {"app_id": "app-1", "amount": -3, "horizontal": False, "space": "px"},
        )
        self.client.scroll("app-1", 2, x=10, y=20, horizontal=True, space="grid")
        self.assertEqual(
            self.fake.last.json(),
            {"app_id": "app-1", "amount": 2, "x": 10, "y": 20, "horizontal": True,
             "space": "grid"},
        )

    def test_drag_move_keys(self) -> None:
        self.client.drag("app-1", 1, 2, 3, 4, space="grid")
        self.assertEqual(
            self.fake.last.json(),
            {"app_id": "app-1", "x1": 1, "y1": 2, "x2": 3, "y2": 4, "button": "left",
             "space": "grid"},
        )
        self.client.move("app-1", 5, 6, device_id="vmouse-1")
        self.assertEqual(
            self.fake.last.json(),
            {"app_id": "app-1", "x": 5, "y": 6, "space": "px", "device_id": "vmouse-1"},
        )
        self.client.key("app-1", "ctrl+s")
        self.assertEqual(self.fake.last.path, "/v1/key")
        self.assertEqual(self.fake.last.json(), {"app_id": "app-1", "keys": "ctrl+s"})
        self.client.tap("app-1", "i", hold_ms=50)
        self.assertEqual(self.fake.last.json(), {"app_id": "app-1", "key": "i", "hold_ms": 50})

    def test_devices(self) -> None:
        self.fake.reply(200, {"ok": True, "devices": [{"device_id": "vmouse-1"}]})
        self.assertEqual(self.client.list_devices(kind="mouse"), [{"device_id": "vmouse-1"}])
        self.assertEqual(self.fake.last.json(), {"kind": "mouse"})
        self.fake.reply(200, {"ok": True, "device_id": "vkbd-1", "lease_id": "L1",
                              "expires_in": 30})
        lease = self.client.claim_device(kind="keyboard", agent="bot")
        self.assertEqual(lease["lease_id"], "L1")
        self.assertEqual(self.fake.last.json(), {"kind": "keyboard", "agent": "bot"})
        self.client.bind_device("L1", "app-1")
        self.assertEqual(self.fake.last.json(), {"lease_id": "L1", "app_id": "app-1"})
        self.client.heartbeat("L1")
        self.assertEqual(self.fake.last.path, "/v1/heartbeat")
        self.client.release_device("L1")
        self.assertEqual(self.fake.last.path, "/v1/release_device")
        with self.assertRaises(ValueError):
            self.client.claim_device()

    def test_wait_idle_and_detach_state(self) -> None:
        self.client.wait_idle("app-1", timeout_ms=3000, quiet_ms=200)
        self.assertEqual(
            self.fake.last.json(), {"app_id": "app-1", "timeout_ms": 3000, "quiet_ms": 200}
        )
        self.fake.reply(200, {"ok": True, "owner": "agent", "alive": True})
        self.assertEqual(self.client.state("app-1")["owner"], "agent")
        self.client.detach("app-1")
        self.assertEqual(self.fake.last.path, "/v1/detach")
        self.assertEqual(self.fake.last.json(), {"app_id": "app-1"})
        self.client.detach("app-1", close=True)
        self.assertEqual(self.fake.last.json(), {"app_id": "app-1", "close": True})

    def test_call_generic(self) -> None:
        self.fake.reply(200, {"ok": True, "new": 1})
        r = self.client.call("future_tool", {"a": 1, "skip": None}, b="ב")
        self.assertEqual(r, {"ok": True, "new": 1})
        self.assertEqual(self.fake.last.path, "/v1/future_tool")
        self.assertEqual(self.fake.last.json(), {"a": 1, "b": "ב"})

    def test_launch(self) -> None:
        self.fake.reply(200, {"ok": True, "app_id": "app-77", "backend": "seat",
                              "wayland_display": "wayland-3"})
        r = self.client.launch(["foot", "-T", HEBREW])
        self.assertEqual(r["backend"], "seat")
        rec = self.fake.last
        self.assertEqual(rec.method, "POST")
        self.assertEqual(rec.path, "/v1/launch")
        self.assertEqual(rec.json(), {"command": ["foot", "-T", HEBREW]})
        self.assertIn(HEBREW.encode("utf-8"), rec.body)  # argv passes through unchanged

        self.client.launch(("foot",), width=1024, height=700, env={"LANG": "he_IL.UTF-8"})
        self.assertEqual(
            self.fake.last.json(),
            {"command": ["foot"], "width": 1024, "height": 700, "env": {"LANG": "he_IL.UTF-8"}},
        )

    def test_launch_validates_argv(self) -> None:
        with self.assertRaises(TypeError):
            self.client.launch("foot -e htop")  # type: ignore[arg-type]
        with self.assertRaises(ValueError):
            self.client.launch([])
        with self.assertRaises(ValueError):
            self.client.launch(["foot", 3])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            self.client.launch(["foot"], env={"A": 1})  # type: ignore[dict-item]
        self.assertEqual(self.fake.requests, [])

    def test_launch_unsupported_maps(self) -> None:
        self.fake.reply(501, {"ok": False, "code": "unsupported", "error": "sway is missing"})
        with self.assertRaises(winseat.Unsupported):
            self.client.launch(["foot"])

    def test_launch_windows(self) -> None:
        self.fake.reply(200, {"ok": True, "app_id": "app-90", "backend": "hook",
                              "launched_pid": 88})
        profile = "C:\\Temp\\פרופיל-1"
        argv = ["msedge.exe", "--user-data-dir=" + profile, "--no-first-run"]
        r = self.client.launch(argv, env={"LANG": "he"}, cwd="C:\\Temp",
                               find={"cmdline_contains": profile, "timeout_ms": 5000})
        self.assertEqual(r["launched_pid"], 88)
        self.assertEqual(self.fake.last.path, "/v1/launch")
        self.assertEqual(
            self.fake.last.json(),
            {"command": argv, "env": {"LANG": "he"}, "cwd": "C:\\Temp",
             "find": {"cmdline_contains": profile, "timeout_ms": 5000}},
        )
        self.client.launch(["notepad.exe"], find={"timeout_ms": 0})
        self.assertEqual(self.fake.last.json(),
                         {"command": ["notepad.exe"], "find": {"timeout_ms": 0}})

    def test_launch_validates_find_and_cwd(self) -> None:
        with self.assertRaises(ValueError):
            self.client.launch(["a.exe"], find={"pid": 1})
        with self.assertRaises(TypeError):
            self.client.launch(["a.exe"], find={"cmdline_contains": 5})
        with self.assertRaises(TypeError):
            self.client.launch(["a.exe"], find={"timeout_ms": "5"})
        with self.assertRaises(TypeError):
            self.client.launch(["a.exe"], find={"timeout_ms": True})
        with self.assertRaises(TypeError):
            self.client.launch(["a.exe"], cwd=b"C:\\")  # type: ignore[arg-type]
        self.assertEqual(self.fake.requests, [])

    def test_attach_by_identity(self) -> None:
        self.client.attach(cmdline_contains="--user-data-dir=C:\\T")
        self.assertEqual(self.fake.last.json(), {"cmdline_contains": "--user-data-dir=C:\\T"})
        self.client.attach(child_of=1234)
        self.assertEqual(self.fake.last.json(), {"child_of": 1234})
        self.client.attach(cmdline_contains="x", child_of=7)
        self.assertEqual(self.fake.last.json(), {"cmdline_contains": "x", "child_of": 7})
        with self.assertRaises(ValueError):
            self.client.attach(pid=1, child_of=7)
        with self.assertRaises(ValueError):
            self.client.attach(exe="a.exe", cmdline_contains="x")

    def test_view(self) -> None:
        self.fake.reply(200, {"ok": True, "viewing": True, "port": 5901, "url": "vnc://127.0.0.1:5901"})
        self.assertEqual(self.client.view("app-77")["port"], 5901)
        self.assertEqual(self.fake.last.path, "/v1/view")
        self.assertEqual(self.fake.last.json(), {"app_id": "app-77"})
        self.client.view("app-77", enable=False)
        self.assertEqual(self.fake.last.json(), {"app_id": "app-77", "enable": False})

    def test_attach_needs_one_selector(self) -> None:
        with self.assertRaises(ValueError):
            self.client.attach()
        with self.assertRaises(ValueError):
            self.client.attach(pid=1, exe="a.exe")

    def test_tools_is_get(self) -> None:
        self.fake.reply(200, {"ok": True, "tools": []})
        self.client.tools()
        self.assertEqual(self.fake.last.method, "GET")
        self.assertEqual(self.fake.last.path, "/v1/tools")


class ScreenshotTests(ClientTestBase):
    def test_decode_and_save(self) -> None:
        png = b"\x89PNG\r\n\x1a\nfake-bytes"
        self.fake.reply(200, {
            "ok": True, "width": 640, "height": 480, "scale": 0.5,
            "client_width": 1280, "client_height": 960, "format": "png",
            "mime_type": "image/png", "data": base64.b64encode(png).decode("ascii"),
        })
        shot = self.client.screenshot("app-1", max_side=640)
        self.assertEqual(self.fake.last.json(), {"app_id": "app-1", "max_side": 640,
                                                 "format": "png"})
        self.assertEqual((shot.width, shot.height, shot.scale), (640, 480, 0.5))
        self.assertEqual(shot.mime_type, "image/png")
        self.assertEqual(shot.data, png)
        self.assertEqual(shot.info["client_width"], 1280)
        self.assertNotIn("data", shot.info)
        path = os.path.join(tempfile.mkdtemp(), "shot.png")
        shot.save(path)
        with open(path, "rb") as f:
            self.assertEqual(f.read(), png)

    def test_missing_data(self) -> None:
        self.fake.reply(200, {"ok": True, "width": 1, "height": 1, "scale": 1})
        with self.assertRaises(winseat.WinseatError) as cm:
            self.client.screenshot("app-1")
        self.assertEqual(cm.exception.code, "bad_reply")


class ErrorMappingTests(ClientTestBase):
    def check(self, status: int, body: Any, cls: type, code: str, message: str) -> None:
        self.fake.reply(status, body)
        with self.assertRaises(winseat.WinseatError) as cm:
            self.client.call("attach", title="World of Warcraft")
        e = cm.exception
        self.assertIs(type(e), cls)
        self.assertEqual(e.code, code)
        self.assertEqual(e.message, message)
        self.assertEqual(e.status, status)

    def test_codes(self) -> None:
        table = [
            ("unauthorized", winseat.Unauthorized, 401),
            ("denied", winseat.Denied, 400),
            ("refused", winseat.Refused, 400),
            ("not_found", winseat.NotFound, 404),
            ("timeout", winseat.Timeout, 400),
            ("unsupported", winseat.Unsupported, 400),
            ("bitness_mismatch", winseat.BitnessMismatch, 400),
            ("inject_failed", winseat.InjectFailed, 400),
            ("permission", winseat.PermissionRequired, 403),
            ("pipe_failed", winseat.PipeFailed, 500),
            ("no_window", winseat.NoWindow, 404),
            ("bad_request", winseat.BadRequest, 400),
            ("unknown_tool", winseat.UnknownTool, 404),
            ("forbidden_origin", winseat.ForbiddenOrigin, 403),
            ("internal", winseat.InternalError, 500),
        ]
        for code, cls, status in table:
            with self.subTest(code=code):
                self.check(status, {"ok": False, "error": "boom " + code, "code": code},
                           cls, code, "boom " + code)

    def test_code_spelling_variants(self) -> None:
        self.check(400, {"ok": False, "error": "x", "code": "BitnessMismatch"},
                   winseat.BitnessMismatch, "BitnessMismatch", "x")
        self.check(400, {"ok": False, "error": "x", "code": "not-found"},
                   winseat.NotFound, "not-found", "x")

    def test_unknown_code(self) -> None:
        self.check(400, {"ok": False, "error": "new thing", "code": "something_new"},
                   winseat.WinseatError, "something_new", "new thing")

    def test_missing_code(self) -> None:
        self.check(400, {"ok": False, "error": "unknown app_id app-9"},
                   winseat.WinseatError, "unknown", "unknown app_id app-9")

    def test_missing_code_401(self) -> None:
        self.check(401, {"ok": False, "error": "bad token"},
                   winseat.Unauthorized, "unauthorized", "bad token")

    def test_hebrew_message_unchanged(self) -> None:
        self.check(400, {"ok": False, "error": "חלון לא נמצא: " + HEBREW, "code": "not_found"},
                   winseat.NotFound, "not_found", "חלון לא נמצא: " + HEBREW)

    def test_ok_false_with_200(self) -> None:
        self.check(200, {"ok": False, "error": "nope", "code": "refused"},
                   winseat.Refused, "refused", "nope")

    def test_non_json_error_body(self) -> None:
        self.check(405, "method not allowed", winseat.WinseatError, "unknown",
                   "method not allowed")

    def test_non_json_success_body(self) -> None:
        self.fake.reply(200, "hello")
        with self.assertRaises(winseat.WinseatError) as cm:
            self.client.call("list_apps")
        self.assertEqual(cm.exception.code, "bad_reply")

    def test_connection_refused(self) -> None:
        port = self.fake.port
        self.fake.close()
        c = winseat.Client("http://127.0.0.1:%d" % port, timeout=2)
        with self.assertRaises(winseat.WinseatError) as cm:
            c.call("list_apps")
        self.assertIn(cm.exception.code, ("connection", "timeout"))
        self.assertIsNone(cm.exception.status)
        self.fake = FakeWinseatd()  # for tearDown

    def test_subclasses(self) -> None:
        for cls in errors.CODE_CLASSES.values():
            self.assertTrue(issubclass(cls, winseat.WinseatError))
        e = winseat.Refused(message="human owns the app")
        self.assertEqual(e.code, "refused")
        self.assertIn("human owns the app", str(e))


if __name__ == "__main__":
    unittest.main()
