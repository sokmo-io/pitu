"""Compare the same HTTP/2 exchanges with hyper, pitu-http and optionally nginx."""

import argparse
import json
import signal
import socket
import ssl
import sys
import tempfile
import time
import tomllib
from pathlib import Path

import common
import h2spec
from h2cases import CASES
from h2frames import exchange


def differences(path, engine):
    table = tomllib.loads(path.read_text(encoding="utf-8"))
    rows = table.get("difference", [])
    if table.keys() - {"difference"} or not isinstance(rows, list):
        raise ValueError(f"expected [[difference]] in {path}")
    known = {}
    names = {case.name for case in CASES}
    for row in rows:
        keys = {"engine", "case", "hyper", "result", "what", "why"}
        if (not isinstance(row, dict) or row.keys() != keys
                or not all(isinstance(v, str) and v.strip() for v in row.values())):
            raise ValueError(f"incomplete difference in {path}")
        name = row["case"]
        if row["engine"] != engine or name not in names or name in known:
            raise ValueError(f"unknown or duplicate difference for {name} in {path}")
        pair = json.loads(row["hyper"]), json.loads(row["result"])
        if pair[0] == pair[1] or not all(isinstance(v, dict) for v in pair):
            raise ValueError(f"expected two different answers for {name} in {path}")
        known[name] = pair
    return known


def describe(result):
    return json.dumps(result, sort_keys=True, separators=(",", ":"))


def compare(names, reference, results, known):
    problems = []
    for name in sorted(names | reference.keys() | results.keys() | known.keys()):
        if name not in names or name not in reference or name not in results:
            problems.append(f"missing or unexpected case {name}")
            continue
        first, second = reference[name], results[name]
        if first == second:
            if name in known:
                problems.append(f"{name} now matches hyper")
        elif (first, second) != known.get(name):
            problems.append(f"{name}\nhyper = '{describe(first)}'\nresult = '{describe(second)}'")
    if problems:
        raise ValueError("\n".join(problems))


class Application(common.Application):
    def handle(self):
        try:
            super().handle()
        except (BrokenPipeError, ConnectionResetError, ValueError):
            pass  # A proxy hangs up in the middle when the visitor's stream was reset.

    def answer(self):
        # Preserve field boundaries, but keep proxy-added names and ports out.
        if self.path in ("/value", "/cookie"):
            self.body()
            name = "Cookie" if self.path == "/cookie" else "X-Value"
            return "\n".join(self.headers.get_all(name, [])).encode("latin-1")
        return super().answer()

    def do_GET(self):
        if self.path not in ("/204", "/304", "/chunked"):
            return self.respond()
        self.body()
        if self.path == "/chunked":
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            self.wfile.write(b"3\r\nabc\r\n0\r\n\r\n")
        else:
            self.send_response(int(self.path[1:]))
            if self.path == "/304":
                self.send_header("ETag", '"abc"')
                self.send_header("Content-Length", "3")
            self.end_headers()


def visit(port, context, case, stop):
    with socket.create_connection((common.LOOPBACK, port), timeout=3) as connection:
        if context is None:
            return exchange(connection, case, stop)
        with context.wrap_socket(connection, server_hostname=h2spec.HOST) as peer:
            if peer.selected_alpn_protocol() != "h2":
                raise ValueError("TLS did not negotiate h2")
            return exchange(peer, case, stop)


def nginx_config(folder, app_port):
    with socket.socket() as sock:
        sock.bind((common.LOOPBACK, 0))
        port = sock.getsockname()[1]
    host = h2spec.HOST
    (folder / "nginx.conf").write_text(f"""daemon off;
master_process off;
pid nginx.pid;
error_log stderr;
events {{}}
http {{
    access_log off;
    client_body_temp_path client;
    proxy_temp_path proxy;
    fastcgi_temp_path fastcgi;
    scgi_temp_path scgi;
    uwsgi_temp_path uwsgi;
    server {{
        listen {common.LOOPBACK}:{port} ssl http2;
        server_name {host};
        ssl_certificate {host}.crt;
        ssl_certificate_key {host}.key;
        location / {{
            proxy_http_version 1.1;
            proxy_set_header Host $host;
            proxy_set_header Connection "";
            proxy_pass http://{common.LOOPBACK}:{app_port};
        }}
    }}
}}
""")
    return port


def wait_for_nginx(process, port, log):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if process.poll() is not None:
            with log.open(errors="replace") as output:
                raise RuntimeError(f"nginx exited: {output.read(2048)}")
        try:
            with socket.create_connection((common.LOOPBACK, port), timeout=1):
                return
        except ConnectionRefusedError:
            time.sleep(0.05)
    raise TimeoutError("nginx did not start")


def run(program, folder, engine, app_port, context):
    log = folder / f"{engine}.log"
    if engine == "nginx":
        port = nginx_config(folder, app_port)
        command = [program, "-p", str(folder) + "/", "-c", "nginx.conf", "-e", "stderr"]
    elif engine == "bare":
        command = [program, "http2"]
    else:
        config = h2spec.configuration(folder, engine, app_port)
        command = [program, "--serve", config, "--certificates", folder,
                   "--listen-https", common.FREE_PORT]
    results = {}
    with common.running(command, log) as process:
        if engine == "nginx":
            wait_for_nginx(process, port, log)
        else:
            port = common.wait_for_server(process, log)

        def stop():
            process.send_signal(signal.SIGQUIT if engine == "nginx" else signal.SIGTERM)

        for case in CASES:
            if engine == "bare" and case.late:
                continue
            try:
                results[case.name] = visit(port, context, case, stop)
            except (OSError, ValueError) as error:
                print(f"{engine} {case.name}: {error!r}", file=sys.stderr)
            else:
                if engine == "bare":
                    print(case.name, describe(results[case.name]))
            if not case.late and process.poll() is not None:
                raise RuntimeError(f"{engine} exited during {case.name}")
        if "goodbye" in results and process.wait(timeout=5) != 0:
            raise RuntimeError(f"{engine} exited with status {process.returncode}")
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("program", help="Pitu, or the example with --bare")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--nginx", help="also compare this nginx executable")
    mode.add_argument("--bare", action="store_true", help="print the example's replies alone")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        if args.bare:
            results = run(args.program, folder, "bare", None, None)
            return int(results.keys() != {case.name for case in CASES if not case.late})

        h2spec.certificate(folder)
        context = ssl.create_default_context(cafile=folder / f"{h2spec.HOST}.crt")
        context.set_alpn_protocols(["h2"])
        engines = {name: args.program for name in common.ENGINES if name != "hyper"}
        if args.nginx:
            engines["nginx"] = args.nginx
        names = {case.name for case in CASES}
        failed = False
        with common.application(Application) as port:
            print("Testing hyper", flush=True)
            reference = run(args.program, folder, "hyper", port, context)
            for engine, program in engines.items():
                print(f"Testing {engine}", flush=True)
                results = run(program, folder, engine, port, context)
                path = Path(__file__).with_name(f"h2compare-{engine}.toml")
                known = differences(path, engine)
                try:
                    compare(names, reference, results, known)
                except ValueError as error:
                    print(f"{engine} against hyper:\n{error}", file=sys.stderr)
                    failed = True
                else:
                    print(f"{engine}: {len(results)} cases, known differences {len(known)}")
    return int(failed)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    try:
        sys.exit(main())
    except h2spec.RUN_ERRORS as error:
        sys.exit(str(error))
