"""winseat.discover: the order ports are tried in and which token each one gets."""

import importlib
import json
import os
import shutil
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from typing import Any, Dict, List

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src"))

import winseat  # noqa: E402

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
        # Every candidate is asked at once, each with its own token file (none for 47800).
        # discover() does not wait for candidates after the winner: give the last one a moment.
        deadline = time.time() + 5
        while len(tried) < 4 and time.time() < deadline:
            time.sleep(0.01)
        self.assertEqual(sorted(tried, key=lambda x: x[0]), [
            ("http://127.0.0.1:47800", None),
            ("http://127.0.0.1:51000", "old"),
            ("http://127.0.0.1:52000", "new"),
            ("http://127.0.0.1:53000", "mid"),
        ])
        # 47800 first, then newest first.
        self.assertEqual(
            disc._candidates(None, None, None, self.dir),
            [(47800, None), (52000, "new"), (53000, "mid"), (51000, "old")],
        )

    def test_parallel_but_candidate_order_wins(self) -> None:
        self.token(51000, "old", 1000)
        self.token(52000, "new", 3000)
        barrier = threading.Barrier(3, timeout=5)

        def probe(c: winseat.Client) -> Dict[str, Any]:
            # Only returns when all three are being asked at the same time.
            barrier.wait()
            if c.base_url.endswith(":47800"):
                time.sleep(0.2)  # the earlier candidate answers last
                raise winseat.WinseatError("connection", "nothing there")
            return {"ok": True, "port": c.base_url}

        found = disc.discover(folder=self.dir, probe=probe)
        # 52000 (newer token file) comes before 51000, though both answered.
        self.assertEqual(found.port, 52000)
        self.assertEqual(found.token, "new")

        # An earlier candidate that answers slowly still wins over a fast later one.
        def slow_first(c: winseat.Client) -> Dict[str, Any]:
            if c.base_url.endswith(":47800"):
                time.sleep(0.2)
            return {"ok": True}

        self.assertEqual(disc.discover(folder=self.dir, probe=slow_first).port, 47800)

    def test_missing_token_file_does_not_fall_back(self) -> None:
        self.token(51000, "folder-token", 1000)
        seen: List[Any] = []

        def probe(c: winseat.Client) -> Dict[str, Any]:
            seen.append((c.base_url, c.token))
            return {"ok": True}

        missing = os.path.join(self.dir, "gone", "token-51000.txt")
        found = disc.discover(token_file=missing, folder=self.dir, probe=probe)
        self.assertEqual((found.port, found.token), (51000, None))
        self.assertEqual(seen, [("http://127.0.0.1:51000", None)])
        # Unreadable (a folder, not a file): no token either.
        found = disc.discover(token_file=self.dir, port=51000, folder=self.dir, probe=probe)
        self.assertIsNone(found.token)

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

    def test_refused_token_is_not_not_running(self) -> None:
        from winseat.errors import Unauthorized

        self.token(51000, "stale", 1000)
        self.token(52000, "other", 2000)

        def probe(c: winseat.Client) -> Dict[str, Any]:
            if c.base_url.endswith(":51000"):
                raise Unauthorized("unauthorized", "missing or wrong X-Winseat-Token header", 401)
            raise winseat.WinseatError("connection", "nothing there")

        with self.assertRaises(Unauthorized) as cm:
            disc.discover(folder=self.dir, probe=probe)
        self.assertEqual(cm.exception.code, "unauthorized")
        self.assertIn("127.0.0.1:51000", cm.exception.message)
        self.assertIn("rejected the token", cm.exception.message)
        self.assertNotIn("not running", cm.exception.message)

        # An older daemon: HTTP 401 without a code still counts.
        def probe_401(c: winseat.Client) -> Dict[str, Any]:
            if c.base_url.endswith(":52000"):
                raise winseat.WinseatError("unknown", "HTTP 401", 401)
            raise winseat.WinseatError("connection", "nothing there")

        with self.assertRaises(winseat.WinseatError) as cm:
            disc.discover(folder=self.dir, probe=probe_401)
        self.assertEqual(cm.exception.message, disc.rejected_token(52000))

        # Another daemon answering still wins.
        def probe_ok(c: winseat.Client) -> Dict[str, Any]:
            if c.base_url.endswith(":52000"):
                return {"ok": True}
            return probe(c)

        self.assertEqual(disc.discover(folder=self.dir, probe=probe_ok).port, 52000)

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


if __name__ == "__main__":
    unittest.main()
