# RFC 0008 — Files from the public folder

**Accepted**, 26 December 2026 · Issue: [#32](https://github.com/sokmo-io/pitu/issues/32) · Code: [`files`](../../crates/pitu/src/files.rs), [`disk`](../../crates/pitu/src/disk.rs) and [`server/files`](../../crates/pitu/src/server/files.rs) · For users: [the guide](../guides/files.md) and [the settings](../configuration.md#files)

## Problem

Until now the application sends every style sheet and every picture. PHP-FPM ([#39](https://github.com/sokmo-io/pitu/issues/39)) cannot do that at all, so Pitu needs files first. Three things must never happen: a file from outside the folder, a file of code or a secret, and a slow disk that holds up requests for an application.

## Settings

Two keys on the site: `public`, and `storage` for the uploads. Both are absolute paths without `..`. `storage` needs `public`. For #39, one more key takes the place of `port`, and the folder is the same.

**`storage` is a key, and Pitu never follows the link** `public/storage`. The user of a site can change that link, and cannot change the settings. Without the key, the application gets everything below `/storage/`, also if `public` has a real folder of that name.

## The folder is opened at the reload

Each folder is opened once, at the start and at each reload, and stays open in the revision of the configuration. Each file is opened from there, one name after the other and never through a link (`openat` with `O_NOFOLLOW`). So a request never mixes two releases, and nobody can put a link in place between a check and the opening. The price: a deploy has to end with a reload, until [#15](https://github.com/sokmo-io/pitu/issues/15).

- **A folder with a problem** is a line in the log and no failed reload, as with certificates. The site keeps the last folder that worked.
- **Who owns the way.** Pitu can read the keys of all sites, and the user of one site can point `current` anywhere. So the first place on the way that belongs neither to root nor to the user of Pitu decides: the real folder must have the same owner. This is checked on the open folder.
- **The wrong folder.** One with `artisan` or `.env` in it is the whole application, and is refused.

## From a request to a file

Files come after every check of a request. A file wins against the application, as with other servers. Everything that is not a file goes to the application as it came, so there is one rule and no new page for errors.

1. **Can it be a file?** A function without the disk. Only `GET` and `HEAD`, without a body and not for a WebSocket. The last name needs an ending, except below `/storage/` and `/.well-known/`. So a request for a page never waits for the disk.
2. **Which one?** Each name is decoded once. These are no file: a broken escape, a zero byte or another control character, an escaped `/` or a `\`, an empty name, a name that begins with a dot (only `/.well-known` may), a name above 255 bytes, more than 32 names.
3. **Code is never sent as text.** No name on the way may have an ending of PHP, in small or large letters, also not in the middle, such as `config.php.txt`.
4. **Only a plain file counts.** A folder, a link, a pipe and a missing file are no file.
5. **Any other problem** also means the application, with a line in the log: no right to read, no file handle left, or a disk that says nothing for five seconds.

## The answer

| | |
| --- | --- |
| `Content-Type` | From a table of endings, with UTF-8 for text, else `application/octet-stream`. Always with `nosniff`, because people upload into `storage`. |
| `ETag` | From the place of the file on the disk, the time at which its entry changed (`ctime`) and its size. The date of the content can be the same in two releases, and the clock of a disk makes steps, so the time alone can be too. |
| 304 and 412 | All four conditions in the order of RFC 9110. `If-Modified-Since` must be the same date and not only a later one, so that a way back to an old release is seen. |
| Ranges | One range, with 206 or 416. For several ranges, or an `If-Range` with another tag, the whole file. |
| `Cache-Control` | A year and `immutable` on 200, 206 and 304 for hashed files under the [site’s configured prefixes](../configuration.md#response-headers). The default is `/build/assets`. |

A file that becomes shorter while it is sent ends the connection, or the request over HTTP/2, so nobody takes a part for the whole. The same happens if the size or the date of the content changed before the last part, because then the visitor could have a mixture of two versions. If it changed before the first part has left, Pitu looks at the file again and sends the new version with its own tag. This is a net and no promise: somebody can write into a file and set its old date again. So an upload has to be replaced and not overwritten, as the guide says.

### Precompressed files

For an eligible public `GET` with `compress` on, [RFC 0012](0012-compression.md#files) chooses among accepted `.zst`, `.br` and `.gz` copies. Only after opening the original does the disk thread try a copy from the same open parent folder, with the same rules for links and plain files. The copy must be nonempty, smaller and at least as new as the original. The time of the original cut to microseconds, milliseconds or whole seconds is new enough, because some programs copy it that way. The copy's change time must be at least two seconds behind the server clock, or a visitor could get, and keep for a year, the first part of a copy that a program is still writing. Pitu counts both open files against the limit during the lookup. Without room for both, it skips the copy. The first read of the copy and the recheck of the original share the five-second limit. Only the file being sent stays open.

The original decides the type, cache policy, date, conditions and ranges. When Pitu sends the copy, it uses `Vary: Accept-Encoding`, the weak form of the original tag and the copy’s length. There is no search for uploads, for a missing original or for a page such as `/`.

## The disk, memory and open files

- **Threads.** No thread that serves connections opens or reads a file. There is a small pool for the whole server, with one thread for each core and at least four, which start when there is work. It is our own and not `spawn_blocking` of tokio: that one panics if the system has no thread left, and it waits for a disk that hangs when Pitu ends.
- **Turns.** A lookup includes the first read. When both lookups and later reads wait, the threads take one of each in turn, oldest first in each line. If only one line has work, all threads take from it. Turns are between these two kinds of work, not between visitors. Each download has at most one part in line. The disk for uploads takes turns in the same way, between new bodies and those under way.
- **Work that waits.** When 1,024 jobs in all are waiting, new requests go to the application. A download can still ask for its next part. Work that still waits when its request ends is taken back, with the open file that it holds. Work that a thread has begun cannot be stopped: if the disk hangs, the file and its place in `max_connections` come back only when the disk answers. There are never more of these than threads.
- **Memory.** For streamed files, one part for each request, at most 64 KiB, and 16 KiB for the first one over HTTP/2. The next part is read when the visitor has taken the last.
- **Open files.** A file that fits into the first part or has a complete copy is closed at once. A streamed file stays open and counts like a connection to an application, and unused connections make room for it. The folders of a revision close when no request needs them any more. A core that has nothing to do keeps none.
- **Engines.** A file is one more kind of body behind `Gateway::answer`, so both engines for visitors run the same code.
- **Kept originals.** Some hashed build files need several reads, and Pitu keeps their bytes. The lookup can read up to 256 KiB in one turn after reserving room in a shared 2 MiB budget. Each entry names the open folder through a weak reference and the full decoded path. The file must still open and match its saved facts, including the change time. A new folder cannot match an old entry. The regular sweep removes entries whose folders have closed. As with the [compressed copies](0012-compression.md#files), one folder uses at most half, and nothing goes out if the room would still be too short. Only one request at a time reads a file into the budget. The others stream it.

With one thread and 1,024 missing files in line, the next part of a download waited for all of them before the turns, and waits for one now.

**One new library:** `rustix`. The standard library cannot open a file from an open folder, and Pitu has no `unsafe` code of its own.

## Next

- Build files of earlier releases, for pages that were open during a deploy: not in Pitu. The deploy [links them into the new release](../guides/files.md#pages-that-are-open-during-a-deploy). That costs nothing for a request, needs no setting, and Pitu never sends a file from a release that is not live.
- Linux can say whether something is in memory already, without waiting for the disk. That can save a thread for small files, if a measurement shows a need.
