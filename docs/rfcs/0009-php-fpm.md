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

`php` takes the place of `port`, and needs `public`. `socket` is the whole path of a Unix socket. There is no TCP, because FastCGI has no login. It is a table, because the [number of processes](#the-queue) belongs to it.

**Only `index.php` of the public folder runs, and that name is no setting.** `/other.php` and `/index.php/x` go to `index.php` too, with the address in `REQUEST_URI`. Pitu never sends `PATH_INFO`, so PHP has nothing to guess from. An application with many PHP files, such as WordPress, needs a second kind of site, which is a later step.

The path of `index.php` is the real one, found when the folder was opened at the reload. PHP never sees `current`. Once Pitu has looked for a public file, the request keeps the path and lets go of the open folder. [Keep the old release in place](../guides/php.md#after-each-deploy) until its last script has finished, including work after the answer.

**A program and its socket stay together.** Each pool can have a user, a version of PHP and settings of its own. If a reload cannot use the new folder, the site keeps the last one with the socket that belongs to it, as long as `index.php` is still there. If it is not, the site answers with 502, and only its files go on. An old program never runs at a new socket.

**The socket decides as whom PHP runs.** Pitu may open the sockets of all sites. If the user of one site could change the way to its socket, a link to the socket of another site would be enough to run code as that one. So each folder and link on the way has to belong to root or to the user of Pitu, and nobody else may write in these folders, not even a group. That also refuses `/tmp`, and `/run/php` of Ubuntu and Debian, which belongs to `www-data`. A socket below `current` works only where root or Pitu owns the releases.

Pitu looks at the way at the start and at a reload, and follows its links then, together with the folder. It looks at the way once more after it opened the folder. If a deploy moved a link in between, it begins again, up to three times, and then the site keeps its last pair. It does not notice a deploy and its rollback that both happen during this one look, because the way is the same again after them. Nobody else can change such a way afterwards, so there is no second look at each connection. PHP-FPM can be away at that moment, so the socket may be missing. A folder may not, because whoever makes it decides whose it is. Something else in place of the socket, such as a plain file, is refused. If the way breaks the rule, the log and `pitu --check` name the first place that does. The site then keeps its last program and socket if the way to that one is still good, and answers with 502 if not.

**A socket that belongs to another site now gets nothing any more.** Pitu looks at the settings of the moment before it connects and again before the first byte, as it does for a port. Between that second look and the first byte, a reload on another core can still win, for a port too. Only a lock around each reload and each first byte would close that gap of some microseconds, and every request would pay for it. The request then takes the new program and socket of its own site, or ends with 502. A pair that the site kept ends too when another site gets its socket.

## A new connection for each request

PHP-FPM keeps a connection open if the web server asks for it. Then the process waits for the next request on it and serves nobody else. With as many quiet connections as processes, the site stands still. So Pitu asks for no such thing, and connects for each request.

| Rule | Why |
| --- | --- |
| Connect after the request is complete. Offer the head and the first body record in one write, including the empty record at the end if the body fits. | A connection that says nothing holds a process for five seconds. The socket can take fewer bytes, and a body record holds at most 65,535 bytes. |
| Collect the whole body first, up to 64 KiB in memory and a larger one [in a file](#uploads) | A form that arrives slowly would hold a process for all of that time, and PHP would run one that breaks off without the rest of it. |
| Close the sending side after the last byte of the request | At the end, PHP waits until the web server has closed. With this it goes on at once, also with work after the answer. |
| Read ahead up to 512 KiB per request. Take another part only while the site holds less than three times the room still free below 24 MiB | PHP is done as soon as Pitu has the answer. A larger answer holds its process until less than that is left. One site on its own stops at about 18 MiB, so 36 slow visitors with a full 512 KiB each leave room for other sites. An answer without room goes on when its visitor takes a part, and looks for room every 100 ms. A reload keeps the count with the `id` of the site, even if its socket changes. |
| Hold at most about 32 MiB of bodies and of answers read ahead for the whole server, and read no answer ahead above 24 MiB. Without room, a small body gets a 503 and a large one goes to its file sooner | An answer can wait at PHP, and a form cannot. So slow readers do not take the room of the forms, however many there are. |
| Take the first part of a body above that limit too | A form in one piece needs PHP only for a moment. Without this, some hundred slow forms would refuse the forms of everybody. It is at most 64 KiB for each open request, so with the default of 10,000 for `max_connections` never more than 625 MiB, and that only if PHP takes none of them. |
| Give a part of an answer to a visitor who asks for one, whatever the limits say | Otherwise nothing would go on. It has a count of its own until it has left, as has what PHP sends together with the head. That is at most about 64 KiB for each open request, or some more with hyper. The more of it there is, the less is read ahead, and it never takes the room of the forms. It does not count for a site, so some 400 slow visitors of one site can still leave the others no room to read ahead. |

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

**Pitu looks for the program first.** A site without one gets its 502 before anybody sends a file for nothing.

**PHP hears of a request when all of its body is there** and the visitor has ended the request. Over HTTP/2 these are two steps, and one byte more would make the request [malformed](https://www.rfc-editor.org/rfc/rfc9113.html#section-8.1.1). Up to 64 KiB wait in memory, and a larger body goes into a file on the disk. So a slow upload holds no process, a broken one never starts the script, and Pitu knows the length of each body before PHP asks for it. A body without a `Content-Length` needs no 411.

| Question | Answer |
| --- | --- |
| Where? | In `/var/lib/pitu/uploads`, next to the certificates. `--uploads <folder>` names another one, as `--certificates` does, for a server with a second disk. It is no setting of a site. |
| Who can read it? | Only the user of Pitu. Pitu makes the folder with mode 0700 and each file with 0600. It refuses a folder that belongs to somebody else or that others can open, so also `/tmp`. It keeps the folder open and makes each file below it, so nobody can put another folder in its place later. |
| What is in a name? | The number of the process and a counter. Nothing of the visitor, the address or the name of an uploaded file. |
| What stays after a kill or a power cut? | **A file has a name only for the moment between two calls of the system.** After that the system frees it as soon as Pitu closes it or ends, however that happens. A power cut can bring the name back, because the disk may have written only the first of the two steps. So Pitu removes files with such names when it starts and at a reload. Nothing else in the folder is touched. |
| How much together? | At most half of the space that is free without the uploads, and **about 1 GiB always stays free**. Up to four parts of 64 KiB can be written at the same moment, and each looks at the space before the others are on the disk. |
| How much for one visitor? | Half of that, so a quarter of the free space, over all sites. |
| When is it counted? | With each part that is written, so a visitor who only announces much takes no room from anybody. A body that announces more than there is room for is refused before the rest of it is read. |
| What does the visitor see without room? | A 503 at once, and the log says whether the disk or this visitor was the reason. Bodies up to 64 KiB, pages and files go on, because they need no room there. |
| And if the disk fails or hangs? | A 503 too, after 30 seconds for one part at the latest, or `stream_idle_seconds` if that is less. Uploads have threads of their own, so they hold up nobody who loads a file. A start and a reload wait 5 seconds for the folder and then go on without it. |

**There is no setting for these numbers.** A fixed size would be too small for one server and would fill the disk of another. What is free is known at each moment.

**`body_mib` is still the limit for one request,** and now nothing of a larger body reaches PHP, with or without a length. A site that allows 10 GiB also needs four times as much free space for it. PHP writes the files of a form to a folder of its own while it reads them, so for a moment they are on the disk twice.

**A slow visitor** has to send 500 bytes per second, as everywhere. Such an upload costs an open file and its bytes on the disk, and no process. So a server with a PHP site needs three open files for each connection and not two. Many visitors together can still use up the half for uploads. Then larger bodies get a 503 until some of them end, and everything else works.

**A reload** changes nothing for a body that is on its way: it keeps the `body_mib` and the release with which it began. Then the rules of [Sent once](#sent-once) hold. **A stop** gives it the 30 seconds that every open request has. After that the visitor's connection closes, and PHP hears nothing of it.

**Two cases are left in which PHP sees a part.** The disk cannot read back what it took, or not in time, while PHP already reads. Or PHP takes the body so slowly that the visitor hears a 504 or leaves before the end. From then on Pitu sends nothing more, and it ends the request without the empty record that ends a body. That is also so if PHP answered before it had the whole form and the visitor leaves while Pitu still has a part of the answer. If all of the answer is with the connection of the visitor, Pitu cannot see that, and sends the rest. The visitor gets a 503 or a 504, or an answer that breaks off if PHP had begun one. PHP does not tell the two apart, so a script that must be sure compares the length with `CONTENT_LENGTH`.

## The queue

```toml
php = { socket = "/run/shop.sock", processes = 8 }
```

**`processes` is `pm.max_children` of the pool,** from 1 to 1,000. With it, Pitu sends PHP-FPM only as many requests as there are processes, and the others wait in Pitu, in order. Without it, Pitu has no queue: every request goes to PHP-FPM as soon as its body is there, and waits in the queue of the system. All that this page says before this section holds for both, also the [early 502](#uploads). Pitu cannot read the number from PHP-FPM, so there is no default. `pitu --check` refuses a number outside the range, and two sites with the same path and different numbers.

**Two paths can lead to one socket,** through a link. Pitu sees that only when it looks at the disk. If the numbers differ then, or one site has none, `--check`, the start and each reload say so. The smallest number counts for all of these sites, because the processes are the same ones.

There is no other setting. The numbers below follow from `processes`, or are the same for everybody.

| Question | Answer |
| --- | --- |
| What does the number count for? | For the socket, and not for the site, because the processes belong to the pool. Two sites with one socket share it. |
| When does a request join? | When all of its body is there. A slow upload has no place in the queue. |
| Who is next? | **Visitors take turns.** Each has a line of its own, and Pitu takes the first request of one line after the other. A visitor with one request passes one with a hundred. A visitor is the same as for `max_requests_per_ip`: the true address behind a proxy that the site trusts, and with IPv6 the whole /64 network. |
| How many wait? | 64 for each process. The time in a full queue is then 64 times the time of a page, however large the pool is. |
| And when it is full? | The visitor with the longest line loses the newest request of it, if the new one belongs to somebody with a shorter line. PHP never saw that request. So one address cannot fill the queue for the others. |
| Where is the body of a request that waits? | In memory or on the disk, and it counts for the [limits](#uploads) there until PHP has it. The queue adds no room of its own. |
| How long? | 10 seconds. After that most visitors are gone. |
| What does a visitor see who waited for nothing? | A 503 with `Retry-After: 10`. The [log](../configuration.md#when-a-request-fails) distinguishes a full queue from a wait of 10 seconds. Each gets one line in a burst and then a count for each minute. |
| A visitor who leaves the queue? | The request is dropped, and PHP never hears of it. |
| A reload? | Everybody keeps their place if the socket stays, and a new number counts as soon as the new configuration does. If the site has another socket now, a request that waits stays with the release where it began. It moves to the queue of the new socket when the old one belongs to another site or is gone, and its 10 seconds go on. If nobody else has the old socket and its last processes are still busy, Pitu learns that it is gone only at the next turn, so somebody can wait there until the 10 seconds are over. |
| A reload that sets `processes` for the first time? | Uploads that began before it go to PHP without a turn, and so do not count. That is over when the last of them is. |
| A release that cannot be used? | The site keeps the last program, its socket and the number for that socket. |
| A socket that comes back, as after a step back to the last release? | It has the same queue for as long as one request still uses it. |
| Too much for a long time? | The oldest request still goes first in each line. With the newest first, more of the answered ones would be fast, and those who waited longest would get the 503. |
| A stop? | The queue goes on within the 30 seconds that every open request has. Nobody waits for a script whose visitor left. Its place is free when its core is done, so another core can send a request a little early. That one waits in the queue of the system. |
| PHP-FPM is away, as in a restart? | That is no full pool. Such a request gives its place back while it waits for `restart_wait_seconds`, as without a queue, and joins again when it can connect. |

### What Pitu can see

**On a successful request, Pitu gives the place back when PHP-FPM reports the end of the request.** A script can send all the bytes of its announced `Content-Length` and still hold its place until then.

When a visitor leaves, or the time for the answer is over, PHP does not notice before it writes. So Pitu keeps such a connection until the first byte or the end, for at most `response_seconds` more, and then closes it. It only listens there: no more of the request leaves, or PHP could still do what the visitor heard had failed. Without that, somebody who presses reload again and again would fill the pool, and Pitu would call it empty.

**These connections have open files of their own.** Pitu sets aside one for each process of each socket, and one for the request in front, beside the three for each connection of a visitor. It keeps no more than that. Two different paths to one socket are counted as two sockets here, because the limit is checked before the paths are followed. After a reload there can be more, from an old socket or a larger number. Then Pitu closes the ones that are too many, and their places are free although PHP may still be at work. Only a script that works on after its whole answer is never cut off for that.

**If the disk fails while PHP reads a form,** Pitu closes the connection at once and gives the place to the next request. PHP can still be busy with the part that it has, so that request may wait in the queue of the system.

**A visitor whose dropped requests hold half of the processes gets no further one,** and with one to three processes that begins at the first. PHP works on for these requests, so somebody could open and drop slow pages one after the other and keep everybody else away, without one request in the queue. The next request of that visitor waits until PHP ends enough of them, also while a process is free. The others pass. This is no limit for requests that are at PHP already: whoever has all processes and drops all of these requests at once holds them until PHP ends them, as with pages that they wait for.

**It cannot see work after `fastcgi_finish_request()`.** Laravel calls that for every answer, and `defer()` and the end of each middleware run after it. PHP-FPM reports the end of the request then and closes the connection, and nothing tells Pitu that the process is still busy. With one process, the next request can wait at the socket while the one after it waits in Pitu. The usual time limits still apply. A public file needs no PHP process, but `/up` can wait behind requests already at the socket.

### `/up` first

Laravel answers `/up` for whoever checks the site. **One such request at a time goes to PHP-FPM although all processes are taken.** Pitu has nobody else waiting there, so it gets the next process that is free. No process is held back for it: with four processes that would cost a quarter of the site, and with one process the whole.

This place is no way to get in front:

- Only `GET` and `HEAD` for exactly `/up`, without a query and without a body.
- One at a time for each pool. A second one stands in the queue like any other request.
- So a flood of them takes at most one process more than its turn, and the others are in line behind it.

### A wrong number

Pitu cannot check `processes`, and somebody will change the pool and forget the file. That must break nothing:

- **Too large:** the requests above `pm.max_children` wait in the queue of the system, as without `processes`. Only their order is lost.
- **Too small:** some processes have nothing to do. Requests wait longer than they must, and the 503 of a full queue comes earlier.

### What stays unfair

- One visitor who waits for slow pages can hold all processes until they end. The turns begin when the next one is free.
- Visitors behind a proxy that the site does not name are one visitor for Pitu. They share one line, and what they dropped counts together.

## Time in the PHP queue (proposal)

**Measure the wait for a turn in Pitu.** A local socket cannot tell Pitu when a PHP process starts the script. Even with a turn, a request can wait in the system while a process finishes work after its last answer.

In [`Gateway::ask`](../../crates/pitu/src/server/php.rs), the upload is complete. For a pool with a queue, `Gateway::turn` reads a monotonic clock just before [`Turns::admit`](../../crates/pitu/src/turns.rs). Stop timing when Pitu gets a turn, the queue refuses or displaces the request, the wait expires or a reload makes it leave that queue. A reload that leaves it in place keeps the clock running. Add the intervals across retries and changes of socket, as `Queueing::waited` already does for the ten-second limit. Leave out connecting, pauses during a restart and the work of PHP.

**Count the request once**, even if the visitor leaves. Cancellation while waiting skips the addition after the wait today. Keep the start of the open interval with the request and close it on cancellation too. An immediate admission or refusal adds zero to the reported wait. Leave the existing time limit calculation alone. With no attempt at a Pitu queue, report `null` and take no sample.

**One access line.** Add `php_wait_us` in whole microseconds to the [proposed access log](0011-access-logs.md#where-the-time-went). In this example, shown in part, the visitor waited 80 ms for a turn and another 250 ms between attempts.

```json
{"site":"shop","status":200,"end":"complete","duration_us":410000,"queue_us":330000,"php_wait_us":80000}
```

`queue_us` includes both waits. Adding the two fields would count the turn twice. Keep the existing failure messages for a full queue and an expired wait.

**Site numbers and cost.** Use the [site histogram](0013-metrics.md#series) pattern for `pitu_php_wait_seconds` with the same bounds, sum and count. Charge the original site id even when sites share a pool. Reuse the two clock readings and the first poll of each attempt. Keep one optional total per request. Cancellation during a wait needs one final reading. With metrics on, add the total to the sum and increment one bucket on the worker's site row. Derive the count from the buckets. The log writer formats one more field. With both off, skip the extra accounting.

**What to check.** If the share waiting over 100 ms rises, check slow scripts and long event streams, then compare `processes` with `pm.max_children` before adding capacity. If only `queue_us` rises, check for restarts. A low wait and a long time to first byte can still mean a busy pool.

## Next

- **How long requests waited** for a process, in the log and the numbers of a site, as [proposed above](#time-in-the-php-queue-proposal).
- **A second kind of site** for applications with many PHP files.
