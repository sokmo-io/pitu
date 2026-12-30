"""What compression costs: compression.py <out.jsonl> <rounds> <servers> <file>:<requests>[:<clients>[:<rest>]] ...

The web server has processor 0 and compresses at gzip level 4. The application, an nginx
that serves the folder `files`, and the client share processor 1. A row holds the processor
time of the web server for one answer, the bytes of one coded answer, and its memory at the
peak of the load. The client reads each answer whole, counts its bytes, and decodes the first
one of every connection. `plain` counts the answers that came without compression, and
`after` is the memory after <rest> seconds without a request, with all connections open.
Pitu runs a second time with a client that accepts zstd, which nginx does not have.

With PUBLIC=1 the web server sends the files itself. `nginx-prepared` then has a finished
.gz file (gzip -9) beside each one and sends that, so it compresses nothing.
"""
import json, os, shutil, socket, ssl, subprocess, sys, threading, time, zlib

import run
from memory import memory

HOST = "example.com"
PUBLIC = os.environ.get("PUBLIC") == "1"
FOLDER = f"{run.STATE}/files"
TYPES = "gzip_types text/css application/javascript application/json; gzip_proxied any; "
APP = """user www-data; daemon off; worker_processes 1; pid /run/pitu-bench/app.pid;
error_log /run/pitu-bench/app-error.log error;
events { worker_connections 4096; }
http { include /etc/nginx/mime.types; access_log off; gzip off; keepalive_requests 1000000000;
  sendfile on; open_file_cache max=10;
  server { listen 127.0.0.1:8001; root %s; } }
"""


def spent():
    """Processor time of the web server and its workers in microseconds."""
    for line in open(f"{run.group(run.WEB)}/cpu.stat"):
        if line.startswith("usage_usec"):
            return int(line.split()[1])


def decode(coding, data):
    if coding == "gzip":
        return zlib.decompress(data, 31)
    if coding == "zstd":
        done = subprocess.run(["zstd", "-dcq"], input=data, capture_output=True)
        if done.returncode:
            raise ValueError(done.stderr)
        return done.stdout
    return data


class Client:
    """One connection. It knows a length and chunks, and nothing else of HTTP."""

    def __init__(self, context, name, coding):
        plain = socket.create_connection(("127.0.0.1", 8443), timeout=20)
        plain.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.file = context.wrap_socket(plain, server_hostname=HOST).makefile("rwb")
        accept = f"Accept-Encoding: {coding}\r\n" if coding else ""
        self.request = f"GET /{name} HTTP/1.1\r\nHost: {HOST}\r\n{accept}\r\n".encode()
        self.coding, self.plain = coding, 0

    def get(self):
        self.file.write(self.request)
        self.file.flush()
        status = self.file.readline()
        head = {}
        while (line := self.file.readline()) not in (b"\r\n", b""):
            key, _, value = line.partition(b":")
            head[key.strip().lower()] = value.strip()
        got = head.get(b"content-encoding", b"").decode()
        # Pitu compresses at most 64 answers at once and sends the others as they are.
        self.plain += got != self.coding
        if b" 200 " not in status or got not in (self.coding, ""):
            raise ValueError(f"expected a {self.coding or 'plain'} answer: {status} {head}")
        if b"content-length" in head:
            return self.file.read(int(head[b"content-length"]))
        parts = []
        while size := int(self.file.readline(), 16):
            parts.append(self.file.read(size))
            self.file.readline()
        self.file.readline()
        return b"".join(parts)


def serve_files(server):
    """Changes the saved configuration of a server, so that it sends the files itself."""
    if server.startswith("nginx"):
        path, old = f"{run.STATE}/nginx-8443.conf", "location / { proxy_pass http://app; }"
        new = f"root {FOLDER}; include /etc/nginx/mime.types; sendfile on;"
        # A finished file and compression while sending are two ways, so only one is on.
        new += " gzip off; gzip_static on;" if server == "nginx-prepared" else ""
    else:
        path, old = f"{run.STATE}/pitu-8443.toml", "port = 8001\n"
        new = f'port = 8001\npublic = "{FOLDER}"\n'
    text = open(path).read()
    assert text.count(old) == 1
    open(path, "w").write(text.replace(old, new))


