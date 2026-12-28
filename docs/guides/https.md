# HTTPS certificates

Pitu gets certificates from Let's Encrypt, renews them and moves visitors to HTTPS. You add one table to the file.

## Before you start

- The DNS records of every name lead to this server. That includes the names in `aliases` and `redirect_from`.
- Ports 80 and 443 are open, and Pitu listens on both. That is the default.
- No other web server uses these ports.

Let's Encrypt checks each name with a request to port 80.

## Try it with test certificates

Let's Encrypt limits how many certificates you can order in a week. Its test system has much higher limits, so start there:

<!-- pitu: with-site -->
```toml
[acme]
directory = "https://acme-staging-v02.api.letsencrypt.org/directory"
```

By adding this table you accept the terms of the issuer.

Reload Pitu. It writes one line for each certificate that it gets. Then ask your site, with your own domain in place of `example.com`:

```sh
curl --insecure --head https://example.com/
```

`--insecure` is needed because nobody trusts test certificates.

## Get real certificates

Take the `directory` line out and reload again:

<!-- pitu: with-site -->
```toml
[acme]
email = "admin@example.com"
```

`email` is optional. The issuer may use it to write to you about your account.

From then on, plain HTTP answers 308 to the HTTPS address for each name that has a certificate. A name without one still works over plain HTTP, so a new site is there while it waits for its first certificate.

## Renewal

Pitu renews certificates by itself, long before they end. A renewal closes no connection, and there is nothing to run at night.

If one fails, the old certificate stays in use and Pitu tries again. The log says why, and how much time is left:

```text
Site shop: the certificate was not renewed (3 failures in a row): shop.example.com: 203.0.113.7: Connection refused. It expires in 46 hours. Next attempt in 44 minutes. Please check this site.
```

To watch it with a program, read `status.json` in `/var/lib/pitu/acme`. A site whose `state` is `failing` needs you. [The reference](../configuration.md#automatic-certificates) explains each field.

## When a certificate does not come

| What the log says | What to do |
| --- | --- |
| Connection refused, or a timeout ("likely firewall problem") | Open port 80 in the firewall of the server and in that of your provider. |
| No address, or the wrong address | Correct the DNS record. A new record can take a while to arrive everywhere. |
| 404 or another page | Another server answers for this name. Look at the DNS records for IPv4 and for IPv6: an old IPv6 record is easy to miss. |
| Too many certificates | You reached a limit of the issuer. Use test certificates while you try things, and wait for the time in the message. |

After a repair, reload Pitu. It then tries failed sites again at once, if the last attempt is at least 15 minutes old and the issuer named no later time.

## Use your own certificate

Put two files for each site into `/var/lib/pitu/certs`. Their names start with the `id` of the site, or with its `host` if it has no `id`:

```text
example.com.crt    the certificate, then its chain
example.com.key    the private key, without a password
```

The key must belong to the user that runs Pitu, and nobody else may read it:

```sh
sudo chown pitu: /var/lib/pitu/certs/example.com.key
sudo chmod 600 /var/lib/pitu/certs/example.com.key
```

Reload Pitu after you replace the files. Your own files always win, and Pitu then orders no certificate for that site.

`pitu --check` warns when less than a third of your certificate's lifetime remains or it has expired. Pitu gives the same warning when it starts or reloads with HTTPS. Look for the site, the file and the end time in UTC.

## Behind a CDN

A CDN can talk to your server over HTTP or over HTTPS. Choose HTTPS. Over plain HTTP, everybody on that way can read the pages, and without [a setting](proxies.md) Pitu would answer each request with a redirect to HTTPS, so that the browser goes around in circles.

## Next

- [Reload the settings](reload.md) after a change.
- [HTTPS](../configuration.md#https) and [automatic certificates](../configuration.md#automatic-certificates) in the reference have every rule.
