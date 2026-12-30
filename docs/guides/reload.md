# Reload the settings

Edit the file, check it and tell Pitu to read it again. Open connections stay open.

## Three steps

Check the new version as the user of the service. Only that user can read the certificate folder. With the service from [Run Pitu on a server](server.md), run this command.

```sh
sudo -u pitu pitu --check /etc/pitu/pitu.toml
```

The check changes nothing on the running server. Read its warnings too. If the configuration is valid, load it.

```sh
sudo systemctl reload pitu
```

Without a service, send the signal yourself:

```sh
pkill -HUP pitu
```

Then look at what Pitu says. `systemctl` only sends the signal, so whether Pitu took the new version stands in the log:

```sh
journalctl -u pitu -n 20
```

A successful reload gives the time in UTC and the number of sites in the new file.

```text
2026-12-20T09:15:00Z /etc/pitu/pitu.toml: reloaded, 12 sites
```

## If the file has a mistake

Pitu checks the whole file before it changes anything. If one line is wrong, it keeps the previous version for every site and says where the mistake is:

```text
/etc/pitu/pitu.toml:13:8: Site 2: choose a port between 1 and 65535.
```

With the service, `systemctl reload` fails too, and the line is in the log. Repair the file and reload again.

A missing [maintenance page](../configuration.md#maintenance-mode) gives a warning during the file check. Pitu refuses the reload even if `systemctl reload` succeeds. Look in Pitu’s log with `sudo journalctl -u pitu -n 20` for the site and the line to fix. The log also explains refusals such as an address that cannot change without a restart.

## What happens to visitors

```mermaid
sequenceDiagram
    participant Visitor
    participant Pitu
    participant App as Application
    Visitor->>Pitu: Request
    Pitu->>App: Request
    Pitu->>Pitu: Reload
    App-->>Pitu: Answer
    Pitu-->>Visitor: Answer
    Visitor->>Pitu: Next request, same connection
    Pitu->>App: With the new settings
```

- Open connections stay open, and a request that has started ends as it began. Only when you name a [trusted proxy](proxies.md) or remove one, its HTTP/2 connections finish their requests and open again.
- New limits, names and ports count from the next request.
- New certificates count for new connections.
- End a deploy with a reload so Pitu opens the [public folder](files.md) of the new release. If that fails, the site [keeps the previous release and its port](files.md#when-a-folder-is-not-used).

## What needs a restart

Only the addresses in `http` and `https` of the `[server]` table. Pitu does not load a file that changes them, and says so in its log. Restart it at a quiet moment:

```sh
sudo systemctl restart pitu
```

Pitu gives open requests up to 30 seconds to finish, and an open WebSocket always takes that long. New visitors cannot connect until the new process is there.

## Restart an application

You do not have to tell Pitu when an application restarts. While nothing listens on its port, up to 1,000 requests of a site wait for up to 10 seconds and then go on. Visitors see a slower page. A request that waited too long, or came when 1,000 waited already, gets 502. `restart_wait_seconds` changes the time, and `0` turns waiting off.

## Write the file with a program

Write the new version to another file in the same folder, and rename it over the old one. So Pitu never reads half a file.

## Next

- [Every rule of a reload](../configuration.md#reloading) is in the reference.
- [When a site does not answer](troubleshooting.md)
