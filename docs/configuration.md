# Configuration

Pitu reads one [TOML](https://toml.io) file that describes every site on the server. This page covers what works today. [RFC 0004](rfcs/0004-site-settings.md) describes the settings that are planned, such as limits and access rules. Each one is added here when it works.

On a Sokmo server the agent will write this file. You can write it by hand to try Pitu.

## Sites

Each site is a `[[sites]]` table, and there must be at least one.

```toml
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_www = true
port = 8001

[[sites]]
host = "shop.example.com"
port = 8002
```

| Key | Required | Default | Meaning |
| --- | --- | --- | --- |
| `host` | Yes | | The main name of the site |
| `aliases` | No | `[]` | More names that show the same site, without a redirect |
| `redirect_www` | No | `false` | Redirect `www.<host>` to `host` with 308, and keep the path and query |
| `port` | Yes | | The port of the application on `127.0.0.1`, from 1 to 65535 |

`redirect_www` will be replaced by a list of names, `redirect_from`, in [#11](https://github.com/sokmo-io/pitu/issues/11).

### Rules

- A name belongs to one site. Aliases and the `www` name count too, and upper and lower case are the same.
- A name uses letters, digits, hyphens and dots. Write an international name in its `xn--` form. IP addresses and wildcards are not accepted.
- The application must be on the same machine. There is no setting for another address.
- An unknown key is an error, so a spelling mistake never goes unnoticed.

## Checking a file

```sh
pitu --check pitu.toml
```

Pitu reports the first problem with its line and column:

```text
pitu.toml:6:8: Site 2: the name "example.com" is already in use by site 1.
```

The check does not contact applications or look at DNS.

## Reloading

Send `SIGHUP` to load the file again. Pitu checks the whole file first, then changes all sites in one step.

- Connections stay open, and a request that has started keeps its application.
- If anything is wrong, nothing changes and the previous version stays active.

Write a new version to another file and rename it into place, so Pitu never reads half a file.

## Command line

| Command | What it does |
| --- | --- |
| `pitu --check <file>` | Checks a file and exits |
| `pitu --serve <file> --listen <address>` | Serves the sites over HTTP/1.1, for development only |
| `pitu --version` | Shows the version |
| `pitu --help` | Shows the help |

| Exit code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | A problem with the file, the configuration or the network |
| 2 | Wrong arguments |

`SIGTERM` and `SIGINT` stop the server. It accepts no new connections and gives open requests 30 seconds.

## Answers from Pitu itself

| Status | Why |
| --- | --- |
| 308 | The request used the `www` name of a site with `redirect_www` |
| 400 | The request is malformed, or could be read in two ways |
| 421 | No site has this name |
| 501 | Pitu does not support the method `CONNECT` or this transfer coding |
| 502 | The application did not accept the connection, or broke it before it answered |

The [request checks](architecture.md#request-checks) list every case.
