# Files from the public folder

Pitu can send the files in the `public` folder of a site itself: styles, scripts, pictures and uploads. The application then has more time for pages, and the files are still there while it restarts.

```mermaid
flowchart LR
    visitor[Visitor] --> pitu{"Is there a file<br/>with this name?"}
    pitu -->|yes| file["Pitu sends it"]
    pitu -->|no| app["The application<br/>gets the request"]
```

## Turn it on

Add the folder to the site. If visitors can upload files, name the folder of the uploads too:

```toml
[[sites]]
host = "shop.example.com"
port = 8002
public = "/srv/shop/current/public"
storage = "/srv/shop/shared/storage/app/public"
```

Pitu answers `/storage/…` from `storage`. It never looks in `public/storage`, which is a link that `php artisan storage:link` makes, and follows no other link inside the folder. Without `storage`, the application gets these requests.

[Reload Pitu](reload.md), and look at the log. A folder that Pitu cannot use has [a line there](#when-a-folder-is-not-used).

## After each deploy

**End the deploy with a reload of Pitu**, after `current` points at the new release:

```sh
sudo systemctl reload pitu
```

Without the service it is `pkill -HUP pitu`. Pitu opens the folder at the reload, and not again for each request. So no request gets files from two releases, and a download that began before the reload ends with the file of the old one. If you forget the reload, Pitu goes on with the old release. When that is deleted, every request goes to the application. A command that switches the release by itself comes with [#15](https://github.com/sokmo-io/pitu/issues/15).

### Pages that are open during a deploy

A page that a visitor opened before the deploy can ask for its scripts and styles later, for example after a click. The new release has files with other names, so the page would stand still. Give the new release the files of the one that is live, just **before** `current` moves. Set `new` to the full path of the new release:

```sh
cd /srv/shop
find "$new/public/build/assets" -maxdepth 1 -type f -printf '%f\n' > "$new/build-files"
if [ -f current/build-files ]; then
    (cd current/public/build/assets &&
        xargs -d '\n' -a ../../../build-files cp --link --update=none -t "$new/public/build/assets" --)
fi
```

`build-files` names what the build made itself, so each release gets the files of one release before it, and they do not pile up. The links take no space, and a file of the new release always stays. It works from the second deploy on. **Do it only for `build/assets`,** where another content has another name.

## Which requests get a file

A request gets a file if it is a `GET` or `HEAD` and the file is there. The application gets every other request, and every WebSocket. A `GET` with a body goes to the application too.

| Request | Who answers |
| --- | --- |
| `/css/app.css`, and the file is there | Pitu |
| `/sitemap.xml` or `/invoices/12.pdf`, and there is no such file | The application. It can make the file itself, also a part of it. |
| `/login`, `/` or anything without an ending such as `.css` | The application. Pitu does not even look. |
| `/storage/photo` or `/.well-known/…`, with or without an ending | Pitu, if the file is there |
| `/folder/` | The application. Pitu looks for no `index.html` and never lists a folder. |
| A name that begins with a dot, or a PHP file | Pitu never sends one. It answers 404 for [sensitive paths](../configuration.md#sensitive-paths) such as `/.env`, and the application gets the others. |

**A file wins against a route of the application.** If your application makes `/sitemap.xml` itself, there must be no old `sitemap.xml` in `public`.

## How long a browser keeps a file

Files in `build/assets` with a hash in their name, as Vite writes them, stay in the browser for a year. **This folder is only for files whose name changes with their content.** Pitu cannot know whether `logo-DarkMode.svg` ends with a hash or with a word. Put such a picture into another folder, such as `public/images`.

For every other file Pitu sends no rule. A browser may then keep it for a while without asking, often longer if the file has not changed for a long time. After that it asks, and gets a short 304 if nothing changed. If a new version has to be seen at once, give the file a new name, or a new address such as `/logo.svg?v=2`.

A download that broke off can go on where it stopped. Browsers and tools such as `curl --continue-at -` ask for the rest by themselves, and Pitu sends only that part.

## Uploads

**Replace an upload with a new file, and do not write into the old one.** Whoever writes into a file while a visitor loads it can give that visitor the start of one version and the end of the other. Pitu looks at the size and the date of the file again before it sends the last part. If they changed, the download ends too early, and [the log says so](../configuration.md#when-a-request-fails). This sees most cases and not all of them.

| In Laravel | What happens |
| --- | --- |
| `$request->file('photo')->store('photos')` | Good. Each upload gets a random name, so it is always a new file. |
| `storeAs()`, `putFileAs()` or `Storage::put()` with a name that exists | Writes into the old file. |
| `Storage::put()` with a new name, and then `Storage::move()` to the old one | Good. On a local disk, this puts the new file into the place of the old one in one step. |

## When a folder is not used

A problem with a folder never stops a reload. If Pitu cannot open the new `public` folder, the site keeps the old folder and its application port together. **Keep the old application running and its files in place** until the new release answers and the old requests have finished. A reload that succeeds does not say so for each site.

```text
Site shop.example.com: the public folder "/srv/shop/current/public" is not used: it does not exist. The site keeps the last release on port 8002.
```

Fix the folder and reload again. Pitu then tries the new folder and port together. If there is no previous release or the new file gives the old port to another site or to a path, the configured applications get all requests. A [PHP site](php.md#after-each-deploy) also needs its `index.php`. Look for the reason in the log or run `pitu --check`.

```sh
journalctl -u pitu -n 20
```

### The folder belongs to somebody else

```text
Site shop: the public folder "/home/deploy/shop/current/public" is not used: "/home/deploy/shop/releases/7/public" belongs to user 0, but the way to it to user 1001, who has "/home/deploy". Give both the same owner. The application gets these requests.
```

Here the user 1001 owns `/home/deploy`, and the release was copied by root, who is user 0. Give the release to the same user, and reload:

```sh
sudo chown -R 1001 /home/deploy/shop/releases/7
sudo systemctl reload pitu
```

Then let the deploy run as that user, so that the next release is right from the start.

Pitu is strict here because it can read more than the user of a site can, such as the keys of all certificates. That user can change where `current` points. Without this rule, a link would be enough to publish the files of somebody else.

These need nothing:

- **Everything belongs to root**, the folders above it too.
- **Everything below one folder belongs to one user**, such as `deploy`, and Pitu runs as another one. The folders above it belong to root, as `/home` and `/srv` do.
- **Pitu runs as the user who owns the files.**

### The other reasons

| The log says | What to do |
| --- | --- |
| it does not exist | Compare the path with `ls`. Before the first deploy, this is normal. |
| the user of Pitu has no right to open it | Pitu needs the right to go through every folder on the way (`x`), and to read the files (`r`). Below `/home`, look at the service too: with `ProtectHome=yes` it sees nothing there. Write `ProtectHome=read-only`, then `sudo systemctl daemon-reload` and `sudo systemctl restart pitu`. |
| it has artisan in it, so it is the whole application | Add `/public` to the path. |

If the disk itself hangs, for example because the folder is on another server, a request for a file goes to the application after five seconds. A download that waits for the disk at that moment keeps its file open until the disk answers, also when the visitor left.

A single file that Pitu may not read goes to the application too, and [the log says so](../configuration.md#when-a-request-fails).

## Next

- [Every rule about files](../configuration.md#files) is in the reference.
- [PHP sites](php.md) use the same folder.
- [RFC 0008](../rfcs/0008-public-files.md) has the reasons.
