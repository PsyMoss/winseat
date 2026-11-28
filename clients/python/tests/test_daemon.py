"""Ready-line parsing and Daemon.start against a fake winseatd (a small Python script)."""

import os
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src"))

import winseat  # noqa: E402
from winseat import parse_ready_file_text, parse_ready_line  # noqa: E402


class ReadyLineTests(unittest.TestCase):
    def test_basic(self) -> None:
        info = parse_ready_line("winseatd ready http://127.0.0.1:51234 pid=4321 bits=32")
        assert info is not None
        self.assertEqual(info.url, "http://127.0.0.1:51234")
        self.assertEqual(info.port, 51234)
        self.assertEqual(info.pid, 4321)
        self.assertEqual(info.bits, 32)
        self.assertIsNone(info.token_file)

    def test_crlf_and_trailing_slash(self) -> None:
        info = parse_ready_line("winseatd ready http://127.0.0.1:80/ pid=1 bits=64\r\n")
        assert info is not None
        self.assertEqual((info.url, info.port, info.pid, info.bits),
                         ("http://127.0.0.1:80", 80, 1, 64))

    def test_token_file_with_spaces(self) -> None:
        path = r"C:\Users\John Doe\AppData\Local\Temp\winseat x\token.txt"
        info = parse_ready_line(
            "winseatd ready http://127.0.0.1:47800 pid=7 bits=64 token_file=" + path
        )
        assert info is not None
        self.assertEqual(info.token_file, path)
        self.assertEqual(info.pid, 7)

    def test_token_file_quoted_and_unicode(self) -> None:
        path = r"C:\Users\אבי\Temp\token.txt"
        info = parse_ready_line(
            'winseatd ready http://127.0.0.1:47800 pid=7 bits=64 token_file="%s"' % path
        )
        assert info is not None
        self.assertEqual(info.token_file, path)

    def test_without_pid_bits(self) -> None:
        info = parse_ready_line("winseatd ready http://127.0.0.1:9")
        assert info is not None
        self.assertEqual((info.port, info.pid, info.bits), (9, None, None))

    def test_not_ready_lines(self) -> None:
        for line in ("", "winseatd listening", "ready http://127.0.0.1:1 pid=1",
                     "winseatd ready nonsense", "winseatd ready http://127.0.0.1 pid=1",
                     "[info] winseatd ready http://127.0.0.1:1 pid=1 bits=32"):
            with self.subTest(line=line):
                self.assertIsNone(parse_ready_line(line))

    def test_file_text(self) -> None:
        info = parse_ready_file_text(
            "\ufeffwinseatd ready http://127.0.0.1:5000 pid=2 bits=32\n"
        )
        assert info is not None
        self.assertEqual(info.port, 5000)
        info = parse_ready_file_text(
            '{"url": "http://127.0.0.1:5001", "pid": 3, "bits": 64, "token_file": "C:\\\\t.txt"}'
        )
        assert info is not None
        self.assertEqual((info.port, info.pid, info.bits, info.token_file),
                         (5001, 3, 64, "C:\\t.txt"))
        info = parse_ready_file_text('{"port": 5002}')
        assert info is not None
        self.assertEqual(info.url, "http://127.0.0.1:5002")
        self.assertIsNone(parse_ready_file_text('{"url": "http://127.0.0.1:50'))
        self.assertIsNone(parse_ready_file_text(""))


