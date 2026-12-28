# Behind Cloudflare or another proxy

If a CDN or a load balancer stands in front of Pitu, every request comes from its address. Without a setting, your application then sees that address in place of the visitor's. This page tells Pitu whom to believe.

```mermaid
flowchart LR
    visitor["Visitor<br/>192.0.2.9"] --> proxy["Your proxy<br/>10.0.0.5"]
    proxy -->|"X-Forwarded-For: 192.0.2.9"| pitu["Pitu<br/>believes only 10.0.0.5"]
    stranger["Somebody else"] -->|"X-Forwarded-For: anything"| pitu
    pitu -->|"the address that is true"| app[Application]
```

Anybody can write such a header. So Pitu believes it only on a connection that comes from a proxy you named. From everybody else it is removed.

## Your own proxy or load balancer

Give its address a name in `[networks]`, and use the name in the site:

```toml
[networks]
front = ["10.0.0.5"]

[[sites]]
host = "example.com"
port = 8001
trusted_proxies = { from = ["front"], header = "x-forwarded-for" }
```

The proxy has to add the address of the visitor to `X-Forwarded-For`, and to send `X-Forwarded-Proto` with `http` or `https`. In nginx:

```nginx
location / {
    proxy_pass https://10.0.0.8;
    proxy_ssl_server_name on;
    proxy_ssl_name $host;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

`$host` has no port. If visitors reach nginx on another port than 80 or 443, such as 8443, the application needs it for its links. Then write this line instead, with nginx 1.29.3 or later:

```nginx
proxy_set_header Host $host$is_request_port$request_port;
```

`$http_host` is shorter, but nginx 1.30 leaves it empty over HTTP/3, and Pitu then answers 400.

**Name only the header that your proxy writes itself.** nginx passes on every header that it does not know, so behind it a visitor could write `CF-Connecting-IP` as they like. The proxy has to write `X-Forwarded-Proto` itself too.

If there are two proxies one after the other, name both. Pitu reads the list from its end and stops at the first address that you did not name.

## Cloudflare

1. Put the published ranges into `[networks]`. These are the 22 of 26 December 2026. Compare them with [the list of today](https://www.cloudflare.com/ips/) first.

   <!-- pitu: with-site -->
   ```toml
   [networks]
   cloudflare = [
       "173.245.48.0/20",
       "103.21.244.0/22",
       "103.22.200.0/22",
       "103.31.4.0/22",
       "141.101.64.0/18",
       "108.162.192.0/18",
       "190.93.240.0/20",
       "188.114.96.0/20",
       "197.234.240.0/22",
       "198.41.128.0/17",
       "162.158.0.0/15",
       "104.16.0.0/13",
       "104.24.0.0/14",
       "172.64.0.0/13",
       "131.0.72.0/22",
       "2400:cb00::/32",
       "2606:4700::/32",
       "2803:f800::/32",
       "2405:b500::/32",
       "2405:8100::/32",
       "2a06:98c0::/29",
       "2c0f:f248::/32",
   ]
   ```

2. Tell each site that uses Cloudflare to believe it:

   <!-- pitu: with-previous -->
   ```toml
   [[sites]]
   host = "example.com"
   port = 8001
   trusted_proxies = { from = ["cloudflare"], header = "cf-connecting-ip" }
   ```

3. In Cloudflare, open **SSL/TLS** and choose **Full (strict)**. The server needs a certificate for that, and [Pitu can get one by itself](https.md).
4. [Reload Pitu](reload.md).

**Do not use "Flexible".** Visitors then see a lock in the browser, but Cloudflare asks your server over plain HTTP, and everybody on that way can read passwords. Pitu does not refuse it. It says so in its log, once for each site.

**With a load balancer between Cloudflare and Pitu**, use `header = "x-forwarded-for"` and name both. Whoever reaches the load balancer directly could write `CF-Connecting-IP`.

### Keep the list up to date

Pitu has no list inside and downloads none. A list that is built in gets old with the program, and one that changes by itself would change whom you trust without asking you. On a Sokmo server, the agent will keep it.

On your own server, let a [small script](../../examples/cloudflare-networks.py) compare it once a week. It only reports. It changes nothing:

```sh
sudo install -m 755 examples/cloudflare-networks.py /usr/local/bin/cloudflare-networks
cloudflare-networks /etc/pitu/pitu.toml
```

```text
/etc/pitu/pitu.toml: "cloudflare" is not the published list.
  add     203.0.113.0/24
  remove  198.51.100.0/24
```

As a timer in systemd, a difference shows up as a failed service:

```ini
# /etc/systemd/system/cloudflare-networks.service
[Service]
Type=oneshot
DynamicUser=yes
ExecStart=/usr/local/bin/cloudflare-networks /etc/pitu/pitu.toml

# /etc/systemd/system/cloudflare-networks.timer
[Timer]
OnCalendar=weekly
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
```

Turn it on with `sudo systemctl enable --now cloudflare-networks.timer`. The service must be able to read `pitu.toml`.

If the list is old, a request from a range that is missing counts for the address of Cloudflare. The application then sees that address, and all visitors behind it share the limit of connections.

### What Cloudflare does not promise

A Cloudflare Worker [can write `CF-Connecting-IP` itself](https://developers.cloudflare.com/fundamentals/reference/http-headers/) when it asks a server that Cloudflare does not proxy, and it comes from Cloudflare's own ranges. The ranges [do not prove](https://developers.cloudflare.com/fundamentals/concepts/cloudflare-ip-addresses/) that a request passed through your account. We have not tried whether such a Worker can ask for the name of your site. So do not protect a page by the address of the visitor alone.

This page follows the documentation of Cloudflare. Pitu was tested with a Laravel application behind nginx and behind a second Pitu, and not behind Cloudflare itself yet.

## How many requests one visitor can have open

`max_connections_per_ip` does not count your proxy, because it has connections for many visitors. In its place, `max_requests_per_ip` counts the open requests of each visitor, also behind the proxy. So one visitor cannot take every place. [Limits of the whole server](limits.md#limits-of-the-whole-server) has both.

Over HTTP/2, a proxy can send requests of many visitors through one connection. If one of them opens requests and drops them again and again, that visitor gets 429 for a while. The connection stays, and so do the requests of all others. Only if many visitors do it at the same time, new requests of others on this connection can get 429 for a moment too. [How Pitu counts](../architecture.md#dropped-requests) has the numbers. If you name a proxy or remove one and reload, its open HTTP/2 connections finish their requests, and the proxy opens new ones.

If a proxy that you did **not** name has many visitors, all of them share one limit. The log then says that there is no room for another connection from one address.

## Check it

Ask the server directly, past the proxy, with a forged header:

```sh
curl --resolve example.com:443:<address of the server> --header 'X-Forwarded-For: 1.1.1.1' https://example.com/
```

The application must see your own address and not `1.1.1.1`. Then open the site through the proxy. It must see your own address again.

| What you see | What to do |
| --- | --- |
| The address of the proxy | Its address is not in `[networks]`, or `from` does not name that list. Reload Pitu after a change. |
| The log says that a trusted proxy did not say who the visitor is | The proxy sends another header than the one in `header` |
| Too many redirects | The proxy asks over plain HTTP and does not send `X-Forwarded-Proto` |
| Links in the page begin with `http://` | [Laravel has to trust Pitu](laravel.md) |

## Next

- [Every rule about these headers](../configuration.md#trusted-proxies) is in the reference.
- [Laravel behind Pitu](laravel.md)
