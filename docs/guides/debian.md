# Install the Debian package

Use a test server with Ubuntu 24.04 or 26.04. Build on the same Ubuntu version and architecture as the server. The package is unsigned and there is no package repository.

## Build and install

From the source folder with stable Rust installed, run

```sh
sudo apt install build-essential cmake dpkg-dev python3
cargo install --locked cargo-deb
bash crates/pitu/debian/build.sh
```

Copy `target/pitu.deb` to the server. In the folder with the file, run

```sh
sudo apt install ./pitu.deb
```

Installation creates the system user and group `pitu` if missing. It does not enable or start the service. There is no site file yet, and another server may still use ports 80 and 443. If you installed Pitu by hand, a unit in `/etc/systemd/system`, `/run/systemd/system` or `/usr/local/lib/systemd/system` takes precedence and may still run `/usr/local/bin/pitu`. Check with `systemctl cat pitu` before switching.

## First start

Free ports 80 and 443. Write [your sites](server.md#3-describe-your-sites) in the new file. The [example](../../examples/pitu.toml) shows more settings. Replace its names and paths before use.

```sh
sudo install -d -o root -g pitu -m 0750 /etc/pitu
if sudo test ! -e /etc/pitu/pitu.toml; then
    sudo install -o root -g pitu -m 0640 /dev/null /etc/pitu/pitu.toml
fi
sudoedit /etc/pitu/pitu.toml
sudo -u pitu /usr/bin/pitu --check /etc/pitu/pitu.toml
sudo systemctl enable --now pitu
systemctl status pitu
```

The packaged service enables the [watchdog](server.md#when-a-core-stops-answering). If a core stops answering, check `journalctl -u pitu` for the core number and the time it stood still. A watchdog restart ends all open connections. A normal stop lets downloads finish for up to 30 seconds.

For later edits, follow [Reload the settings](reload.md).

## Upgrade

[Back up the configuration and keys](server.md#what-to-keep) and keep the previous package. Install the new file with `sudo dpkg -i ./pitu.deb`. The package leaves a running process on the old program. The file `/etc/needrestart/conf.d/pitu.conf` tells Ubuntu’s `needrestart` to skip `pitu.service` during automatic restarts. Pitu cannot yet pass its listening sockets to the new one. A reload only changes settings and certificates.

Check with the new program. If it passes, restart at a quiet time. New visitors cannot connect while open requests finish, for up to 30 seconds.

```sh
sudo -u pitu /usr/bin/pitu --check /etc/pitu/pitu.toml
sudo systemctl restart pitu
systemctl status pitu
```

## What removal keeps

`sudo apt remove pitu` stops and disables the packaged service even if masked, leaving the mask in place. It leaves a separately installed unit alone. Offline, it removes only the enabling link to the packaged unit. The package manager removes these files.

| File the package owns | Purpose |
| --- | --- |
| `/usr/bin/pitu` | Program |
| `/usr/lib/systemd/system/pitu.service` | [Service](server.md#4-add-the-service) |
| `/usr/share/doc/pitu/examples/pitu.toml` | Example configuration |
| `/usr/share/doc/pitu/copyright` | Pitu copyright and licence |
| `/usr/share/doc/pitu/licences.txt` | Parts of this build and their licence texts |

`sudo apt purge pitu` also removes `/etc/needrestart/conf.d/pitu.conf` and clears the remaining package records. Both commands keep your configuration in `/etc/pitu` and everything in `/var/lib/pitu`, including certificates, private keys and the ACME account. The user and group stay so their numbers cannot be given to someone else.

## Check a build on Ubuntu

Only on a fresh, disposable machine with systemd and both ports free, run these commands after building, before installing anything by hand.

```sh
sudo apt install shellcheck curl adduser ca-certificates
sh crates/pitu/debian/check.sh
bash crates/pitu/debian/test.sh target/pitu.deb
```

The test installs a copy with an earlier version number, starts a maintenance site on loopback and checks that a reload changes the name it answers. It upgrades without changing the running process, restarts it, freezes it until the watchdog starts it again, masks the running service, removes the package and purges it. It leaves the test configuration and sample state in place to check that they survived.
