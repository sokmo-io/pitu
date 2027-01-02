# Configuration

Pitu reads one [TOML](https://toml.io) file that describes every site on the server. This page covers what works today. [RFC 0004](rfcs/0004-site-settings.md) describes the settings that are planned, such as sign-in. Each one is added here when it works.

On a Sokmo server the agent will write this file. You can write it by hand to try Pitu. The service in the [Debian package](guides/debian.md) reads `/etc/pitu/pitu.toml`.

A site needs a `host`, and either the `port` of its application or [`php`](#php) and `public`. Every other setting has a safe default. The [example file](../examples/pitu.toml) shows all of them.

## Help in the editor

If your TOML editor understands JSON Schema, copy the first line of the [example file](../examples/pitu.toml) to the top of `pitu.toml`.

```text
#:schema https://pitu.sokmo.io/schema/0.0.2/pitu.json
```

Use the version shown by `pitu --version`. To work offline, point the editor at the [local schema](schema/0.0.2/pitu.json) for that version.

The editor can suggest keys, explain them and flag a mistake such as `port = "8001"`. Pitu reads the first line as a comment. Always run `pitu --check pitu.toml` before reloading. It also checks things the editor cannot see, such as two sites claiming the same name.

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
| `id` | No | `host` | A name for the site that stays the same when its domain changes. Pitu counts waiting requests by it and names the site with it in [the log](#when-a-request-fails), and metrics will use it. |
| `host` | Yes | | The main name of the site |
| `aliases` | No | `[]` | More names that show the same site, without a redirect |
| `redirect_from` | No | `[]` | Names that redirect to `host` with 308 and keep the path and query, such as the `www` name or an old domain |
| `port` | Yes, or `php` | | The port of the application on `127.0.0.1`, from 1 to 65535. Write it without quotes, for example `port = 8001`. |
| `php` | Yes, or `port` | | The socket of PHP-FPM, which answers in place of an application, and the number of its `processes`. See [PHP](#php) |
| `public` | With `php` | | The folder with the files that Pitu sends itself. See [files](#files) |
| `storage` | No | | The folder for `/storage/…`, where the uploads are. It needs `public` |
| `limits` | No | | See [limits of a site](#limits-of-a-site) |
| `response` | No | | [Security headers and caching of hashed files](#response-headers) |
| `sensitive_paths` | No | `true` | Answer 404 for [sensitive paths](#sensitive-paths) |
| `access` | No | | [Client addresses](#access-rules) to allow or deny on this site |
| `rate` | No | None | [Requests allowed per client](#rate-limits) |
| `maintenance` | No | Off | [Show a maintenance page](#maintenance-mode) even when the application is stopped |
| `paths` | No | `[]` | [Paths](#path-rules) to block or give their own port, limits, access rules or rate |
| `trusted_proxies` | No | Nobody | Who may state the address of a visitor. See [trusted proxies](#trusted-proxies) |

### Rules

- A name belongs to one site. Aliases and the names in `redirect_from` count too, and upper and lower case are the same.
- An `id` uses lower-case letters, digits, hyphens and dots, at most 245. A `host` that is longer needs one. No two sites have the same one, also when it comes from `host`.
- A name uses letters, digits, hyphens and dots. Write an international name in its `xn--` form. IP addresses and wildcards are not accepted.
- The application must be on the same machine. There is no setting for another address.
- An unknown key is an error, so a spelling mistake never goes unnoticed.

## Path rules

Give each path its own `[[sites.paths]]` table with either `prefix` or `exact`. Write the path in normal form, starting with `/` and without a query or fragment. Write each path once per site, even if one rule would use `prefix` and the other `exact`.

A rule can set a `port`, [limits](#limits-of-a-site), [access](#access-rules) and [rate](#rate-limits), together or separately. An exact rule can use `public = true` in place of `access`. To block a path, use `block = true` on its own. Pitu refuses an empty rule, an empty `limits` table and `block = false`.

<!-- pitu: with-site -->
```toml
[[sites.paths]]
prefix = "/reports"
port = 8080
limits = { body_mib = 2, response_seconds = 90 }

[[sites.paths]]
exact = "/reports/import"
limits = { body_mib = 16 }
```

**The port and each key in `limits` have their own winner.** An exact match wins for the keys it sets. For every other key Pitu takes the longest matching prefix that sets it, then the site value, then the default. This applies to each limit separately. The order of the tables makes no difference.

Here `/reports/import` goes to port 8080 and accepts 16 MiB. It keeps the 90-second response limit from `/reports` and the site's other limits. A request for `/reports/import/next` gets the 2 MiB limit. A request for `/reports%2Fimport/?a=1` matches the exact rule and reaches the application with that same spelling and query.

**A stricter limit holds for every spelling.** Some applications read `/index.php/reports` or `//name/reports` as `/reports`, as [the table below](#blocking-paths) shows. Pitu works out each limit for every such reading and takes the lowest. So a higher limit counts in full only when no other reading has a lower one: `/index.php/reports/import` gets the lower of 16 MiB and the site’s own limit. The port always comes from the normal form alone. `OPTIONS *` has no path and keeps the site’s port and limits.

A path port uses `127.0.0.1` and must be from 1 to 65535. Pitu refuses a port that would lead back to one of its own listeners, including on reload. Pitu still serves files from the site's public folder first. When a request needs the application, a path port takes the place of the site's port or PHP socket.

## Blocking paths

A block wins over every matching port and limit, even on a more specific path.

<!-- pitu: with-site -->
```toml
[[sites.paths]]
prefix = "/internal"
block = true

[[sites.paths]]
exact = "/preview"
block = true
```

- A prefix covers whole segments. The first rule blocks `/internal` and `/internal/reports`, but leaves `/internally` alone. A longer rule cannot undo a block. The prefix `/` covers every path, but not `OPTIONS *`, which has none.
- An exact rule covers one path. The second rule blocks `/preview` and `/preview/`, and leaves `/preview/page` alone. Both kinds respect upper and lower case and ignore the query.

**Sites with path rules, site access rules or maintenance mode check the spelling.** Pitu answers 400 for a broken percent escape or `%00`. It decodes escapes once, so `%2F` becomes a slash and `%252F` stays `%2F`. It treats `%5C` and a backslash as slashes too, and counts repeated slashes as one. A segment of `.` or `..`, even escaped, gets 400. Pitu drops the final slash except on `/`. On other sites the [sensitive path check](#sensitive-paths) does not add a 400.

Once the spelling passes, Pitu answers a pending certificate challenge and applies redirects from other names and to HTTPS before checking for a block. A match gets 404 for every method, including an upgrade request. Pitu looks for no file and asks neither PHP nor the application. When the request goes through, the application gets the original path and query.

Some applications read more into a path, so a block on `/internal` also covers these:

| Path | Why |
| --- | --- |
| `/index.php/internal` | Laravel leaves out the program in front. `/index.phpinternal` is blocked too, to be safe |
| `//name/internal`, `/\name/internal` | A URL parser takes `name` for a host |

## Sensitive paths

Every site answers 404 for these paths by default.

- At any depth, a whole segment named `.env`, `.git`, `.svn`, `.hg` or `.DS_Store`, or one that starts with `.env.`, such as `.env.local`.
- At the root, `/composer.json`, `/composer.lock`, `/storage/logs` and everything below `/storage/logs`.
- On a site without [`[sites.php]`](#php), any path ending in `.php`. A site with it keeps its usual handling of PHP files, even on a path with its own port.

**If the application behind `port` is PHP itself**, for example in a container, and uses addresses such as `/index.php` or `/wp-login.php`, set `sensitive_paths = false`. A Git host or a file manager can need it too, because its addresses can end in `/.env.example` or `/index.php`. This also opens `/.env` and the rest of the list for that site, so the application has to refuse them.

Pitu checks every [reading of the path](#blocking-paths) in normal form and ignores ASCII case. For example, `/index.php/%2eENV` and `//host/composer.lock` get 404. The list leaves `/.well-known/`, `/vendor`, `/.environment` and `/storage/logs-old` open.

Pending certificate challenges and redirects come first. The list applies alongside blocks, before address rules, rate limits, files, PHP and the application. No path rule, even `public = true`, can lift it. `sensitive_paths = false` stands under `[[sites]]` and turns off the whole list for that site. Explicit blocks still apply.

**Unusual paths.** Outside maintenance mode, a site without path or address rules still sends the application `/a/../b` and `/%zz` as written. When a path has no normal form, Pitu decodes valid escapes once and leaves broken escapes in place. Applications resolve `.` and `..` in different orders, so a path with one of them is refused when `composer.json`, `composer.lock` or a name ending in `.php` stands anywhere in it, or `storage` with `logs` somewhere after it. For a zero byte it checks the part before the first zero and the path with zeros removed. A match such as `/a/../composer.json` or `/%zz/.git` gets 404. Pitu uses these spellings only for this check.

Some spellings mean a sensitive file only to certain applications, and Pitu lets them through: `/.env;x` for one that cuts off everything after a semicolon, `/%252eenv` for one that decodes twice, and `/.env%3Fx` for one that decodes before it cuts off the query. Keep such files out of the folder that the application serves.

## Access rules

Use `access` on a site, on a path or on both. Anyone can check `/up` in this example. The rest of the site is open only to the office, except for one excluded address. Only `192.0.2.8` can open the reports.

```toml
[networks]
office = ["192.0.2.0/24", "2001:db8:1::/48"]

[[sites]]
host = "example.com"
port = 8001
access = { allow = ["office"], deny = ["192.0.2.7"] }

[[sites.paths]]
prefix = "/reports"
access = { allow = ["192.0.2.8"] }

[[sites.paths]]
exact = "/up"
public = true
```

- Give `deny`, `allow` or both. Each list needs at least one address, range or name from [`[networks]`](#trusted-proxies). An unknown name is an error. An access rule cannot use a list whose name reads like an address or a range.
- Pitu checks `deny` first. A match gets 403 even if it also matches `allow`. When `allow` is present, everyone outside it gets 403. Pitu uses the visitor address established by [trusted proxies](#trusted-proxies) or the connection itself. IPv4 inside IPv6 counts as IPv4. An unspecified address such as `0.0.0.0` never passes `allow`.
- **Every matching rule must let the visitor through.** The site rule and all matching path rules apply in any order. A match on any [reading of the path](#blocking-paths) counts, so `/index.php/reports` and `//host/%72eports` also require `192.0.2.8`. Case matters. Only the site rule applies to `OPTIONS *`.
- **Only the exact spelling lifts access rules and maintenance.** In the example, `/up?probe=1` is open. The rules still apply to `/up/`, `/%75p`, `//host/up` and `/index.php/up`. Every reading must agree with the path as written. Use `public = true` only with `exact`, without `access` on that entry. Blocks, sensitive paths, rate limits and body limits still apply. The site's own `public` setting still names a folder.

Pitu answers pending certificate challenges, redirects and blocks first. A refused visitor gets 403 with the site's security headers before Pitu waits for a body, handles an upgrade, looks for a file or contacts PHP or an application. The [server check](#checking-the-server) probes applications directly. It needs no public path.

A reload applies the new rules and named networks together to the next request, including on an open connection. If the file fails validation, the previous rules stay in effect.

## Rate limits

Use `rate` to limit requests from one client. Without a rule there is no rate limit.

```toml
[[sites]]
host = "example.com"
port = 8001
rate = { requests = 600, per_seconds = 60, burst = 100 }

[[sites.paths]]
prefix = "/login"
rate = { requests = 10, per_seconds = 60, burst = 5 }
```

Give all three numbers. Set `requests` from 1 to 1,000,000, `per_seconds` from 1 to 3,600 and `burst` from 0 to 1,000,000. A client starts with `requests` plus `burst` and earns back `requests` evenly over `per_seconds`, up to that starting amount. In the example a client can make 15 login requests at once. After that it earns one more every six seconds.

- Pitu uses the same [client address](#trusted-proxies) as access rules. An IPv6 network of size /64 shares one allowance. Mapped IPv4 addresses count as IPv4. A proxy that gives no visitor address counts as the client itself. A connection with no known IP shares one allowance with all other unknown clients.
- The site and each matching path have separate allowances. A match on any [reading](#blocking-paths) counts once, so `/login`, `/%6cogin/` and `/index.php/login` use the same login allowance. Only the site rate applies to `OPTIONS *`. Even an exact path with `public = true` keeps all matching rates.
- Pending certificate challenges, redirects, blocks and access refusals use no allowance. Pitu checks rates before maintenance, body size, files, PHP or the application. A rate refusal spends nothing on any rule. It gives 429 with `Retry-After` in whole seconds, rounded up to cover every rule. Another request using the same allowance can extend the wait. A request that `max_requests_per_ip` refuses afterwards has used its allowance.
- A reload keeps the count for the same site `id`, selector and three numbers, even after reordering paths. Changing a rule starts that rule full. Changing or removing a rule leaves its old places in use until they expire. Restarting the server clears the counts.

The [address table](architecture.md#rate-limits) has 65,536 places across all sites. Each place belongs to one client at one rule. A rule can take a new place only while it holds fewer than three times as many places as are free at that moment. A lone rule stops at 49,152, leaving 16,384 for other rules, even for a site added by a reload. Several busy rules can fill the table together. A client keeps its place until its allowance has refilled and any promised retry has passed.

When a rule cannot take a place, it sorts new clients into 256 shared allowances by network (/24 for IPv4 and /48 for IPv6). A client that gets a place later starts with what is left of the shared allowance. Changing places never gives a fresh burst.

All cores use the same table. Even if the first requests arrive on several cores at once, the client gets one burst.

When a rule first uses a shared allowance or takes the last place, Pitu logs the site ID, the rule and how many places are in use. For a path rule it gives the configured `prefix` or `exact` selector. The warning covers the whole table. Pitu can warn again only after at least half the places have been free for one continuous second.

## Maintenance mode

1. On a [server running the Pitu service](guides/server.md), create the folder and page as the user `pitu`. For a short text instead, skip this step and leave out `page` below.

   ```sh
   sudo -u pitu mkdir -p /var/lib/pitu/pages
   echo '<p>Back soon. Please try again in five minutes.</p>' | sudo -u pitu tee /var/lib/pitu/pages/shop.html
   ```

2. In `/etc/pitu/pitu.toml`, add this table at the end of your site, before the next `[[sites]]`.

   <!-- pitu: with-site -->
   ```toml
   [sites.maintenance]
   page = "/var/lib/pitu/pages/shop.html"
   retry_after_seconds = 300
   ```

3. [Reload](#reloading) and check Pitu's log. Even if `systemctl` succeeds, Pitu can refuse the reload. The log tells you why.

   ```sh
   sudo systemctl reload pitu
   sudo journalctl -u pitu -n 20
   ```

4. Look at your site. Replace `example.com` with your domain and run `curl -i https://example.com/`. Add `-k` if the site still has a test certificate. Expect 503, `Retry-After: 300` and your page. The wait (1 to 86400 seconds, default 300) tells visitors when to try again. It does not reopen the site.

5. To reopen the site, remove the table and its settings, then run `sudo systemctl reload pitu` again.

**Reload after editing the HTML too.** Pitu keeps the page in memory until a successful reload or a restart. If a page is missing or unreadable, Pitu refuses a reload and keeps the previous settings and pages. At startup it logs the problem, keeps that site in maintenance with the short 503 text and starts the other sites as usual. Until you repair the page, each reload logs the problem again and still applies your other changes.

Use regular files under `/var/lib/pitu/pages/`, up to 1 MiB each and 16 MiB in total. Sites can share a page. Pitu allows links above `pages`, but refuses links at `pages` and below.

Certificate checks, redirects, blocks, sensitive paths, address rules and rate limits come first. To keep a health check open, use [an exact public path](#access-rules) such as `/up`.

Pitu answers uploads and WebSocket requests too. It skips the upload, public files, PHP and the application. The page has the site's security headers and `Cache-Control: no-store`. Pitu sends it without compression. A `HEAD` request gets only the headers.

## Response headers

These are the defaults for each site. The table is optional. Only these three keys are accepted.

<!-- pitu: with-site -->
```toml
[sites.response]
hsts_seconds = 31536000
compress = true
immutable = ["/build/assets"]
```

Pitu removes `Server` and fills in missing headers on answers from the application, PHP-FPM and the public folder. An empty header counts as present. If the application sends one of the headers below more than once, Pitu keeps all its values.

| Header | Value Pitu adds |
| --- | --- |
| `Strict-Transport-Security` | `max-age=31536000` by default, only over HTTPS |
| `X-Content-Type-Options` | `nosniff` |
| `X-Frame-Options` | `SAMEORIGIN` |
| `Referrer-Policy` | `strict-origin-when-cross-origin` |

**HTTPS.** Pitu uses the visitor's connection or the scheme stated by a [trusted proxy](#trusted-proxies). On plain HTTP it removes even an application's `Strict-Transport-Security` header (RFC 6797 section 7.2). The redirect from HTTP to HTTPS never carries HSTS. A redirect from one HTTPS name to another carries the policy for the name the visitor asked for.

HSTS covers every port of the host name. A browser keeps the last HSTS policy it received. If the application sends its own policy, Pitu still sends its policy on files and other answers without one. Keep HSTS in one place if you can. If the application sets it, set `hsts_seconds` to the same value. Pitu's policy has no `includeSubDomains`, so a browser forgets that part of the application's policy after the next file, even with the same number.

Set `hsts_seconds` from 0 to 63072000 (two years). Zero sends `max-age=0` over HTTPS so browsers forget the policy. Pitu leaves out `includeSubDomains` because other sites below this name may still need HTTP. It leaves out `preload` because putting a domain on a browser's built-in list is a separate decision that a reload cannot undo.

**Frames.** `X-Frame-Options: SAMEORIGIN` keeps other sites from showing pages and files in a frame. An application can send its own value or an empty header. A file served by Pitu cannot override this header yet.

**Which answers get the headers.** The defaults apply to final answers once Pitu knows the site and visitor, including errors, redirects, replies to `HEAD`, 206, 304 and pending ACME challenges. A 304 can update the headers of a stored answer. A challenge gets no immutable policy. An error before site selection, such as an unknown host, has no site policy. Pitu adds none of these headers to informational answers (1xx), including a 101 that switches protocols.

**Hashed files.** List only paths whose files are public and change name when their content changes. Each prefix must start with `/`, be in [normal form](#blocking-paths) and appear only once. The list replaces the default. Use `[]` to turn the rule off. Pitu compares whole path segments in normal form, respecting case and ignoring the query. A path with no normal form gets no cache policy from Pitu.

For a hashed filename below a prefix, Pitu adds `Cache-Control: public, max-age=31536000, immutable` only when `Cache-Control` is absent. The rule covers `/build/assets/app-BkX3f9aZ.js` and its source map. It skips plain names like `app.js` and the Vite manifest `/build/manifest.json`, even with `immutable = ["/build"]`.

- For files Pitu serves itself, the rule applies to 200, 206 and 304.
- For an application or PHP-FPM, it applies only to `GET` or `HEAD` with 200 or 206. Pitu skips answers with `Set-Cookie`, `Expires` or `Pragma`. It also skips `text/html` and `application/xhtml+xml`, regardless of case or parameters, and answers without a `Content-Type`. Pitu never adds this policy to an application's 304 because it cannot tell which stored answer it would refresh.

### Gzip and zstd

`compress = true` lets Pitu use gzip or zstd over HTTP/1.1 and HTTP/2 for files, PHP and application answers. Set it to `false` to turn it off for the site. Pitu leaves an application's own encoding alone.

Pitu needs one `Content-Type` and a length of at least 512 bytes or an unknown length. It can compress HTML, plain text, CSS, XML, JavaScript, JSON, JSON-LD, web manifests, RSS, Atom, WebAssembly, SVG and TrueType or OpenType fonts. WebSockets and event streams pass through unchanged.

- Pitu reads all `Accept-Encoding` lines together. It chooses the highest `q` weight. When making a copy itself, Pitu prefers zstd on a tie. The default weight is 1. A weight of 0 rules out that encoding. A name overrides `*`, and `x-gzip` means gzip. If a name appears more than once, the lowest weight counts. For example, `*, gzip;Q=0` accepts zstd and refuses gzip. A missing, empty, malformed or overlong list (more than 1 KiB) gets the plain answer.
- Pitu skips requests with `Range`, `If-Range` or `If-Match`. It skips 1xx, 204, 205, 206 and 304 answers, and those with `Content-Range`, `Cache-Control: no-transform`, `X-Accel-Buffering: no`, `Content-Digest`, `Repr-Digest`, `Content-MD5` or `Signature-Input`.
- Both formats share a limit of 64 compressors across all sites. If Pitu needs a compressor and none is available, the plain answer leaves immediately. When Pitu already has a whole answer of up to 64 KiB, it sends the smaller form. Compressed answers omit `Accept-Ranges`. A streamed compressed answer also omits `Content-Length`.

For [public files up to 1 MiB](rfcs/0012-compression.md#files), Pitu can prepare a copy in the requested format in the background. The file’s change time (`ctime`) must be at least two seconds behind the server clock. If the file is too new or the time is in the future, Pitu checks again on the next request. Visitors never wait for a copy. Pitu still opens the file and checks its facts on each request. When it sends a ready copy, it includes `Content-Length` and skips reading the original bytes. If it saves less than 10%, Pitu remembers to send the original. All sites share a 16 MiB budget. Unused copies expire after ten minutes.

When an application or PHP pauses, Pitu flushes the first waiting bytes at once and later ones at most once every 100 milliseconds. For pieces that must always leave at once, send `X-Accel-Buffering: no`. A pause while reading a file never causes a flush.

**Caches.** Pitu adds `Accept-Encoding` to `Vary` on eligible answers even when it sends the original bytes. It keeps `Vary: *`. For requests that allow a coding Pitu can use, a strong `ETag` becomes weak. `Last-Modified` stays the same. A `HEAD` request gets the same cache headers as `GET` and omits the length and encoding when Pitu could compress the answer.

A file's 304 uses the same rules as its 200. A 206 for part of a file keeps the full file's `Vary` even for a single byte. The range and its length refer to the original bytes.

For an application or PHP, Pitu adds `Accept-Encoding` to `Vary` on a 304 and weakens a strong tag only if the same weak tag appears in `If-None-Match`. If the 304 carries a field that rules out compression of the 200, such as `Signature-Input` or `Cache-Control: no-transform`, Pitu keeps the supplied `Content-Length`. Otherwise it omits the length when the request allows a coding Pitu can use or the tag identifies a weak copy. A missing `Content-Type` on a 304 leaves compression possible.

**BREACH.** Even over HTTPS, the size of a compressed page can reveal a secret if an attacker can put text beside it and observe how the size changes. For a page that mixes a long-lived secret with visitor input, send `Cache-Control: no-transform` and disable compression in the application too. Use `compress = false` to disable Pitu's compression for the whole site.

#### Precompressed files

With `compress = true`, a build can put `app-BkX3f9aZ.css.br` beside `app-BkX3f9aZ.css`. A visitor who asks for the CSS and accepts Brotli can then get the smaller file without using a compressor. Pitu passes the bytes through. It cannot make or decode Brotli. Asking for the `.br` file itself still downloads it as an ordinary file.

Keep both files in the same release of `public`. The original must meet the type and size rules above. Pitu skips `storage`, links, empty files and copies as large as the original or larger. **Rebuild the copy whenever you edit the original.** Pitu skips an older copy but cannot tell whether a copy with the same or a later modification time has the right contents. A copy whose time is that of the original, cut to microseconds, milliseconds or whole seconds, counts as the same, because some versions of `gzip`, `brotli` and `zstd` leave it so.

Pitu uses a copy only once its change time is at least two seconds behind the server clock, so that a visitor does not get one that a program is still writing. A program that pauses for longer can still leave half a copy there. Compress the files before the release goes live, or write the copy under another name and rename it.

The highest accepted `q` wins. At equal weights Pitu tries `.zst`, `.br` and `.gz` in that order before a copy it made itself. For example, `gzip, br;q=0.5` prefers gzip even if the build supplied only Brotli. The answer keeps the original type, cache policy and modification date, with `Vary: Accept-Encoding` and the original tag in weak form. `If-None-Match` can use that tag for a 304. Ranges always count the original bytes. Neither `HEAD` nor a 304 needs to open a copy.

After opening the original, Pitu tries each candidate at most once in the same five-second lookup. It remembers copies that are missing or that it cannot use, for up to 1,024 originals across sites, until the next five-second check. A repeat request for an unchanged file in that table skips those names. Once the table fills, Pitu checks other files again on each request. A copy added or repaired in place may therefore take up to five seconds longer to appear.

## Files

```toml
[[sites]]
host = "shop.example.com"
port = 8002
public = "/srv/shop/current/public"
storage = "/srv/shop/shared/storage/app/public"
```

With `public`, Pitu sends the files in this folder itself after checking [sensitive paths](#sensitive-paths) and other site rules. [The guide](guides/files.md) shows how to turn it on and what a deploy has to do.

- Both are whole paths without `..`. `/storage/…` comes from `storage`, and never from `public/storage`. Without `storage`, the application gets these requests.
- Only `GET` and `HEAD` without a body can get a file, and never a WebSocket. A file wins against the application. If there is none, the application gets the request like any other.
- The name needs an ending, such as `.css`. Below `/storage/` and `/.well-known/` it does not. So a file such as `public/LICENSE` is left to the application.
- Pitu never sends a PHP file, a name that begins with a dot, or anything behind a link inside the folder. It lists no folder and looks for no `index.html`. An address that can be read in two ways, such as one with `%2f`, is no file.
- `ETag`, `Last-Modified`, the four conditions and one range for each request work as in RFC 9110. The site’s [response headers](#response-headers) also apply to files.
- Pitu opens the folders at the start and at a reload. After a deploy, [reload it](#reloading).
- Links on the way to the folder are followed, such as `current`. The first place on the way that belongs neither to root nor to the user of Pitu decides: the folder must have the same owner. A folder with `artisan` or `.env` in it is refused, because it is the whole application.
- A file that needs more than one part counts for `max_connections` in the same way as a connection to an application, unless Pitu has a complete copy of it in memory.
- When both wait for the disk, looking up a file and reading the next part of a download [take turns](rfcs/0008-public-files.md#the-disk-memory-and-open-files). If 1,024 jobs are already waiting, a new request for a file goes to the application.
- A file lookup has five seconds, including the wait for a disk thread and the first read. If time runs out, Pitu logs the delay and sends the request to the application. The application then has its usual time to answer.
- A request such as `GET /orders` skips the lookup even when all disk threads are busy. A lookup still in line when time runs out gives back its place at once. One that a thread has started keeps its place until the disk answers.

**Build files.** For a full GET without conditions or a range, Pitu can keep the original bytes of a hashed public file under a [prefix in `response.immutable`](#response-headers). This applies to types outside the compression list, such as WOFF2 and PNG, larger than 64 KiB and up to 256 KiB. The file’s change time must be at least two seconds behind the server clock. Pitu still opens the file and checks it on every request. A new release gets its own copies after a reload.

All sites share 2 MiB for these copies, separate from the compressed copies. The files of one public folder take at most half of that. The least recently used files go first, and only if that makes enough room. A copy still going to a visitor counts until the visitor lets it go. While one visitor’s request reads a file into memory, others get it from the disk as usual. Set `immutable = []` to turn off both this reuse and the year-long browser policy for the site. Files in `storage` never enter this cache.

## PHP

```toml
[[sites]]
host = "shop.example.com"
public = "/srv/shop/current/public"
php = { socket = "/run/shop.sock", processes = 8 }
```

With `php`, PHP-FPM answers every request that is no [file](#files). [The guide](guides/php.md) shows how to turn it on.

- `socket` is the whole path of a Unix socket, at most 107 bytes long. There is no TCP.
- Each folder and link on the way to the socket has to belong to root or to the user of Pitu, and nobody else may write in these folders. On Ubuntu and Debian, `/run/php` is not such a folder. [The guide](guides/php.md#the-socket-is-not-used) says why and what to do.
- Pitu looks at the way and follows its links at the start and at a reload, also when the socket is a link itself. The socket may be missing then, and the folders may not. Anything else in its place is refused. The real path can also have at most 107 bytes.
- If a reload cannot use the socket, the site keeps the last folder and socket. If others can write on the way to that one now, the site answers with 502.
- Only `index.php` of the public folder runs, whatever the address is. It has to be a file and not a link. Pitu finds its real path at the start and at a reload. If a reload cannot use the folder, the site keeps the last one together with its socket, or answers with 502 if `index.php` is gone there too.
- `processes` is `pm.max_children` of the pool, from 1 to 1000. With it, only so many requests are at PHP-FPM, and the others wait in Pitu in order. Up to 64 wait for each process, for at most 10 seconds, and visitors take turns. One request at a time for `/up` goes in front, in addition to that number. Without `processes`, all requests go to PHP-FPM at once. Sites with the same socket need the same number, because they share the processes. If two different paths lead to one socket and the numbers differ, Pitu says so and uses the smallest. [The guide](guides/php.md#when-every-process-is-busy) says more.
- Pitu connects for each complete request and closes its sending side as soon as it has sent the last record. While there is no socket, nobody listens or the queue of PHP-FPM is full, a request waits for up to `restart_wait_seconds`, for all its attempts together. After the first byte of a request has left, Pitu never sends it again.
- If a reload gives the socket to another site, a request that has not left yet goes to the new socket of its own site, or gets a 502 if there is none.
- PHP hears of a request when all of its body is there, with or without a `Content-Length`. Up to 64 KiB wait in memory, and a larger body in a file in `/var/lib/pitu/uploads`. All these files take at most half of the free space, those of one visitor a quarter, and about 1 GiB stays free. [The guide](guides/php.md#uploads) says more.
- On HTTP/1.1 and HTTP/2 the same [upload limits](#limits-of-a-site) apply as for a site with a `port`. An application on a port can start reading while the visitor sends. PHP gets the saved body in parts, with its length. A visitor who stops halfway through the upload starts no script.
- `body_mib` limits the request only. Downloads and event streams can be larger. Once the response headers arrive, `response_seconds` no longer limits the answer. Send and flush events or comments often enough to stay within `stream_idle_seconds`. If a stream goes quiet for too long, Pitu closes the HTTP/1.1 connection or resets that HTTP/2 stream.
- Pitu reads up to 512 KiB of an answer ahead of a slow visitor. All bodies and answers read ahead have about 32 MiB together. The first part of a body is taken above that too, so that a form that arrives in one piece is never refused. That is at most 64 KiB for each open request, or `header_kib` if that is more, and `max_connections` limits those.
- Even when there is no room to read ahead, a visitor who asks for more gets the next part. Pitu counts the whole part once, including any bytes still in the queue. Those bytes leave less room to read ahead and keep the space for forms free.
- An answer is complete with the `Content-Length` that the script announced, or without one when PHP-FPM reports its end. If the connection closes before that, the visitor's connection or stream is cut too. A visitor with HTTP/1.0 cannot tell that from a good end if there is no length.
- A script that works on after its answer has up to `stream_idle_seconds` for that, and 30 seconds when Pitu stops. It no longer counts for the limits of the visitor. After `fastcgi_finish_request()` it has no limit from Pitu. If the visitor leaves before the end of the answer, Pitu closes the connection, and PHP stops the script when it writes next. With `processes`, Pitu closes it only when PHP writes, or after `response_seconds`, because the process is busy until then. It sends nothing more of the request in that time. After a reload with fewer processes, Pitu closes the connections that are too many.
- `application_client` changes nothing here, and a WebSocket needs a server of its own.

### What PHP gets

| Name in `$_SERVER` | Value |
| --- | --- |
| `SCRIPT_FILENAME` | The real path of `index.php` |
| `DOCUMENT_ROOT` | The real path of the public folder |
| `SCRIPT_NAME`, `DOCUMENT_URI` | `/index.php` |
| `REQUEST_URI` | The path and query as the visitor sent them |
| `QUERY_STRING` | The query without `?`, or nothing |
| `REQUEST_METHOD` | Such as `GET` |
| `REQUEST_SCHEME` | `https` or `http`, as the visitor used it |
| `HTTPS` | `on`, only if the visitor used HTTPS |
| `SERVER_PROTOCOL` | `HTTP/1.0`, `HTTP/1.1` or `HTTP/2.0` |
| `SERVER_NAME` | The name that the visitor asked for, without the port |
| `SERVER_ADDR` | The address of this server on which the connection arrived |
| `SERVER_PORT` | The port that the visitor used |
| `REMOTE_ADDR` | The address of the visitor |
| `REMOTE_PORT` | The port of the visitor. It is missing when a proxy states the address, because nobody knows it then |
| `SERVER_SOFTWARE` | `Pitu` |
| `GATEWAY_INTERFACE` | `CGI/1.1` |
| `CONTENT_LENGTH` | The length of the body, if there is one |
| `CONTENT_TYPE` | The header `Content-Type`, if there is one |
| `HTTP_…` | Every other header, such as `HTTP_USER_AGENT`. [Those that Pitu sets](guides/sites.md#what-the-application-gets) are among them |

If a [trusted proxy](#trusted-proxies) states who the visitor is, these names and the headers of Pitu follow it, and in all other cases only the connection counts.

`PATH_INFO` is never there. The header `Proxy` is left out, because some programs take `HTTP_PROXY` for their own setting, and so is every header with `_` in its name. Repeated headers are joined with `, `, and `Cookie` with `; `. A header that has no room in one record of FastCGI, which is about 64 KiB, gets a 431.

## Limits of a site

<!-- pitu: with-site -->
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
| `stream_idle_seconds` | 3600 | 1 to 86,400 | Time in which no byte moves while a body, an event stream or a WebSocket is open | The connection closes. Before a response has started: 504, or 408 when the client is the one that stopped. |
| `restart_wait_seconds` | 10 | 0 to 60 | Waiting for an application that restarts, or for room in the queue of PHP-FPM | 502, or 503 if the queue is still full |

**Waiting for a restart.** When nothing listens on the port of the application, Pitu tries again every 250 ms. It does the same when the system has no free port for the connection. Requests that started to wait together are spread over that time, so the application does not get them all at once. No part of the request was sent, so this is safe for every method. At most 1,000 requests of a site wait at once, and more get 502 immediately. `0` turns waiting off.

**Repeating a request.** If a reused connection closes or resets after Pitu finishes writing a bodyless `GET` or `HEAD` with no transfer coding or upgrade but before any response byte arrives, `pitu-http` may send it once more on a fresh connection within the original deadline, even though the application may already have processed it. Set `application_client = "hyper"` in `[server]` to turn this off.

**Slow uploads.** Each upload starts with 20 seconds to spare. Waiting for the client uses that time. An upload earns back one second per 500 bytes, up to 20 seconds. A single upload that sends nothing gets 408 after 20 seconds of waiting. At 250 bytes per second it gets 408 after about 40 seconds.

Over HTTP/2 a visitor can send uploads in order. Bytes count when the application takes them, so up to 1 MiB sent earlier on the connection (64 KiB per stream) can earn time later.

The connection owes 500 bytes per second for each upload the applications are waiting to read. With 90 waiting uploads that takes 45 KB per second. After a shortfall the connection must make up the missing bytes as well, even if all the applications pause between reads. Until the connection catches up, only an upload's own bytes earn it time and it can still get 408. Once the connection catches up, Pitu discounts the time an upload has spent waiting for its current turn. Opening or ending another upload gives it no extra time.

When Pitu holds as much of all uploads on the connection as it can, the client may not send and the time stands still too. If that lasts for `stream_idle_seconds`, the client gets 504. The [upload rate](architecture.md#limits) is fixed. The separate limit on time without a byte still applies.

**Slow visitors.** While bytes of an answer wait for the visitor, at least 30,000 of them must leave in time. A browser over HTTP/2 says how much it still takes, and when it takes no more, the time is 60 seconds. When the connection itself takes no more, it is 180 seconds, because on a slow line what is already on its way has to arrive first. After that, Pitu gives the answer up: over HTTP/2 this answer alone, and the connection if the visitor holds up all of its answers or does not read at all. While the whole connection is held up, the time of a single answer runs at a tenth of its speed. So an answer that the visitor does not take ends after 10 minutes at the latest, also beside a slow download that goes on. With `visitor_engine = "pitu-http"`, the time of an answer that the visitor would take, and that only waits for its turn, stands still. Hyper does not tell Pitu which answers those are, so with `visitor_engine = "hyper"` they have 10 minutes for their 30,000 bytes too. With 100 pictures at once, that needs a line with at least 5 KB per second. Only time in which something waits for the visitor counts, so a quiet event stream and an application that is slow to answer have all of `stream_idle_seconds`. A WebSocket has that too, whoever is quiet. So a download that somebody pauses ends after one to four minutes if nothing else is on the connection, and the browser has to ask for the rest. This is not a setting. Pitu learns from the system how much has left. On Linux the system keeps about 128 KiB for each connection that it has not sent yet, so it reports that in small steps. But what is already on its way through the network counts only when the visitor's system confirms it. If a fast line suddenly drops to about 4 KB per second, with much on its way, that can take longer than the 180 seconds. Then the download ends although the visitor still reads.

**An answer before the end of the request.** An application can answer while the client still sends. Pitu then passes on the rest of the body, for as long as the application takes some of it within `response_seconds`, or within `stream_idle_seconds` if that is less. After that Pitu closes the connection to the application. Pitu only sees that the application reads when the system has room for more, and that can be once for about 1 MB. So with a short limit, the application has to read at least that much in that time. Until then the request keeps its place in `max_connections`, also when the client has left. A client that sends the rest too slowly is cut off as for any other upload, and `idle_seconds` begins when the answer and the upload are both over. With `visitor_engine = "hyper"`, a request whose first bytes came together with the end of such an upload has `idle_seconds` until its next byte, and `header_seconds` from then on.

## Trusted proxies

If a CDN or a load balancer stands in front of Pitu, it can say who the visitor is. Pitu believes that only from addresses that you name. The [guide](guides/proxies.md) has the steps, also for Cloudflare.

```toml
[networks]
front = ["10.0.0.5", "2001:db8:f::/48"]

[[sites]]
host = "example.com"
port = 8001
trusted_proxies = { from = ["front"], header = "x-forwarded-for" }
```

`[networks]` gives names to lists of addresses. A range looks like `203.0.113.0/24`, and `203.0.113.7` is one address. Two spellings that would surprise you later are errors: a range that begins in its middle, such as `203.0.113.7/24`, and IPv4 written as IPv6, such as `::ffff:203.0.113.0/120`. An empty list is an error too. A list that no site uses is fine.

| Key in `trusted_proxies` | Required | Meaning |
| --- | --- | --- |
| `from` | Yes | Names from `[networks]`. Each range is `/8` or smaller for IPv4 and `/16` or smaller for IPv6, or it is private, such as `fc00::/7`. |
| `header` | Yes | `"x-forwarded-for"` or `"cf-connecting-ip"`: the one header with the address of the visitor |

**Without `trusted_proxies`, and for everybody who is not in it,** the visitor is whoever opened the connection. Whatever the request says about an address, a scheme or a port is removed.

**`x-forwarded-for`** is a list, and Pitu reads it from its end. The first address that is no trusted proxy is the visitor. What stands left of it can come from the visitor, so it does not count. Several of these headers are one list. An address may have a port. Something that is no address ends the search, and then the last address before it is the visitor. If all of them are trusted, it is the one furthest to the left. Pitu looks at 32 addresses at most.

**`cf-connecting-ip`** has to be there once, with one address and nothing else. Only Cloudflare writes it. Another proxy passes on what the visitor sent, so do not use it there.

**The proxy itself is the visitor** if it states nobody in that header. Pitu says so in [the log](#when-a-request-fails).

**The scheme** is the one in `X-Forwarded-Proto`, if a trusted proxy sends it once with `http` or `https`. The redirect to HTTPS follows it, and so does what the application gets. Without that header, it is the scheme of the connection to Pitu.

**The port** is the one in `Host`, if it names one. Else it is 80 or 443 if a trusted proxy stated the scheme, and the port of the connection to Pitu if not. So a proxy on an unusual port has to pass the port on in `Host`.

**The host** always comes from `Host`. No proxy can state another one. The rules for [names on a TLS connection](architecture.md#names-on-a-tls-connection) are about the connection from the proxy to Pitu.

The application gets the result in the [same headers as always](guides/sites.md#what-the-application-gets), once each. It never sees `CF-Connecting-IP`.

## Server

The `[server]` table holds what Pitu needs before it knows the site.

<!-- pitu: with-site -->
```toml
[server]
http = ["[::]:80"]
https = ["[::]:443"]
max_connections = 10000
max_connections_per_ip = 200
max_requests_per_ip = 1000
```

| Key | Default | Range | Meaning | When it is reached |
| --- | --- | --- | --- | --- |
| `http` | `["[::]:80"]` | 1 to 16 addresses | Where Pitu listens without TLS. `[::]` also accepts IPv4. | |
| `https` | `["[::]:443"]` | 1 to 16 addresses | Where Pitu listens with TLS | |
| `max_connections` | 10,000 | 1 to 1,000,000 | Client connections in total, and open requests in total. A request is open until its answer and its body are both over, and a WebSocket until it ends. | 503, and the connection closes. A connection above the cap on an `https` address closes without an answer. |
| `max_connections_per_ip` | 200 | 1 to 1,000,000 | Connections from one address. An address that any site trusts as a [proxy](#trusted-proxies) does not count. | As for `max_connections` |
| `max_requests_per_ip` | 1,000 | 1 to 1,000,000 | Open requests of one visitor, also behind a trusted proxy. Without a proxy, they are those of one address on all of its connections. | 429 with `Retry-After`. Over HTTP/1.1 the connection closes too. |
| `header_seconds` | 10 | 1 to 60 | Time to finish the TLS handshake, and then to send the request line and headers, each from the first byte. Over HTTP/1.1, if the next request starts early, its time begins when Pitu has handed the whole previous answer to the system. More bytes do not start it again. | The connection closes |
| `header_kib` | 32 | 8 to 256 | Size of the request line and headers together. There can be at most 100 headers. | 431 |
| `idle_seconds` | 60 | 1 to 600 | Time a connection stays open without a request | The connection closes |
| `application_client` | `"pitu-http"` | `"pitu-http"` or `"hyper"` | The code that sends requests to the applications. Temporary, see [below](#the-client-for-applications). | |
| `visitor_engine` | `"hyper"` | `"hyper"` or `"pitu-http"` | The code that reads the requests of visitors. Temporary, see [below](#the-engine-for-visitors). | |

**Addresses.** Each address and port can be there once, in one of the two lists. `0.0.0.0` receives the connections for every IPv4 address and `[::]` those for every address, so Pitu refuses another address with the same port beside them. `[::]:80` is enough for IPv4 and IPv6, unless `net.ipv6.bindv6only` is 1 on a Linux system. Then it receives IPv6 only, and Pitu still refuses `0.0.0.0:80` beside it. On such a system, use `0.0.0.0:80` and each IPv6 address of the server in place of `[::]:80`.

A site cannot have a port on which Pitu itself receives connections for `127.0.0.1`, or it would send each request back to itself:

```text
pitu.toml:3:8: Site 1: "example.com" cannot use port 80, because Pitu itself listens on [::]:80. Write the port of the application.
```

**Choosing a core.** Pitu gives a new connection to the core with the fewest open connections. Open requests break a tie. The limits above apply across all cores.

**One visitor.** With IPv6, a visitor is a whole `/64`, because one customer usually has at least that many addresses. A WebSocket and an event stream are open requests until they end. People in one office, or at a provider that shares its IPv4 addresses, count as one visitor. A higher number suits a server that they use a lot. A trusted proxy that does not say who the visitor is counts as one visitor too.

**Open files.** Every request can need two sockets, and a large upload to a PHP site a file too. At startup Pitu raises its own limit on open files as far as the system allows. It needs twice `max_connections`, or three times if a site has `php`, and 64 more, one for each of the `processes` of each PHP socket and one more for that socket, one for each address after the first two, and on a server with more than 8 CPU cores another 4 for each core above 8. If a site has `public`, it also needs two for each folder in `public` and `storage` of all sites, because a reload opens the new ones before it closes the old ones, and one for each CPU core, at least 8. With one site that has both folders, that is 12 more. If that does not fit, Pitu lowers the default and says so, but it refuses a number that you wrote in the file:

```text
pitu.toml: [server]: max_connections = 10000 needs 20064 open files, and the system allows 4096. Raise that limit (LimitNOFILE in systemd, ulimit -n in a shell) or set at most 2016 connections.
```

Once Pitu has looked for a file, a request that waits for its application or PHP-FPM keeps no folder of a site open. A lookup in progress does, and a download keeps only its own file open. If a reload finds no room for a folder, the site keeps the last one, and the log says so.

Only [`--check` with `--server`](#checking-the-server) checks this limit. The service can have a different `LimitNOFILE` from your shell.

**CPU cores.** Pitu uses every core that the system gives it, but at most one for each 64 files that it may open. All limits hold for the whole server. There is no key for this. To use fewer cores, set `CPUAffinity` or `CPUQuota` in systemd. [How cores share the work](architecture.md#cores) is in the architecture notes.

### A server with 1 GB

With 1,000 answers of 100 KB open at once, Linux can run short of memory for TCP. It then shrinks the buffers and drops data, so visitors wait for TCP to send it again.

Run [`pitu --check pitu.toml --server`](#checking-the-server). If the second number in `/proc/sys/net/ipv4/tcp_mem` times the page size is below 64 MiB, Pitu suggests doubling all three numbers (`tcp_mem` in JSON). It changes nothing. Save the original numbers first. For example, with `10287 13719 20574` and 4 KiB pages, run

```sh
sudo sysctl -w net.ipv4.tcp_mem="20574 27438 41148"
```

With these limits the kernel may use up to about 160 MiB for TCP under that load. To keep the change after a restart, put `net.ipv4.tcp_mem = 20574 27438 41148` in `/etc/sysctl.d/99-pitu.conf`. If another file in `/etc/sysctl.d` sets it already, change that line instead. After a restart, `sysctl net.ipv4.tcp_mem` shows the numbers in use. In a container, do all of this on the host. To go back, remove that line and run the command again with the three original numbers.

### The client for applications

Pitu sends the requests to your applications with its [own code](rfcs/0003-pitu-http.md), `"pitu-http"`. `application_client` is **temporary**: it is the way back to the library hyper, which did this before. If something goes wrong with an application, write `application_client = "hyper"` in the `[server]` table and reload. WebSockets do not work with it. Then please [tell us](https://github.com/sokmo-io/pitu/issues). hyper stays for two releases, and the setting goes away with it. [Measured](research/engine-prototypes.md#the-second-deciding-run), `"pitu-http"` answers more requests or as many, and needs less memory. It became the default under the [original plan](rfcs/0003-pitu-http.md#result-for-part-1). The later p99 rule leaves four cases undecided.

Your sites should work the same with both. These are the differences on purpose:

| | `"hyper"` | `"pitu-http"` |
| --- | --- | --- |
| WebSockets | No: the application gets a normal request | Work, and close after `stream_idle_seconds` without a byte |
| Unused connections to applications | `max_connections` for all cores together | An equal share of `max_connections` for each core, at least 4 |
| Unused connections to a port that their site does not have any more | Close within 35 seconds | Close within 5 seconds after a reload |

With both, a connection to an application serves one site only.

With the default client, each core checks unused connections every five seconds. It looks up the site’s `id` and port in the index Pitu builds when it loads the configuration. At this check, while the server has more connections to applications than it may keep, each core closes its oldest unused ones, one at a time.

When an application restarts, all its unused connections close at once. With `application_client = "pitu-http"`, Pitu looks at four of them and then opens a new one, so that the first request does not have to clear them all. The rest go by themselves within a minute.

With both, the connection to the application closes after an answer to `HEAD`, unless that says `Content-Length: 0`, and after a 204 or 304 that announces a body. Some applications send a body there by mistake, and it must not become the answer to the next request.

When Pitu stops, an open WebSocket closes only at the end of the time that open requests get.

### The engine for visitors

`visitor_engine` is **temporary and for tests**. `"pitu-http"` reads the requests of visitors and writes the answers with Pitu's own code in place of hyper, over [HTTP/1.1](rfcs/0007-http1-for-visitors.md) with and without TLS and over [HTTP/2](rfcs/0005-http2-for-visitors.md). Do not use it on a server that matters: this code faces the internet, it is new, and nobody outside the project has reviewed it yet. [Measured](rfcs/0003-pitu-http.md#result-for-part-2) over HTTPS with HTTP/1.1, it needs 40% less memory with 1,000 busy connections. Most answers are about as fast as with hyper, and uploads with many connections are faster. HTTP/2 was measured on a server [with uploads](../bench/results/2026-12-26-fewer-writes) so far.

To go back, remove the line or write `"hyper"`, and reload. An open connection keeps the engine that it started with.

The two settings do not depend on each other. WebSockets work with both engines for visitors, but not with `application_client = "hyper"`.

With `visitor_engine = "hyper"`, each busy core can keep two empty buffers for HTTP/2 answers. One holds up to 16 KiB and the other up to 64 KiB for visitors who keep up. The core frees both when it has no more work. A quiet connection keeps neither.

Both engines use the same settings for limits. They differ in these cases over HTTP/1.1.

| | `"hyper"` | `"pitu-http"` |
| --- | --- | --- |
| A request with both `Content-Length` and `Transfer-Encoding` | Read as chunks, and the connection closes after the answer | 400 |
| Lines that end in a line feed alone, a `#` in the address, or more than one empty line before a request | Accepted | 400 |
| A visitor who leaves while Pitu waits for an application that restarts | Noticed at once, or after the wait if a part of the body is missing | Noticed at once, unless more than 4 KiB of the body wait to be read |
| A visitor who stops sending in the middle of a body and still listens | 400 | The connection closes without an answer |
| The first line of an answer to a visitor with HTTP/1.0 | `HTTP/1.0 200 OK` | `HTTP/1.1 200 OK`, which the standard allows |
| The `Connection` header for HTTP/1.0 | Can be missing, or say `keep-alive` on a connection that closes | Always there, and says what happens |
| A status without a usual reason, such as 599, from PHP that gives no reason | `599 <none>` | `599` and no reason |
| `Content-Length` above 9,223,372,036,854,775,807 | 413, or 431 when it is above 18,446,744,073,709,551,613 | 400 |
| `Transfer-Encoding: chunked, chunked` | 501 | 400 |
| `Expect: 100-continue` in a list, or before another `Expect` line | Pitu sends no `100 Continue` | Pitu sends it |
| The length on a 304 of an application | Left out | Kept |
| A reload lowers `header_kib` on a quiet connection. The next request fits only the old limit | Accepted until Pitu takes the socket back [after 250 ms of silence](architecture.md#memory-of-a-quiet-connection). After that, 431 | 431 from the next request |
| The same reload while an answer is on its way. The next request follows without a pause | The answer finishes and the next request is accepted | The answer finishes and the next request gets 431 |
| Pitu gives the engine an answer it cannot write, such as one with an invalid `Content-Length` | The connection closes without an answer | Pitu sends 502 with no body and closes the connection |

The last row concerns a mistake in Pitu. Pitu normally checks the application's answer before it reaches either engine.

[RFC 0007](rfcs/0007-http1-for-visitors.md#what-a-request-may-look-like) has the answer to every other malformed request. And over HTTP/2:

| | `"hyper"` | `"pitu-http"` |
| --- | --- | --- |
| The `priority` of a request, which browsers send | Ignored: open answers take turns | [Followed](rfcs/0005-http2-for-visitors.md#priorities) with [these limits](research/rfc9218.md) |
| A malformed name or value of a header | The connection closes, with all its requests | Only that request ends |
| A space at the start or end of a value | Accepted | That request ends |
| An address that is not a path, such as `GET *` | 400 | That request ends |
| A `#` in the address | Dropped with what follows it | That request ends |
| The same `Content-Length` twice | 400 | Accepted, and sent on once |
| `Content-Length` above 9,223,372,036,854,775,807 | 413, or that request ends when it has more than 19 digits | That request ends |
| A method with more than 32 characters | Sent to the application | 501 |
| `Expect: 100-continue` | Pitu sends no `100 Continue` | Pitu sends it |
| Headers that are larger than `header_kib` | 431 without a text or a date | 431 with both |
| Headers several times larger than `header_kib` | The connection can close | The connection closes when they arrive with more than twice that size |
| Headers, or another frame that is no part of a body, that stay incomplete for `header_seconds` while other requests are open | No limit until those end | The connection closes, with all its requests, because nothing else can arrive on it |
| A scheme other than `http` or `https` in a request that names its host only in `Host` | Accepted as if it were `https`, because the h2 library does not pass the scheme on | That request ends |
| Many frames that do nothing, such as `PING` | Accepted | The connection closes after [1,000 of them](rfcs/0005-http2-for-visitors.md#limits), with 10 more for each second |

A request that is refused before Pitu knows its site counts in `pitu_refused_without_site_total`. What hyper refuses by itself, such as two different lengths, is missing there, and its answer has no text. `"pitu-http"` counts each request that breaks a rule. A request above its [limits for one connection](architecture.md#limits-over-http2) counts in `pitu_http2_stream_limit_total` or `pitu_http2_header_limit_total`. Neither counts a connection that ends because its bytes make no sense as HTTP/2.

With `visitor_engine = "pitu-http"`, an HTTP/2 answer without a length can end even when the visitor allows no more bytes. Only body bytes wait for a [window](rfcs/0005-http2-for-visitors.md#flow-control).

WebSockets work over HTTP/1.1 with both engines, and over HTTP/2 with neither. Browsers open an HTTP/1.1 connection for them.

## HTTPS

A site gets its certificate in one of two ways:

- **By itself**, from Let's Encrypt or another issuer. Add an [`[acme]`](#automatic-certificates) table.
- **From your own files**, as below. Your files always win, and Pitu then asks for no certificate for that site.

Pitu reads your files from `/var/lib/pitu/certs`. There is no key for this in the file. `--certificates <folder>` names another folder.

| File | Content | Mode |
| --- | --- | --- |
| `<id>.crt` | The certificate of the site and then its chain, in PEM form | Any |
| `<id>.key` | The private key, in PEM form and without a password | `0600` or `0400` |

`<id>` is the `id` of the site, so it is the `host` if you did not set one: `example.com.crt` or `shop.crt`. Both files must be readable by the user that runs Pitu. Pitu refuses a key that any other user can read, write or run.

One certificate should cover `host`, `aliases` and `redirect_from`. A name that it does not cover has no HTTPS, and the other names work. If you replace a certificate with one for fewer names, Pitu keeps the earlier one for the other names until it ends, and tells you so at each reload. That only holds while Pitu runs, because it writes nothing into your folder: after a restart, only your files count.

When less than a third of your certificate's lifetime remains, `--check` and each HTTPS start or reload warn you. For a six-day certificate, that means less than two days left. The warning names the site, the file and the end time in UTC. It says if the certificate has already expired. Replace the files and reload Pitu. The warning leaves the exit code unchanged and never stops a start or reload.

A problem with one site never stops the others. Pitu says what is wrong without quoting lines from a file:

```text
Site shop has no HTTPS: /var/lib/pitu/certs/shop.key: other users can use this key (mode 0644). Set the mode to 0600, and replace the key if someone else may have read it
```

**From HTTP to HTTPS.** As soon as a name has a certificate, plain HTTP for it answers 308 to the same address with `https`. A name in `redirect_from` leads straight to the `https` address of `host` when that one has a certificate. A name without one still works over plain HTTP. So a new site works before its first certificate, and an expired certificate does not switch the site back to plain HTTP. The redirect goes to port 443 if Pitu listens on it, or else to the port of the first address in `https`. Behind a trusted proxy it names no port. After a reload, the order in the new file counts.

If something in front of Pitu ends TLS and asks Pitu over plain HTTP, this redirect goes around in circles. Make it a [trusted proxy](#trusted-proxies) that sends `X-Forwarded-Proto`. If the internet lies between both, let it use HTTPS to Pitu too.

**What a client gets.** TLS 1.3 if it can, or else 1.2, and HTTP/2 if it can, or else HTTP/1.1. A client that asks for a name without a certificate, or for no name, gets a TLS error and never the certificate of another site.

**One connection, several names.** A client may use one connection for more than one name. Pitu allows the names of one site that its certificate covers. Any other name gets 421, which tells a browser to try again on a new connection. [The rule](architecture.md#names-on-a-tls-connection) has the details.

**HTTP/2 limits.** One connection can have 100 open requests, and Pitu holds at most 64 KiB of each request body. All limits of a site and of the server count for each request, as over HTTP/1.1. These two numbers are not settings.

## Automatic certificates

<!-- pitu: with-site -->
```toml
[acme]
email = "admin@example.com"
```

With this table Pitu gets a certificate for every site and renews it. **By adding it you accept the terms of the issuer.** Without it, Pitu contacts nobody. An empty table is enough.

| Key | Default | Meaning |
| --- | --- | --- |
| `email` | None | Where the issuer may write to you about the account |
| `directory` | `https://acme-v02.api.letsencrypt.org/directory` | The address of the issuer. It must start with `https://`. If it is a public address, all others that the issuer names must be public too. |
| `profile` | None | The kind of certificate, if the issuer offers more than one. `shortlived` at Let's Encrypt is valid for about six days. |
| `storage` | `/var/lib/pitu/acme` | Folder for the account, the certificates and the state of each site. An absolute path. |
| `directory_ca` | None | For a test server only: a PEM file with the authority that signed the certificate of the `directory`. The authorities of the system do not count then. An absolute path. |

To try it, use `https://acme-staging-v02.api.letsencrypt.org/directory`. Its limits are much higher, but browsers do not trust its certificates.

**What it needs.** The issuer checks each name with a request to port 80 (HTTP-01). So every name must lead to this server, and port 80 must be open. Pitu must serve both HTTP and HTTPS. `host`, `aliases` and `redirect_from` share one certificate. A name without a dot, such as `localhost`, is left out.

**An issuer of your own.** `directory` can also lead to an address inside your network. Such an issuer can name other addresses there. One at a public address cannot: then Pitu connects to no address of this server or of a private network, and the line about the failure says so. If your own issuer has its directory at a public address and the rest inside your network, set `directory` to an address inside too.

**When Pitu renews.**

- In the window that the issuer suggests ([RFC 9773](https://www.rfc-editor.org/rfc/rfc9773)), but never with less than a sixth of the lifetime left.
- Without a suggestion, with a third of the lifetime left, or a little earlier so that sites do not renew together. For six days that is two days before the end, and for 90 days it is 30.

**When something fails.** Pitu tries again after 10 minutes, then waits twice as long each time, up to 6 hours, plus a random part of up to a quarter. If the clock goes back to before the last attempt, the wait from then on is at most the pause Pitu chose, even after a restart. If the issuer names a time, Pitu still waits for that. The old certificate stays in use. A reload tries failed sites again at once, if the last attempt is at least 15 minutes old and the issuer named no later time.

Pitu saves an open order so it can continue after a restart, without the names that the issuer had refused by then. If Pitu cannot save the state of the site, it tries to save it again about once a minute. A restart before that succeeds can cost another order.

If the issuer refuses only some names, the others get a certificate. Pitu asks for the missing ones again after a day, or with the renewal if that comes first. If a missing name still has an earlier certificate that ends within three days, Pitu asks more than once a day: after a quarter of the time that is left, plus a random part of up to a quarter of that, but at most once an hour. If the issuer names a time for a refused name, Pitu still orders the others in the same attempt. The next attempt for any name of the site waits until then, and if the issuer named several times, until the last of them.

**How you learn of it.** Pitu writes one line for each new certificate and each failure:

```text
Site shop: the certificate was not renewed (3 failures in a row): shop.example.com: 203.0.113.7: Connection refused. It expires in 46 hours. Next attempt in 44 minutes. Please check this site.
```

`status.json` in the `storage` folder has the same for programs. Pitu replaces the whole file at each change, so a reader never sees half of one. If that fails, Pitu says so and still gets certificates. All times are seconds since 1970.

```json
{
  "version": 1,
  "updated_at": 1797931800,
  "sites": [
    {
      "id": "shop",
      "state": "failing",
      "names": ["shop.example.com"],
      "missing": [],
      "expires_at": 1798097400,
      "renew_at": 1797924600,
      "failures": 3,
      "error": "shop.example.com: 203.0.113.7: Connection refused",
      "next_attempt_at": 1797934440
    }
  ]
}
```

| `state` | Meaning |
| --- | --- |
| `waiting` | A name has no certificate yet, and nothing failed |
| `valid` | Every name has a certificate |
| `retrying` | Something failed. There is time, and Pitu tries again. |
| `failing` | Please look at it: three failures in a row, a failure with less than a quarter of the lifetime left (at most 21 days), a failure while a name of a site with a certificate has none, or an expired certificate |

A site with your own files is not in this list. If an issuer refuses a name at a renewal, the name keeps the earlier certificate until that ends, also after a restart. The name is then still in `names`, `error` has the reason, and `expires_at` is the end of the certificate that ends first. If Pitu cannot save the earlier certificate, the log says so, and the name has no HTTPS after a restart.

**The storage folder.** Pitu creates it for its own user alone, and only that user can read the files in it. A folder that was there before keeps its mode, so others may see the names at its top level. Pitu refuses a folder that others can write to. Keep it when you move or update the server: without it Pitu must order every certificate again, and Let's Encrypt allows only five a week for the same names. Two running Pitu processes must not share a folder. When you change `storage` and reload, Pitu does the same as after a restart with the new folder: it uses the certificates that are there and orders those that are missing or cannot be used. Until a new one arrives, the site keeps the one in use. Copy the files first, with their owner and mode, and nothing is ordered. Keep the earlier folder until then: if the issuer refuses a name, Pitu copies the certificate that still serves it. Certificates that a site still needs for refused names are in `earlier`. If Pitu cannot use that folder, it says so and gets certificates all the same. The files of a site that you remove stay.

**Not possible yet:** port 443 for the check ([#14](https://github.com/sokmo-io/pitu/issues/14)), wildcard names ([#31](https://github.com/sokmo-io/pitu/issues/31)), and issuers that need an external account binding.

## Listing certificates

```sh
pitu certs pitu.toml
pitu certs pitu.toml --certificates /srv/certs
```

Run this as the user that runs Pitu, with the same configuration and certificate folder. It works while Pitu is running or stopped. It reads only local files, opens no port and asks no issuer. It skips listener checks so you can use the same file as with `--listen`.

Each row shows the site id and host, the source (`own file` or `ordered`), the end in UTC, the state and the last error. The end comes from the files on disk. When several certificates serve a site, the earliest end counts. When an earlier certificate takes over, the row shows its state and the last column reports the problem with the current file. A running server can still have a different certificate in memory.

For your own files, `expires soon` means less than a third of the lifetime remains. For ordered certificates, Pitu uses the renewal state and error from [`status.json`](#automatic-certificates) only if the site id and names still match. An unreadable file is reported on the affected rows. A dash means there is no date or error to show. Pitu shows up to 300 characters of the saved error on one line.

The command exits with 0 if it could list the sites, even if a certificate needs attention.

## Checking a file

```sh
pitu --check pitu.toml
```

With the [service](guides/server.md), run `sudo -u pitu pitu --check /etc/pitu/pitu.toml` so the check can read the same certificates as the server.

The file can also be a pipe such as `/dev/stdin`, but only for the check. A server reads the file again with each reload, so it needs a plain file. In both cases it has at most 16 MiB.

If you set `max_connections_per_ip` or `max_requests_per_ip` above [`max_connections`](#server) (10,000 by default), the check points to that value. Pitu refuses new connections or answers 503 for new requests before one visitor can reach the higher limit. This advice leaves the exit code unchanged.

When a [blocked prefix](#blocking-paths) or the [sensitive path list](#sensitive-paths) covers a path, the check points to each unused `port`, `limits`, `rate` or `access` key. For example, blocking the prefix `/private` leaves a body limit on `/private/reports` unused. Remove the rule or choose another path. The exit code stays 0.

For a prefix, the block must also cover all its children. An exact block on `/private` leaves `/private/reports` open. Likewise, the sensitive path list covers `/composer.json` but leaves `/composer.json/info` open. A block on `/private` gives no advice for a rule on `/index.php/private`, because `/index.php/index.php/private` matches that rule and gets past the block.

The check points to the line and column of `public = true` when an [access exception](#access-rules) cannot work. This advice leaves the exit code unchanged.

- If a block covers the path or another reading of it, Pitu answers 404. For example, a block on the prefix `/private` also covers `/private/up`. Choose a path outside the block.
- If the path is a [sensitive path](#sensitive-paths), Pitu answers 404 too. Choose another path.
- If the path has another reading, access rules for either reading still apply. For example, Pitu also reads `/index.php/up` as `/up`. Use `/up` for both the exception and the request.
- A browser sends `/a%20b` for `/a b` and `/caf%C3%A9` for `/café`. `public = true` compares the path as it was sent, before Pitu reads `%20` as a space, so it has no effect there. A path rule cannot contain `%`. Choose a short path such as `/up` for both the rule and the request. The check stays silent about `{`, `}`, `"` and `^`: browsers escape them, but curl can send them as they are.

If `[acme]` names the Let's Encrypt test issuer, Pitu points to the `directory` line and suggests removing it before going live. Browsers do not trust those certificates. The message starts with the file, line and column and says `advice` on standard error. The file is valid and the exit code stays 0.

With `[acme]`, the plain file check points out names that cannot get a public certificate. It gives this advice before looking at your certificate files, so it can include sites that use your own certificates. The advice does not change the exit code. For automatic certificates, use public names you control.

- Pitu skips names without a dot when ordering certificates. Its certificate verifier also rejects names with an all-numeric last label.
- The check recognises the [special-use names](https://www.iana.org/assignments/special-use-domain-names/) `.alt`, `.test`, `.local`, `.example`, `.invalid`, `.localhost`, `home.arpa`, `example.com`, `example.net` and `example.org`, including their subdomains. It also recognises [`.internal` for private use](https://www.icann.org/en/board-activities-and-meetings/materials/approved-resolutions-special-meeting-of-the-icann-board-29-07-2024-en). The [rules for public issuers](https://cabforum.org/working-groups/server/baseline-requirements/requirements/) leave out the names of addresses, `in-addr.arpa` and `ip6.arpa`, and labels such as `ab--cd`, with two hyphens in the third and fourth place. Only `xn--` may have them. For example, `test.example.com` is reserved for documentation. The letters `test` in `mytest.com` are fine.

The check cannot tell whether you control a domain or whether a particular issuer will accept it.

Pitu reports the first problem with its line and column:

```text
pitu.toml:6:8: Site 2: the name "example.com" is already in use by site 1.
```

Pitu refuses an unknown key. If one spelling is clearly closest, the message suggests it. If the key belongs elsewhere, the message names the line to put it directly below. Otherwise it lists the keys you can use here.

```text
pitu.toml:2:1: `hots` is no setting. Did you mean `host`?
pitu.toml:4:1: `hsts_seconds` is no setting here. It belongs directly below `[sites.response]`.
```

Put a site's own keys directly below `[[sites]]`, before the next line that starts with `[`. A key after `[sites.php]` belongs to PHP.

Correct the file and run the check again. The check, plan, startup and reload all give the same correction. Pitu shortens long key names, escapes special characters and leaves out the value.

If you write `max_connections = "500"` under `[server]`, the quotes make `500` text. The check tells you how to write the number.

```text
pitu.toml:2:19: [server]: write max_connections as a whole number from 1 to 1000000, without quotes.
```

A number outside its range is an error too, and the message names the range:

```text
pitu.toml:5:12: Site 1: body_mib must be from 1 to 10240.
```

The check also looks at the [certificates](#https). It prints every problem with them as an error message, but the exit code stays 0, because the file is valid and the other sites work. A certificate that has expired, or is not valid yet, is one of them. So is a file for `directory_ca` that is missing or holds no certificate. Without `--server`, the check uses no network. It also checks the site folders and the path to each PHP socket. With `[acme]`, a site that has no certificate yet is not a problem.

If a [maintenance page](#maintenance-mode) cannot be loaded on this computer, `--check` names the site and points to the `page` setting. A valid configuration still gives exit code 0. With `--server`, the same problem gives exit code 1.

## Checking the server

Before the first start, run the check on the server as the service user.

```sh
pitu --check pitu.toml --server
```

The line `configuration is valid` only confirms that the file passed validation. Check the exit code before starting Pitu.

| Exit code | Meaning |
| --- | --- |
| 0 | The file is valid and no check reported an error. Read the advice, especially if Pitu is already running or you checked as another user. |
| 1 | Pitu could not read or validate the file, or a server check failed or timed out. A valid file can still name a port, application or folder the service cannot use. Follow the message on standard error and run the check again. |
| 2 | The command arguments were invalid. Use the form above and give `--server` only once. |

For a setting in the file, the message points to its line and column. For a default, look at `[server]` or the start of the file.

- Pitu binds and releases each HTTP and HTTPS address without listening. On Linux, if `/proc` shows the same executable listening there, check that it is the service for this file. Another instance would prevent startup. A busy port held by another program or an unknown listener is an error. Usually a shell user cannot open ports below 1024, so run the check once with `sudo` to see whether another program has port 80 or 443. The service gets this right from its unit.
- Pitu raises its open file limit as it would at startup. The numbers apply to this shell. Compare the required limit with the service’s `LimitNOFILE`. An explicit `max_connections` that does not fit is an error. A lower default is advice.
- On Linux, Pitu reads how much memory all TCP connections may use together and suggests more on a [server with about 1 GB](#a-server-with-1-gb).
- Pitu opens `public` and `storage` as it would when serving files. On Linux it needs permission to search the folders, even when it cannot list them. If `public/storage` is a link and the site has no `storage`, Pitu advises setting it.
- Access and ownership checks use the effective user ID (UID) of the command. If the result depends on that user, Pitu gives advice. Run the check as the service user before changing owners, because only then does it look behind such a problem. A missing folder or a socket path writable by other users remains an error.
- Pitu connects over loopback once per application port, including ports set by path rules. It also connects once to each PHP-FPM socket that passed the path checks. It disconnects without sending data or waiting for a reply. A connection alone cannot tell whether the application works.

Up to 16 connections run at once and share two seconds. The report lists applications in file order and identifies those the check had no time to try. The server checks have ten seconds in total, including reading the configuration from a pipe. They write no files, leave the temporary upload folder alone and never contact a certificate issuer.

### DNS for automatic certificates

With `[acme]`, the server check skips public certificate name advice and DNS lookups for sites with [your own certificates](#https). Either the certificate or the key file is enough. Pitu still reports problems with those files.

For sites that use automatic certificates, Pitu checks the `host` and the names in `aliases` and `redirect_from`. It points out names unsuitable for public certificates and asks the system resolver for IPv4 (A) and IPv6 (AAAA) addresses only for the remaining names. Up to four lookups run at once. All names share six seconds within the server check’s ten seconds. Most checks need much less, but Linux asks again only after five seconds when an answer is lost.

- If the resolver finds no A or AAAA record, check the spelling and publish an address for the name. The issuer needs an address to reach port 80.
- A public issuer cannot reach loopback, unspecified, link-local or private addresses. Correct any public DNS records that point there.
- Pitu tries to bind other addresses on a temporary port and releases it without listening. If some addresses are on this server, check the ones Pitu lists as absent. Remove any old records. On a server without IPv6, an IPv6 address counts as absent.
- If all addresses are elsewhere, NAT or a CDN may forward the traffic. Check that requests to port 80 reach Pitu.
- The result is unknown if the lookup fails, takes too long, returns more than 64 addresses or leaves Pitu unable to tell whether an address is local. Check the server’s resolver and try again.

The text report lists missing records first among DNS findings, one line per name. Names with the same addresses and the same advice share a line. Names that ran out of time share another. For each group, Pitu shows the count and up to five names in file order.

DNS advice alone leaves the exit code at 0. The issuer may see different records. The check sends no HTTP request and cannot confirm that port 80 is reachable from outside.

### The server check as JSON

```sh
pitu --check pitu.toml --server --json
```

The panel gets one object on standard output, even if the file is missing or invalid. For example, a reserved name on line 6 and a missing public folder on line 7 give

```json
{
  "version": 1,
  "ok": false,
  "diagnostics": [
    {"kind": "acme_name", "result": "advice", "line": 6, "column": 8},
    {"kind": "public", "result": "error", "line": 7, "column": 10}
  ]
}
```

`version` is the format number. `ok` is true for exit code 0 and false for 1. Advice alone leaves it true. An argument error, including `--json` without `--server` on a file check, gives exit code 2 and only a message on standard error.

`diagnostics` follows file order. It is empty when the check has nothing to report. Each name with DNS advice has its own entry and location, even when the text groups several names. Each `result` is `advice` or `error`. The line and column count from 1 and are both `null` when unknown. For an unknown configuration key, `message` gives the same text as the file check. Other diagnostics omit `message`, and so does an unknown key with characters other than letters, digits, `_` and `-`, because it can be a path or an address. The report leaves out file paths and values. Run the same command without `--json` for the details and next steps.

| `kind` | What Pitu checked |
| --- | --- |
| `configuration` | Reading and validating the file |
| `test_issuer`, `acme_name` | The test issuer or a name for a public certificate |
| `visitor_limit` | A limit for one visitor is above `max_connections` |
| `path_blocked` | A blocked prefix or the sensitive path list covers a path with `port`, `limits`, `rate` or `access` |
| `public_blocked` | A block or the list of sensitive paths covers a path with `public = true` |
| `public_readings` | A path with `public = true` has another reading |
| `public_spelling` | A browser sends a path with `public = true` in another spelling, so the exception has no effect |
| `dns_missing` | The resolver found no A or AAAA record |
| `dns_address` | An address is absent from this server or unreachable by a public issuer |
| `dns_unknown` | The lookup or local address check was inconclusive or ran out of time |
| `certificate` | Certificates on disk and the issuer’s CA file |
| `listener`, `open_files` | A listening address or the open file limit |
| `tcp_mem` | The memory that Linux gives to all TCP connections, see [A server with 1 GB](#a-server-with-1-gb) |
| `public`, `storage`, `storage_link` | A site folder or the link at `public/storage` |
| `php_socket` | The path and ownership of a PHP-FPM socket |
| `application`, `php_fpm` | A connection to an application or PHP-FPM |
| `timeout`, `server` | The whole check ran out of time or could not finish |

## Previewing a reload

```sh
pitu plan current.toml next.toml
```

Give the file in use first and the proposed file second. Pitu lists the changes to sites, names, redirects, ports, limits and certificate settings. It matches sites by `id`, which defaults to the host in lower case. If you move `www.example.com` from `aliases` to `redirect_from` on the same site, for example, you might see

```text
www.example.com now redirects to example.com (site shop). In the current file it serves site shop.
Site shop changed.
```

The plan shows when `maintenance` changes from `false` to `true` or back. While it stays on, the plan reports changes to the wait and the page path. It does not read the page or print the path.

The plan shows changes to `response.hsts_seconds` in seconds and both `sensitive_paths` and `response.compress` as `true` or `false`. It names `response.immutable` without showing its prefixes. The order of these prefixes, path rules, addresses within a network and names in `trusted_proxies.from` does not matter. A change to the rules, including a path port or limit, shows up as `paths changed.` without the paths themselves. Pitu compares file and folder names as written, including a final slash.

If a change needs a restart, the first line gives the reason a reload would refuse the whole file. Pitu checks application ports against the current listening addresses before checking for changes to those addresses. A successful comparison exits with code 0 even then. If nothing changes, Pitu says `No changes.` An invalid file gets the same error as with `--check` and exit code 1.

The plan shows changes to `rate.requests`, `rate.per_seconds` and `rate.burst` as numbers. It reports a change to a path rate as `paths.rate` without naming the path. URL questions have no request history and spend no allowance.

Check `access`, `paths.access` and `paths.public` before reloading. The plan names additions, removals and changes without printing client addresses, list names or paths. A change to a named network also marks the rules that use it. Reordering an address list changes nothing. Review the file to see who gains or loses access.

The plan reads only the two plain files. It shows the names of changed settings under `[acme]` and of changed paths and proxy settings, keeping their values private. An error can name a key that Pitu does not know. It uses the listening addresses in the files and cannot see command line overrides, the system's open file limit or the contents of folders and certificates. Run `pitu --check next.toml` as the service user before reloading.

### The plan as JSON

```sh
pitu plan current.toml next.toml --json
```

Pitu writes one object to standard output. For the same change from an alias to a redirect, with the application still on port 8001, the panel gets

```json
{
  "version": 1,
  "reloadable": true,
  "restart_required": false,
  "refused": false,
  "restart_reason": null,
  "refusal_reason": null,
  "current_error": null,
  "changes": [
    {
      "kind": "name",
      "name": "www.example.com",
      "before": {"site": "shop", "redirect": null},
      "after": {"site": "shop", "redirect": "example.com"}
    },
    {
      "kind": "site",
      "site": "shop",
      "before": 8001,
      "after": 8001,
      "settings": []
    }
  ]
}
```

`version` is the format number. Use the flags to decide what to offer and the reasons for display. A reason is a string or `null` when there is none.

- `reloadable` is true when the two files pass the reload checks, including when `changes` is empty.
- `restart_required` means the listening addresses changed. `restart_reason` says which check failed.
- `refused` means the proposed file could not be read, was invalid or sends an application to a port Pitu has open. `refusal_reason` says why. A port conflict and a change of listening addresses can set both `refused` and `restart_required`.
- If the current file cannot be read or is invalid, `current_error` gives the reason. Pitu stops before checking the proposed file. All three flags are false.

The exit codes stay the same. A completed comparison exits with 0, even if a reload would fail. A file error exits with 1 and an empty list of changes. The object gives the line and column when known. For an unknown key it includes the same message as the file check, unless the key has characters other than letters, digits, `_` and `-`. File errors omit paths and values. Invalid arguments exit with 2 and print only a usage message on standard error.

Each entry in `changes` has a `kind`, a value `before` and a value `after`. A missing side is `null`. Entries follow the text plan in order.

| `kind` | What the values mean |
| --- | --- |
| `address` | A listening address with its port, as a string. `scheme` is `http` or `https`. |
| `server` | `field` names a server setting or `redirect_port` for HTTPS. Values are numbers, except for the two engine choices (`hyper` or `pitu-http`) and the default for `max_connections` (`{"default_max": 10000}`). |
| `acme` | For `field` equal to `enabled`, whether automatic certificates are on. For `directory`, `directory_ca`, `email`, `profile` or `storage`, whether the setting has a value after defaults apply. |
| `networks` | Whether any address lists exist. |
| `name` | `name` is the lower-case name. Each destination gives the site id in `site` and the redirect host in `redirect`, or `null` for a name that serves the site. |
| `site` | `site` is the id. Values are the application port or `"php-fpm"`. The `settings` array lists the other changes. A change to names alone leaves it empty. |

Each site setting has `field`, `before` and `after`. The primary name (`host`) is a string. Site limits, rate values, `maintenance.retry_after_seconds`, `php.processes` and `response.hsts_seconds` are numbers. `maintenance`, `sensitive_paths` and `response.compress` are booleans. For an added or removed site, the plan shows `sensitive_paths` only when it is `false` and omits limits and response settings that match the defaults. For `maintenance.page`, `php.socket`, `public`, `storage`, `paths`, `access`, `paths.access`, `paths.public`, `paths.rate`, `response.immutable` and `trusted_proxies`, only the presence of a value is shown. An empty list of prefixes counts as absent. As with certificate settings and networks, two `true` values mean the private value changed.

### Checking expected routes

To check individual URLs, give the proposed configuration and a separate file of questions. You can try the [example questions](../examples/questions.toml) with the [example configuration](../examples/pitu.toml).

```sh
pitu plan next.toml --questions questions.toml
pitu plan next.toml --questions questions.toml --json
```

Write one `[[question]]` per URL in the questions file.

```text
[[question]]
url = "https://shop.example.com/checkout"
site = "shop"

[[question]]
url = "https://www.example.com/about"
redirect = "https://example.com/about"

[[question]]
url = "https://shop.example.com/%2eenv"
refused = true

[[question]]
url = "http://unknown.example.com/"
refused = true
```

Give an HTTP or HTTPS URL with a name, an optional port and a path starting with `/`. Use `/` for the home page. Leave out user information and fragments. The path and query may contain UTF-8 and together can be at most 65,534 bytes. Pitu prints the URLs, including any query, so keep secrets out of them.

Give exactly one expected answer per question.

- `site` is the site's `id`, which defaults to its main host in lower case. A file served by that site counts too. A path with its own port keeps the same site ID. Questions check the site, redirect or refusal and do not report the application port or limits.
- `redirect` is the exact URL Pitu should send in `Location`, including the path and any query.
- `refused = true` means Pitu should refuse the request, for example because no site has that name, the site is in maintenance mode, the site blocks the path, the [sensitive path list](#sensitive-paths) applies or the spelling gets a 400.

Each question assumes a direct visitor from `192.0.2.1` on the port of the URL. Use `refused = true` when an [access rule](#access-rules) excludes that address. Pitu checks a direct GET against the proposed file's `header_kib` limit. It counts bytes as HTTP/1.1 does, including the request line, the `Host` header and the final blank line. HTTP/2 counts fields differently.

For HTTPS, Pitu assumes a certificate is available for the name and refuses names a certificate cannot cover. For HTTP it assumes no certificate is available to trigger an automatic [redirect to HTTPS](#https). The plan opens no listeners, checks no certificates or pending challenges and asks no application for a response. With `header_kib` at 64 or more, the plan does not say that Pitu refuses a URL of almost 64 KiB for a [PHP](#php) site.

Pitu prints every answer in order. If one differs, the line also shows what you expected, for example `https://shop.example.com/checkout -> site shop (expected site store)`. The command exits with 0 if all answers match and 1 if any differ. A bad file also gives 1. Pitu identifies a bad entry by number, starting at 1, and prints no partial list.

With `--json`, the object has `version` 1, a `questions` array and an `error` that is `null` on a completed check. Each entry has `url`, `expected`, `actual` and a boolean `matches`. An answer is `{"site":"shop"}`, `{"redirect":"https://example.com/"}` or `"refused"`. A file error gives an empty array and a message in `error`.

## Reloading

Send `SIGHUP` to load the file again. Pitu checks the whole file first, then changes all sites in one step.

At startup and after a successful reload, the log gives the time in UTC and the number of sites. Each `[[sites]]` table counts once, however many names it has.

With the [example service](guides/server.md#4-add-the-service), `systemctl status pitu` shows the same for the last start or reload. Even if `systemctl reload` succeeds, Pitu can refuse the file. The status then shows when, and the line and column if the error has them. Pitu tells systemd this through the socket in `NOTIFY_SOCKET`, and tells nobody without it.

Pitu checks the file about once a minute. If it sees the same edit a minute later, it logs the edit time in UTC and the command to reload. Saving the same text again or changing permissions does not restart the wait or repeat the warning. Check the file before running the command. Pitu never reloads it on its own.

Restoring the original text or reloading successfully before the second check prevents the warning. Pitu logs a refused reload and keeps the previous version in use. If the file is missing or unreadable for two checks in a row, Pitu logs that once too.

- Connections stay open, and a request that has started keeps its application. One exception: when an address becomes a trusted proxy or stops being one, its HTTP/2 connections finish their requests and close.
- A request that waits for a restart keeps waiting for the port it started with. If another site gets that port, the request gets 502.
- A site that keeps its `id` keeps its connections for each application port it still uses, including path ports. The next request uses the new path rules.
- A request to PHP-FPM goes to the release where it began, also if its body is still arriving. Only when it cannot connect there, it takes the new socket and the new folder, always both together.
- New limits apply from the next request on a connection. A request that has begun to arrive keeps its `header_seconds`, also behind one that is still open. If its first bytes came together with the request before it, Pitu looks up the limit only after that answer, so the new limit applies. The new `idle_seconds` counts at the latest after the answer to the next one. `header_kib` applies to new connections. On open HTTP/1.1 connections, [`pitu-http` uses it for the next request](#the-engine-for-visitors). With hyper it can take 250 ms of silence after an answer.
- Pitu reads all certificates again. A new one counts for new connections, and open ones go on with the old one.
- A new or changed site gets its certificate after the reload, without another signal.
- If Pitu refuses a reload, it still renews certificates on the previous schedule. A reload alone does not start a renewal again that is under way, while Pitu still gets the certificate of that site for the same names, from the same issuer and into the same storage.
- An open order ends if its site, its issuer or the `[acme]` table is gone. It goes on if they come back in time.
- If the new files of a site have a problem, Pitu says so and the site keeps the certificate that worked. A certificate that has expired, or is not valid yet, never replaces one that is valid now. For a certificate that Pitu got itself, five minutes are allowed, because the clock of the server can be slow. Send the signal again when the files are right. Pitu keeps the last certificate only in memory, so after a restart the files count.
- Pitu opens `public` and `storage` again. A download that has started finishes from the old folder. If Pitu cannot open `public`, a site with a `port` keeps the last working folder and port together. Its path rules, with their ports and limits, come from the new file. The log names the site, the folder that failed, the reason and the port still in use. Other sites get their changes. Fix the folder and reload again.
- Without a usable previous release, Pitu uses the configured ports and serves no files when `public` cannot be opened. This happens at startup, when PHP-FPM ran the site before, or when the new file gives the old port to another site or to a path. If only `storage` fails, the site keeps its last working storage folder and the new port takes effect.
- `application_client` counts from the next request on. Unused connections of the other one close within 35 seconds.
- `visitor_engine` counts for new connections, over HTTP/1.1 and HTTP/2. An open one keeps its engine.
- The addresses in `http` and `https` cannot change. Pitu refuses such a file and asks for a restart.
- If anything is wrong in the file, nothing changes and the previous version stays active.

Write a new version to another file and rename it into place, so Pitu never reads half a file. Do the same with certificates and keys, and send the signal when both are there.

## Command line

| Command | What it does |
| --- | --- |
| `pitu --check <file> [--server [--json]]` | Checks a file, certificates, site folders and maintenance pages, and exits |
| `pitu plan <current> <next> [--json]` | [Shows what a reload would change](#previewing-a-reload) and whether it needs a restart |
| `pitu plan <next> --questions <file> [--json]` | [Checks expected routes](#checking-expected-routes) against the proposed file |
| `pitu certs <file>` | [Lists the certificates](#listing-certificates) and last errors on disk |
| `pitu --serve <file>` | Serves the sites on the addresses in `http` and `https`, for development only |
| `pitu --version` | Shows the version |
| `pitu --help` | Shows the help |

| Option | What it does |
| --- | --- |
| `--server` | Also [checks the server](#checking-the-server). Only with `--check`. |
| `--json` | Prints [the server check](#the-server-check-as-json) or [the plan](#the-plan-as-json) as JSON. |
| `--questions <file>` | Reads URLs and their expected answers. Only with `plan`. |
| `--certificates <folder>` | Reads your own certificates from this folder instead of `/var/lib/pitu/certs`. Works with `--check`, `certs` and `--serve`. |
| `--uploads <folder>` | Keeps large bodies for [PHP](#php) in this folder instead of `/var/lib/pitu/uploads`, until all of a body is there. Only with `--serve`. Pitu makes the folder if it is missing, and uses it only if it belongs to the user of Pitu and nobody else can open it. |
| `--listen <address>` | Serves plain HTTP on this address |
| `--listen-https <address>` | Serves HTTPS on this address |

Give each option at most once, after the file. Separate an option from its value with a space. If you use `=`, Pitu rejects the argument and leaves the value out of the message. If a file or folder name starts with a dash, put `./` before it.

When one letter of a long option is wrong, missing or too many, or two letters are swapped, Pitu names the option you probably meant if it can. For `--chek` it suggests `--check`, and for `pitu plan next.toml --question` it suggests `--questions`. It still exits with code 2. Run the command again with the right spelling.

Use an IP address and a port, for example `--listen 127.0.0.1:8080` or `--listen-https 127.0.0.1:8443`. If another program uses the port, choose a free one. For ports below 1024, the [service](guides/server.md) gives Pitu the right to listen.

With `--listen` or `--listen-https`, Pitu uses no address from the file. The same [rules](#server) hold for the addresses in use, at the start and with each reload. `--check` looks at those in the file. With only `--listen` there is no HTTPS, and Pitu reads and requests no certificates.

| Exit code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | A wrong answer to a question or a problem with the file, the configuration or the network |
| 2 | Wrong arguments |

If Pitu cannot write a message to standard error, the message is lost. This does not stop a site from starting or change the exit code.

`SIGTERM` and `SIGINT` stop the server. It accepts no new connections and gives open requests 30 seconds, including those that wait for an application.

## Answers from Pitu itself

| Status | Why |
| --- | --- |
| 200 | A check by the issuer of certificates, only for a token that Pitu waits for at that moment |
| 308 | The request used a name in `redirect_from`, or plain HTTP for a name that [has a certificate](#https) |
| 400 | The request is malformed, or could be read in two ways |
| 403 | A site or path [access rule](#access-rules) refuses the visitor address |
| 404 | The site [blocks this path](#blocking-paths) or it is a [sensitive path](#sensitive-paths). A 404 for any other path comes from the application |
| 408 | The client sent its body too slowly |
| 413 | The body is larger than `body_mib` |
| 421 | No site has this name, or it does not belong on [this TLS connection](architecture.md#names-on-a-tls-connection) |
| 429 | The visitor reached a [rate limit](#rate-limits), has `max_requests_per_ip` open requests already, or [dropped too many](architecture.md#dropped-requests) behind a trusted proxy. `Retry-After` says when to come back |
| 431 | The headers are larger than `header_kib`, or there are more than 100, or one is too large for [PHP](#php) |
| 501 | Pitu does not support the method `CONNECT` or this transfer coding |
| 502 | Pitu could not connect to the application or get a valid answer from it. [The log](#when-a-request-fails) has the reason |
| 503 | There are already `max_connections` connections or requests, or `max_connections_per_ip` connections from this address, or there is no room for the body of a request for [PHP](#php), or all its processes are busy. Only a full queue in Pitu or a wait of 10 seconds there gives `Retry-After: 10` |
| 504 | The application did not answer within `response_seconds`, or did not get the whole body in time. [The log](#when-a-request-fails) says which |

Over HTTP/1.1, the connection closes after 400, 403, 404, 408, 413, 421, 429, 431, 501 and 503. Over HTTP/2 only the request ends. A request that breaks the rules of HTTP/2 itself is reset without a status.

The [request checks](architecture.md#request-checks) list every case.

For a [file](#files), Pitu answers with 200, with 206 for a part of it, 304 if the copy of the browser is current, 412 if the request is about another version, and 416 if the file ends before the part begins.

## When a request fails

If a request fails and it is not the fault of the visitor, `pitu --serve` writes a line to its standard error, where a service manager such as systemd keeps it:

```text
2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502)
2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502)
2026-12-26T03:14:06Z Site shop: the application does not listen on port 8001 (502)
2026-12-26T03:15:05Z Site shop: the application does not listen on port 8001 (502), and 1,240 more in the last minute
```

It has the time in UTC, the `id` of the site, the reason and the status that Pitu chose. If the answer already began, the line has no status. A complete 502 from the application itself gets no failure line. A visitor who left can still cause a line, if Pitu did not notice it yet. For each site and reason, the first three failures have a line of their own. While it goes on, one line a minute has the number of the others. After a minute without that failure, the next three have a line again. A reload that changes the port starts anew too, so a line always names the port that failed. The two about a trusted proxy and the last three in the table below have one line at first. The last two have no number either.

After a failure on an application port, the first complete answer from that application gets one line:

```text
2026-12-26T03:15:08Z Site shop: the application on port 8001 answers again
```

Any status from the application counts. A file that Pitu sends itself or an answer that breaks off does not. If the log has no room for a new entry, Pitu tries again on the next complete answer. If the application keeps coming and going, the same rule applies to these lines. The first three appear separately and Pitu counts the rest once a minute. A reload keeps track of the failure only if the site keeps its `id` and port.

A line of Pitu has nothing of the request or the answer: no address, no path, no query and no header. What a [PHP](#php) script writes for the log gets lines of its own, which begin with `PHP wrote:`. They can have anything in them that the script puts there. Pitu passes on at most 8 KiB for each request.

Once a second, Pitu checks when each core last signalled that it was running. `Core 2 has made no progress since …` means that its last signal is at least five seconds old. Its visitors may be waiting. Check the server load at the time shown. When Pitu sees a new signal, it logs how long the core stood still, for example `Core 2 resumed after 8 seconds.` The [server counter](rfcs/0013-metrics.md#server-totals) `pitu_core_stalls_total` counts one standstill per core at the first warning. It survives a reload. Pitu keeps these totals only in tests and benchmarks today.

With the [packaged or example service](guides/server.md#when-a-core-stops-answering), a core still stuck at 30 seconds gets another line, for example `Core 2 has made no progress for 30 seconds.` The service restarts Pitu about 34 to 35 seconds after the last signal, plus the two seconds before starting again. There is no setting in this file. Pitu sends reports only with a notification socket and a positive `WATCHDOG_USEC`. If set, `WATCHDOG_PID` must name this process. Without the watchdog, Pitu just logs the warning and recovery.

If a check is a second or more late, Pitu skips it to give all cores time to run after a pause of the whole computer. Pitu makes the next check even if it too is late. A standstill that ends between checks can go unreported.

Requests never wait for the log to be written. If whoever reads it stands still, Pitu keeps counting request failures. Other messages wait in a queue. Once 500 messages are waiting, Pitu drops further lines from PHP. At 1,000 it drops server messages too. When writing resumes, a line marks the first missing message.

```text
2026-12-30T09:00:00Z 312 log messages are missing because too many were waiting.
```

The time is when Pitu writes the line, so messages after it can have an earlier one. Each time the writer empties the queue, it writes at most one such line. The number includes each nonempty PHP line and each server message dropped since it last emptied the queue. A stop gives the writer up to one second to finish, including this line.

Lines that the disk refuses are lost separately and do not count here. If a request failure goes on, there is a new line about it within a minute after there is room again.

Each reason also has a number in the [server counter](rfcs/0013-metrics.md#why-requests-failed) `pitu_failures_total`, for all sites together. It has every failure, also those without a line of their own, and survives a reload. Like the counter above, nothing outside Pitu can read it yet.

With PHP-FPM, the same lines say `PHP-FPM` in place of `the application on port …`.

| The log says | What to do |
| --- | --- |
| the application does not listen on port … | Is the application running? If it is, compare the port on which it listens with `port` of the site. A restart that takes longer than `restart_wait_seconds` shows up here too, and so do more than 1,000 requests that wait for one. |
| the application on port … did not take the connection in time | It runs, and is too busy to take connections, or it hangs. Look at its processor time and its number of workers, and restart it if it hangs. The time is `connect_seconds`. |
| Pitu has no right to connect to the application on port … | Check which connections the system allows the service to open. |
| the application on port … cannot be reached | The connection failed for another reason. Look at the rules of the firewall for 127.0.0.1. |
| its port … belongs to another site now | A reload gave the port away while requests still waited for it. It ends by itself. |
| its socket belongs to another site now | The same for a site that has no PHP any more. |
| the system has no free port left to connect to the application on port … | Very many short connections. An application that keeps its connections open needs fewer of them. |
| the system has no file left to connect to the application on port … | Raise the number of files that Pitu may open (`LimitNOFILE` in systemd, `ulimit -n` in a shell), or that the whole system may open. |
| Pitu could not use the connection to the application on port … to send the request | The connection ended before the first byte left. Check whether the application restarts, or closes each connection at once. |
| the application on port … closed the connection before it answered | It crashed or was stopped during the request. Look in its log for the error. |
| an answer of the application on port … broke off in the headers | The answer began but its headers never ended. Look in the application log for a crash or restart. |
| the application on port … sent too many headers, or too large ones | There can be 100 of them, with 64 KiB together. With `application_client = "hyper"`, it is at least 400 KiB over HTTP/1.1. Look for very long cookies or a header for debugging. |
| the application on port … did not send a valid HTTP answer | Check that the port speaks plain HTTP. A service that expects HTTPS can cause this, or one that speaks first, such as a mail server. If the port is right, check the status line and headers. |
| the application on port … sent an invalid or conflicting Content-Length | Send one length in decimal digits. Repeated lengths must agree. Never send a length together with `Transfer-Encoding`. |
| the application on port … tried to switch protocols without agreement | Check that the application sends 101 only for a protocol the visitor asked for. WebSockets need `application_client = "pitu-http"`. |
| Pitu could not send an answer over HTTP/1.1 | Only with `visitor_engine = "pitu-http"`. A mistake in Pitu. Please [report it](https://github.com/sokmo-io/pitu/issues). |
| PHP-FPM sent less than its Content-Length | The whole answer came with the headers, so Pitu could still send a 502. Check the length the script sets. |
| Pitu refused the answer of PHP-FPM | Look in the PHP log for a broken response or headers that contradict each other. |
| Pitu could not pass a request on to the application on port … | A mistake in Pitu. Please [report it](https://github.com/sokmo-io/pitu/issues). |
| the request did not reach the application on port … in time | Usually the application hangs in the middle of an upload. Over HTTP/2, all uploads of a visitor share one limit, so it can also be another upload, whose application takes nothing. The time is `stream_idle_seconds`. |
| the application on port … did not answer in time | It works on the request for longer than `response_seconds`. Move long work to a queue, or raise the limit. |
| an answer of the application on port … broke off in the middle | The connection ended before the body was complete. Check the application log for a crash or restart. The visitor already had the status, and sees a page or a download that ends too early. |
| the application on port … sent an invalid body | Check the chunks and trailers of the HTTP answer, or the records from PHP-FPM. The visitor already had the status. |
| Pitu has no right to read a file of the public folder, so the application on port … got the request | Give the user of Pitu the right to read the files, and to go through every folder on the way. A deploy has to do that for each release. |
| the disk did not find a file of the public folder in time, so the application on port … got the request | The disk is very slow or hangs. Look at its load, and at the network if the folder is on another server. |
| Pitu could not read a file of the public folder, so the application on port … got the request | Usually Pitu has no file handle left. Raise the number as above. If that is not it, look for errors of the disk in the log of the system. |
| a file of the public folder changed or could not be read any more while it was sent | Something wrote into a file that visitors load. [Write a new file instead](guides/files.md#uploads). The visitor sees a download that ends too early. |
| Pitu could not find the socket of PHP-FPM | Check that PHP-FPM started and that the path in `socket` exists. |
| PHP-FPM does not listen on its socket | Is PHP-FPM running? If it is, compare `socket` with `listen` in the file of its pool. |
| Pitu has no right to open the socket of PHP-FPM | Look at `listen.owner`, `listen.group` and `listen.mode` in the file of the pool. |
| every process of PHP-FPM is busy, and its queue is full | Look for slow pages first. If they are as fast as usual, raise `pm.max_children` if the server has the memory for it. |
| the queue for 8 PHP processes is full | Pitu had no place for the request. Look for slow pages first. Then check that `processes` matches `pm.max_children`. There is one line and then a count for each minute. |
| a request waited 10 seconds in the queue for 8 PHP processes | The request had a place but its turn never came. Look for slow pages. This has its own line and count. |
| processes is not the same as for site …, and … is the same socket | Two paths lead to one socket. Give both sites the same number, the `pm.max_children` of its pool. Until then the smallest one counts for both. |
| the socket or the public folder with its index.php cannot be used, see the last reload | The line of the last reload or start says why. |
| slow visitors of PHP sites hold as much memory as they may, and there is no room for another body | Very many visitors read or send slowly at the same time. It ends by itself. If it does not, look for one address with many connections. |
| the disk has no room for a large body … | Make room on the disk with the folder for uploads, or name a folder on another one with `--uploads`. If the disk has much room, very many uploads arrive at the same time, and it ends by itself. |
| one visitor has several large bodies on the disk … | Usually somebody sends very much at once, and then the limit does its work. If it is a proxy or a CDN, [name it](guides/proxies.md). |
| Pitu could not read the request body from disk after PHP-FPM answered | Check the disk that holds uploads. PHP-FPM started its answer before it got the whole request. |
| Pitu could not keep a large body on the disk, or not in time … | At a start and a reload, Pitu looks at the folder for uploads and says what is wrong with it. If there is no such line, the disk fails or is very slow. |
| No room for another connection or request: max_connections is … | The visitor got a 503. A new connection over HTTPS was closed without an answer. Raise `max_connections` if the server has the memory for it. If the number of visitors is usual, look for an application that became slow, because its requests stay open for longer. |
| No room for another connection from one address: max_connections_per_ip is … | Often a proxy or a CDN that you did not name, which has connections for many visitors. [Name it](guides/proxies.md). Or somebody opens very many connections, and then the limit does its work. |
| No room for another request of one visitor: max_requests_per_ip is … | Somebody sends very many requests at once, or a trusted proxy does not say who the visitors are, and then there is a line about that too. Or many people share one address, such as an office. Then raise the number. |
| a visitor behind a proxy dropped too many requests, so Pitu refuses new ones of this visitor for some seconds | Somebody opens requests and drops them at once, again and again, which is work for the application and none for them. Everybody else goes on. If you see it all the time, look for a page or a program that cancels most of what it asks for. |
| the visitors on one connection of a proxy dropped too many requests together, so Pitu refuses new ones on this connection for a moment | Very many visitors drop requests at the same time, or the proxy itself does. This also refuses visitors who dropped nothing. Look at what the proxy gives up, such as requests that take longer than it waits. |
| a trusted proxy did not say who the visitor is | The header in `trusted_proxies` was not there, or had no address. Compare it with what the proxy sends. Pitu used the address of the proxy instead, also for access rules. |
| visitors use HTTPS, but a trusted proxy asks for their pages over plain HTTP across the internet | Everybody on that way can read the pages and the passwords. Let the proxy use HTTPS to this server. In Cloudflare, that is "Full (strict)". This line comes once for each site until Pitu starts again, however often it reloads, and not for a proxy on this machine or in a private network. |
| More requests failed than the log can tell apart | Thousands of sites fail at the same time, so look for what they share, such as a database or the memory of the server. Or nobody read the log for a long time while reloads changed very many sites. Then look at the service that reads it. There is room for 10,000 pairs of a site and a reason. |
| Pitu cannot accept new connections now, because it has no file descriptor left | The same as for the files above. Visitors who came before still get their answers. New ones wait, or their connection closes. |
| Pitu cannot accept new connections now, because the system gives it none | The system has no memory for more connections, or its network has a problem. Its own log says more. |

Except for the two limits of one visitor above, there is no line when the visitor is the reason, as with 400, 408, 413 and 421, or when Pitu noticed that the visitor left. An error that the application sends itself is an answer like any other, also a 502. An answer that ends because no byte moved for `stream_idle_seconds` has none either.
