# PHP sites

Pitu can talk to PHP-FPM itself, so a Laravel site needs no second web server. Pitu sends the files of the `public` folder, and PHP answers the rest.

```mermaid
flowchart LR
    visitor[Visitor] --> pitu{"Is there a file<br/>with this name?"}
    pitu -->|yes| file["Pitu sends it"]
    pitu -->|no| fpm["PHP-FPM runs<br/>public/index.php"]
```

**This is a first step, and not for production.** Pitu does not know yet how many processes there are, so it cannot put requests in order when all of them are busy.

## Turn it on

Write `php` in place of `port`, with the socket of the PHP-FPM pool, and the public folder:

```toml
[[sites]]
host = "shop.example.com"
public = "/srv/shop/current/public"
storage = "/srv/shop/shared/storage/app/public"
php = { socket = "/run/shop.sock" }
```

The socket is `listen` in the file of the pool. Pitu needs the right to open it, and nobody else should have it, because **whoever can open the socket can run code as the site**:

```ini
[shop]
user = shop
group = shop
listen = /run/shop.sock
listen.owner = shop
listen.group = pitu
listen.mode = 0660
```

**Do not use `/run/php` on Ubuntu and Debian.** It belongs to `www-data` there, and Pitu [refuses such a place](#the-socket-is-not-used). `/run` itself belongs to root.

[Reload Pitu](reload.md), and look at the log. If the folder has no `index.php`, there is [a line](#when-it-does-not-work) and the site answers with 502.

## Only index.php runs

PHP gets every request without a file, and always runs `index.php` of the public folder. So `/other.php` runs nothing of its own: `index.php` sees the address and decides, as Laravel and Symfony expect it. An application with many PHP files, such as WordPress, does not work this way yet.

PHP gets the usual names in `$_SERVER`. [All of them](../configuration.md#what-php-gets) are in the reference. `REMOTE_ADDR` is the visitor and `HTTPS` says what that one used, so Laravel needs no setting for trusted proxies here. If Cloudflare or another proxy stands in front of Pitu, tell [Pitu whom to believe](proxies.md).

## After each deploy

**End the deploy with a reload of Pitu**, after `current` points at the new release:

```sh
sudo systemctl reload pitu
```

Pitu gives PHP the real path of the release, such as `/srv/shop/releases/7/public/index.php`. So the cache of PHP cannot mix up two releases, and PHP-FPM needs no reload for a new one. A request that began before the reload ends with the old release, so keep that for as long as your longest request.

Links to the socket work in the same way, also when the socket itself is a link: Pitu follows them only at a reload, and does not notice one that you move without it. So with a pool for each release, the old program never meets the new pool. A socket below `current` is possible only if all folders on the way belong to root or to the user of Pitu.

If the new release has no `index.php`, the log says so, and the site stays with the last release and its socket. That works only while the last release is still there. So delete old releases after the reload, and not before it.

## Uploads

**PHP hears of a request when all of its body is there.** So a slow upload holds no process, and one that breaks off never starts the script. Up to 64 KiB wait in memory. A larger body goes into a file in `/var/lib/pitu/uploads`, which only Pitu can read.

You have nothing to set up for that. The disk needs room:

- All uploads together take at most half of what is free, and one visitor a quarter. About 1 GiB always stays free.
- Without room, a larger body gets a 503, and [the log](#when-it-does-not-work) says why. Small forms, pages and files go on.
- PHP writes the files of a form to a folder of its own (`upload_tmp_dir`) while it reads them. So for a moment they are on the disk twice.

The files have no name while they are in use, so the folder looks empty, and nothing stays there after a crash. `df` counts them all the same. `sudo lsof +L1` lists them.

`--uploads <folder>` names another folder, for example on a larger disk. It has to belong to the user of Pitu, with mode 0700. With [the service of the guide](server.md#4-add-the-service), add the folder to `ReadWritePaths` too.

PHP has limits of its own. For larger uploads, raise `upload_max_filesize` and `post_max_size` too, next to [`body_mib`](limits.md).

## Event streams and slow pages

Whatever PHP writes goes to the visitor at once, so event streams work without a setting. PHP itself can hold text back: call `flush()`, and look at `output_buffering`. An open stream holds a process for as long as it lasts. For many of them, use a server for WebSockets such as [Reverb](websockets.md).

When a visitor reads slowly, Pitu takes up to 512 KiB of the answer ahead. So for most pages the process is free for somebody else at once. A larger answer, such as an export, holds its process until less than that is left. Let Pitu send large files [from a folder](files.md) where you can.

An answer is complete when the visitor has as much as its `Content-Length` says, or without one when PHP-FPM reports the end. If PHP dies before that, the visitor sees a broken answer and never a part that looks whole. Only HTTP/1.0 cannot tell the two apart when there is no `Content-Length`, because there an answer simply ends with its connection. So a script that makes files for old programs should say the length. If PHP dies later, in its work after the answer, the visitor notices nothing.

Such work has up to `stream_idle_seconds` after the answer, an hour if you change nothing. When Pitu stops, it has the same 30 seconds as an open request. After that Pitu closes the connection, and PHP stops the script when it writes next. A script that calls `fastcgi_finish_request()` first does not need Pitu any more, so neither limit counts for it.

When a visitor leaves, Pitu closes the connection to PHP at once. PHP notices that only when it writes, so a script that works without a word goes on until its next output or its end. `request_terminate_timeout` in the file of the pool limits that.

## When it does not work

| The log says | What to do |
| --- | --- |
| PHP-FPM does not listen on its socket | Is PHP-FPM running? Compare `socket` with `listen` in the file of the pool. |
| Pitu has no right to open the socket of PHP-FPM | Look at `listen.owner`, `listen.group` and `listen.mode` in the file of the pool. |
| the socket or the public folder with its index.php cannot be used | The line of the last reload says why. `index.php` has to be a file, and not a link, and `socket` has to lead to a socket. |
| every process of PHP-FPM is busy, and its queue is full | The pages are too slow, or `pm.max_children` is too small. |
| the disk has no room for a large body … | Make room on the disk with `/var/lib/pitu/uploads`, or [use another one](#uploads). |
| Pitu could not keep a large body on the disk … | The line of the last start or reload says what is wrong with the folder. If there is none, the disk fails or hangs. |
| PHP wrote: … | An error or a warning of the script. |

[Every message](../configuration.md#when-a-request-fails) is in the reference.

### The socket is not used

```text
Site shop: the socket "/run/php/shop.sock" is not used: "/run/php" belongs to user 33. Each folder and link on the way to a socket has to belong to root or to the user of Pitu, and nobody else may write there. The site answers with 502 until a reload finds this solved.
```

The line names the first place that breaks the rule. Here the user 33, `www-data`, owns the folder of the socket. **The socket decides as whom PHP runs.** Whoever can write in its folder can put a link to the socket of another site there, and then runs code as that site.

Give the pool a socket in `/run`, or in a folder of root that nobody else can write in, and compare it with `socket`. If others may write in a folder that belongs to root, take that right away with `chmod go-w`.

`pitu --check` finds this before a reload. Run it as the user of Pitu, because the folders of that user are fine too:

```sh
sudo -u pitu pitu --check /etc/pitu/pitu.toml
```

## Next

- [Files from the public folder](files.md) has the rules for files and uploads.
- [RFC 0009](../rfcs/0009-php-fpm.md) has the reasons.
