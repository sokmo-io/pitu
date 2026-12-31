"""Run h2spec against Pitu or the pitu-http example."""
import argparse
import signal
import socket
import subprocess
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ET
from pathlib import Path

import common

HOST = "h2spec.test"
TESTS = 146
RUN_ERRORS = (OSError, RuntimeError, ValueError, subprocess.SubprocessError)


def differences(path):
    known = {engine: set() for engine in common.ENGINES}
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
    if {address[4][0] for address in addresses} != {common.LOOPBACK}:
        raise ValueError(f"Add '{common.LOOPBACK} {HOST}' to /etc/hosts as the only address for {HOST}.")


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


def run_engine(args, folder, engine, app_port, known):
    report = folder / f"{engine}.xml"
    if engine == "bare":
        server = common.server([args.program, "http2"], folder / "bare.log")
        host, tls = common.LOOPBACK, []
    else:
        config = configuration(folder, engine, app_port)
        options = "--certificates", folder, "--listen-https", common.FREE_PORT
        server = common.pitu(args.program, config, *options)
        host, tls = HOST, ["-t", "-k"]
    with server as port:
        result = subprocess.run([
            args.h2spec, "-h", host, "-p", str(port), *tls, "-o", "3", "-j", report,
        ], timeout=200)
    compare(report, known, result.returncode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bare", action="store_true", help="run the pitu-http example alone")
    parser.add_argument("program")
    parser.add_argument("h2spec")
    args = parser.parse_args()
    known = differences(Path(__file__).with_suffix(".toml"))
    failed = False
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        if args.bare:
            known["bare"] = known["pitu-http"]
        else:
            check_host()
            certificate(folder)
        with common.targets(args.bare) as (engines, port):
            for engine in engines:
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
