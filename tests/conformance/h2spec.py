"""Run h2spec against Pitu with each visitor engine."""
import argparse
import re
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import xml.etree.ElementTree as ET
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HOST = "h2spec.test"
LOCAL = "127.0.0.1"
ENGINES = ("hyper", "pitu-http")
TESTS = 146
RUN_ERRORS = (OSError, ValueError, subprocess.SubprocessError)


def differences(path):
    known = {engine: set() for engine in ENGINES}
    with path.open("rb") as file:
        table = tomllib.load(file)
    rows = table.get("difference", [])
    if table.keys() - {"difference"} or not isinstance(rows, list):
        raise ValueError(f"expected [[difference]] entries in {path}")
    fields = ("engine", "package", "classname", "what", "why")
    for number, row in enumerate(rows, 1):
        if not isinstance(row, dict) or not all(
            isinstance(row.get(field), str) and row[field].strip() for field in fields
        ):
            raise ValueError(f"incomplete difference {number} in {path}")
        engine = row["engine"]
        key = row["package"], row["classname"]
        if engine not in known:
            raise ValueError(f"unknown visitor engine {engine} in {path}")
        if key in known[engine]:
            raise ValueError(f"duplicate difference {number} in {path}")
        known[engine].add(key)
    return known


def compare(report, known, status):
    try:
        root = ET.parse(report).getroot()
    except ET.ParseError as error:
        raise ValueError(f"cannot read {report}: {error}") from error
    if root.tag != "testsuites":
        raise ValueError(f"expected h2spec results in {report}")

    seen = set()
    failed = set()
    for case in root.findall("testsuite/testcase"):
        key = case.get("package"), case.get("classname")
        if not all(key):
            raise ValueError("testcase without a package or classname")
        if key in seen:
            raise ValueError(f"duplicate testcase {key}")
        if case.find("skipped") is not None:
            raise ValueError(f"skipped testcase {key}")
        seen.add(key)
        if case.find("error") is not None or case.find("failure") is not None:
            failed.add(key)

    problems = []
    if len(seen) != TESTS:
        problems.append(f"expected {TESTS} tests, found {len(seen)}")
    # h2spec exits with an error even when every failure is known.
    if status < 0 or bool(status) != bool(failed):
        problems.append(f"h2spec exited with status {status} for {len(failed)} failures")
    for package, name in sorted(failed - known):
        problems.append(f"unexpected failure in {package}: {name}")
    for package, name in sorted(known - failed):
        result = "passed" if (package, name) in seen else "missing"
        problems.append(f"{result} in {package}: {name}")
    if problems:
        raise ValueError("\n".join(problems))


def check_host():
    try:
        addresses = socket.getaddrinfo(HOST, None, type=socket.SOCK_STREAM)
    except socket.gaierror:
        addresses = []
    if {address[4][0] for address in addresses} != {LOCAL}:
        raise ValueError(f"Add '{LOCAL} {HOST}' to /etc/hosts as the only address for {HOST}.")


class Application(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 5

    def discard(self, size):
        while size > 0:
            data = self.rfile.read(min(size, 65536))
            if not data:
                raise ConnectionError("incomplete request body")
            size -= len(data)

    def answer(self):
        # Pitu can reuse this connection, so finish reading the request first.
        if self.headers.get("Transfer-Encoding") == "chunked":
            while size := int(self.rfile.readline(128), 16):
                self.discard(size + 2)
            self.rfile.readline(128)
        else:
            self.discard(int(self.headers.get("Content-Length", 0)))
        body = b"x" * 1024
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    do_GET = do_POST = do_HEAD = answer

    def log_message(self, *args):
        pass


@contextmanager
def application():
    with ThreadingHTTPServer((LOCAL, 0), Application) as app:
        thread = threading.Thread(target=app.serve_forever)
        thread.start()
        try:
            yield app.server_port
        finally:
            app.shutdown()
            thread.join()


def certificate(folder):
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
        "-nodes", "-days", "1", "-subj", f"/CN={HOST}", "-addext", f"subjectAltName=DNS:{HOST}",
        "-keyout", folder / f"{HOST}.key", "-out", folder / f"{HOST}.crt",
    ], check=True, timeout=10)


def configuration(folder, engine, port):
    path = folder / f"{engine}.toml"
    path.write_text(f"""[server]
visitor_engine = "{engine}"

[[sites]]
host = "{HOST}"
port = {port}
""")
    return path


def listening_port(pitu, log):
    # Let Pitu take a free port and keep it from the start.
    deadline = time.monotonic() + 10
    while pitu.poll() is None and time.monotonic() < deadline:
        match = re.search(r"Listening on https://127\.0\.0\.1:(\d+),", log.read_text())
        if match:
            return match[1]
        time.sleep(0.05)
    raise ValueError(f"Pitu did not start.\n{log.read_text()}")


def run_engine(args, folder, engine, app_port, known):
    config = configuration(folder, engine, app_port)
    report = folder / f"{engine}.xml"
    log = folder / f"{engine}.log"
    command = [args.pitu, "--serve", config, "--certificates", folder,
               "--listen-https", f"{LOCAL}:0"]
    with log.open("w") as output, subprocess.Popen(command, stderr=output) as pitu:
        try:
            port = listening_port(pitu, log)
            result = subprocess.run([
                args.h2spec, "-h", HOST, "-p", port, "-t", "-k", "-o", "3", "-j", report,
            ], timeout=200)
            if pitu.poll() is not None:
                raise ValueError(f"Pitu stopped during the tests.\n{log.read_text()}")
            compare(report, known, result.returncode)
        finally:
            pitu.terminate()
            try:
                pitu.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pitu.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pitu")
    parser.add_argument("h2spec")
    args = parser.parse_args()
    check_host()
    known = differences(Path(__file__).with_suffix(".toml"))
    failed = False
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        certificate(folder)
        with application() as port:
            for engine in ENGINES:
                print(f"Testing {engine}", flush=True)
                try:
                    run_engine(args, folder, engine, port, known[engine])
                except RUN_ERRORS as error:
                    print(f"{engine}: {error}", file=sys.stderr)
                    failed = True
                else:
                    print(f"{engine}: {TESTS} tests, {len(known[engine])} known differences")
    return int(failed)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    try:
        sys.exit(main())
    except RUN_ERRORS as error:
        sys.exit(str(error))
