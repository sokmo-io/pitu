# RFC 0009 — PHP sites through PHP-FPM

**Accepted**, 26 December 2026 · Issue: [#39](https://github.com/sokmo-io/pitu/issues/39) · Builds on: [RFC 0008](0008-public-files.md)

## Problem

Most PHP applications run on PHP-FPM, which speaks FastCGI and not HTTP. Pitu has to talk to it without a second web server in between. PHP-FPM is not like an application that listens on a port: **one PHP process serves one connection at a time**, there are often only four or eight of them, and whoever can open its socket can run code as the site.

## Settings

```toml
[[sites]]
host = "shop.example.com"
public = "/srv/shop/current/public"
php = { socket = "/run/shop.sock" }
```

`php` takes the place of `port`, and needs `public`. `socket` is the whole path of a Unix socket. There is no TCP, because FastCGI has no login. It is a table, so that a later step can add the number of processes.

**Only `index.php` of the public folder runs, and that name is no setting.** `/other.php` and `/index.php/x` go to `index.php` too, with the address in `REQUEST_URI`. Pitu never sends `PATH_INFO`, so PHP has nothing to guess from. An application with many PHP files, such as WordPress, needs a second kind of site, which is a later step.

The path of `index.php` is the real one, found when the folder was opened at the reload. PHP never sees `current`, so a request that began before a switch loads all its files from the release where it began.

**A program and its socket stay together.** Each pool can have a user, a version of PHP and settings of its own. If a reload cannot use the new folder, the site keeps the last one with the socket that belongs to it, as long as `index.php` is still there. If it is not, the site answers with 502, and only its files go on. An old program never runs at a new socket.

**The socket decides as whom PHP runs.** Pitu may open the sockets of all sites. If the user of one site could change the way to its socket, a link to the socket of another site would be enough to run code as that one. So each folder and link on the way has to belong to root or to the user of Pitu, and nobody else may write in these folders, not even a group. That also refuses `/tmp`, and `/run/php` of Ubuntu and Debian, which belongs to `www-data`. A socket below `current` works only where root or Pitu owns the releases.

Pitu looks at the way at the start and at a reload, and follows its links then, together with the folder. It looks at the way once more after it opened the folder. If a deploy moved a link in between, it begins again, up to three times, and then the site keeps its last pair. It does not notice a deploy and its rollback that both happen during this one look, because the way is the same again after them. Nobody else can change such a way afterwards, so there is no second look at each connection. PHP-FPM can be away at that moment, so the socket may be missing. A folder may not, because whoever makes it decides whose it is. Something else in place of the socket, such as a plain file, is refused. If the way breaks the rule, the log and `pitu --check` name the first place that does. The site then keeps its last program and socket if the way to that one is still good, and answers with 502 if not.

**A socket that belongs to another site now gets nothing any more.** Pitu looks at the settings of the moment before it connects and again before the first byte, as it does for a port. Between that second look and the first byte, a reload on another core can still win, for a port too. Only a lock around each reload and each first byte would close that gap of some microseconds, and every request would pay for it. The request then takes the new program and socket of its own site, or ends with 502. A pair that the site kept ends too when another site gets its socket.

## A new connection for each request

PHP-FPM keeps a connection open if the web server asks for it. Then the process waits for the next request on it and serves nobody else. With as many quiet connections as processes, the site stands still. So Pitu asks for no such thing, and connects for each request.

| Rule | Why |
| --- | --- |
| Connect only when there is something to send, and send the head and the first part of the body at once | A connection that says nothing holds a process for five seconds. |
| Collect a body of up to 64 KiB first, or refuse it with 503 when there is no room | A form that arrives slowly would hold a process for all of that time, and PHP would run one that breaks off without the rest of it. |
| Close the sending side after the last byte of the request | At the end, PHP waits until the web server has closed. With this it goes on at once, also with work after the answer. |
| Read ahead for a slow visitor, up to 512 KiB for a request | PHP is done as soon as Pitu has the answer. A larger answer holds its process until less than that is left. |
| Hold at most about 32 MiB of bodies and of answers read ahead for the whole server, and read no answer ahead above 24 MiB | An answer can wait at PHP, and a form cannot. So slow readers do not take the room of the forms, however many there are. |
| Take the first part of a body above that limit too | A form in one piece needs PHP only for a moment. Without this, some hundred slow forms would refuse the forms of everybody. It is at most 64 KiB for each open request, so with the default of 10,000 for `max_connections` never more than 625 MiB, and that only if PHP takes none of them. |
| Give a part of an answer to a visitor who asks for one, whatever the limits say | Otherwise nothing would go on. It has a count of its own until it has left, as has what PHP sends together with the head. That is at most about 64 KiB for each open request, or some more with hyper. The more of it there is, the less is read ahead, and it never takes the room of the forms. |

## What PHP gets

A fixed list of names, and each header as `HTTP_…`. The [reference](../configuration.md#what-php-gets) has all of them.

1. **`Proxy` never becomes `HTTP_PROXY`,** which some programs take for their own setting.
2. **A header with `_` in its name is left out,** because it would look like the one with `-`.
3. **Every name from outside begins with `HTTP_`.** So no visitor can set `SCRIPT_FILENAME`, or `PHP_VALUE` and `PHP_ADMIN_VALUE`, which change the settings of PHP.
4. **A length has one byte up to 127 and four from 128,** for names and for values. The length and the content of a value come from one copy of it.
5. **Repeated headers are joined,** each without the spaces and tabs around it: with `; ` for `Cookie` and `, ` for the others.
6. **A name with its value never crosses two records.** FastCGI allows it, but PHP then closes the connection. A pair that does not fit into one record gets a 431.
7. **Who the visitor is comes from one place.** `REMOTE_ADDR`, `HTTPS`, `REQUEST_SCHEME` and `SERVER_PORT` say the same as the headers of Pitu: what the connection says, or what a [trusted proxy](../configuration.md#trusted-proxies) states. `REMOTE_PORT` is left out behind such a proxy, because the port of its connection is not the one of the visitor.

## The answer

The head has a `Status`, or it is a 200. A status below 200, a `Transfer-Encoding`, a head without an end or a record that is not allowed is a 502. A script that writes more than its own `Content-Length` says loses the rest, because it would look like the next answer. After `HEAD`, 204 and 304 nothing of a body is passed on.

**A good end is the `Content-Length` that the script announced, or without one the end that PHP-FPM reports.** If the connection closes before that, the visitor's connection or stream is cut, and nobody takes a part for the whole. HTTP/1.0 is the exception: without a length, an answer there ends with its connection, whether that is good or not. Pitu does not hold such an answer back to count it. Pitu does not wait for the report after an announced length: the visitor has everything, and PHP reports the end only after the work that a script does behind its answer. So a script that dies in that work does not change the answer.

**That work has `stream_idle_seconds` from the answer on,** and not `response_seconds`, which is for a request that PHP does not read to its end. When Pitu stops, it waits for such work as for a visitor, within the same 30 seconds. The visitor has everything by then, so the request no longer counts for `max_requests_per_ip` or `max_connections`. Its connection to PHP still counts.

What PHP writes as an error goes to the log of Pitu with the name of the site, at most 8 KiB for each request, and never to the visitor.

## Sent once

**After the first byte of a request has left, Pitu never sends it again,** also not a `GET`. When a connection breaks, nobody can say whether the script ran.

As long as connecting fails, nothing was sent. So a request of any method waits while there is no socket, nobody listens or its queue is full. All its attempts together have `restart_wait_seconds`, also when PHP-FPM takes a connection in between and closes it before the first byte. No attempt begins after that time.

The first attempt goes to the release where the request began, also when a reload came while its body arrived. If that attempt fails or the socket belongs to another site, the next one takes the folder and the socket from the settings of that moment, always both together.

## Uploads

**In this step, a body of more than 64 KiB streams to PHP while it arrives.** That has two faults, and a file on the disk will repair both in the next step:

- **It holds a process for as long as it takes.**
- **If the visitor breaks off, PHP runs the script all the same,** with a part of the body or none, and no error. Pitu closes the connection without the empty record that ends a body, but PHP does not tell the two apart. The guide says how a script can: the body is shorter than `CONTENT_LENGTH`.

**A larger body without a length gets a 411 in this step.** PHP reads only as many bytes as `CONTENT_LENGTH` says, and would see an empty form. When the body goes through a file, Pitu knows its length, and the 411 goes away again. So nothing else may depend on it.

## Next

- **Large uploads through a file**: in a folder of Pitu's own that nobody else can read, with a limit for the whole server, a clear answer when the disk is full, and nothing left behind after a crash. Sokmo offers Pitu for PHP sites only after this.
- **`processes`**, the size of the pool: a short queue in order, `/up` first, and a 503 with `Retry-After` that names the reason in the log.
- **A second kind of site** for applications with many PHP files.
