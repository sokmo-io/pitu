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
max_connections = 10000
```

| Key | Default | Range | Meaning | When it is reached |
| --- | --- | --- | --- | --- |
| `http` | `["[::]:80"]` | 1 to 16 addresses | Where Pitu listens. `[::]` also accepts IPv4. | |
| `max_connections` | 10,000 | 1 to 1,000,000 | Client connections in total, and open requests in total | 503, and the connection closes |
| `header_seconds` | 10 | 1 to 60 | Time to send the request line and headers, from the first byte | The connection closes |
| `header_kib` | 32 | 8 to 256 | Size of the request line and headers together. There can be at most 100 headers. | 431 |
| `idle_seconds` | 60 | 1 to 600 | Time a connection stays open without a request | The connection closes |

There is no key for HTTPS yet.

**Open files.** Every request can need two sockets. At startup Pitu raises its own limit on open files as far as the system allows. It needs twice `max_connections` and 64 more, and on a server with more than 8 CPU cores another 4 for each core above 8. If that does not fit, Pitu lowers the default and says so, but it refuses a number that you wrote in the file:

```text
pitu.toml: [server]: max_connections = 10000 needs 20064 open files, and the system allows 4096. Raise that limit (LimitNOFILE in systemd, ulimit -n in a shell) or set at most 2016 connections.
```

`pitu --check` does not look at this, because it may run on another machine or as another user.

**CPU cores.** Pitu uses every core that the system gives it, and all limits hold for the whole server. There is no key for this. To use fewer cores, set `CPUAffinity` or `CPUQuota` in systemd. [How cores share the work](architecture.md#cores) is in the architecture notes.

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

The check does not contact applications or look at DNS.

## Reloading

Send `SIGHUP` to load the file again. Pitu checks the whole file first, then changes all sites in one step.

- Connections stay open, and a request that has started keeps its application.
- A request that waits for a restart keeps waiting for the port it started with.
- New limits apply from the next request on a connection. `header_kib` applies to new connections.
- The addresses in `http` cannot change. Pitu refuses such a file and asks for a restart.
- If anything is wrong, nothing changes and the previous version stays active.

Write a new version to another file and rename it into place, so Pitu never reads half a file.

## Command line

| Command | What it does |
| --- | --- |
| `pitu --check <file>` | Checks a file and exits |
| `pitu --serve <file>` | Serves the sites over HTTP/1.1 on the addresses in `http`, for development only |
| `pitu --serve <file> --listen <address>` | The same, on this address instead |
| `pitu --version` | Shows the version |
| `pitu --help` | Shows the help |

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
| 421 | No site has this name |
| 431 | The headers are larger than `header_kib`, or there are more than 100 |
| 501 | Pitu does not support the method `CONNECT` or this transfer coding |
| 502 | The application did not accept the connection, or broke it before it answered |
| 503 | There are already `max_connections` connections or requests |
| 504 | The application did not answer within `response_seconds`, or did not read the body |

The [request checks](architecture.md#request-checks) list every case.
