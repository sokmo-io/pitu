"""Measure one web server at a time: run.py <out.jsonl> <rounds> <warm-up s> <time s> <servers> <cells>

The web server has processor 0. The application and the load share processor 1.
A server is nginx, nginx-memory, nginx-stream, nginx-log, nginx-unix, apache,
apache-log, caddy or pitu-<name>, which is the file of that name in this directory.
nginx writes an upload to a file before it goes to the application, as it does by
default. nginx-memory keeps up to 128 KB of it in memory instead, and nginx-stream
passes it on as it arrives, as Pitu does. pitu-<name>@<client> sets its
application_client, and pitu-<name>:<engine> its visitor_engine. Both together are
pitu-<name>@<client>:<engine>. nginx-php and apache-php run index.php with PHP-FPM
in place of the application. A cell is <h1|h2>:<KB>:<connections>:<requests at once on
each>[:<requests per second>]. 1close is an answer of 1 KB after which the
application closes its connection, 1up100 an upload of 100 KB before it, and
1chunk100 the same upload without a length.
"""
import json, os, socket, subprocess, sys, time

HERE, STATE = os.path.dirname(os.path.abspath(__file__)), "/run/pitu-bench"
WEB, APP, PHP = "pitu-bench-web", "pitu-bench-app", "pitu-bench-php"
PHP_FPM = "/usr/sbin/php-fpm8.5"
NGINX_FILES = f"{HERE}/nginx-files"
# What a name after the kind of a server can be.
VARIANTS = {"nginx": ("", "memory", "stream", "log", "unix", "php"), "apache": ("", "log", "php"), "caddy": ("",)}
# Where nginx keeps an upload, in place of its default.
UPLOADS = {"memory": "client_body_buffer_size 128k;", "stream": "proxy_request_buffering off;"}
CERTIFICATE = "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30"


def sh(command):
    return subprocess.run(command, shell=True, capture_output=True, text=True)


def group(name):
    return f"/sys/fs/cgroup/system.slice/{name}.service"


def unit(name, core, command):
    """Run a command as a service of its own, so the kernel counts its time and memory."""
    log = f"append:{STATE}/{name}.log"
    if command.startswith("/usr/sbin/nginx"):
        # nginx gives these folders to its user, so an installed nginx keeps its own.
        os.makedirs(NGINX_FILES, exist_ok=True)
        command = f"-p BindPaths={NGINX_FILES}:/var/cache/nginx {command}"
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


def prepare_php():
    """Start PHP-FPM on the processor of the application."""
    if sh(f"systemctl is-active {PHP}").stdout.strip() == "active":
        return
    os.makedirs(f"{STATE}/public", exist_ok=True)
    save("public/index.php", configuration("index.php"))
    unit(PHP, 1, f"{PHP_FPM} --fpm-config {save('php-fpm.conf', configuration('php-fpm.conf'))}")
    while not os.path.exists(f"{STATE}/php.sock"):
        time.sleep(0.05)


def stop():
    sh(f"systemctl stop {WEB}; systemctl reset-failed {WEB}; rm -f {STATE}/extra-* {STATE}/access.log")


def configuration(name):
    return open(f"{HERE}/{name}").read()


def save(name, text):
    with open(f"{STATE}/{name}", "w") as file:
        file.write(text)
    return f"{STATE}/{name}"


def command(server, port=8443, pitu="pitu-https.toml", *, gzip=False):
    """The command that starts a server on a port. pitu-<name>+A=1 sets a variable for Pitu."""
    kind, _, variant = server.partition("-")
    # A name with a mistake would measure the plain server and not say so.
    if variant not in VARIANTS.get(kind, (variant,)):
        raise SystemExit(f"there is no server {server}")
    if kind == "nginx":
        text = configuration("nginx-https.conf").replace("8443", str(port)).replace("nginx.pid", f"nginx-{port}.pid")
        if gzip:
            text = text.replace("gzip off;", "gzip on; gzip_comp_level 4; gzip_min_length 512; gzip_vary on;")
        if variant == "log":
            text = text.replace("access_log off;", f"access_log {STATE}/access.log combined buffer=64k flush=1s;")
        if variant in UPLOADS:
            text = text.replace("    proxy_http_version 1.1;\n", f"    proxy_http_version 1.1;\n    {UPLOADS[variant]}\n")
        if variant == "unix":
            text = text.replace("server 127.0.0.1:8001;", f"server unix:{STATE}/app.sock;")
        if variant == "php":
            prepare_php()
            text = text.replace("location / { proxy_pass http://app; }", configuration("nginx-php.conf"))
        return f"/usr/sbin/nginx -c {save(f'nginx-{port}.conf', text)}"
    if kind == "apache":
        if variant == "log":
            save("extra-httpd.conf", f"CustomLog {STATE}/access.log combined\nBufferedLogs On\n")
        # Ubuntu's packages, installed or unpacked in this directory.
        root = f"{HERE}/apache" if os.path.exists(f"{HERE}/apache/usr/sbin/apache2") else ""
        text = configuration("httpd-https.conf")
        if variant == "php":
            prepare_php()
            proxy = text[text.index("    # Connections to the application"):text.index("</VirtualHost>")]
            text = text.replace(proxy, configuration("httpd-php-site.conf"))
            text = text.replace("ServerLimit 16", configuration("httpd-php.conf") + "ServerLimit 16")
        text = text.replace("/usr/lib/apache2", f"{root}/usr/lib/apache2")
        return (f"/usr/bin/env LD_LIBRARY_PATH={root}/usr/lib/x86_64-linux-gnu {root}/usr/sbin/apache2 "
                f"-f {save('httpd.conf', text)} -DFOREGROUND")
    if kind == "caddy":
        config = save("Caddyfile", configuration("Caddyfile-https"))
        # Its files go to the directory of the run, not to those of an installed Caddy.
        return f"/usr/bin/env HOME={STATE} XDG_DATA_HOME={STATE} XDG_CONFIG_HOME={STATE} /usr/bin/caddy run --adapter caddyfile --config {config}"
    build, *variables = server.split("+")
    build, _, engine = build.partition(":")
    build, _, client = build.partition("@")
    text = configuration(pitu).replace("8443", str(port)).replace("8080", str(port + 1000))
    if gzip:
        text = text.replace("response.compress = false", "response.compress = true")
    for key, value in (("application_client", client), ("visitor_engine", engine)):
        if value:
            text = text.replace("[server]\n", f'[server]\n{key} = "{value}"\n')
    config = save(f"pitu-{port}.toml", text)
    return f"/usr/bin/env {' '.join(variables)} {HERE}/{build} --serve {config} --certificates {STATE}/certs"


def start(server):
    stop()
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
