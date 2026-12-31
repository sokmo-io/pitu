"""HTTP/2 frames and a bounded exchange on one connection."""

import hashlib
import time

from h2pack import Decoder

DATA, HEADERS, PRIORITY, RESET, SETTINGS, PUSH, PING, GOAWAY, WINDOW, CONTINUATION = range(10)
END_STREAM = ACK = 1
END_HEADERS = 4
PADDED = 8
PREFACE = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"
# Site policy headers come from the proxy configuration.
FIELDS = {"content-length", "content-type", "content-encoding", "content-range",
          "allow", "etag", "location", "trailer", "transfer-encoding", "connection"}


def frame(kind, flags, stream, payload=b""):
    return (len(payload).to_bytes(3) + bytes([kind, flags]) + stream.to_bytes(4) + payload)


def window(stream, credit):
    return frame(WINDOW, 0, stream, credit.to_bytes(4))


def receive(peer, size, deadline, quiet=False):
    data = bytearray()
    while len(data) < size:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("HTTP/2 exchange took too long")
        peer.settimeout(min(left, 0.08) if quiet and not data else left)
        try:
            part = peer.recv(size - len(data))
        except TimeoutError:
            if quiet and not data:
                return None
            raise
        except ConnectionResetError:
            part = b""
        if not part:
            if data:
                raise ValueError("partial HTTP/2 frame")
            return b""
        data.extend(part)
    return bytes(data)


def unpad(payload, flags):
    if not flags & PADDED:
        return payload
    if not payload or payload[0] >= len(payload):
        raise ValueError("invalid padding")
    return payload[1:len(payload) - payload[0]]


class Reply:
    def __init__(self):
        self.result = {}
        self.length = 0
        self.body = hashlib.sha256()

    def headers(self, pairs):
        if "status" in self.result:
            self.result["trailers"] = sorted([k, v] for k, v in pairs)
            return
        statuses = [v for k, v in pairs if k == ":status"]
        if len(statuses) != 1 or len(statuses[0]) != 3 or not statuses[0].isdigit():
            raise ValueError("missing or invalid status")
        status = int(statuses[0])
        kept = sorted([k, v] for k, v in pairs if k in FIELDS)
        if status < 200:
            self.result.setdefault("interim", []).append([status, kept])
        else:
            self.result.update(status=status, fields=kept)

    def finish(self):
        self.result.setdefault("end", "incomplete")
        self.result.update(length=self.length, sha256=self.body.hexdigest())
        return self.result


def check_frame(kind, flags, stream, payload):
    if kind in (HEADERS, DATA, RESET, CONTINUATION) and not stream:
        raise ValueError("missing stream")
    if kind in (SETTINGS, GOAWAY, PING) and stream:
        raise ValueError("unexpected stream")
    if kind == SETTINGS and (len(payload) % 6 or (flags & ACK and payload)):
        raise ValueError("bad SETTINGS")
    if kind == GOAWAY and len(payload) < 8:
        raise ValueError("short GOAWAY")
    if kind in (RESET, WINDOW, PING) and len(payload) != (8 if kind == PING else 4):
        raise ValueError("wrong frame length")


class Reader:
    def __init__(self, case):
        self.case = case
        self.pending = set(case.streams)
        self.replies = {}
        self.result = {}
        self.decoder = Decoder()
        self.continuing = None
        self.credit = case.window
        self.stopping = False

    def complete(self):
        if self.continuing or self.case.late:
            return False
        if self.result.get("goaway"):
            return self.result["goaway"][-1][1] != 0 or not self.pending
        return not self.pending and (not self.case.ping or "pong" in self.result)

    def finish(self, closed):
        if self.continuing:
            raise ValueError("missing CONTINUATION")
        self.result["connection"] = "closed" if closed else "open"
        for stream, reply in self.replies.items():
            self.result[str(stream)] = reply.finish()
        return self.result

    def control(self, kind, flags, payload):
        if kind == SETTINGS and not flags & ACK:
            return frame(SETTINGS, ACK, 0)
        if kind == PING:
            if not flags & ACK:
                return frame(PING, ACK, 0, payload)
            if payload != self.case.ping:
                raise ValueError("unexpected PING acknowledgement")
            self.result["pong"] = payload.hex()
        if kind == GOAWAY:
            last = int.from_bytes(payload[:4]) & 0x7fffffff
            code = int.from_bytes(payload[4:8])
            self.result.setdefault("goaway", []).append([last, code])
            if self.stopping and len(self.result["goaway"]) == 1:
                self.pending.add(3)
                return self.case.late
        return b""

    def read(self, kind, flags, stream, payload):
        check_frame(kind, flags, stream, payload)
        if self.continuing:
            if kind != CONTINUATION or self.continuing != stream:
                raise ValueError("expected CONTINUATION")
            self.block.extend(payload)
            if flags & END_HEADERS:
                self.continuing = None
                self.replies[stream].headers(self.decoder.decode(self.block))
                flags = self.first_flags
            else:
                return b""
        elif kind == CONTINUATION:
            raise ValueError("unexpected CONTINUATION")
        elif kind not in (HEADERS, DATA, RESET):
            return self.control(kind, flags, payload)
        reply = self.replies.setdefault(stream, Reply())
        if kind == RESET:
            reset = f"RST_STREAM {int.from_bytes(payload)}"
            if reply.result.get("end") == "END_STREAM":
                reset = f"END_STREAM, {reset}"
            reply.result["end"] = reset
            self.pending.discard(stream)
            return b""
        if "end" in reply.result:
            raise ValueError("frame after stream ended")
        if kind == HEADERS:
            block = unpad(payload, flags)
            if flags & 32:
                if len(block) < 5:
                    raise ValueError("short priority")
                block = block[5:]
            if not flags & END_HEADERS:
                self.continuing = stream
                self.block = bytearray(block)
                self.first_flags = flags
                return b""
            reply.headers(self.decoder.decode(block))
        elif kind == DATA:
            if "status" not in reply.result:
                raise ValueError("DATA before status")
            if stream == 1:
                self.credit -= len(payload)
                if self.credit < 0:
                    raise ValueError("stream window exceeded")
            body = unpad(payload, flags)
            reply.length += len(body)
            reply.body.update(body)
        if flags & END_STREAM:
            if "status" not in reply.result:
                raise ValueError("stream ended before status")
            reply.result["end"] = "END_STREAM"
            self.pending.discard(stream)
        elif stream == 1 and self.credit == 0:
            self.credit += 65535
            return window(1, 65535)
        return b""


def exchange(peer, case, stop):
    reader = Reader(case)
    deadline = time.monotonic() + 3
    peer.sendall(case.wire)
    # A small grace period catches a close or GOAWAY after the last stream.
    budget = 256 << 10
    for _ in range(256):
        head = receive(peer, 9, deadline, reader.complete())
        if not head:
            return reader.finish(head == b"")
        size = int.from_bytes(head[:3])
        budget -= size
        if size > 16384 or budget < 0:
            raise ValueError("large HTTP/2 reply")
        payload = receive(peer, size, deadline)
        if len(payload) != size:
            raise ValueError("missing frame payload")
        stream = int.from_bytes(head[5:]) & 0x7fffffff
        outgoing = reader.read(head[3], head[4], stream, payload)
        if outgoing:
            peer.sendall(outgoing)
        if case.late and not reader.stopping and not reader.pending:
            reader.stopping = True
            stop()
    raise ValueError("too many reply frames")
