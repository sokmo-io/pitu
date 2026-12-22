# Configuration

Pitu reads one [TOML](https://toml.io) file that describes every site on the server. This page covers what works today. [RFC 0004](rfcs/0004-site-settings.md) describes the settings that are planned, such as trusted proxies and access rules. Each one is added here when it works.

On a Sokmo server the agent will write this file. You can write it by hand to try Pitu.

Only the `host` and `port` of a site are required. Every other setting has a safe default. The [example file](../examples/pitu.toml) shows all of them.

## Sites

Each site is a `[[sites]]` table, and there must be at least one.

```toml
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_from = ["www.example.com"]
port = 8001

[[sites]]
id = "shop"
host = "shop.example.com"
port = 8002
```

| Key | Required | Default | Meaning |
| --- | --- | --- | --- |
| `id` | No | `host` | A name for the site that stays the same when its domain changes. Pitu counts waiting requests by it, and logs and metrics will use it. |
| `host` | Yes | | The main name of the site |
| `aliases` | No | `[]` | More names that show the same site, without a redirect |
| `redirect_from` | No | `[]` | Names that redirect to `host` with 308 and keep the path and query, such as the `www` name or an old domain |
| `port` | Yes | | The port of the application on `127.0.0.1`, from 1 to 65535 |
| `limits` | No | | See [limits of a site](#limits-of-a-site) |

### Rules

- A name belongs to one site. Aliases and the names in `redirect_from` count too, and upper and lower case are the same.
- An `id` uses lower-case letters, digits, hyphens and dots. No two sites have the same one, also when it comes from `host`.
- A name uses letters, digits, hyphens and dots. Write an international name in its `xn--` form. IP addresses and wildcards are not accepted.
- The application must be on the same machine. There is no setting for another address.
- An unknown key is an error, so a spelling mistake never goes unnoticed.

## Limits of a site

```toml
[sites.limits]
body_mib = 64
response_seconds = 300
```

The table belongs to the `[[sites]]` entry above it.

| Key | Default | Range | Meaning | When it is reached |
| --- | --- | --- | --- | --- |
| `body_mib` | 64 | 1 to 10,240 | Size of a request body | 413. If the request announces its size, the application never sees it. A chunked body is cut off. |
| `connect_seconds` | 5 | 1 to 60 | Connecting to the application | 502 |
| `response_seconds` | 300 | 1 to 3,600 | Waiting for the response headers after the whole request was sent | 504 |
| `stream_idle_seconds` | 3600 | 1 to 86,400 | Time in which no byte moves while a body or an event stream is open | The connection closes. Before a response has started: 504, or 408 when the client is the one that stopped. |
| `restart_wait_seconds` | 10 | 0 to 60 | Waiting for an application that restarts | 502 |

**Waiting for a restart.** When nothing listens on the port of the application, Pitu tries again every 250 ms. Requests that started to wait together are spread over that time, so the application does not get them all at once. No part of the request was sent, so this is safe for every method. A request that may have reached the application is never sent again. At most 1,000 requests of a site wait at once, and more get 502 immediately. `0` turns waiting off.

**Slow uploads.** A request body must arrive at 500 bytes per second or more. A client that falls behind, or stops, has 20 seconds before it gets 408. Time in which the application is slow to read does not count. This is not a setting.

## Server

The `[server]` table holds what Pitu needs before it knows the site.

```toml
[server]
http = ["[::]:80"]
https = ["[::]:443"]
max_connections = 10000
```

| Key | Default | Range | Meaning | When it is reached |
| --- | --- | --- | --- | --- |
| `http` | `["[::]:80"]` | 1 to 16 addresses | Where Pitu listens without TLS. `[::]` also accepts IPv4. | |
| `https` | `["[::]:443"]` | 1 to 16 addresses | Where Pitu listens with TLS. An address cannot be in both lists. | |
| `max_connections` | 10,000 | 1 to 1,000,000 | Client connections in total, and open requests in total | 503, and the connection closes. A connection above the cap on an `https` address closes without an answer. |
| `header_seconds` | 10 | 1 to 60 | Time to finish the TLS handshake, and then to send the request line and headers, each from the first byte | The connection closes |
| `header_kib` | 32 | 8 to 256 | Size of the request line and headers together. There can be at most 100 headers. | 431 |
| `idle_seconds` | 60 | 1 to 600 | Time a connection stays open without a request | The connection closes |

**Open files.** Every request can need two sockets. At startup Pitu raises its own limit on open files as far as the system allows. It needs twice `max_connections` and 64 more, one for each address after the first two, and on a server with more than 8 CPU cores another 4 for each core above 8. If that does not fit, Pitu lowers the default and says so, but it refuses a number that you wrote in the file:

```text
pitu.toml: [server]: max_connections = 10000 needs 20064 open files, and the system allows 4096. Raise that limit (LimitNOFILE in systemd, ulimit -n in a shell) or set at most 2016 connections.
```

`pitu --check` does not look at this, because it may run on another machine or as another user.

**CPU cores.** Pitu uses every core that the system gives it, and all limits hold for the whole server. There is no key for this. To use fewer cores, set `CPUAffinity` or `CPUQuota` in systemd. [How cores share the work](architecture.md#cores) is in the architecture notes.

## HTTPS

Pitu reads the certificate of each site from `/var/lib/pitu/certs`. There is no key for this in the file. `--certificates <folder>` names another folder. Pitu does not get or renew certificates yet, so put them there yourself.

| File | Content | Mode |
| --- | --- | --- |
| `<id>.crt` | The certificate of the site and then its chain, in PEM form | Any |
| `<id>.key` | The private key, in PEM form and without a password | `0600` or `0400` |

`<id>` is the `id` of the site, so it is the `host` if you did not set one: `example.com.crt` or `shop.crt`. Both files must be readable by the user that runs Pitu. Pitu refuses a key that any other user can read, write or run.

One certificate should cover `host`, `aliases` and `redirect_from`. A name that it does not cover has no HTTPS, and the other names work.

A problem with one site never stops the others. Pitu says what is wrong, and never shows what is in a file:

```text
Site shop has no HTTPS: /var/lib/pitu/certs/shop.key: other users can use this key (mode 0644). Set the mode to 0600, and replace the key if someone else may have read it
```

A site without a certificate still answers over plain HTTP. Pitu does not redirect HTTP to HTTPS yet.

**What a client gets.** TLS 1.3 if it can, or else 1.2, and HTTP/2 if it can, or else HTTP/1.1. A client that asks for a name without a certificate, or for no name, gets a TLS error and never the certificate of another site.

**One connection, several names.** A client may use one connection for more than one name. Pitu allows the names of one site that its certificate covers. Any other name gets 421, which tells a browser to try again on a new connection. [The rule](architecture.md#names-on-a-tls-connection) has the details.

**HTTP/2 limits.** One connection can have 100 open requests, and Pitu holds at most 64 KiB of each request body. All limits of a site and of the server count for each request, as over HTTP/1.1. These two numbers are not settings.

## Checking a file

```sh
pitu --check pitu.toml
```

Pitu reports the first problem with its line and column:

```text
pitu.toml:6:8: Site 2: the name "example.com" is already in use by site 1.
```

A number outside its range is an error too, and the message names the range:

```text
pitu.toml:5:12: Site 1: body_mib must be from 1 to 10240.
```

The check also looks at the [certificates](#https). It prints every problem with them as an error message, but the exit code stays 0, because the file is valid and the other sites work. It does not look at the date on which a certificate expires, contact applications or look at DNS.

## Reloading

Send `SIGHUP` to load the file again. Pitu checks the whole file first, then changes all sites in one step.

- Connections stay open, and a request that has started keeps its application.
- A request that waits for a restart keeps waiting for the port it started with.
- New limits apply from the next request on a connection. `header_kib` applies to new connections.
- Pitu reads all certificates again. A new one counts for new connections, and open ones go on with the old one.
- If the new files of a site have a problem, Pitu says so and the site keeps the certificate that worked.
- The addresses in `http` and `https` cannot change. Pitu refuses such a file and asks for a restart.
- If anything is wrong in the file, nothing changes and the previous version stays active.

Write a new version to another file and rename it into place, so Pitu never reads half a file. Do the same with certificates and keys, and send the signal when both are there.

## Command line

| Command | What it does |
| --- | --- |
| `pitu --check <file>` | Checks a file and the certificates, and exits |
| `pitu --serve <file>` | Serves the sites on the addresses in `http` and `https`, for development only |
| `pitu --version` | Shows the version |
| `pitu --help` | Shows the help |

| Option | What it does |
| --- | --- |
| `--certificates <folder>` | Reads certificates from this folder instead of `/var/lib/pitu/certs`. Works with both commands. |
| `--listen <address>` | Serves plain HTTP on this address |
| `--listen-https <address>` | Serves HTTPS on this address |

With `--listen` or `--listen-https`, Pitu uses no address from the file. With only `--listen` there is no HTTPS and Pitu reads no certificates.

| Exit code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | A problem with the file, the configuration or the network |
| 2 | Wrong arguments |

`SIGTERM` and `SIGINT` stop the server. It accepts no new connections and gives open requests 30 seconds, including those that wait for an application.

## Answers from Pitu itself

| Status | Why |
| --- | --- |
| 308 | The request used a name in `redirect_from` |
| 400 | The request is malformed, or could be read in two ways |
| 408 | The client sent its body too slowly |
| 413 | The body is larger than `body_mib` |
| 421 | No site has this name, or it does not belong on [this TLS connection](architecture.md#names-on-a-tls-connection) |
| 431 | The headers are larger than `header_kib`, or there are more than 100 |
| 501 | Pitu does not support the method `CONNECT` or this transfer coding |
| 502 | The application did not accept the connection, or broke it before it answered |
| 503 | There are already `max_connections` connections or requests |
| 504 | The application did not answer within `response_seconds`, or did not read the body |

Over HTTP/1.1, the connection closes after 400, 408, 413, 421, 431, 501 and 503. Over HTTP/2 only the request ends. A request that breaks the rules of HTTP/2 itself is reset without a status.

The [request checks](architecture.md#request-checks) list every case.
