"""Run with python3 -m unittest discover -s tests/conformance."""

import json
import unittest
from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock

from common import Application
from http11probe import check_report


class Reports(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name, "report.json")
        self.results = [{"id": str(i), "verdict": "Pass"} for i in range(261)]

    def check(self, known):
        self.path.write_text(json.dumps({"results": self.results}))
        check_report(self.path, known)

    def test_unscored_results_count_too(self):
        self.results[0].update(scored=False, verdict="Warn")
        self.check({"0": "Warn"})
        for verdict in ("Warn", "Fail", "Error"):
            with self.subTest(verdict=verdict), self.assertRaisesRegex(ValueError, verdict):
                self.results[1].update(scored=False, verdict=verdict)
                self.check({"0": "Warn"})

    def test_a_known_warning_must_still_be_a_warning(self):
        for verdict in ("Pass", "Fail", "Error"):
            with self.subTest(verdict=verdict), self.assertRaisesRegex(ValueError, verdict):
                self.results[0]["verdict"] = verdict
                self.check({"0": "Warn"})

    def test_a_known_id_must_still_appear(self):
        with self.assertRaisesRegex(ValueError, "gone"):
            self.check({"gone": "Warn"})

    def test_count_and_ids(self):
        self.results[-1]["id"] = "0"
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.check({})
        self.results.pop()
        with self.assertRaisesRegex(ValueError, "261"):
            self.check({})
        self.results.extend([{"id": "260", "verdict": "Pass"}, {"id": "261", "verdict": "Pass"}])
        with self.assertRaisesRegex(ValueError, "261"):
            self.check({})

    def test_missing_or_cut_off(self):
        with self.assertRaises(FileNotFoundError):
            check_report(self.path, {})
        self.path.write_text('{"results": [')
        with self.assertRaises(ValueError):
            check_report(self.path, {})


class ApplicationReplies(unittest.TestCase):
    def test_answers_without_a_socket(self):
        cases = [
            (b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc", b"abc"),
            (b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
             b"1\r\na\r\n2\r\nbc\r\n0\r\n\r\n", b"abc"),
            (b"GET /echo?q HTTP/1.1\r\nX: a\r\nX: b\r\n\r\n", b"X: a\nX: b\n"),
            (b"GET /cookie HTTP/1.1\r\nCookie: a=; b=x=y\r\nCookie: c=3\r\n\r\n",
             b"a=\nb=x=y\nc=3\n"),
            (b"OPTIONS / HTTP/1.1\r\n\r\n", b"x" * 1024),
            (b"HEAD / HTTP/1.1\r\n\r\n", b""),
            (b"GET / HTTP/1.1\r\n\r\n", b"x" * 1024),
        ]
        for request, expected in cases:
            with self.subTest(request=request):
                connection = Mock()
                connection.makefile.return_value = BytesIO(request)
                Application(connection, ("127.0.0.1", 1), None)
                reply = b"".join(call.args[0] for call in connection.sendall.call_args_list)
                head, body = reply.split(b"\r\n\r\n", 1)
                self.assertTrue(head.startswith(b"HTTP/1.1 200"))
                if request.startswith(b"OPTIONS"):
                    self.assertIn(b"\r\nAllow: GET, HEAD, POST, OPTIONS", head)
                self.assertEqual(body, expected)
