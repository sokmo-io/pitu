# Uploads and time limits

Every site has limits for the size of an upload and for the time an application may take. The defaults suit most sites.

## The way of a request

```mermaid
flowchart LR
    visitor[Visitor] -->|"body_mib"| pitu[Pitu]
    pitu -->|"connect_seconds"| app[Application]
    app -->|"response_seconds"| answer[Answer]
```

| Limit | Default | When it is reached |
| --- | --- | --- |
| `body_mib` | 64 MiB for one request | 413 |
| `connect_seconds` | 5 seconds until the application takes the connection | 502 |
| `response_seconds` | 300 seconds until the answer starts | 504 |
| `stream_idle_seconds` | One hour in which no byte moves | The connection closes |

## Allow larger uploads

Set the limit for the site that needs it. The table belongs to the `[[sites]]` entry above it:

```toml
[[sites]]
host = "example.com"
port = 8001

[sites.limits]
body_mib = 512
```

Reload Pitu. The other sites keep their own limits.

The application has a limit too, and the smaller one counts. For PHP these are `upload_max_filesize` and `post_max_size`. If the 413 stays after you raised `body_mib`, it comes from the application. A [PHP site](php.md#uploads) also needs room on the disk: four times the size of the largest upload, and 1 GiB. How many requests PHP works on at once is [`processes`](php.md#when-every-process-is-busy).

There is no limit on how long an upload takes. A single upload that sends nothing gets 408 after 20 seconds of waiting. Each upload needs 500 bytes per second. Over HTTP/2 a visitor can send them in order if the connection keeps up with [all the uploads waiting to be read](../configuration.md#limits-of-a-site). With 90 waiting uploads that takes 45 KB per second. After a shortfall, uploads can still get 408 until the connection makes up the missing bytes.

## Give a slow page more time

A page that works for longer than `response_seconds` gets 504. You can raise the limit:

<!-- pitu: with-site -->
```toml
[sites.limits]
response_seconds = 900
```

It is better to move long work, such as an export or a report, into a queue and to answer at once. The visitor then does not depend on one long connection.

## Limits of the whole server

The `[server]` table has the limits that count before Pitu knows the site:

| Setting | Default | Raise it when |
| --- | --- | --- |
| `max_connections` | 10,000 | The log says that there is no room, and the server has memory left |
| `max_connections_per_ip` | 200 | Very many people share one address, such as a large office. If it is a CDN or a load balancer, [name it](proxies.md) in place of that. |
| `max_requests_per_ip` | 1,000 | The same, or a page keeps very many streams open. Behind a [trusted proxy](proxies.md) it counts for each visitor. |
| `header_kib` | 32 | Visitors get 431 because of long cookies. Look at the cookies first. |
| `idle_seconds` | 60 | Rarely. A browser opens a new connection when it needs one. |

A visitor above `max_requests_per_ip` gets 429, and everybody else goes on.

Each connection needs up to two open files, and three if a site has `php`. Each of the `processes` of a PHP pool needs one more. Pitu raises its own limit as far as the system allows, and refuses to start with a `max_connections` that does not fit. The message names the number that does. In a service, set `LimitNOFILE`.

## Next

- [Every limit with its range](../configuration.md#limits-of-a-site) is in the reference.
- [WebSockets and live streams](websockets.md) use `stream_idle_seconds`.
