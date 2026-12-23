"""Measure one web server at a time: run.py <out.jsonl> <rounds> <warm-up s> <time s> <servers> <cells>

The web server has processor 0. The application and the load share processor 1.
A server is nginx, nginx-log, nginx-unix, apache, apache-log or pitu-<name>, which
is the file of that name in this directory. A cell is <h1|h2>:<KB>:<connections>:<requests
at once on each>[:<requests per second>].
"""
import json, os, socket, subprocess, sys, time

HERE, STATE = os.path.dirname(os.path.abspath(__file__)), "/run/pitu-bench"
WEB, APP = "pitu-bench-web", "pitu-bench-app"
CERTIFICATE = "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30"


def sh(command):
    return subprocess.run(command, shell=True, capture_output=True, text=True)


def group(name):
    return f"/sys/fs/cgroup/system.slice/{name}.service"


def unit(name, core, command):
    """Run a command as a service of its own, so the kernel counts its time and memory."""
    log = f"append:{STATE}/{name}.log"
    r = sh(f"systemd-run -q --unit={name} --collect -p CPUAffinity={core} -p LimitNOFILE=65536 -p KillMode=control-group "
           f"-p TimeoutStopSec=5 -p StandardOutput={log} -p StandardError={log} {command}")
    assert r.returncode == 0, r.stderr


def opens(port):
    for _ in range(200):
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            return
        except OSError:
            time.sleep(0.03)
    raise SystemExit(f"nothing listens on {port}: " + sh(f"tail -5 {STATE}/*.log").stdout)


def certificate(name):
    path = f"{STATE}/certs/{name}"
    if not os.path.exists(path + ".crt"):
        r = sh(f"{CERTIFICATE} -subj /CN={name} -addext subjectAltName=DNS:{name} -keyout {path}.key -out {path}.crt")
        assert r.returncode == 0, r.stderr


def prepare():
    """Start the application. It keeps running for all servers."""
    os.makedirs(f"{STATE}/certs", exist_ok=True)
    certificate("example.com")
    if sh(f"systemctl is-active {APP}").stdout.strip() != "active":
        unit(APP, 1, f"{HERE}/https-load app 127.0.0.1:8001 {STATE}/app.sock")
    opens(8001)
    sh(f"chmod 666 {STATE}/app.sock")


def stop():
    sh(f"systemctl stop {WEB}; systemctl reset-failed {WEB}")


def configuration(name):
    return open(f"{HERE}/{name}").read()


def save(name, text):
    with open(f"{STATE}/{name}", "w") as file:
        file.write(text)
    return f"{STATE}/{name}"


def command(server, port=8443, pitu="pitu-https.toml"):
    """The command that starts a server on a port. pitu-<name>+A=1 sets a variable for Pitu."""
    kind, _, variant = server.partition("-")
    if kind == "nginx":
        text = configuration("nginx-https.conf").replace("8443", str(port)).replace("nginx.pid", f"nginx-{port}.pid")
        if variant == "log":
            text = text.replace("access_log off;", f"access_log {STATE}/access.log combined buffer=64k flush=1s;")
        if variant == "unix":
            text = text.replace("server 127.0.0.1:8001;", f"server unix:{STATE}/app.sock;")
        return f"/usr/sbin/nginx -c {save(f'nginx-{port}.conf', text)}"
    if kind == "apache":
        if variant == "log":
            save("extra-httpd.conf", f"CustomLog {STATE}/access.log combined\nBufferedLogs On\n")
        return f"/usr/sbin/apache2 -f {HERE}/httpd-https.conf -DFOREGROUND"
    build, *variables = server.split("+")
    text = configuration(pitu).replace("8443", str(port)).replace("8080", str(port + 1000))
    config = save(f"pitu-{port}.toml", text)
    return f"/usr/bin/env {' '.join(variables)} {HERE}/{build} --serve {config} --certificates {STATE}/certs"


def start(server):
    stop()
    sh(f"rm -f {STATE}/extra-* {STATE}/access.log")
    unit(WEB, 0, command(server))
    opens(8443)
    time.sleep(0.3)


def load(cell, warm, seconds, port=8443, name=WEB):
    proto, size, connections, streams, *rate = cell.split(":")
    r = sh(f"ulimit -n 65536; taskset -c 1 {HERE}/https-load load to=127.0.0.1:{port} group={group(name)} proto={proto} size={size} "
           f"c={connections} m={streams} rate={rate[0] if rate else 0} warm={warm} for={seconds}")
    assert r.returncode == 0, r.stderr[-500:]
    return json.loads(r.stdout)


def disturbed(row):
    """The host gave time of our processors to other machines."""
    return row["core_steal"] > 1.5 or row["load_steal"] > 3


if __name__ == "__main__":
    out, rounds, warm, seconds, servers, cells = sys.argv[1:]
    servers = servers.split(",")
    prepare()
    with open(out, "a") as file:
        for r in range(int(rounds)):
            for cell in cells.split(","):
                turn = r % len(servers)
                for server in servers[turn:] + servers[:turn]:
                    # A disturbed run is repeated. It stays in the file with a mark.
                    for _ in range(4):
                        start(server)
                        row = {"server": server, "cell": cell, "round": r + 1, **load(cell, warm, seconds)}
                        row["disturbed"] = disturbed(row)
                        file.write(json.dumps(row) + "\n")
                        file.flush()
                        if not row["disturbed"]:
                            break
    stop()
    print("DONE")
