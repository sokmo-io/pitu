# Run Pitu on a server

Install Pitu as a service on a Linux server, so that it starts with the server and comes back after a crash.

**Do not use Pitu for a site that matters yet.** It is in early development, writes no access logs, and nobody outside the project has reviewed it. Use a server for tests. The [status page](../status.md) says what is missing.

## Before you start

- A Linux server with systemd 253 or newer (`systemctl --version`), and a user that may use `sudo`. The commands are tested on Ubuntu 24.04.
- Ports 80 and 443 are free. Stop another web server first.
- An application that answers on a port of `127.0.0.1`.

## 1. Build and install it

On Ubuntu you can [build and install the Debian package](debian.md), which includes the service. For a manual install, build Pitu on the server or on another machine with the same system. It needs about 2 GB of memory and a few minutes, and Git, a C compiler, `make` and [Rust](https://rustup.rs) 1.85 or newer.

```sh
git clone https://github.com/sokmo-io/pitu.git
cd pitu
cargo build --release --locked -p pitu
sudo install -m 755 target/release/pitu /usr/local/bin/pitu
pitu --version
```

## 2. Create a user for it

Pitu needs no rights of its own on the server, so it gets a user that can do nothing else:

```sh
sudo useradd --system --user-group --home-dir /var/lib/pitu --shell /usr/sbin/nologin pitu
sudo install -d -o root -g pitu -m 0750 /etc/pitu
if sudo test ! -e /etc/pitu/pitu.toml; then
    sudo install -o root -g pitu -m 0640 /dev/null /etc/pitu/pitu.toml
fi
```

## 3. Describe your sites

Use `sudoedit /etc/pitu/pitu.toml` to write this with your own domain and port.

```toml
[acme]
directory = "https://acme-staging-v02.api.letsencrypt.org/directory"

[[sites]]
host = "example.com"
port = 8001
```

The `[acme]` table gets certificates by itself. This one uses the test system of Let's Encrypt. [HTTPS certificates](https.md) says how to go on with real ones. Leave the table out if the domain does not lead to this server yet.

## 4. Add the service

Save this as `/etc/systemd/system/pitu.service`:

```ini
[Unit]
Description=Pitu web server
After=network-online.target
Wants=network-online.target

[Service]
Type=notify-reload
User=pitu
ExecStartPre=/usr/local/bin/pitu --check /etc/pitu/pitu.toml
ExecStart=/usr/local/bin/pitu --serve /etc/pitu/pitu.toml
WatchdogSec=30
WatchdogSignal=SIGKILL
Restart=on-failure
RestartSec=2
TimeoutStopSec=40
LimitNOFILE=65536
StateDirectory=pitu
StateDirectoryMode=0700
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes

[Install]
WantedBy=multi-user.target
```

What the less common lines do:

| Line | Why |
| --- | --- |
| `Type` | `systemctl start` waits until Pitu takes connections, and fails if a port is in use. `systemctl reload` sends SIGHUP and waits for Pitu to report the result |
| `AmbientCapabilities` | Lets Pitu use ports 80 and 443 without being root |
| `StateDirectory` | Creates `/var/lib/pitu` for the certificates and for large uploads to [PHP](php.md#uploads). Only the user `pitu` can read it. |
| `LimitNOFILE` | Room for 10,000 connections, which need two open files each, or three with a PHP site |
| `TimeoutStopSec` | Longer than the 30 seconds that open requests get when Pitu stops |
| `ProtectSystem` and the lines below | Pitu can write only into its own folder, and sees no home folders. For [files](files.md) below `/home`, write `ProtectHome=read-only` |

Before a [reload](reload.md), run `sudo -u pitu pitu --check /etc/pitu/pitu.toml`, then look for `Reload refused` in `systemctl status pitu` after the reload.

### When a core stops answering

Check `journalctl -u pitu` for the [core number and duration](../configuration.md#when-a-request-fails). At five seconds Pitu warns once. At 30 seconds it logs how long the core has stood still. A watchdog restart cuts off **all** open connections.

With this unit, one thread checks the cores once a second in place of the usual check. It sends `WATCHDOG=1` only if every core last signalled less than five seconds ago. With one stalled core and regular checks, the last report leaves four to just under five seconds after its last signal. Add `WatchdogSec=30` and the timeout falls 34 to 35 seconds after that signal. The core could have run for another second before it stalled. If it recovers within 30 seconds, allow another second to signal and one to report. That takes at most 33 seconds in all. The margin assumes the checks run on time and the reports arrive. Overlapping stalls can keep the whole server from reporting for longer.

The [watchdog](https://manpages.ubuntu.com/manpages/noble/man5/systemd.service.5.html#WatchdogSec=) normally sends `SIGABRT`, which can dump the process memory, including private keys. This unit uses `SIGKILL` so there is no dump. `Restart=on-failure` covers a watchdog timeout. After two seconds the service starts its checks again.

- The watchdog starts at readiness, after Pitu loads the certificates, opens the ports and starts the cores. The separate service start timeout still applies.
- A reload reads files on another thread. The same cores keep signalling through a successful or refused reload.
- On stop, Pitu ends the reports before `STOPPING=1` and turns the watchdog off with `WATCHDOG_USEC=0`, because a report that was already on its way would start it again. The [service manager](https://github.com/systemd/systemd/blob/v255/src/core/service.c#L1145-L1146) stops the watchdog on leaving the running and reload states. Downloads have 30 seconds to finish within `TimeoutStopSec=40`.
- Both clocks [exclude Linux suspend time](https://man7.org/linux/man-pages/man3/clock_gettime.3.html). A provider pause that advances the guest's monotonic clock can still expire the watchdog before Pitu runs again.

## 5. Check DNS and open the firewall

With `[acme]`, Let's Encrypt checks each name through port 80 as soon as Pitu starts. Point the DNS records for each name at this server, including the names in `aliases` and `redirect_from`. Wait until the public records show the right addresses. Check both A for IPv4 and AAAA for IPv6 if you use both.

Open ports 80 and 443 before you start Pitu. If you use `ufw`, run these commands.

```sh
sudo ufw allow 80/tcp
sudo ufw allow 443/tcp
```

Many providers have a firewall of their own in front of the server. Open both ports there too.

## 6. Start it

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now pitu
systemctl status pitu
```

If it does not start, the reason is in its log:

```sh
journalctl -u pitu -n 30
```

## 7. Look at your site

```sh
curl --head http://example.com/
```

The answer comes from your application, or it is a 308 to HTTPS as soon as the certificate is there. A 502 means that nothing answers on the port. [When a site does not answer](troubleshooting.md) helps with the rest.

## Update Pitu

Read the [changelog](../../CHANGELOG.md) first: settings can still change. A restart waits up to 30 seconds for open requests, and nobody can connect during that time. Choose a quiet moment.

### What to keep

Pitu keeps everything in two folders. This copies both, with their owners and permissions:

```sh
sudo sh -c 'umask 077 && tar -czf /root/pitu-backup.tar.gz -C / --exclude=var/lib/pitu/uploads etc/pitu var/lib/pitu'
```

| Folder | What is in it | When it is lost |
| --- | --- | --- |
| `/etc/pitu` | The configuration | Pitu cannot start. |
| `/var/lib/pitu/certs` | Certificates that you put there | These sites have no HTTPS. With `[acme]`, Pitu orders new ones. |
| `/var/lib/pitu/acme` | Certificates from `[acme]`, their keys and your account | Pitu makes a new account and orders every certificate again. Until they arrive the sites have no HTTPS, and the limits of the issuer count these orders. |
| `/var/lib/pitu/pages` | Your maintenance pages | Visitors see a short text instead. |

The copy holds private keys, so keep it where nobody else can read it. If your configuration or the service names other folders for certificates, copy those too. The files of your sites belong to your applications and are not in this copy.

To put everything back on a server that has the user `pitu`:

```sh
sudo tar -xzpf /root/pitu-backup.tar.gz -C /
sudo systemctl restart pitu
```

### Install the new version

Keep the program that works, and its configuration:

```sh
sudo cp -p /usr/local/bin/pitu /usr/local/bin/pitu.previous
sudo cp -p /etc/pitu/pitu.toml /etc/pitu/pitu.toml.previous
```

Build the new one, and let it check your configuration before the restart:

```sh
cd pitu
git pull
cargo build --release --locked -p pitu
sudo target/release/pitu --check /etc/pitu/pitu.toml
```

If the check finds nothing wrong:

```sh
sudo install -m 755 target/release/pitu /usr/local/bin/pitu
sudo systemctl restart pitu
systemctl status pitu
```

### Go back to the version before

If the earlier version cannot report to the watchdog, restore its unit first and run `sudo systemctl daemon-reload`. Otherwise the service will restart repeatedly.

An older version refuses a setting that it does not know, so its configuration goes back with it. Certificates stay as they are.

```sh
sudo install -m 755 /usr/local/bin/pitu.previous /usr/local/bin/pitu
sudo cp -p /etc/pitu/pitu.toml.previous /etc/pitu/pitu.toml
sudo systemctl restart pitu
systemctl status pitu
```

## Next

- [Sites and domains](sites.md)
- [Reload the settings](reload.md)
