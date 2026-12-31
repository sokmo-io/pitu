"""One connection per case. RFC 9113 sections 5, 6 and 8, RFC 9110 sections 8, 9 and 15."""

from dataclasses import dataclass

from h2frames import (
    CONTINUATION, DATA, END_HEADERS, END_STREAM, HEADERS, PADDED, PING, PREFACE, RESET,
    SETTINGS, frame,
)
from h2pack import fields
from h2spec import HOST


@dataclass(frozen=True)
class Case:
    name: str
    request: bytes
    streams: tuple = (1,)
    window: int = 65535
    settings: bytes = b""
    ping: bytes = b""
    late: bytes = b""

    @property
    def wire(self):
        settings = self.settings
        if self.window != 65535:
            settings += b"\x00\x04" + self.window.to_bytes(4)
        return PREFACE + frame(SETTINGS, 0, 0, settings) + self.request


METHOD = (b":method", b"GET")
SCHEME = (b":scheme", b"https")
AUTHORITY = (b":authority", HOST.encode())
PATH = (b":path", b"/")
HOST_FIELD = (b"host", HOST.encode())
GET = (METHOD, SCHEME, AUTHORITY, PATH)
POST = ((b":method", b"POST"), *GET[1:])


def headers(*pairs, stream=1, end=True):
    flags = END_HEADERS | (END_STREAM if end else 0)
    return frame(HEADERS, flags, stream, fields(*pairs))


def get(path=b"/", *extra, stream=1):
    return headers(*GET[:3], (b":path", path), *extra, stream=stream)


def upload(length=None, stream=1):
    extra = () if length is None else ((b"content-length", length),)
    return headers(*POST, *extra, end=False, stream=stream)


def data(body, stream=1, end=True):
    return frame(DATA, END_STREAM if end else 0, stream, body)


def split(block, at):
    return (frame(HEADERS, END_STREAM, 1, block[:at])
            + frame(CONTINUATION, END_HEADERS, 1, block[at:]))


PROBE = b"abcdefgh"
CASES = (
    Case("get", get()),
    Case("head", headers((b":method", b"HEAD"), *GET[1:])),
    Case("options", headers((b":method", b"OPTIONS"), *GET[1:])),
    Case("no-content", get(b"/204")),
    Case("not-modified", get(b"/304")),
    Case("chunked-answer", get(b"/chunked")),
    Case("post-length", upload(b"3") + data(b"abc")),
    Case("post-no-length", upload() + data(b"abc")),
    Case("post-empty", upload(b"0") + data(b"")),
    Case("post-pieces", upload(b"3") + data(b"a", end=False) + data(b"bc")),
    Case("trailers", upload() + data(b"abc", end=False) + headers((b"x-trailer", b"done"))),
    Case("short-body", upload(b"4") + data(b"abc")),
    Case("long-body", upload(b"2") + data(b"abc")),
    Case("missing-body", headers(*POST, (b"content-length", b"1"))),
    Case("padded-data", upload(b"3") + frame(DATA, PADDED | END_STREAM, 1, b"\x02abc\0\0")),
    Case("padded-headers", frame(HEADERS, PADDED | END_STREAM | END_HEADERS, 1,
                                 b"\x01" + fields(*GET) + b"\0")),
    Case("split-headers", split(fields(*GET), 5)),
    Case("long-headers", split(fields(*GET, *((f"x-{i}".encode(), b"x" * 6000)
                                           for i in range(3))), 12000)),
    Case("unknown-frame", frame(0xf0, 0, 0, b"ignored") + get()),
    Case("unknown-setting", get(), settings=bytes.fromhex("f000 00000001")),
    Case("ping", frame(PING, 0, 0, PROBE) + get(), ping=PROBE),
    Case("zero-window", get(), window=0),
    Case("grow-window", get(), window=1),
    Case("parallel", get() + get(b"/204", stream=3), (1, 3)),
    Case("interleaved", upload() + upload(stream=3) + data(b"a", end=False)
         + data(b"two", 3) + data(b"b"), (1, 3)),
    Case("reset-neighbour", upload() + get(stream=3) + frame(RESET, 0, 1, (8).to_bytes(4)), (3,)),
    Case("uppercase", headers(*GET, (b"X-Name", b"x"))),
    Case("no-method", headers(*GET[1:])),
    Case("no-scheme", headers(METHOD, AUTHORITY, PATH)),
    Case("no-path", headers(*GET[:3])),
    Case("two-paths", headers(*GET, PATH)),
    Case("two-authorities", headers(*GET, AUTHORITY)),
    Case("late-pseudo", headers(*GET[:3], (b"x", b"a"), PATH)),
    Case("cookies", get(b"/cookie", (b"cookie", b"a=1"), (b"cookie", b"b=2"))),
    Case("host-only", headers(METHOD, SCHEME, PATH, HOST_FIELD)),
    Case("host-and-authority", headers(*GET, HOST_FIELD)),
    Case("different-host", headers(*GET, (b"host", b"example.com"))),
    Case("no-host", headers(METHOD, SCHEME, PATH)),
    Case("host-other-scheme", headers(METHOD, (b":scheme", b"ftp"), (b":path", b"/204"), HOST_FIELD)),
    Case("te-trailers", headers(*GET, (b"te", b"trailers"))),
    Case("te-gzip", headers(*GET, (b"te", b"gzip"))),
    Case("extended-value", get(b"/value", (b"x-value", b"a\x80\xff"))),
    # Stop this server after the first answer, with a request still on its way.
    Case("goodbye", get(), late=get(stream=3)),
)