def start(server):
    run.stop()
    command = run.command("nginx" if server == "nginx-prepared" else server, gzip=True)
    if PUBLIC:
        serve_files(server)
    if server.startswith("nginx"):
        path = f"{run.STATE}/nginx-8443.conf"
        text = open(path).read()
        # The files of this comparison fit in memory, so nginx writes no answer to a disk.
        text = text.replace("gzip on;", f"gzip on; {TYPES}").replace("proxy_buffers 32 8k;", "proxy_buffers 128 8k;")
        assert TYPES in text and "128 8k" in text
        open(path, "w").write(text)
    run.unit(run.WEB, 0, command)
    run.opens(8443)


def measure(context, server, name, coding, requests, clients=16, rest=0):
    page = open(f"{run.HERE}/files/{name}", "rb").read()
    start(server)
    before = memory()
    turns, count = requests // clients, requests // clients * clients
    clients = [Client(context, name, coding) for _ in range(clients)]
    sizes, failed = set(), []
    for client in clients:
        data = client.get()
        if decode("" if client.plain else coding, data) != page:
            raise ValueError("the decoded answer differs from the file")

    def work(client, times):
        try:
            for _ in range(times):
                sizes.add(len(client.get()))
        except Exception as error:
            failed.append(repr(error))

    def all_of(times):
        threads = [threading.Thread(target=work, args=(client, times)) for client in clients]
        for thread in threads:
            thread.start()
        return threads

    for thread in all_of(max(1, turns // 5)):
        thread.join()
    for client in clients:
        client.plain = 0
    first, begun = spent(), time.monotonic()
    threads, peak = all_of(turns), memory()
    while any(thread.is_alive() for thread in threads):
        peak = max(peak, memory(), key=lambda sample: sample["pss"])
        time.sleep(0.05)
    seconds, used = time.monotonic() - begun, spent() - first
    if failed:
        raise ValueError(failed[0])
    time.sleep(rest)
    return dict(server=server, file=name, coding=coding or "none", clients=len(clients), requests=count,
                plain=sum(client.plain for client in clients), original=len(page), bytes=[min(sizes), max(sizes)],
                cpu_us=round(used / count, 2), busy=round(used / 1e6 / seconds, 2), seconds=round(seconds, 2),
                before=before, peak=peak, after=memory() if rest else None)


if __name__ == "__main__":
    out, rounds, servers, *cells = sys.argv[1:]
    os.sched_setaffinity(0, {1})
    run.stop()
    run.sh(f"systemctl stop {run.APP}")
    os.makedirs(f"{run.STATE}/certs", exist_ok=True)
    # Its workers are not root and may not look into the folder of this script.
    shutil.copytree(f"{run.HERE}/files", FOLDER, dirs_exist_ok=True)
    if "nginx-prepared" in servers.split(","):
        assert PUBLIC, "nginx-prepared needs PUBLIC=1"
        for name in os.listdir(FOLDER):
            if not name.endswith(".gz"):
                assert run.sh(f"gzip -9 -kf {FOLDER}/{name}").returncode == 0
    run.certificate(HOST)
    run.unit(run.APP, 1, f"/usr/sbin/nginx -c {run.save('app.conf', APP % (run.STATE + '/files'))}")
    run.opens(8001)
    tls = ssl.create_default_context(cafile=f"{run.STATE}/certs/{HOST}.crt")
    jobs = []
    for cell in cells:
        name, *numbers = cell.split(":")
        for coding in ("", "gzip", "zstd"):
            jobs += [(server, name, coding, *map(int, numbers)) for server in servers.split(",")
                     if coding != "zstd" or server.startswith("pitu")]
    try:
        with open(out, "a") as file:
            for number in range(int(rounds)):
                # Each round begins at another place, so no server is always first.
                turn = number * 5 % len(jobs)
                for job in jobs[turn:] + jobs[:turn]:
                    row = measure(tls, *job) | {"round": number}
                    file.write(json.dumps(row) + "\n")
                    file.flush()
                    if number == 0:
                        print(json.dumps(row), flush=True)
    finally:
        run.stop()
        run.sh(f"systemctl stop {run.APP}")
