"""winseat.discover order and the panel's formatting helpers (no GUI is created)."""

import importlib
import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from typing import Any, Dict, List

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src"))

import winseat  # noqa: E402
from winseat import panel  # noqa: E402

# The module, not the function `winseat.discover` that the package exports under its name.
disc = importlib.import_module("winseat.discover")


class DiscoveryOrderTests(unittest.TestCase):
    def test_port_of_token_file(self) -> None:
        self.assertEqual(disc.port_of_token_file("token-47800.txt"), 47800)
        for bad in ("token-0.txt", "token-x.txt", "token-70000.txt", "token-1.txt.tmp-3", "ready.txt"):
            with self.subTest(name=bad):
                self.assertIsNone(disc.port_of_token_file(bad))

    def test_ports_to_try(self) -> None:
        files = [(51000, 10.0), (47800, 50.0), (52000, 30.0), (53000, 20.0)]
        self.assertEqual(disc.ports_to_try(None, None, files), [47800, 52000, 53000, 51000])
        self.assertEqual(disc.ports_to_try(None, None, []), [47800])
        self.assertEqual(disc.ports_to_try(9000, None, files), [9000])
        self.assertEqual(disc.ports_to_try(None, os.path.join("d", "token-51000.txt"), files), [51000])
        self.assertEqual(disc.ports_to_try(None, "mine.txt", files), [47800])


class DiscoverTests(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = tempfile.mkdtemp(prefix="winseat-disc-")

    def tearDown(self) -> None:
        shutil.rmtree(self.dir, ignore_errors=True)

    def token(self, port: int, text: str, mtime: float) -> None:
        path = os.path.join(self.dir, "token-%d.txt" % port)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text + "\n")
        os.utime(path, (mtime, mtime))

    def test_order_tokens_and_first_answer(self) -> None:
        self.token(51000, "old", 1000)
        self.token(52000, "new", 3000)
        self.token(53000, "mid", 2000)
        tried: List[Any] = []

        def probe(c: winseat.Client) -> Dict[str, Any]:
            tried.append((c.base_url, c.token))
            if c.base_url.endswith(":53000"):
                return {"ok": True, "apps": []}
            raise winseat.WinseatError("connection", "nothing there")

        found = disc.discover(folder=self.dir, probe=probe)
        self.assertEqual(found.port, 53000)
        self.assertEqual(found.token, "mid")
        self.assertEqual(found.status, {"ok": True, "apps": []})
        # 47800 first (no token file for it), then newest first, stopping at the first answer.
        self.assertEqual(tried, [
            ("http://127.0.0.1:47800", None),
            ("http://127.0.0.1:52000", "new"),
            ("http://127.0.0.1:53000", "mid"),
        ])

    def test_none_answers(self) -> None:
        self.token(51000, "t", 1000)

        def probe(c: winseat.Client) -> Dict[str, Any]:
            raise winseat.WinseatError("connection", "nothing there")

        with self.assertRaises(winseat.WinseatError) as cm:
            disc.discover(folder=self.dir, probe=probe)
        self.assertEqual(cm.exception.code, "not_running")
        self.assertIn("winseatd serve", cm.exception.message)
        # An explicit port reports what went wrong there.
        with self.assertRaises(winseat.WinseatError) as cm:
            disc.discover(port=51000, folder=self.dir, probe=probe)
        self.assertEqual(cm.exception.code, "connection")

    def test_explicit_token_wins(self) -> None:
        self.token(47800, "from-file", 1000)
        seen: List[Any] = []

        def probe(c: winseat.Client) -> Dict[str, Any]:
            seen.append(c.token)
            return {"ok": True}

        disc.discover(port=47800, token="given", folder=self.dir, probe=probe)
        # A given token never goes to ports found by scanning.
        with self.assertRaises(ValueError):
            disc.discover(token="given", folder=self.dir, probe=probe)
        tf = os.path.join(self.dir, "other.txt")
        with open(tf, "w", encoding="utf-8") as f:
            f.write("tf\n")
        disc.discover(token_file=tf, folder=self.dir, probe=probe)
        self.assertEqual(seen, ["given", "tf"])

    def test_against_a_fake_daemon(self) -> None:
        class H(BaseHTTPRequestHandler):
            def log_message(self, *args: Any) -> None:
                pass

            def do_POST(self) -> None:
                n = int(self.headers.get("Content-Length") or 0)
                self.rfile.read(n)
                ok = self.path == "/v1/status" and self.headers.get("X-Winseat-Token") == "tok"
                data = json.dumps({"ok": ok, "apps": [], "code": None if ok else "unauthorized"}).encode()
                self.send_response(200 if ok else 401)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        srv = HTTPServer(("127.0.0.1", 0), H)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            self.token(port, "tok", 1000)
            found = disc.discover(port=port, folder=self.dir)
            self.assertEqual(found.status["apps"], [])
            self.assertEqual(found.client.status()["ok"], True)
        finally:
            srv.shutdown()
            srv.server_close()


