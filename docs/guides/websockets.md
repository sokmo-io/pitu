# WebSockets and live streams

WebSockets and event streams work without a setting. Pitu passes each message on as it comes, in both directions. Only the way back to the older client, [`application_client = "hyper"`](../configuration.md#the-client-for-applications), has no WebSockets.

## WebSockets

The application answers the request for a WebSocket itself, on the port of the site. Pitu then joins both sides:

```mermaid
sequenceDiagram
    participant Browser
    participant Pitu
    participant App as Application
    Browser->>Pitu: Open a WebSocket
    Pitu->>App: Open a WebSocket
    App-->>Browser: 101, the WebSocket is open
    Browser->>App: Message
    App-->>Browser: Message
```

On a site with HTTPS, use `wss://` in the browser. The application still gets plain `ws://` on `127.0.0.1`.

Browsers use HTTP/1.1 for a WebSocket, also when the rest of the page comes over HTTP/2. They do that by themselves.

## A WebSocket server on its own port

A separate server for WebSockets, such as Laravel Reverb, needs a name of its own today:

```toml
[[sites]]
host = "example.com"
port = 8001

[[sites]]
host = "ws.example.com"
port = 8080
```

Point the DNS record of `ws.example.com` at the server, and connect the browser to that name on port 443. A path of the same domain, such as `/app`, cannot lead to another port yet ([#17](https://github.com/sokmo-io/pitu/issues/17)).

## Event streams

Server-sent events leave Pitu as soon as the application sends them. There is no buffer to turn off. If events come late or all at once, look at the application: many frameworks collect output before they send it.

## Keep quiet connections open

A connection on which no byte moves for one hour closes. Send a small message from time to time, or set another limit:

<!-- pitu: with-site -->
```toml
[sites.limits]
stream_idle_seconds = 14400
```

Most WebSocket libraries send such a message every 25 to 60 seconds.

## Reloads and restarts

| What happens | An open WebSocket |
| --- | --- |
| Pitu reloads | Stays open |
| The application restarts | Closes, and the browser has to connect again |
| Pitu restarts | Closes after 30 seconds at the latest |

Every WebSocket counts as one request in `max_connections` for as long as it is open.

## Next

- [Uploads and time limits](limits.md)
- [When a site does not answer](troubleshooting.md)
