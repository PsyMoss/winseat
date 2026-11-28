"""winseat.pipe.PipeClient without a real hook (commands recorded)."""

import os
import sys
import unittest
from typing import List

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src"))

import winseat  # noqa: E402
from winseat.pipe import PipeClient, legacy_pipe_name, pipe_name  # noqa: E402


class Recorder(PipeClient):
    def __init__(self, reply: str = "") -> None:
        super().__init__(1234)
        self.sent: List[str] = []
        self.reply = reply

    def command(self, line: str) -> str:
        self.sent.append(line)
        return self.reply


class PipeTests(unittest.TestCase):
    def test_names(self) -> None:
        self.assertEqual(pipe_name(42), r"\\.\pipe\winseat-42")
        self.assertEqual(legacy_pipe_name(42), r"\\.\pipe\vinput-42")
        self.assertEqual(PipeClient(42).path, r"\\.\pipe\winseat-42")

    def test_type_text_mixed(self) -> None:
        r = Recorder()
        r.type_text("Hi שלום!\r\n")
        self.assertEqual(r.sent, [
            "key_down shift", "tap h", "key_up shift", "tap i", "tap space",
            "char U+05E9", "char U+05DC", "char U+05D5", "char U+05DD",
            "key_down shift", "tap 1", "key_up shift", "tap enter",
        ])

    def test_char_outside_bmp_and_errors(self) -> None:
        r = Recorder()
        r.char("🙂")
        self.assertEqual(r.sent, ["char U+1F642"])
        with self.assertRaises(ValueError):
            r.char(0)
        with self.assertRaises(ValueError):
            r.char(0xD800)
        with self.assertRaises(ValueError):
            r.char("ab")

    def test_scroll_and_click(self) -> None:
        r = Recorder()
        r.scroll(-2)
        r.scroll(1, horizontal=True)
        r.click("right", 80)
        r.move(10.6, 3)
        self.assertEqual(r.sent, ["wheel -240", "wheel 120 h", "click right 80", "move 10 3"])

    def test_state_parse(self) -> None:
        r = Recorder("mode=bot x=10 y=-2 hwnd=1a2b title=x")
        self.assertEqual(r.state(), {"mode": "bot", "x": 10, "y": -2, "hwnd": 0x1A2B,
                                     "title": "x"})

    def test_single_line_only(self) -> None:
        with self.assertRaises(ValueError):
            PipeClient(1).command("tap a\ntap b")

    @unittest.skipUnless(sys.platform == "win32", "named pipes are Windows-only")
    def test_missing_pipe_is_not_found(self) -> None:
        p = PipeClient(4294967, timeout=0.2)
        with self.assertRaises(winseat.NotFound) as cm:
            p.command("state")
        self.assertEqual(cm.exception.code, "not_found")


if __name__ == "__main__":
    unittest.main()