APP = {
    "app_id": "app-4321", "pid": 4321, "exe": "heroes3.exe", "title": "Heroes III", "bits": 32,
    "backend": "hook", "owner": "auto", "owner_now": "human", "actions_per_s": 4.2, "queue": 0,
    "clicks": 128, "clicks_delivered": 120, "game_cursor": [320, 240], "busy": False,
}


class PanelHelperTests(unittest.TestCase):
    def test_lines(self) -> None:
        self.assertEqual(panel.app_name(APP), "Heroes III")
        self.assertEqual(panel.app_name({"exe": "Game.EXE", "title": " "}), "Game")
        self.assertEqual(panel.app_name({"app_id": "app-1"}), "app-1")
        self.assertEqual(panel.file_line(APP), "heroes3.exe · 32-bit · hook")
        self.assertEqual(panel.file_line({"backend": "seat"}), "off-screen seat")
        self.assertEqual(panel.file_line({}), "")
        parts = panel.counter_parts(APP)
        self.assertEqual(panel.counters_text(parts), "act/s 4.2   queue 0   clicks 120/128   cursor 320 240")
        no_cursor = dict(APP, game_cursor=None)
        self.assertEqual([k for k, _ in panel.counter_parts(no_cursor)], ["act/s", "queue", "clicks"])
        self.assertTrue(panel.yours_until_leave(APP))
        self.assertFalse(panel.yours_until_leave(dict(APP, owner_now="agent")))
        self.assertFalse(panel.yours_until_leave(dict(APP, owner="human")))
        self.assertEqual(panel.windows_label(1), "1 window")
        self.assertEqual(panel.windows_label(3), "3 windows")

    def test_direction(self) -> None:
        self.assertTrue(panel.is_rtl("מחשבון — Calculator"))
        self.assertTrue(panel.is_rtl("123 שלום"))  # digits are weak: the Hebrew decides
        self.assertFalse(panel.is_rtl("Calculator — מחשבון"))
        self.assertFalse(panel.is_rtl("123"))

    def test_colours_and_burn_in(self) -> None:
        self.assertEqual(panel.blend("#8ea6a5", 1.0), "#8ea6a5")
        self.assertEqual(panel.blend("#8ea6a5", 0.5), "#475352")
        self.assertEqual(panel.blend("#ffffff", 0.0), "#000000")
        self.assertEqual(panel.burn_offset(0), (0, 0))
        self.assertEqual(panel.burn_offset(179.9), (0, 0))
        self.assertEqual(panel.burn_offset(180), panel.OFFSETS[1])
        self.assertEqual(panel.burn_offset(180 * len(panel.OFFSETS)), (0, 0))
        for dx, dy in panel.OFFSETS:
            self.assertTrue(0 <= dx <= 2 and 0 <= dy <= 2)
        self.assertFalse(panel.should_dim(100.0, 50.0, False))
        self.assertTrue(panel.should_dim(110.0, 50.0, False))
        self.assertFalse(panel.should_dim(110.0, 50.0, True))
        self.assertEqual(panel.signature({"b": 1, "a": 2}), panel.signature({"a": 2, "b": 1}))
        self.assertNotEqual(panel.signature(None), panel.signature({"apps": []}))

    def test_position_file(self) -> None:
        d = tempfile.mkdtemp(prefix="winseat-panel-")
        try:
            path = os.path.join(d, "sub", "panel.json")
            self.assertIsNone(panel.load_position(path))
            panel.save_position(path, 120, -5)
            self.assertEqual(panel.load_position(path), (120, -5))
            with open(path, "w", encoding="utf-8") as f:
                f.write('{"x": "a", "y": 1}')
            self.assertIsNone(panel.load_position(path))
        finally:
            shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
