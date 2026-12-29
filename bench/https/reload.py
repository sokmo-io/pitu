"""Change the configuration under load: reload.py <out.jsonl> <rounds> <servers> <cells with a rate>

Each run takes 20 seconds, once without a reload and once with ten.
"""
import atexit, json, os, signal, socket, ssl, sys, threading, time
from http.client import HTTPConnection
from pathlib import Path

import run
from failures import failures
from run import STATE, WEB, group, save, sh

NAME = "change.example.com"


def prepare():
    # Also after a failed reload, so the extra site never reaches another script.
    atexit.register(run.stop)
    run.prepare()
    run.certificate(NAME)


def site(kind):
    cert = f"{STATE}/certs/{NAME}"
    if kind == "nginx":
        return "extra-nginx.conf", f"""server {{
    listen 127.0.0.1:8443 ssl;
    server_name {NAME};
    ssl_certificate {cert}.crt;
    ssl_certificate_key {cert}.key;
    location / {{ proxy_pass http://127.0.0.1:8001; }}
}}
"""
    if kind == "apache":
        # extra-httpd.conf belongs to apache-log.
        return "extra-httpd_reload.conf", f"""<VirtualHost 127.0.0.1:8443>
    ServerName {NAME}
    SSLEngine on
    SSLCertificateFile {cert}.crt
    SSLCertificateKeyFile {cert}.key
    ProxyPass / http://127.0.0.1:8001/
</VirtualHost>
"""
    if kind == "caddy":
        return "extra-caddy", f"""https://{NAME}:8443 {{
    bind 127.0.0.1
    tls {cert}.crt {cert}.key
    reverse_proxy 127.0.0.1:8001
}}
"""
    return "pitu-8443.toml", f'[[sites]]\nhost = "{NAME}"\nport = 8001\nresponse.compress = false\n'


def signal_reload(kind):
    if kind == "nginx":
        sh(f"/usr/sbin/nginx -s reload -c {STATE}/nginx-8443.conf").check_returncode()
    elif kind == "caddy":
        sh(f"/usr/bin/caddy reload --adapter caddyfile --config {STATE}/Caddyfile --address unix/{STATE}/caddy.sock").check_returncode()
    elif kind == "apache":
        os.kill(int(Path(STATE, "httpd.pid").read_text()), signal.SIGUSR1)
    else:
        with open(f"{group(WEB)}/cgroup.procs") as processes:
            os.kill(int(processes.readline()), signal.SIGHUP)


def certificate(name):
    return ssl.PEM_cert_to_DER_cert(Path(STATE, "certs", name + ".crt").read_text())


def answer(context, name):
    # A fresh handshake sees the current sites without sending an HTTP request.
    with socket.create_connection(("127.0.0.1", 8443), timeout=0.2) as connection:
        try:
            with context.wrap_socket(connection, server_hostname=name) as tls:
                return tls.getpeercert(binary_form=True)
        except ssl.SSLError as error:
            return error.reason


def caddy_hosts(servers):
    return sorted(host for server in servers.values() for route in server["routes"]
                  for match in route["match"] for host in match["host"])


def caddy_sites():
    # For an unknown name Caddy gives a generic TLS error. Ask its running
    # admin service which hosts it routes instead.
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(0.2)
        sock.connect(f"{STATE}/caddy.sock")
        admin = HTTPConnection("localhost")
        admin.sock = sock
        admin.request("GET", "/config/apps/http/servers/")
        with admin.getresponse() as response:
            if response.status != 200:
                raise RuntimeError(f"Caddy returned {response.status} for its active sites")
            return caddy_hosts(json.loads(response.read(65536)))


def expected_answer(kind, present, main, extra):
    if kind == "caddy":
        return sorted(["example.com", NAME]) if present else ["example.com"]
    if main == extra:
        raise RuntimeError(f"Use separate certificates for example.com and {NAME}")
    if present:
        return extra
    # Apache uses its first virtual host when no name matches.
    return {"apache": main, "nginx": "TLSV1_UNRECOGNIZED_NAME", "pitu": "TLSV1_ALERT_ACCESS_DENIED"}[kind]


def wait_for_site(kind, present):
    main = certificate("example.com")
    expected = expected_answer(kind, present, main, certificate(NAME))
    # Compare the exact self-signed certificates, including Apache's fallback.
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    # Apache can take a second to notice the signal. A run starts a reload every 1.9 seconds.
    limit = time.monotonic() + 1.8
    while time.monotonic() < limit:
        try:
            actual = caddy_sites() if kind == "caddy" else answer(context, NAME)
            if actual == expected and answer(context, "example.com") == main:
                return
        except OSError:
            pass
        time.sleep(0.05)
    action = "add" if present else "remove"
    raise RuntimeError(f"Could not confirm that {kind} reloaded to {action} {NAME}")


def reload(server, number):
    kind = server.partition("-")[0]
    if kind not in run.VARIANTS:
        kind = "pitu"
    present = number % 2 == 0
    path, extra = site(kind)
    # Pitu has no include. Keep the build's settings from run.command.
    if kind == "pitu":
        base = Path(STATE, path).read_text().removesuffix(extra)
        save(path, base + (extra if present else ""))
    elif present:
        save(path, extra)
    else:
        Path(STATE, path).unlink(missing_ok=True)
    signal_reload(kind)
    wait_for_site(kind, present)


def measure(server, cell, reloads):
    run.start(server)
    row = {"server": server, "cell": cell, "reloads": reloads}
    load = threading.Thread(target=lambda: row.update(run.load(cell, 2, 20)))
    load.start()
    first = time.monotonic() + 2.5
    for number in range(reloads):
        time.sleep(max(0, first + number * 1.9 - time.monotonic()))
        reload(server, number)
    load.join()
    row["disturbed"] = run.disturbed(row)
    return row


if __name__ == "__main__":
    out, rounds, servers, cells = sys.argv[1:]
    prepare()
    with open(out, "a") as file:
        for r in range(int(rounds)):
            for cell in cells.split(","):
                for server in servers.split(","):
                    for reloads in (0, 10):
                        # A run that the host disturbed is repeated, and stays with a mark.
                        for _ in range(4):
                            row = measure(server, cell, reloads)
                            row["round"] = r + 1
                            file.write(json.dumps(row) + "\n")
                            file.flush()
                            print(f"{cell:16} {server:16} {reloads:2} reloads  {row['rps']}/s  p50 {row['p50'] / 1000:.2f} p99 {row['p99'] / 1000:.2f} p99.9 {row['p999'] / 1000:.2f} ms  "
                                  f"{failures([row])}  sent again {row['retried']}  connections closed {row['reopened']}{'  DISTURBED' if row['disturbed'] else ''}", flush=True)
                            if not row["disturbed"]:
                                break
    print("DONE")
