"""HPACK for the comparison. Requests use literals without indexing."""

from io import BytesIO


def string(value):
    if len(value) < 127:
        return bytes([len(value)]) + value
    length = bytearray([127])
    remaining = len(value) - 127
    while remaining >= 128:
        length.append(128 | remaining & 127)
        remaining >>= 7
    length.append(remaining)
    return bytes(length) + value


def fields(*pairs):
    return b"".join(b"\0" + string(name) + string(value) for name, value in pairs)


# RFC 7541 Appendix A. Index zero introduces a literal name.
STATIC = [None, (b":authority", b""), (b":method", b"GET"), (b":method", b"POST"),
          (b":path", b"/"), (b":path", b"/index.html"), (b":scheme", b"http"),
          (b":scheme", b"https")]
STATIC.extend((b":status", status) for status in b"200 204 206 304 400 404 500".split())
STATIC.extend((name, b"gzip, deflate" if name == b"accept-encoding" else b"") for name in b"""
accept-charset accept-encoding accept-language accept-ranges accept access-control-allow-origin
age allow authorization cache-control content-disposition content-encoding content-language
content-length content-location content-range content-type cookie date etag expect expires from
host if-match if-modified-since if-none-match if-range if-unmodified-since last-modified link
location max-forwards proxy-authenticate proxy-authorization range referer refresh retry-after
server set-cookie strict-transport-security transfer-encoding user-agent vary via www-authenticate
""".split())

# RFC 7541 Appendix B in byte order, followed by EOS. Codes are canonical.
LENGTHS = (
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28,
    28, 28, 28, 28, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 28,
     6, 10, 10, 12, 13,  6,  8, 11, 10, 10,  8, 11,  8,  6,  6,  6,
     5,  5,  5,  6,  6,  6,  6,  6,  6,  6,  7,  8, 15,  6, 12, 10,
    13,  6,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,
     7,  7,  7,  7,  7,  7,  7,  7,  8,  7,  8, 13, 19, 13, 14,  6,
    15,  5,  6,  5,  6,  5,  6,  6,  6,  5,  7,  7,  6,  6,  6,  5,
     6,  7,  6,  5,  5,  6,  7,  7,  7,  7,  7, 15, 11, 14, 13, 28,
    20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23,
    24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24,
    22, 21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23,
    21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23,
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25,
    19, 21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27,
    20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23,
    26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26,
    30,
)


def codes():
    table = {}
    bits = previous = 0
    for symbol in sorted(range(len(LENGTHS)), key=LENGTHS.__getitem__):
        width = LENGTHS[symbol]
        bits <<= width - previous
        table[width, bits] = symbol
        bits += 1
        previous = width
    return table


CODES = codes()


def unpack(data):
    output = bytearray()
    bits = width = 0
    for byte in data:
        for shift in reversed(range(8)):
            bits = bits << 1 | ((byte >> shift) & 1)
            width += 1
            symbol = CODES.get((width, bits))
            if symbol is not None:
                if symbol == 256:
                    raise ValueError("HPACK end symbol")
                output.append(symbol)
                bits = width = 0
    if width > 7 or bits != (1 << width) - 1:
        raise ValueError("invalid HPACK padding")
    return bytes(output)


def byte(source):
    value = source.read(1)
    if not value:
        raise ValueError("short HPACK block")
    return value[0]


def number(source, first, prefix):
    mask = (1 << prefix) - 1
    value = first & mask
    if value < mask:
        return value
    for shift in range(0, 32, 7):
        part = byte(source)
        value += (part & 127) << shift
        if part < 128:
            return value
    raise ValueError("long HPACK integer")


def text(source):
    first = byte(source)
    size = number(source, first, 7)
    data = source.read(size)
    if len(data) != size:
        raise ValueError("short HPACK string")
    return unpack(data) if first & 128 else data


class Decoder:
    def __init__(self):
        self.dynamic = []
        self.limit = 4096

    def lookup(self, index):
        if not 0 < index < len(STATIC) + len(self.dynamic):
            raise ValueError(f"invalid HPACK index {index}")
        if index < len(STATIC):
            return STATIC[index]
        return self.dynamic[index - len(STATIC)]

    def trim(self):
        size = 0
        for i, (name, value) in enumerate(self.dynamic):
            size += 32 + len(name) + len(value)
            if size > self.limit:
                del self.dynamic[i:]
                return

    def decode(self, block):
        source = BytesIO(block)
        pairs = []
        size = 0
        while source.tell() < len(block):
            first = byte(source)
            if first & 128:
                name, value = self.lookup(number(source, first, 7))
            elif 32 <= first < 64:
                self.limit = number(source, first, 5)
                if pairs or self.limit > 4096:
                    raise ValueError("invalid HPACK table size update")
                self.trim()
                continue
            else:
                add = first & 64
                index = number(source, first, 6 if add else 4)
                name = self.lookup(index)[0] if index else text(source)
                value = text(source)
                if add:
                    self.dynamic.insert(0, (name, value))
                    self.trim()
            size += 32 + len(name) + len(value)
            if size > 65536:
                raise ValueError("large reply headers")
            pairs.append((name.decode("ascii"), value.decode("latin-1")))
        return pairs
