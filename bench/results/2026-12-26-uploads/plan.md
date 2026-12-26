# Plan, written before the measurement

This run compares uploads through Pitu with three settings of nginx in one session ([issue 159](https://github.com/sokmo-io/pitu/issues/159)). The runs before had only the default of nginx, which writes an upload to a file first.

| Server | What it is |
| --- | --- |
| Pitu | Main at `ce8ffbe`, with its defaults: hyper for visitors, `pitu-http` for the application |
| Pitu, `:pitu-http` | The same file with `visitor_engine = "pitu-http"`, which is off by default |
| `nginx` | The default |
| `nginx-memory` | `client_body_buffer_size 128k` |
| `nginx-stream` | `proxy_request_buffering off` |

- **The fair opponent is the faster of `nginx-memory` and `nginx-stream`** in each case, by the middle of its requests per second. The default stays in the table under its own name.
- A number is the middle of the ratios of neighbouring runs, each server to Pitu with its defaults. The range holds the middle of 95% of random samples.
- A server is ahead or behind when the range does not contain 100. Otherwise no clear difference shows.
- Where Pitu is behind, the notes say that first.
- A run does not count if the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated up to four times.

## Cases

Uploads of 100 KB with an answer of 1 KB, 16 rounds of three seconds, every server started again before each run, in the order A B C D E E D C B A:

- over HTTP/1.1 with 16 connections and over HTTP/2 with 8 × 8, with a length and without one
- with 1,000 connections, over HTTP/1.1 and HTTP/2. The warm-up is five seconds there and not two, because in earlier trials some connections broke after two

Before that, every byte of answers and uploads through Pitu, with a reload each second.

## What was seen before

A trial of two rounds of one second on the same machine, with the program of a day earlier. `nginx-memory` answered more requests than Pitu in most cases. So the outcome is expected, and none of those numbers counts here.

## What follows

No case is measured again, whatever its number is. If the run breaks off because of the machine or the scripts, the reason is written here and the whole run starts again.

## Apache with PHP

In the same service, after the uploads, for [issue 133](https://github.com/sokmo-io/pitu/issues/133): 1 KB from PHP over HTTP/2 with 8 × 8 at 500 requests a second, nginx and Apache, 10 rounds of six seconds. The load tool of the first run could hold back a request behind a later one, which probably made one of the four p99 of Apache too high. The files are in [`2026-12-26-php`](../2026-12-26-php).
