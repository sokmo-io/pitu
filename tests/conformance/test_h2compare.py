"""The HTTP/2 comparison without servers."""

import hashlib
import io
import unittest
from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import h2compare as runner
import h2frames as h2
from h2cases import CASES
from h2pack import fields


class Writer(unittest.TestCase):
    def test_frames_and_literals(self):
        self.assertEqual(h2.frame(h2.DATA, 1, 3, b"abc"),
                         bytes.fromhex("000003 00 01 00000003 616263"))
        self.assertEqual(fields((b"x", b"a")), b"\x00\x01x\x01a")
        self.assertEqual(fields((b"x", b"a"*256))[:6], b"\x00\x01x\x7f\x81\x01")
        self.assertEqual(h2.window(3, 256), bytes.fromhex("000004 08 00 00000003 00000100"))

    def test_every_sequence_starts_with_settings_and_fits_the_default_frame_size(self):
        self.assertGreaterEqual(len(CASES), 38)
        self.assertEqual(len({case.name for case in CASES}), len(CASES))
        for case in CASES:
            with self.subTest(case=case.name):
                data = io.BytesIO(case.wire)
                self.assertEqual(data.read(24), b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
                seen = []
                while head := data.read(9):
                    self.assertEqual(len(head), 9)
                    size = int.from_bytes(head[:3], "big")
                    self.assertLessEqual(size, 16384)
                    self.assertEqual(len(data.read(size)), size)
                    seen.append(head[3])
                self.assertEqual(seen[0], h2.SETTINGS)
                self.assertIn(h2.HEADERS, seen)


def case_named(name):
    return next(case for case in CASES if case.name == name)


def head(stream=1, block=b"\x88", flags=4):
    return h2.frame(h2.HEADERS, flags, stream, block)


def data(payload, stream=1, flags=1):
    return h2.frame(h2.DATA, flags, stream, payload)


class Peer:
    def __init__(self, reply, closed=False):
        self.reply = io.BytesIO(reply)
        self.closed = closed
        self.sent = []

    def recv(self, size):
        piece = self.reply.read(min(2, size))
        if not piece and not self.closed:
            raise TimeoutError
        return piece

    def settimeout(self, seconds):
        pass

    def sendall(self, data):
        self.sent.append((self.reply.tell(), data))


class Reader(unittest.TestCase):
    def read(self, reply, name="get", closed=False):
        self.peer = Peer(reply, closed)
        self.stop = Mock()
        return h2.exchange(self.peer, case_named(name), self.stop)

    def test_pieces_noise_and_frame_order_do_not_change_the_answer(self):
        # A literal content-type, then the same field by dynamic index on stream 3.
        block = b"\x88\x5f\x0atext/plain"
        a = self.read(head(1, block) + head(3, b"\x88\xbe") + data(b"a") + data(b"bc", 3),
                      "parallel")
        b = self.read(h2.frame(h2.SETTINGS, 0, 0, bytes.fromhex("0003 00000010"))
                      + head(3, block + fields((b"date", b"now"))) + h2.window(0, 7)
                      + data(b"b", 3, 0) + data(b"c", 3)
                      + head(1, b"\x88", 0)
                      + h2.frame(h2.CONTINUATION, 4, 1, b"\xbe" + fields((b"server", b"s")))
                      + data(b"\x02a\0\0", flags=9), "parallel")
        self.assertEqual(a, b)
        self.assertEqual(a["1"], dict(status=200, fields=[["content-type", "text/plain"]],
                                      length=1, sha256=hashlib.sha256(b"a").hexdigest(),
                                      end="END_STREAM"))
        self.assertIn(h2.frame(h2.SETTINGS, 1, 0), [wire for _, wire in self.peer.sent])

    def test_huffman_padding_priority_and_trailers(self):
        # RFC 7541 C.4.1, www.example.com.
        block = bytes.fromhex("88 0f1f 8c f1e3c2e5f23a6ba0ab90f4ff")
        reply = head(1, b"\x01" + bytes(5) + block + b"\0", 44) + data(b"x", flags=0)
        result = self.read(reply + head(1, fields((b"x-trailer", b"ok")), 5))
        self.assertEqual(result["1"]["fields"], [["location", "www.example.com"]])
        self.assertEqual(result["1"]["trailers"], [["x-trailer", "ok"]])

    def test_endings_are_distinct(self):
        reset = h2.frame(h2.RESET, 0, 1, bytes.fromhex("00000001"))
        self.assertEqual(self.read(reset)["1"]["end"], "RST_STREAM 1")
        result = self.read(h2.frame(h2.GOAWAY, 0, 0, bytes.fromhex("00000000 00000009")), closed=True)
        self.assertEqual(result["goaway"], [[0, 9]])
        self.assertEqual(result["connection"], "closed")
        self.assertEqual(self.read(head(1, b"\x89", 5))["connection"], "open")

    def test_reset_after_a_complete_response_is_visible(self):
        # RFC 9113 section 8.1 permits a server to stop the rest of an upload.
        reset = h2.frame(h2.RESET, 0, 1, bytes(4))
        answer = self.read(head(flags=5) + reset, "post-pieces")
        self.assertEqual(answer["1"]["end"], "END_STREAM, RST_STREAM 0")

    def test_window_updates_wait_for_the_right_frame(self):
        for name, at in [("zero-window", head()), ("grow-window", head() + data(b"a", flags=0))]:
            self.read(at + data(b"b"), name)
            self.assertEqual(self.peer.sent[-1], (len(at), h2.window(1, 65535)))
        with self.assertRaises(ValueError):
            self.read(head() + data(b"ab"), "grow-window")

    def test_goodbye_sends_the_late_request_before_the_ping_ack(self):
        first = head(flags=5)
        goodbye = h2.frame(h2.GOAWAY, 0, 0, bytes.fromhex("7fffffff 00000000"))
        ping = h2.frame(h2.PING, 0, 0, b"12345678")
        self.read(first + goodbye + ping + head(3, flags=5), "goodbye", closed=True)
        self.stop.assert_called_once()
        self.assertEqual(self.peer.sent[1][0], len(first + goodbye))
        self.assertEqual(self.peer.sent[1][1][3:9], bytes.fromhex("01 05 00000003"))
        self.assertEqual(self.peer.sent[2][1], h2.frame(h2.PING, 1, 0, b"12345678"))

    def test_incomplete_or_invalid_replies_cannot_pass(self):
        for reply in [head(), head()[:-1], head(flags=1) + data(b"x"), head(1, b"\x80", 5),
                      head(1, b"\x88\x00\x81\xff\x00", 5), data(b"\x03x", flags=9),
                      bytes.fromhex("ffffff 01 04 00000001"), head(1, b"\x88\xbe", 5)]:
            with self.subTest(reply=reply), self.assertRaises((ValueError, TimeoutError)):
                self.read(reply)


class Comparison(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name, "known.toml")
        self.row = """[[difference]]
engine = "nginx"
case = "get"
hyper = '{"connection":"open"}'
result = '{"connection":"closed"}'
what = "The connection closes."
why = "The server is stopping."
"""
        self.path.write_text(self.row)
        self.known = runner.differences(self.path, "nginx")
        self.reference = {"get": {"connection": "open"}}

    def test_exact_pair_only(self):
        other = {"get": {"connection": "closed"}}
        runner.compare({"get"}, self.reference, other, self.known)
        for expected, actual, known in [
            (self.reference, other, {}), (self.reference, self.reference, self.known),
            (self.reference, {"get": {"goaway": [[1, 1]]}}, self.known),
            ({"get": {"connection": "changed"}}, other, self.known),
            ({}, {}, {}), (self.reference, {}, self.known), ({}, other, self.known),
        ]:
            with self.assertRaisesRegex(ValueError, "get"):
                runner.compare({"get"}, expected, actual, known)

    def test_only_documented_differences_for_real_cases(self):
        for text in [self.row * 2, self.row.replace("nginx", "pitu-http"),
                     self.row.replace("get", "gone"), self.row.replace("closed", "open"),
                     self.row.replace("The server is stopping.", " "), "[[typo]]"]:
            self.path.write_text(text)
            with self.assertRaises(ValueError):
                runner.differences(self.path, "nginx")


class Targets(unittest.TestCase):
    def test_local_replies(self):
        for path, extra, status, expected in [
            (b"/204", b"", b"204", b""), (b"/304", b"", b"304", b""),
            (b"/value", b"X-Value: a\x80\xff\r\n", b"200", b"a\x80\xff"),
            (b"/cookie", b"Cookie: a=1; b=2\r\n", b"200", b"a=1; b=2"),
            (b"/chunked", b"", b"200", b"3\r\nabc\r\n0\r\n\r\n"),
        ]:
            peer = Mock()
            peer.makefile.return_value = io.BytesIO(b"GET " + path + b" HTTP/1.1\r\n" + extra + b"\r\n")
            runner.Application(peer, ("127.0.0.1", 1), None)
            reply = b"".join(call.args[0] for call in peer.sendall.call_args_list)
            head, body = reply.split(b"\r\n\r\n", 1)
            self.assertTrue(head.startswith(b"HTTP/1.1 " + status))
            self.assertEqual(body, expected)

    def test_same_target_bytes_and_alpn(self):
        context = Mock()
        peer = Peer(head(flags=5))
        context.wrap_socket.return_value = nullcontext(peer)
        peer.selected_alpn_protocol = lambda: "h2"
        case = case_named("get")
        with patch("socket.create_connection", side_effect=lambda *a, **kw: nullcontext(peer)):
            runner.visit(1234, context, case, None)
            peer.reply.seek(0)
            runner.visit(1234, None, case, None)
            self.assertEqual([wire for _, wire in peer.sent], [case.wire, case.wire])
            peer.selected_alpn_protocol = lambda: "http/1.1"
            with self.assertRaisesRegex(ValueError, "h2"):
                runner.visit(1234, context, case, None)


class WireRules(unittest.TestCase):
    def test_only_the_probe_ping_counts(self):
        case = case_named("ping")
        for payload in [b"12345678", case.ping]:
            peer = Peer(head(flags=5) + h2.frame(h2.PING, 1, 0, payload))
            if payload == case.ping:
                self.assertEqual(h2.exchange(peer, case, None)["pong"], payload.hex())
            else:
                with self.assertRaises(ValueError):
                    h2.exchange(peer, case, None)

    def test_policy_headers_do_not_mask_protocol_differences(self):
        case = case_named("get")

        def result(*pairs):
            return h2.exchange(Peer(head(1, b"\x88" + fields(*pairs), 5)), case, None)

        plain = result()
        self.assertEqual(plain, result((b"x-frame-options", b"SAMEORIGIN"),
                                       (b"strict-transport-security", b"max-age=31536000")))
        for name in (b"content-length", b"content-type", b"allow", b"etag", b"content-encoding"):
            self.assertNotEqual(plain, result((name, b"1")))

    def test_checked_in_lists(self):
        folder = Path(runner.__file__).parent
        known = runner.differences(folder / "h2compare-pitu-http.toml", "pitu-http")
        runner.differences(folder / "h2compare-nginx.toml", "nginx")
        case = case_named("host-other-scheme")
        hyper = h2.exchange(Peer(head(1, b"\x89", 5)), case, None)
        own = h2.exchange(Peer(h2.frame(h2.RESET, 0, 1, (1).to_bytes(4))), case, None)
        self.assertEqual(known[case.name], (hyper, own))
