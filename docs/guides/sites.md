# Sites and domains

A site is a name on the internet and an application on your server. Pitu reads the name in each request and sends the request to the application of that site.

```mermaid
flowchart LR
    visitor[Visitor] -->|"asks for a name"| pitu["Pitu<br/>finds the site by name"]
    pitu -->|"example.com"| first["Your first app<br/>127.0.0.1:8001"]
    pitu -->|"shop.example.com"| second["Your second app<br/>127.0.0.1:8002"]
```

## Add a site

Each site is one `[[sites]]` table in `pitu.toml`. It needs a name and the port of the application. A [PHP site](php.md) has the socket of PHP-FPM in place of the port:

```toml
[[sites]]
host = "example.com"
port = 8001

[[sites]]
host = "shop.example.com"
port = 8002
```

The application must listen on `127.0.0.1` of the same machine. Pitu has no setting for another address.

[Reload Pitu](reload.md) after each change. Requests that are open go on.

## Use more than one domain

There are two ways to add a name to a site. They differ in what the visitor sees:

| Setting | What the visitor sees | Good for |
| --- | --- | --- |
| `aliases` | The site, and the address stays as it was typed | A second domain with its own visitors |
| `redirect_from` | The browser goes to `host`, with the same path | The `www` name, an old domain, a spelling mistake |

```toml
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_from = ["www.example.com", "old-example.com"]
port = 8001
```

The redirect is a 308. The browser remembers it and sends a form again to the new address, with its content.

A name belongs to one site only. If it is there twice, Pitu says where:

```text
pitu.toml:6:8: Site 2: the name "example.com" is already in use by site 1.
```

## Move a site to a new domain

1. Point the DNS records of the new domain at the server.
2. Give the site an `id`, if it has none. It keeps its certificate files, its connections and its place in the log when `host` changes.
3. Make the new domain the `host`, and move the old one to `redirect_from`.
4. Reload Pitu.

```toml
[[sites]]
id = "shop"
host = "new-example.com"
redirect_from = ["shop.example.com"]
port = 8002
```

Use the earlier `host` as the `id` if you had none: that is the name Pitu used until now. Keep the old domain registered for as long as links lead to it.

## What the application gets

Pitu sets these headers itself. What a visitor sends under the same names is removed, so your application can trust them.

| Header | Value |
| --- | --- |
| `Host` and `X-Forwarded-Host` | The name that the visitor asked for |
| `X-Forwarded-For` | The address of the visitor |
| `X-Forwarded-Proto` | `https` or `http` |
| `X-Forwarded-Port` | The port that the visitor used |
| `Forwarded` | The same facts in the form of [RFC 7239](https://www.rfc-editor.org/rfc/rfc7239) |

A framework usually has to be told that it may read them. [Laravel behind Pitu](laravel.md) shows how.

If a CDN or another proxy stands in front of Pitu, tell Pitu [whom to believe](proxies.md). Without that, the address is the one of the proxy.

## Names that no site has

Pitu answers 421 when no site has the name of a request. It never shows another site in its place, so a stranger's domain that points at your server gets nothing.

If your own domain gets 421, look for a spelling mistake in `host`, `aliases` or `redirect_from`, and check that Pitu was reloaded.

## Next

- [Turn on HTTPS](https.md) for the names of your sites.
- [Let Pitu send the files](files.md) in the public folder.
- [Every setting of a site](../configuration.md#sites) is in the configuration reference.
