# Getting started

This guide serves an application through Pitu on your own machine. **Do not use Pitu in production yet:** it writes no access logs yet.

You need Rust 1.85 or newer, on Linux or macOS. Linux also needs a C compiler and `make`, for example from the package `build-essential`.

## 1. Build it

```sh
git clone https://github.com/sokmo-io/pitu.git
cd pitu
cargo build --locked -p pitu
```

The program is now at `target/debug/pitu`.

## 2. Start an application

Any program that answers HTTP on `127.0.0.1` will do. If you have none at hand, Python can serve a folder with one page:

```sh
mkdir public
echo 'Hello from the application' > public/index.html
python3 -m http.server 8001 --bind 127.0.0.1 --directory public
```

Serve only `public`, and not the folder of the project. [Step 6](#6-try-https) puts a private key there.

## 3. Describe the site

In another terminal, save this as `pitu.toml`:

```toml
#:schema https://pitu.sokmo.io/schema/0.0.2/pitu.json
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_from = ["www.example.com"]
port = 8001
```

The [configuration builder](https://pitu.sokmo.io/builder/) can also write this file for your own site.

The first line lets an editor with [schema support](configuration.md#help-in-the-editor) suggest keys under `[[sites]]`. Try putting quotes around `8001`. The editor should mark the mistake because a port must be a number. Remove the quotes before you continue.

Check the file before you use it.

```console
$ target/debug/pitu --check pitu.toml
pitu.toml: configuration is valid
No certificate was read: /var/lib/pitu/certs: it does not exist
```

The second line is fine for now. [Step 6](#6-try-https) adds a certificate.

## 4. Serve it

```console
$ target/debug/pitu --serve pitu.toml --listen 127.0.0.1:8080
2026-12-20T09:00:00Z Experimental server, not for production.
2026-12-20T09:00:00Z Listening on http://127.0.0.1:8080, 1 site
```

Pitu chooses the site by the host name, so send one with each request:

| Command | Answer |
| --- | --- |
| `curl -i -H 'Host: example.com' http://127.0.0.1:8080/` | The application |
| `curl -i -H 'Host: example.org' http://127.0.0.1:8080/` | The application, because it is an alias |
| `curl -i -H 'Host: www.example.com' http://127.0.0.1:8080/` | 308 to `http://example.com/` |
| `curl -i -H 'Host: other.test' http://127.0.0.1:8080/` | 421, because no site has this name |

Stop the application and run the first command again. Pitu waits up to 10 seconds for it to come back, so visitors do not notice a short restart. If it does not come back, the answer is 502.

Start the application again before you go on. The next steps need it. For Python, that is the last command of [step 2](#2-start-an-application).

## 5. Change it while it runs

Edit `pitu.toml`, then ask Pitu to read it again:

```sh
pkill -HUP pitu
```

Open connections stay. If the file has a mistake, Pitu says where it is and keeps the previous version:

```text
2026-12-20T09:05:00Z pitu.toml:6:8: Site 1: choose a port between 1 and 65535.
2026-12-20T09:05:00Z Keeping the previous configuration
```

Press <kbd>Ctrl</kbd>+<kbd>C</kbd> to stop. Open requests get 30 seconds to finish.

## 6. Try HTTPS

Make a certificate for your own machine. The names of the files start with the name of the site:

```sh
mkdir certs
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=example.com \
  -addext 'subjectAltName=DNS:example.com,DNS:example.org,DNS:www.example.com' \
  -keyout certs/example.com.key -out certs/example.com.crt
chmod 600 certs/example.com.key
```

Start Pitu with both kinds of address:

```console
$ target/debug/pitu --serve pitu.toml --certificates certs --listen 127.0.0.1:8080 --listen-https 127.0.0.1:8443
2026-12-20T09:10:00Z Experimental server, not for production.
2026-12-20T09:10:00Z Listening on http://127.0.0.1:8080, 1 site
2026-12-20T09:10:00Z Listening on https://127.0.0.1:8443, 1 site
```

`curl` needs to know where the name is, and that it can trust your certificate:

```sh
curl -i --cacert certs/example.com.crt --resolve example.com:8443:127.0.0.1 https://example.com:8443/
```

The answer starts with `HTTP/2 200` and ends with the page. The key stays private: with `https://example.com:8443/certs/example.com.key` as the address, the answer is 404.

Plain HTTP on port 8080 now answers 308 to the HTTPS address, because the site has a certificate. Add `--http1.1` to use HTTP/1.1. After you replace the files, `pkill -HUP pitu` loads them for new connections.

[HTTPS](configuration.md#https) in the configuration reference explains the files and every message. On a server that the internet can reach, Pitu can [get certificates by itself](configuration.md#automatic-certificates).

## Next

- [Run Pitu on a server](guides/server.md) installs it as a service.
- [Sites and domains](guides/sites.md) covers more than one domain and redirects.
- [When a site does not answer](guides/troubleshooting.md) goes from the status to the reason.
- [Configuration](configuration.md) lists every setting and error.
- [Architecture](architecture.md) explains what happens to a request.
- [Roadmap](roadmap.md) shows what comes next, and [where you can help](../CONTRIBUTING.md).
