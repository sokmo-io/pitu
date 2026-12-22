# Getting started

This guide serves an application through Pitu on your own machine. **Do not use Pitu in production yet:** it has no HTTPS.

You need Rust 1.85 or newer, on Linux or macOS.

## 1. Build it

```sh
git clone https://github.com/sokmo-io/pitu.git
cd pitu
cargo build --locked -p pitu
```

The program is now at `target/debug/pitu`.

## 2. Start an application

Any program that answers HTTP on `127.0.0.1` will do. If you have none at hand, Python can serve a folder:

```sh
python3 -m http.server 8001 --bind 127.0.0.1
```

## 3. Describe the site

In another terminal, save this as `pitu.toml`:

```toml
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_from = ["www.example.com"]
port = 8001
```

Check it before you use it:

```console
$ target/debug/pitu --check pitu.toml
pitu.toml: configuration is valid
```

## 4. Serve it

```console
$ target/debug/pitu --serve pitu.toml --listen 127.0.0.1:8080
Experimental server, not for production.
Listening on http://127.0.0.1:8080
```

Pitu chooses the site by the host name, so send one with each request:

| Command | Answer |
| --- | --- |
| `curl -i -H 'Host: example.com' http://127.0.0.1:8080/` | The application |
| `curl -i -H 'Host: example.org' http://127.0.0.1:8080/` | The application, because it is an alias |
| `curl -i -H 'Host: www.example.com' http://127.0.0.1:8080/` | 308 to `http://example.com/` |
| `curl -i -H 'Host: other.test' http://127.0.0.1:8080/` | 421, because no site has this name |

Stop the application and run the first command again. Pitu waits up to 10 seconds for it to come back, so a restart loses no request. If it does not come back, the answer is 502.

## 5. Change it while it runs

Edit `pitu.toml`, then ask Pitu to read it again:

```sh
pkill -HUP pitu
```

Open connections stay. If the file has a mistake, Pitu says where it is and keeps the previous version:

```text
pitu.toml:5:8: Site 1: choose a port between 1 and 65535.
Keeping the previous configuration
```

Press <kbd>Ctrl</kbd>+<kbd>C</kbd> to stop. Open requests get 30 seconds to finish.

## Next

- [Configuration](configuration.md) lists every setting and error.
- [Architecture](architecture.md) explains what happens to a request.
- [Roadmap](roadmap.md) shows what comes next, and [where you can help](../CONTRIBUTING.md).
