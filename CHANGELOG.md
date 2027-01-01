# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Added

- `pitu --check --server` tells you when a small server should give TCP more memory, with the command to run. With 1,000 open answers of 100 KB, a server with 1 GB [was faster with it](docs/configuration.md#a-server-with-1-gb) ([#365](https://github.com/sokmo-io/pitu/issues/365)).
- The [HTTP semantics table](docs/research/rfc9110.md) lists the tests and known differences for files and applications. File ranges now keep the full file’s `Vary`. Pitu drops `Content-Length` on 101 and 204 and when a 304 may refer to a compressed answer. It keeps the length if the 304 fields rule out compression of the 200 ([#82](https://github.com/sokmo-io/pitu/issues/82)).

- The [service](docs/guides/server.md#when-a-core-stops-answering) restarts Pitu if a core stands still for over 30 seconds. Pitu logs the core number and duration before the restart ([#28](https://github.com/sokmo-io/pitu/issues/28)).
- The [Debian package](docs/guides/debian.md) leaves the first start and the restart after an upgrade to you. It asks Ubuntu’s `needrestart` to skip `pitu.service` ([#28](https://github.com/sokmo-io/pitu/issues/28)).
- Pitu counts how often each reason in the [failure log](docs/configuration.md#when-a-request-fails) came up, including failures without a line of their own. The numbers survive a reload and will be part of the metrics ([#161](https://github.com/sokmo-io/pitu/issues/161)).
- Pitu checks each core once a second and [logs](docs/configuration.md#when-a-request-fails) a warning if it has stood still for at least five seconds. When the core resumes, Pitu logs how long it stood still ([#28](https://github.com/sokmo-io/pitu/issues/28)).
- Pitu can send a [compressed file beside the original](docs/configuration.md#precompressed-files) when the visitor accepts zstd, Brotli or gzip ([#32](https://github.com/sokmo-io/pitu/issues/32)).
- The [HTTP/1.1 table](docs/research/rfc9112.md) lists the tests for each rule, including new checks at the limits of requests and answers ([#82](https://github.com/sokmo-io/pitu/issues/82)).
- The [HTTP/2 table](docs/research/rfc9113.md) lists the tests for each rule and names the rules that Pitu does not keep. New checks cover settings, late frames and cipher suites ([#82](https://github.com/sokmo-io/pitu/issues/82)).
- The [HTTP/2 priorities table](docs/research/rfc9218.md) shows which answer goes first and why. Pitu now ignores commas inside quoted values and refuses priority updates for idle push streams ([#82](https://github.com/sokmo-io/pitu/issues/82)).
- The [configuration check](docs/configuration.md#checking-a-file) points out unused settings on paths covered by a blocked prefix or the list of sensitive paths ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- The [configuration check](docs/configuration.md#checking-a-file) warns when you set a connection or request limit for one visitor above `max_connections` ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- With the new [example service](docs/guides/server.md#4-add-the-service), `systemctl start` waits until Pitu is ready and `systemctl reload` until the reload has ended. Check the file first with `pitu --check` and look for a refusal in `systemctl status pitu` afterwards. This needs systemd 253 or newer. An older Pitu never says that it is ready, so change your service after the update, and change it back before you go back ([#28](https://github.com/sokmo-io/pitu/issues/28)).
- The tests limit the number of allocations and bytes allocated for one more request on a warm HTTP/1.1 or HTTP/2 connection in `pitu-http` ([#160](https://github.com/sokmo-io/pitu/issues/160)).
- The [server guide](docs/guides/server.md#update-pitu) says what to copy before an update and how to go back to the previous version ([#28](https://github.com/sokmo-io/pitu/issues/28)).
- The [guide about files](docs/guides/files.md#pages-that-are-open-during-a-deploy) shows how a deploy keeps the scripts and styles of pages that are still open ([#32](https://github.com/sokmo-io/pitu/issues/32)).
- Pitu can reuse [hashed build files](docs/configuration.md#files) such as fonts and pictures larger than 64 KiB and up to 256 KiB. All sites share 2 MiB ([#221](https://github.com/sokmo-io/pitu/issues/221)).
- The [configuration check](docs/configuration.md#checking-a-file) warns when `public = true` has no effect on a path such as `/a b` or `/café`, because browsers send it in another spelling ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- For an unknown key in `pitu.toml`, Pitu [suggests the spelling or names the right table](docs/configuration.md#checking-a-file). Reports in JSON have the same sentence in `message` ([#308](https://github.com/sokmo-io/pitu/issues/308)).
- The [failure log](docs/configuration.md#when-a-request-fails) now says how many messages Pitu dropped when too many were waiting ([#19](https://github.com/sokmo-io/pitu/issues/19)).
- Pitu now reuses [compressed copies of public files](docs/configuration.md#gzip-and-zstd) up to 1 MiB once their change time is at least two seconds behind the server clock. Visitors never wait for a copy to be made ([#22](https://github.com/sokmo-io/pitu/issues/22)).
- A site in [maintenance mode](docs/configuration.md#maintenance-mode) sends 503 with a page and `Retry-After`, even when the application is stopped. A missing page never keeps the other sites from starting ([#23](https://github.com/sokmo-io/pitu/issues/23)).
- The [configuration check](docs/configuration.md#checking-a-file) warns when a block, the list of sensitive paths or another reading of the path keeps `public = true` from working ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- Every site now answers 404 for [sensitive paths](docs/configuration.md#sensitive-paths) such as `/.env` and, on a site without `[sites.php]`, every address that ends in `.php`. **An application behind `port` that is PHP itself needs `sensitive_paths = false`** ([#20](https://github.com/sokmo-io/pitu/issues/20)).
- [Rate limits](docs/configuration.md#rate-limits) on a site or path answer 429 with `Retry-After` when a client runs out of requests ([#21](https://github.com/sokmo-io/pitu/issues/21)).
- [Access rules](docs/configuration.md#access-rules) can allow or deny client addresses on a site or path. Use `public = true` on an exact path such as `/up` to let everyone reach it ([#20](https://github.com/sokmo-io/pitu/issues/20)).
- Pitu now offers [zstd alongside gzip](docs/configuration.md#gzip-and-zstd). It chooses the encoding with the higher weight and uses zstd when the weights are equal ([#22](https://github.com/sokmo-io/pitu/issues/22)).
- [Gzip](docs/configuration.md#gzip-and-zstd) is on by default for eligible files, PHP and application answers. Set `compress = false` under `[sites.response]` to turn it off ([#22](https://github.com/sokmo-io/pitu/issues/22)).
- The [server check](docs/configuration.md#dns-for-automatic-certificates) gives name and DNS advice only for sites using automatic certificates. It flags missing records, signs of old records and addresses a public issuer cannot reach. Text groups matching findings and JSON keeps each name’s location ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- A [path](docs/configuration.md#path-rules) can have its own application port and limits. Pitu chooses the port from the normal form and takes the lowest value of each limit across all readings of the path. The server check includes path ports ([#17](https://github.com/sokmo-io/pitu/issues/17)).
- A site can [block a path](docs/configuration.md#blocking-paths) or everything below it with `[[sites.paths]]`. Pitu answers 404 before serving a file or asking the application ([#17](https://github.com/sokmo-io/pitu/issues/17)).
- The [HTTPS load generator](bench/README.md#https-on-one-small-server) reports requests planned, sent, answered, failed and still open. Reports list connection errors separately, including errors on retries. The [reload comparison](docs/benchmarks.md) gives Apache’s answer totals with and without reloads ([#220](https://github.com/sokmo-io/pitu/issues/220)).
- The tests check that idle connections use little processor time after [a reload](docs/configuration.md#reloading) and that certificate renewals finish once, even when Pitu refuses the reload ([#216](https://github.com/sokmo-io/pitu/issues/216)).
- The [server check](docs/configuration.md#the-server-check-as-json) can give the panel advice and errors in JSON, with the line and column when known ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- With `[acme]`, the [configuration check](docs/configuration.md#checking-a-file) points out names for which Pitu cannot get a public certificate ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- [`pitu --check <file> --server`](docs/configuration.md#checking-the-server) checks listening addresses, the open file limit, applications, PHP-FPM sockets, site folders and the link at `public/storage` before startup. It flags running Pitu listeners and reports access and file limits for the user and shell running the check ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- The [reload preview](docs/configuration.md#checking-expected-routes) checks which site or redirect a URL would reach, including UTF-8 paths. It accounts for the HTTP/1.1 request head limit and refuses HTTPS names a certificate cannot cover ([#137](https://github.com/sokmo-io/pitu/issues/137)).
- The [reload preview](docs/configuration.md#the-plan-as-json) can give the panel the changes in JSON, including why a reload would fail ([#137](https://github.com/sokmo-io/pitu/issues/137)).
- [`pitu plan`](docs/configuration.md#previewing-a-reload) compares two configuration files. It shows what a reload would change and when Pitu needs a restart ([#137](https://github.com/sokmo-io/pitu/issues/137)).
- [`pitu certs`](docs/configuration.md#listing-certificates) shows each site's certificate source, end date, state and last error for its current names, even when Pitu is stopped ([#222](https://github.com/sokmo-io/pitu/issues/222)).
- The check, startup and reload warn when [your own certificate](docs/configuration.md#https) has less than a third of its lifetime left or has expired ([#222](https://github.com/sokmo-io/pitu/issues/222)).
- The [configuration check](docs/configuration.md#checking-a-file) points out the Let's Encrypt test issuer. A misspelt option such as `--chek` gets a suggestion ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- A [schema](docs/configuration.md#help-in-the-editor) lets editors suggest keys in `pitu.toml` and flag mistakes such as a port in quotes ([#225](https://github.com/sokmo-io/pitu/issues/225)).
- After a failure, the log says once when the application on that port answers again. ([#202](https://github.com/sokmo-io/pitu/issues/202)).
- Pitu warns once when a configuration edit still needs a reload ([#219](https://github.com/sokmo-io/pitu/issues/219)).
- The log says why Pitu refused an application’s answer with a 502. It also covers a refusal that used to leave no line ([#201](https://github.com/sokmo-io/pitu/issues/201)).
- The tests check every configuration example in the README, the reference and the guides ([#218](https://github.com/sokmo-io/pitu/issues/218)).
- A Rust 2024 workspace with the `pitu` library and binary and the `pitu-config` crate.
- A typed TOML schema shared with the Sokmo agent and a `pitu --check` command to validate files.
- Host and alias routing, redirects from other names with `redirect_from`, and loopback upstream selection.
- Configuration errors with the line and column to fix, and the other site when a name is used twice.
- Library code that replaces the configuration in one step and keeps the old one when a reload fails.
- Request checks that refuse malformed or conflicting hosts, body lengths with more than one reading, unsupported transfer codings and tunnels.
- Forwarding headers set from the connection. Values sent by the client are removed in every spelling.
- An experimental HTTP/1.1 server and streaming proxy, started with `pitu --serve <config>`. It reloads on `SIGHUP`, finishes open requests on `SIGTERM` and is not for production.
- Limits for each site: body size, time to connect, time to answer and time without a byte. A request body must arrive at 500 bytes per second or more.
- A `[server]` table with the addresses, the total number of connections, the time and size of headers and the time a connection may stay unused.
- Requests wait up to `restart_wait_seconds` while an application restarts, at most 1,000 for each site. A request that may have reached the application is never sent again.
- An `id` for each site that stays the same when its domain changes.
- [Trusted proxies](docs/configuration.md#trusted-proxies) for each site: a CDN or a load balancer that you name can state the address and the scheme of a visitor, and nobody else can. There is a [guide](docs/guides/proxies.md) with Cloudflare, and one for [Laravel](docs/guides/laravel.md).
- Limits for one visitor: `max_connections_per_ip`, 200, and `max_requests_per_ip`, 1,000. **If a proxy stands in front of Pitu, name it**, or all its visitors share these numbers.
- Behind a trusted proxy, a visitor who opens and drops very many requests over HTTP/2 gets 429 for a while. The connection of the proxy stays open for everybody else. If a reload changes whether an address is a trusted proxy, its open HTTP/2 connections end after the requests that they have.
- Pitu raises its limit on open files at startup, and refuses a `max_connections` that does not fit.
- One single-threaded runtime for each CPU core. Each new connection goes to the core with the fewest, and every limit still holds for the whole server.
- HTTPS with TLS 1.2 and 1.3 on the addresses in `https`, port 443 by default. Certificates and keys come from `/var/lib/pitu/certs`, or from the folder in `--certificates`. A key that other users can read is refused. A problem with one site never stops the others, and `pitu --check` reports it.
- HTTP/2 for clients that offer it, with the same request checks and limits as HTTP/1.1, at most 100 open requests for each connection, and an end for clients that open and drop requests.
- A reload reads the certificates again. New connections get the new ones, and open connections stay.
- 421 for a request whose host does not belong to the site and certificate of its TLS connection.
- Session tickets that work on every core. Their keys change every six hours.
- The option `--listen-https`, beside `--listen`.
- Automatic certificates over ACME HTTP-01, turned on with an [`[acme]` table](docs/configuration.md#automatic-certificates). Pitu renews when the issuer suggests it or with a third of the lifetime left, and an open order survives a restart. Your own files win.
- A `status.json` and a log line that report a failed renewal while there is time to act.
- Property tests and fuzz targets for requests, configurations, certificates, TLS handshakes and the TLS records after them, run in CI.
- The crate `pitu-http` with an HTTP/1.1 client for the application, the first part of [our own engine](docs/rfcs/0003-pitu-http.md). **Pitu uses it for every application now**, in place of hyper ([measured](docs/rfcs/0003-pitu-http.md#result-for-part-1)). It passes WebSockets.
- A temporary setting [`application_client`](docs/configuration.md#the-client-for-applications). `"hyper"` is the way back, for two releases.
- The parts of an upload leave together, with a length or without one. An upload of 100 KB with a length is 5% faster than with hyper over HTTP/2 and 11% over HTTP/1.1, and without a length 7% and 54%. Over HTTP/2 both ranges contain 100%, so the gain is not certain there.
- Small answers over HTTP/1.1 are no longer slower than with hyper (1 KB, 16 connections): 107%, with a range of 99.7% to 109.1%. They were 4% slower.
- Answers over HTTP/2 need less memory. What Pitu gathers for one TLS record took up to twice the room of that record. With 1,000 answers of 100 KB a second, the heap went from 2.3 to 1.6 MiB.
- Time in which the application does not take an upload no longer counts against the visitor, with either [`application_client`](docs/configuration.md#the-client-for-applications).
- In `pitu-http`, a strict reader for the requests of visitors and a connection that answers them, compared with hyper and nginx and fuzzed. The [draft](docs/rfcs/0007-http1-for-visitors.md) has every rule.
- A temporary setting [`visitor_engine`](docs/configuration.md#the-engine-for-visitors) to test `pitu-http` for visitors over HTTP/1.1, with and without TLS. hyper stays the default. With `"pitu-http"`, a request with both `Content-Length` and `Transfer-Encoding` gets 400. [Measured](docs/rfcs/0003-pitu-http.md#result-for-part-2) over HTTPS, it needs 40% less memory with 1,000 busy connections at about the same speed.
- With `visitor_engine = "pitu-http"`, an answer no longer holds memory that has already left. With 200 slow clients that load 1 MB, Pitu went from about 16 to 10 MiB.
- Pitu says in its log why a request failed: the application does not listen, closed the connection, did not answer in time and [others](docs/configuration.md#when-a-request-fails), each with the site and what to do. A burst becomes three lines and a count for each minute. There is also a line when `max_connections` is reached, and when the system has no file left. No line has anything of the request, and no request and no stop waits for whoever reads the log. With `application_client = "hyper"`, an answer to `HEAD` with a broken `Content-Length` is a 502 now, and a length that is there twice leaves once, as with `pitu-http` ([#161](https://github.com/sokmo-io/pitu/issues/161)).
- Pitu sends the files in the `public` folder of a site itself, also while the application is stopped, and uploads from `storage` ([guide](docs/guides/files.md), [#32](https://github.com/sokmo-io/pitu/issues/32)). With conditions, ranges and a year in the browser for build files with a hash. Every request without a file goes to the application as it came. It never sends PHP or a hidden file and follows no link inside the folder. A deploy has to end with a reload of Pitu.
- PHP sites through PHP-FPM, with `php = { socket = "…" }` in place of `port` ([guide](docs/guides/php.md), [#39](https://github.com/sokmo-io/pitu/issues/39)). Pitu sends the files and PHP-FPM runs `index.php`, always from one release. A slow form and a slow visitor hold no process. Nothing is sent again after its first byte, and an answer that breaks off never looks complete, except over HTTP/1.0 without a `Content-Length`. A body of more than 64 KiB waits in a file in `/var/lib/pitu/uploads`, or in the folder of the new option `--uploads`. PHP hears of it when all of it is there, so a broken upload never starts the script. These files take at most half of the free space and leave about 1 GiB, and without room a large body gets a 503. With a PHP site, Pitu needs three open files for each connection, and one more for each of its `processes`. With `processes`, the `pm.max_children` of the pool, requests [wait in order](docs/guides/php.md#when-every-process-is-busy) when every process is busy: visitors take turns, one request for `/up` goes in front, and after 10 seconds there is a 503 with `Retry-After`.
- Per-site request, status and byte counters and a latency histogram.
- The connection of a visitor over HTTP/2 in `pitu-http`: headers, frames, streams, flow control, priorities, limits against the known attacks and a clean end. It has tests, fuzz targets and a [draft](docs/rfcs/0005-http2-for-visitors.md) with every rule. Pitu uses it with `visitor_engine = "pitu-http"`, for tests. hyper stays the default. The [differences](docs/configuration.md#the-engine-for-visitors) are listed, and it is not measured on Linux yet.
- With `visitor_engine = "pitu-http"`, Pitu reads only as much of an answer from the application as the visitor can take now over HTTP/2. The rest waits in the socket of the application and not in Pitu.
- The same for HTTP/3 above QUIC, with a [draft](docs/rfcs/0006-http3.md) and a [proof](http3-proof/README.md) that works with clients we did not write. The proof is not the server.
- Experimental data path prototypes on hyper and Pingora in the unpublished `bench` crate, with shared integration tests and a [local benchmark runner](bench/README.md).
- nginx, TLS handshakes, 1,000 connections and 20 sites in the benchmark runner, and [scripts](bench/README.md#two-machines) to run it on two Linux machines. The first [Linux results](docs/research/engine-prototypes.md#linux-results) put hyper ahead of Pingora and Caddy but behind nginx, and show a memory problem with busy HTTP/2 connections.
- A [comparison over HTTPS](docs/research/engine-prototypes.md#https-against-nginx-and-apache) of Pitu, nginx and Apache httpd: speed, latency, memory and reloads, with the [scripts](bench/README.md#https-on-one-small-server) to repeat it. A [second one](docs/research/engine-prototypes.md#four-servers-in-one-run) adds Caddy, and PHP behind nginx and Apache.

### Changed

- With `visitor_engine = "pitu-http"`, several uploads on one HTTP/2 connection no longer wait for each other as long ([#213](https://github.com/sokmo-io/pitu/issues/213)).
- Pitu gives memory back sooner: on an HTTP/2 connection that stays open after a busy spell, and during uploads of a known length ([#221](https://github.com/sokmo-io/pitu/issues/221)).
- Requests need fewer memory reservations: long addresses, cookies over HTTP/2, chunked uploads and large HTTP/2 frames that arrive in small pieces ([#160](https://github.com/sokmo-io/pitu/issues/160)).
- New [file lookups](docs/configuration.md#files) and downloads now take turns on the disk, and so do new uploads and those under way. A long line of missing files no longer holds up a download ([#32](https://github.com/sokmo-io/pitu/issues/32)).
- A request that waits for its application or PHP-FPM no longer keeps old [site folders](docs/configuration.md#files) open after a reload ([#42](https://github.com/sokmo-io/pitu/issues/42)).
- Requests without a body that go to an HTTP application reserve less memory with the default `application_client` ([#140](https://github.com/sokmo-io/pitu/issues/140)).
- When Pitu sends a [kept gzip or zstd copy](docs/rfcs/0012-compression.md#files), it now skips reading the original bytes. It still opens the public file and checks its facts ([#305](https://github.com/sokmo-io/pitu/issues/305)).
- Pitu now [adds missing security headers](docs/configuration.md#response-headers) to site answers and removes `Server`. By default, it sends HSTS for one year over HTTPS and sets `X-Frame-Options: SAMEORIGIN`. It also lets browsers cache eligible hashed assets for a year ([#22](https://github.com/sokmo-io/pitu/issues/22)).
- The [HTTPS reload test](bench/README.md#https-on-one-small-server) adds and removes the same unused site on every server and checks each change before counting it ([#220](https://github.com/sokmo-io/pitu/issues/220)).
- After a restart of an application, a request looks at four of its old connections and then opens a new one. Before, it cleared up to 128 of them at once while the other sites on that core waited ([#214](https://github.com/sokmo-io/pitu/issues/214)).
- Pitu suggests what to do about a wrong argument, a port it cannot open, a port in quotes or a certificate folder it cannot read. The log gives the time and number of sites at startup and after a reload ([#200](https://github.com/sokmo-io/pitu/issues/200)).
- In the crate `pitu-config`, `port` of a site can be missing, because a site has either `port` or `php`. `Php` has the socket and, if the file says so, the `processes`. `Config::kept_for_php` says how many connections to PHP-FPM may stay open without a visitor.
- An answer that waits for its visitor must move at least 30,000 bytes in time, over HTTP/1.1 and HTTP/2 and with both engines for visitors. That is 60 seconds when the browser takes no more, and 180 seconds when the connection does not. Before, one byte within `stream_idle_seconds` was enough, except over HTTP/2 with `visitor_engine = "pitu-http"`. A paused download ends after one to four minutes if nothing else is on the connection, and the browser has to ask for the rest. Quiet event streams, WebSockets and slow applications keep [all of their time](docs/configuration.md#limits-of-a-site).
- An answer over HTTP/2 that its visitor does not take gives its place back after 10 minutes at the latest, also while the visitor slowly takes another one on the same connection. Before, it could wait for as long as the other one lasted. With `visitor_engine = "pitu-http"`, an answer that only waits for its turn has no such limit.
- When the issuer refuses a name at a renewal and the earlier certificate of that name ends within three days, Pitu asks for it again more often than once a day, also after a restart. A new certificate for the other names is no reason to wait. If the issuer names a time for such a name, Pitu still orders the others in the same attempt, and the next attempt waits until then.
- Over HTTP/2 with hyper, a request keeps its place in `max_connections` until the last byte of its answer left, and not only until Pitu passed it on.
- Plain HTTP answers 308 to HTTPS for each name that has a certificate.
- `pitu --check` and a reload report a certificate that has expired or is not valid yet.
- Pitu listens on port 443 too, unless `https`, `--listen` or `--listen-https` says otherwise.
- Trailers after a body are dropped in both directions.
- Applications get `Content-Length: 0` with a `POST`, `PUT` or `PATCH` that has no body, and no `Expect` header, which Pitu answers itself.
- Fewer memory allocations for the headers of each request.
- Small HTTP/2 answers that are ready together leave in one write. With 8 connections and 8 requests open on each, Pitu answers 27% more requests than before.
- A quiet HTTPS connection needs about two thirds less memory over HTTP/1.1, which is less than in nginx, and a fifth less over HTTP/2. After 250 ms without a request, an HTTP/1.1 connection gives its buffers back until the next one arrives, and TLS uses one set of buffers for each core.
- On Linux, Pitu gives its memory back within seconds when many clients leave. A minute after 1,000 HTTP/2 clients with large answers it holds 11 MiB, and more than 100 before. With 1,000 busy HTTP/2 connections and small answers it also answers 12% more requests. The allocator is now jemalloc, and the build needs `make`.
- A quiet HTTPS connection needs less memory, because it has room only for the engine that serves it.
- A request that waits for the application needs less memory, most of all over HTTP/2 with `visitor_engine = "pitu-http"`.
- With `visitor_engine = "pitu-http"`, a visitor over HTTP/2 who is behind has one record of 16 KiB waiting in Pitu, and not four. Only the first batch that has to wait can still have four.
- With `visitor_engine = "pitu-http"`, the header table of a visitor over HTTP/2 no longer fills up with old dates.
- An upload that has arrived goes to the application in fewer writes, about 128 KiB at once, while at most 16 uploads run on a core. Pitu takes 5% more uploads of 100 KB with a length over HTTP/1.1 from 16 connections, and needs about 1 MiB more for that ([measured](docs/research/engine-prototypes.md#fewer-writes-for-an-upload)).
- With `visitor_engine = "pitu-http"`, Pitu reads all that arrived over HTTP/2 before it answers, up to 64 KiB and at most what two TLS records bring. With this engine, that and the change above take 6% more uploads of 100 KB with a length from 16 connections over HTTP/1.1, and from 1,000 connections. With 8 connections and 8 uploads on each over HTTP/2, no gain is proven ([measured](docs/research/engine-prototypes.md#fewer-writes-for-an-upload)).
- With `visitor_engine = "hyper"`, up to 64 KiB of large answers over HTTP/2 leave in one system call when the visitor keeps up, and not 16.
- Release builds optimize the whole program as one unit.

### Fixed

- With `visitor_engine = "pitu-http"`, a request that breaks a rule of HTTP gets the same short text as with hyper, and it counts in `pitu_refused_without_site_total`. The documentation [lists the differences](docs/configuration.md#the-engine-for-visitors) that stay ([#351](https://github.com/sokmo-io/pitu/issues/351)).
- Over HTTP/2 with `pitu-http`, a padded part of an upload that arrives in several pieces costs the same as one that arrives whole. Before, Pitu could close the connection of an honest visitor ([#348](https://github.com/sokmo-io/pitu/issues/348)).
- Over HTTPS, a client that is still sending when Pitu refuses its upload now gets the answer, such as 413. Before, the connection could break first ([#347](https://github.com/sokmo-io/pitu/issues/347)).
- With `visitor_engine = "pitu-http"`, an empty HTTP/2 answer without a length now ends at once even when the visitor allows no more bytes. It could time out after 60 seconds ([#101](https://github.com/sokmo-io/pitu/issues/101)).
- When a visitor asks for part of a PHP answer and takes only a slice, Pitu now counts the bytes still in the queue when deciding how much to read ahead ([#101](https://github.com/sokmo-io/pitu/issues/101)).
- One [PHP site](docs/rfcs/0009-php-fpm.md#a-new-connection-for-each-request) with many slow visitors no longer takes all the memory in which Pitu reads answers ahead. PHP of your other sites is done sooner ([#39](https://github.com/sokmo-io/pitu/issues/39)).
- The [failure log](docs/configuration.md#when-a-request-fails) says where an answer broke off and tells a full PHP queue from a request that waited too long ([#138](https://github.com/sokmo-io/pitu/issues/138)).
- HTTP/2 uploads can take turns at 500 bytes per second per waiting upload (45 KB per second for 90 uploads). After a shortfall, an upload can still get 408 until the connection makes up the missing bytes ([#165](https://github.com/sokmo-io/pitu/issues/165)).
- The [rate limit](docs/configuration.md#rate-limits) warning names the rule that ran out of places and says how many are in use. `Server::load().rate_table_full()` counts these events. The warning repeats only after half the table has been free for a full second ([#21](https://github.com/sokmo-io/pitu/issues/21)).
- One [rate limit](docs/configuration.md#rate-limits) can hold at most three quarters of the address table. A crowd at one site leaves room for the others, including a site added by a reload ([#291](https://github.com/sokmo-io/pitu/issues/291)).
- [Command line](docs/configuration.md#command-line) errors leave out values after `=` and still suggest the right spelling. The suggestions now cover `plan` options too ([#215](https://github.com/sokmo-io/pitu/issues/215)).
- The [default client for applications](docs/configuration.md#the-client-for-applications) reuses the index of sites and ports when it checks unused connections. At this check it also no longer searches every port for each connection that it closes above a lowered limit ([#141](https://github.com/sokmo-io/pitu/issues/141)).
- Control characters in a configuration error can no longer overwrite the line in a terminal.
- When an option has the wrong kind of value, the [configuration check](docs/configuration.md#checking-a-file) names the option and says what to write. For whole numbers it gives the range ([#263](https://github.com/sokmo-io/pitu/issues/263)).
- Pitu keeps the pause it chose for a certificate when the clock goes back. If the disk fills up during an order, Pitu tries to save it again about once a minute.
- Pitu starts even when it cannot write its messages. A bad configuration still gives exit code 1.
- When many visitors come at once, up to 4,096 of them can wait until Pitu takes their connection, or as many as the system allows. Before, there was room for 128, and in a measurement the others waited a second or longer.
- An answer of Pitu itself to `HEAD`, such as a 502, has no body over HTTP/2 any more. hyper sent the text of the error there.
- Headers in which a client names its own address, scheme or port no longer reach the application when they are written with a dot or another sign in place of the hyphen. `Remote-Addr`, `Https` and `Server-Port` are removed as well.
- Pitu starts no more requests of an HTTP/2 connection that used up its budget of 200 dropped requests. Before, with hyper, it still passed on what arrived in the last 5 seconds. Now such a request is refused in a way that tells the browser that it can safely send it again. Each complete answer of an application gives one back, also while its upload still goes on, and an answer of Pitu itself, such as 421, does not.
- With `visitor_engine = "pitu-http"`, a long answer without a length uses the room of its small parts again as they leave, also when the visitor is always a little behind. Before, the buffer could grow with the answer.
- One connection that cannot be accepted no longer holds up the next ones for 50 ms. Pitu waits only when that fails several times in a row, as with too many open files.
- The application never takes an upload over HTTP/2 that is cut at the limit of `body_mib` for a complete one. Before, it could get the part up to the limit as the whole body, and the visitor its answer in place of 413, when the last bytes arrived together ([#125](https://github.com/sokmo-io/pitu/issues/125)).
- When `max_connections` is reached, a busy core that has said that it has no unused connection to an application left is not asked again until it keeps one. Before, requests could wait up to 50 ms for it again and again, for 5 seconds ([#182](https://github.com/sokmo-io/pitu/issues/182)).
- A request waits when the server has no free local port to reach the application, as it does while the application restarts. Before, it got 502 at once ([#120](https://github.com/sokmo-io/pitu/issues/120)).
- A page that keeps event streams open no longer loses its HTTP/2 connection because the application had no news for `stream_idle_seconds`. Before, each stream that ended for that reason counted as one that the visitor had dropped. An upload that the application does not read, or that Pitu did not allow yet, costs nothing either ([#153](https://github.com/sokmo-io/pitu/issues/153) with `visitor_engine = "pitu-http"`, [#183](https://github.com/sokmo-io/pitu/issues/183) with hyper).
- With hyper on both sides, an answer to `HEAD` that names its length twice reaches the visitor, with one length. Before, the connection of the visitor closed without an answer ([#178](https://github.com/sokmo-io/pitu/issues/178)).
- The end of a chunked request body counts as its end over HTTP/1.1. Before, such a connection kept the memory of the engine while it was unused, and a stop waited 5 seconds for it.
- A connection to an application that stopped reading a request body ends with the request. Before, it stayed open until the application closed it, and an HTTP/1.1 client kept its connection too.
- A name that a new certificate does not cover keeps the earlier one until that ends. Before, it had no HTTPS from that moment, for example when an issuer refused one name of a site at a renewal. Automatic certificates keep this over a restart ([#124](https://github.com/sokmo-io/pitu/issues/124)).
- If a site keeps its last certificate, the message about names that it does not cover no longer blames the new file.
- A reload no longer replaces a valid certificate with one that has expired or is not valid yet. The site keeps the valid one, and the message says so. Before, browsers refused the site until the files were right ([#124](https://github.com/sokmo-io/pitu/issues/124)).
- Pitu refuses a site with a port on which it listens itself, in the file and with `--listen` or `--listen-https`. Before, one request to such a site could take all connections of the server ([#127](https://github.com/sokmo-io/pitu/issues/127)).
- `pitu --check` refuses two addresses of which one receives the connections for the other, such as `[::]:80` and `127.0.0.1:80`. Before, it called the file valid and Pitu could not start with it on Linux ([#142](https://github.com/sokmo-io/pitu/issues/142)).
- The check reports a `directory_ca` that cannot be used.
- An `id` has at most 245 characters. Pitu could not save a certificate for a longer one.
- A pipe in place of the configuration file no longer holds up a reload, the renewal of certificates and the end of Pitu. A server reads only a plain file of at most 16 MiB, and `--check` still reads a pipe ([#130](https://github.com/sokmo-io/pitu/issues/130)).
- After a reload, the new `header_seconds` counts from the next request, and the new `idle_seconds` at the latest after its answer, also on open HTTP/2 connections. Before, those kept the old limits until they closed, and over HTTP/1.1 `header_seconds` counted one request late ([#131](https://github.com/sokmo-io/pitu/issues/131)).
- A request that begins together with the one before it has `header_seconds` to arrive, also with `visitor_engine = "hyper"`. Before, it could stay unfinished for `idle_seconds`.
- With `visitor_engine = "pitu-http"`, the rest of an HTTP/2 frame that Pitu does not use, such as `PRIORITY`, has to arrive within `header_seconds` too.
- With `visitor_engine = "hyper"`, each part of an HTTP/2 connection has its own `header_seconds`, however the bytes arrive. Before, a request could take over the time of the frame before it.
- Over HTTP/2, a request whose headers are still arriving is no longer ended by `idle_seconds`. It has its `header_seconds`, from the moment that Pitu can tell it from other frames.
- The redirect to HTTPS follows the order of the addresses in `https` after a reload. Port 443 still comes first, wherever it is in the list, and the guide says so now.
- A visitor of `www.example.com` needs one redirect and not two when `host` has capital letters.
- An upload over HTTP/2 no longer gets 408 because Pitu lets the visitor send nothing, as it does while a slow application holds many other uploads on the same connection. If that lasts for `stream_idle_seconds`, the answer is 504 ([#126](https://github.com/sokmo-io/pitu/issues/126)).
- With `visitor_engine = "pitu-http"`, that is so with 16 slow uploads on a connection too. Before, they left the others a window of 16 bytes, and those could get 408 ([#162](https://github.com/sokmo-io/pitu/issues/162)).
- A request counts for `max_connections` until its upload is over too, also when the application answers early, and a WebSocket counts until it ends. An application that has answered must take some more of the upload within `response_seconds`, and a client that sends the rest slowly is no longer cut off by the limits of the application ([#154](https://github.com/sokmo-io/pitu/issues/154)).
- A request that Pitu forwards always states the length of its body, or sends it in chunks, whatever its method is.
- With `visitor_engine = "pitu-http"`, a request over HTTP/2 keeps its place in `max_connections` until the last byte of its answer left or the request ended. Before, the place was free as soon as Pitu had read the answer. The connection to the application still goes back at that moment.
- With `visitor_engine = "pitu-http"`, each chunk of an HTTP/1.1 answer ends before the next one starts, even when a slow visitor pauses at the last byte of the data ([#100](https://github.com/sokmo-io/pitu/issues/100)).
- In `pitu-http` over HTTP/1.1, an answer whose wait was dropped keeps its last bytes, and `close()` still sends them. A refusal that has started leaves once, whichever call finishes it ([#100](https://github.com/sokmo-io/pitu/issues/100)).
- An upload that goes on after the answer is no longer ended by the limits for a connection without a request: `header_seconds` over HTTP/1.1, and `idle_seconds` over HTTP/2. With `visitor_engine = "pitu-http"`, `stream_idle_seconds` does not end it over HTTP/2 either. A client that sends the rest too slowly is still cut off ([#157](https://github.com/sokmo-io/pitu/issues/157)).
- With `visitor_engine = "pitu-http"`, the work for the headers of one request over HTTP/2 has a limit.
- With `visitor_engine = "pitu-http"`, `100 Continue` is left out over HTTP/2 when the answer is there already.
- With `visitor_engine = "hyper"`, an HTTP/2 connection that Pitu ends without waiting for its open requests always closes within 5 seconds.
- An issuer with its `directory` at a public address can no longer send Pitu to an address of this server or of a private network. An issuer inside your own network [works as before](docs/configuration.md#automatic-certificates).
- When the clock of the server was ahead and goes back, the next attempt to get a certificate waits for 30 hours at most.
- When Pitu has no room for another connection to an application, it closes one that nobody uses first.
- With `visitor_engine = "pitu-http"`, an HTTP/2 request with a scheme other than `http` or `https` never reaches the application, also when only `Host` names the host. With hyper it still does, because the h2 library does not pass the scheme on ([#152](https://github.com/sokmo-io/pitu/issues/152)).
- Fewer orders for certificates ([#129](https://github.com/sokmo-io/pitu/issues/129)). A restart goes on with the open order, remembers refused names, and finds a certificate that is in use already. A reload stops the order of a site or an issuer that is gone. A refused name puts off no renewal, and a `status.json` that cannot be written stops no order.
- After a reload that gives a name to another site, an HTTPS connection from before gets 421 for that name, also when the name redirects. A browser then opens a new connection and gets the certificate of the new site. Before, the open connection reached the new site with the certificate of the old one. Every other request on it goes on as before.
- A connection to an application belongs to one site. When a reload gives the port of one site to another, the new owner never uses a connection from before, and a request that still waits for the port gets 502. A reload that keeps the `id` and the `port` of a site keeps its connections.
- The connection to an application closes after an answer to `HEAD`, unless that says `Content-Length: 0`. With `application_client = "hyper"` it also closes after a 204 or 304 that announces a body, as it did before with `pitu-http`. A body that an application sends there by mistake never becomes the next answer.
- A reload to another `storage` folder uses the history of that folder. Until now Pitu kept the history of the earlier one, so an empty folder got no certificate before the next renewal, and a folder with a certificate got the wrong time for it. A certificate in the new folder that cannot be used is replaced too, and one that a refused name still needs moves along.
- When Pitu stopped before it had saved its new account, and the `email` setting changed before the next start, the issuer kept the earlier address. Now Pitu sends the one from the configuration, or removes it.
- When the `profile` setting changed while Pitu was stopped, an open order still led to a certificate with the earlier profile. Now Pitu begins a new order and asks for every name again. An order that an earlier version saved goes on.
- Pitu makes no order that it cannot save. Until now a full disk could cost another order with each restart.
- If a reload cannot open the new public folder, the site keeps its last port and folder together. Before, it could serve new pages with old styles and scripts ([#227](https://github.com/sokmo-io/pitu/issues/227)).

### Docs

- [RFC 0011](docs/rfcs/0011-access-logs.md), a draft, proposes the access log: one line for each request, what stays private and what happens when the disk is full. The plan no longer says that it follows a format of the Sokmo panel, which reads no such log today ([#18](https://github.com/sokmo-io/pitu/issues/18)).
- [RFC 0003](docs/rfcs/0003-pitu-http.md#how-to-judge-p99) now gives p99 a 5% margin. The published comparisons say “Not decidable” when the median is within the limit but the range goes above it ([#220](https://github.com/sokmo-io/pitu/issues/220)).
- [RFC 0008](docs/rfcs/0008-public-files.md) has the reasons behind files from the public folder.
- [RFC 0009](docs/rfcs/0009-php-fpm.md) says how Pitu talks to PHP-FPM, and what the next two steps are.
- How [cores share the work](docs/architecture.md#cores), and why Pitu does not use `SO_REUSEPORT`.
- A [documentation index](docs/README.md), a [getting started guide](docs/getting-started.md), a [configuration reference](docs/configuration.md) and a [roadmap](docs/roadmap.md) with an issue for each piece of work.
- The README says what works today and how to try it.
- Rules for coding agents in [AGENTS.md](AGENTS.md).
- The comparison with nginx matches its releases up to 1.31.11.
- A [plan for phase 1](docs/plans/phase-1.md) in 17 slices.
- [RFC 0004](docs/rfcs/0004-site-settings.md) defines the settings for limits, trusted proxies, paths, access rules, rate limits, responses and maintenance.
- [RFC 0002](docs/rfcs/0002-engine.md) chooses hyper with rustls as the engine, with a [comparison of the two prototypes](docs/research/engine-prototypes.md) as evidence, including a preliminary benchmark on one Mac.
- A [survey of existing servers](docs/research/existing-servers.md) and a [feature inventory](docs/features.md) for Pitu.

## [0.0.1](https://crates.io/crates/pitu/0.0.1)

### Added

- A placeholder crate to reserve the `pitu` name on crates.io.
