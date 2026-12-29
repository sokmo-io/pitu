"""Compare level 4 gzip over HTTPS on one Linux machine. See bench/README.md."""
import gzip, json, os, re, socket, ssl, sys, time
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection

import run
from memory import memory

HOST = "example.com"
PATH = "/100k"


def original():
    app = HTTPConnection("127.0.0.1", 8001, timeout=10)
    try:
        app.request("GET", PATH, headers={"Host": HOST})
        response = app.getresponse()
        data = response.read()
        if response.status != 200 or len(data) != 100 * 1024:
            raise ValueError("Expected the 100 KiB page from the application")
        return data
    finally:
        app.close()


def measure(server, page, context, clients=16, requests=200):
    run.stop()
    run.unit(run.WEB, 0, run.command(server, gzip=True))
    run.opens(8443)
    before = memory()

    def read(_):
        client = HTTPConnection(HOST, timeout=10)
        total = 0
        try:
            for _ in range(requests):
                if client.sock is None:
                    sock = socket.create_connection(("127.0.0.1", 8443), timeout=10)
                    client.sock = context.wrap_socket(sock, server_hostname=HOST)
                client.request("GET", PATH, headers={"Accept-Encoding": "gzip"})
                answer = client.getresponse()
                if answer.status != 200 or answer.getheader("Content-Encoding") != "gzip":
                    raise ValueError("Expected a gzip answer")
                data = answer.read()
                if gzip.decompress(data) != page:
                    raise ValueError("Decoded page differs from the application")
                total += len(data)
            return total
        finally:
            client.close()

    with ThreadPoolExecutor(max_workers=clients) as workers:
        start = time.monotonic()
        jobs = [workers.submit(read, i) for i in range(clients)]
        peak = memory()
        while not all(job.done() for job in jobs):
            peak = max(peak, memory(), key=lambda sample: sample["pss"])
            time.sleep(0.01)
        size = sum(job.result() for job in jobs)
        seconds = time.monotonic() - start
    time.sleep(11)
    return dict(server=server, clients=clients, requests=clients * requests, seconds=seconds,
                gzip_bytes=size, before=before, peak=peak, after=memory())


if __name__ == "__main__":
    build, = sys.argv[1:]
    if not re.fullmatch(r"pitu-[a-zA-Z0-9_.-]+", build):
        raise SystemExit("Give the build name, for example pitu-main")
    os.sched_setaffinity(0, {1})
    run.prepare()
    tls = ssl.create_default_context(cafile=f"{run.STATE}/certs/{HOST}.crt")
    page = original()
    try:
        for server in ("nginx", build):
            print(json.dumps(measure(server, page, tls)), flush=True)
    finally:
        run.stop()
