"""Local servers for conformance tests."""

import re
import subprocess
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ENGINES = ("hyper", "pitu-http")
LOOPBACK = "127.0.0.1"
# Pitu takes a free port itself, so nobody can take it in between.
FREE_PORT = f"{LOOPBACK}:0"


class Application(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 10

    def log_message(self, *args):
        pass

    def body(self):
        limit = 64 << 20  # Pitu's default body limit.
        if not self.headers.get("Transfer-Encoding"):
            length = int(self.headers.get("Content-Length", 0))
            if not 0 <= length <= limit:
                raise ValueError("invalid body length")
            return self.rfile.read(length)

        data = bytearray()
        while size := int(self.rfile.readline(8192).split(b";")[0], 16):
            if not 0 < size <= limit - len(data):
                raise ValueError("invalid chunk size")
            data.extend(self.rfile.read(size))
            if self.rfile.read(2) != b"\r\n":
                raise ValueError("incomplete chunk")
        # Pitu drops trailers.
        if self.rfile.readline(8192) != b"\r\n":
            raise ValueError("missing end of body")
        return data

    def answer(self):
        body = self.body()
        path = self.path.partition("?")[0]
        if path == "/echo":
            return "".join(f"{k}: {v}\n" for k, v in self.headers.items()).encode()
        if path == "/cookie":
            cookies = self.headers.get_all("Cookie", [])
            return "".join(
                pair.strip() + "\n" for line in cookies for pair in line.split(";") if "=" in pair
            ).encode("latin-1")
        # Long enough for the small windows that h2spec sets.
        return body if self.command == "POST" else b"x" * 1024

    def respond(self):
        body = self.answer()
        self.send_response(200)
        if self.command == "OPTIONS":
            self.send_header("Allow", "GET, HEAD, POST, OPTIONS")
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    do_GET = do_POST = do_HEAD = do_PUT = do_DELETE = do_PATCH = do_OPTIONS = respond


@contextmanager
def application(handler=Application):
    with ThreadingHTTPServer((LOOPBACK, 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def targets(bare):
    if bare:
        yield ("bare",), None
    else:
        with application() as port:
            yield ENGINES, port


def wait_for_server(process, log):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        with log.open("rb") as file:
            start = file.read(8192)
        if process.poll() is not None:
            raise RuntimeError(f"Server exited with status {process.returncode}\n{start.decode()}")
        match = re.search(rb"Listening on https?://127\.0\.0\.1:(\d+),", start)
        if match:
            return int(match[1])
        time.sleep(0.05)
    raise TimeoutError("Server did not start in 10 seconds")


def pitu(program, config, *options):
    return server([program, "--serve", config, *options], config.with_suffix(".log"))


@contextmanager
def server(command, log):
    with running(command, log) as process:
        yield wait_for_server(process, log)
        if process.poll() is not None:
            raise RuntimeError(f"Server exited with status {process.returncode}")


@contextmanager
def running(command, log):
    with log.open("wb") as output, subprocess.Popen(command, stderr=output) as process:
        try:
            yield process
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