FAKE_DAEMON = textwrap.dedent(
    r'''
    import argparse, json, os, sys, time
    from http.server import BaseHTTPRequestHandler, HTTPServer

    sys.stdout.reconfigure(encoding="utf-8")
    p = argparse.ArgumentParser()
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--ready-file", required=True)
    p.add_argument("--token")
    p.add_argument("--token-file")
    p.add_argument("--parent-pid", type=int)
    p.add_argument("--mode", default="stdout")
    a = p.parse_args()

    if a.mode == "exit":
        print("error: cannot start", file=sys.stderr, flush=True)
        sys.exit(3)
    if a.mode == "hang":
        time.sleep(60)
        sys.exit(0)

    token = a.token
    token_file = None
    if token is None and a.token_file:
        with open(a.token_file, encoding="utf-8") as f:
            token = next((l.strip() for l in f if l.strip()), None)
        token_file = a.token_file
    if token is None:
        token = "generated-token"
        token_file = os.path.join(os.path.dirname(a.ready_file), "token file.txt")
        with open(token_file, "w", encoding="utf-8") as f:
            f.write(token + "\n")

    class H(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            n = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(n) if n else b"{}"
            if self.headers.get("X-Winseat-Token") == token:
                status = 200
                reply = {"ok": True, "path": self.path, "echo": json.loads(body.decode("utf-8"))}
            else:
                status = 401
                reply = {"ok": False, "error": "bad token", "code": "unauthorized"}
            data = json.dumps(reply, ensure_ascii=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    s = HTTPServer(("127.0.0.1", a.port), H)
    line = "winseatd ready http://127.0.0.1:%d pid=%d bits=64" % (s.server_address[1], os.getpid())
    if token_file:
        line += " token_file=" + token_file
    print("winseatd 0.1.0 starting", flush=True)
    if a.mode == "file":
        tmp = a.ready_file + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            f.write(line + "\n")
        os.replace(tmp, a.ready_file)
    else:
        print(line, flush=True)
    s.serve_forever()
    '''
)


class DaemonTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.dir = tempfile.mkdtemp(prefix="winseat-test-")
        cls.script = os.path.join(cls.dir, "fake_winseatd.py")
        with open(cls.script, "w", encoding="utf-8") as f:
            f.write(FAKE_DAEMON)

    def argv(self) -> list:
        return [sys.executable, "-I", self.script]

    def test_stdout_ready_with_token(self) -> None:
        with winseat.Daemon.start(self.argv(), token="tok", ready_timeout=20) as d:
            self.assertTrue(d.running)
            self.assertGreater(d.port, 0)
            self.assertEqual(d.bits, 64)
            self.assertEqual(d.token, "tok")
            self.assertIsNotNone(d.info.pid)  # the fake's own pid (venv python may be a launcher)
            r = d.client().call("type_text", app_id="app-1", text="שלום Привет")
            self.assertEqual(r["path"], "/v1/type_text")
            self.assertEqual(r["echo"], {"app_id": "app-1", "text": "שלום Привет"})
            # The token goes in a private file, never on the command line.
            args = list(d.proc.args)
            self.assertNotIn("tok", args)
            self.assertNotIn("--token", args)
            token_path = args[args.index("--token-file") + 1]
            with open(token_path, encoding="utf-8") as f:
                self.assertEqual(f.read(), "tok\n")
            if os.name == "posix":
                self.assertEqual(os.stat(token_path).st_mode & 0o777, 0o600)
            self.assertEqual(args[args.index("--parent-pid") + 1], str(os.getpid()))
        self.assertFalse(d.running)
        self.assertFalse(os.path.exists(token_path))

    def test_ready_file_and_token_file(self) -> None:
        d = winseat.Daemon.start(self.argv(), ready_timeout=20, extra_args=["--mode", "file"])
        try:
            self.assertEqual(d.token, "generated-token")
            assert d.info.token_file is not None
            self.assertTrue(d.info.token_file.endswith("token file.txt"))
            self.assertTrue(d.client().call("list_apps")["ok"])
            bad = winseat.Client(d.url, token="wrong")
            with self.assertRaises(winseat.Unauthorized):
                bad.call("list_apps")
        finally:
            d.stop()
        self.assertFalse(d.running)

    def test_exit_before_ready(self) -> None:
        with self.assertRaises(winseat.WinseatError) as cm:
            winseat.Daemon.start(self.argv(), ready_timeout=20, extra_args=["--mode", "exit"])
        self.assertEqual(cm.exception.code, "daemon_exited")
        self.assertIn("cannot start", cm.exception.message)

    def test_ready_timeout(self) -> None:
        with self.assertRaises(winseat.Timeout):
            winseat.Daemon.start(self.argv(), ready_timeout=1.5, extra_args=["--mode", "hang"])

    def test_missing_exe(self) -> None:
        with self.assertRaises(OSError):
            winseat.Daemon.start(os.path.join(self.dir, "no-such-winseatd.exe"))


if __name__ == "__main__":
    unittest.main()
