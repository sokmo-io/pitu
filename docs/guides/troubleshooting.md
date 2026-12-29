# When a site does not answer

Start with the status that the browser or `curl` shows. Then look at the log of Pitu, which names the site and the reason.

```sh
curl --head https://example.com/
journalctl -u pitu -n 50
```

Without a service, the messages are in the terminal where Pitu runs.

## Find your case

| What you see | What it means |
| --- | --- |
| [502](#502-the-application-is-not-there) | The application is not there, or it broke off |
| [504](#504-the-application-is-too-slow) | The application stopped reading, or took too long to answer |
| [503](#503-no-room) | There is no room: too many connections, every PHP process busy, or no place for an upload |
| [429](#429-too-much-from-one-visitor) | One visitor has too many requests open |
| [421](#421-no-site-has-this-name) | No site has this name, or the address does not belong to this connection |
| [413](#413-the-upload-is-too-large) | The upload is too large |
| [431](#431-the-headers-are-too-large) | The headers are too large, mostly because of cookies |
| [Too many redirects](#too-many-redirects) | Something in front of Pitu asks over plain HTTP |
| [No connection at all](#no-connection-at-all) | Pitu does not run, or a firewall is in the way |
| [A warning about the certificate](https.md#when-a-certificate-does-not-come) | It is a test certificate, or it has expired |

A 500 comes from the application, and not from Pitu. So does a 404, unless the site [blocks the path](../configuration.md#blocking-paths). Look at the log of the application.

## 502: the application is not there

The log says which application it is, for example:

```text
2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502)
```

1. Ask the application without Pitu, on the server itself: `curl --head http://127.0.0.1:8001/`.
2. If that fails too, start the application, and read its own log. Memory that ran out is a common reason.
3. If it answers, compare its port with `port` of the site in `pitu.toml`, and reload Pitu.

After the restart, ask for a page through Pitu that the application serves. When the answer is complete, look for `Site shop: the application on port 8001 answers again` in [the log](../configuration.md#when-a-request-fails).

The application has to listen on `127.0.0.1` or on every address. In a container, publish the port on `127.0.0.1` of the server.

## 504: the application is too slow

The application did not answer within `response_seconds`, which is 300 seconds by default. Look for a slow database query or a call to another service that hangs. [Give a slow page more time](limits.md#give-a-slow-page-more-time) if the work really takes that long.

The same status comes when the application stops reading an upload for `stream_idle_seconds`. The log says which of the two it was.

## 503: no room

The log says what is full. On a PHP site it can be [the queue for PHP-FPM](php.md#when-every-process-is-busy), or the disk for [large uploads](php.md#uploads).

Otherwise the number of connections or requests reached `max_connections`. A new HTTPS connection above it closes without an answer. If you have as many visitors as always, look for an application that became slow: its requests stay open for longer and fill the places. Raise the number only if the server has memory left.

If the log says `max_connections_per_ip`, all of these connections come from one address. Mostly that is a CDN or a load balancer. [Tell Pitu about it](proxies.md), and it does not count any more.

## 429: too much from one visitor

One visitor has `max_requests_per_ip` requests open, which is 1,000 by default. If the visitors come through a proxy, look for the line that it did not say who they are: then all of them count as one. [Behind Cloudflare or another proxy](proxies.md#check-it) helps.

Behind a named proxy there is a second reason: visitors opened very many requests and dropped them. Mostly only the visitor who did that is refused. If many do it together, others on the same connection of the proxy are refused for a moment too. It ends by itself after some seconds.

The log has a line about each reason, and counts repeated ones once a minute. If there is none, the 429 comes from the application.

## 421: no site has this name

Compare the address in the browser with `host`, `aliases` and `redirect_from`. Reload Pitu after you add a name. The same status comes when a request over HTTPS asks for another site than its connection was opened for. [Names that no site has](sites.md#names-that-no-site-has) says why Pitu shows no other site.

## 413: the upload is too large

[Allow larger uploads](limits.md#allow-larger-uploads) for this site, and in the application too.

## 431: the headers are too large

One browser gets this and others do not? Then it is the cookies of that browser. Delete the cookies of the site, and find out why the application sets so many. `header_kib` raises the limit.

## Too many redirects

Pitu sends plain HTTP to HTTPS as soon as a name has a certificate. If a CDN in front of it always asks over plain HTTP, that never ends. Set the CDN to use HTTPS to your server. For a load balancer in your own network, [name it](proxies.md), and let it send `X-Forwarded-Proto`.

If there is no CDN, the application sends the redirect. It has to be told that it may trust `X-Forwarded-Proto` from `127.0.0.1`. [Laravel behind Pitu](laravel.md) shows how.

## No connection at all

1. Does Pitu run? `systemctl status pitu`
2. Does it listen? `sudo ss -ltnp | grep pitu` shows the ports 80 and 443.
3. Does the name lead to this server? Compare `dig +short example.com` with the address of the server.
4. Are ports 80 and 443 open, on the server and at your provider?

## Every message

The configuration reference has [each line that the log can have](../configuration.md#when-a-request-fails) with what to do, and [every status that Pitu sends itself](../configuration.md#answers-from-pitu-itself).

If you think that Pitu does something wrong, please [open an issue](https://github.com/sokmo-io/pitu/issues) with the line from the log. Report a security problem [privately](../../SECURITY.md).
