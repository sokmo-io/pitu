#!/bin/bash
# Only on a fresh, disposable Ubuntu machine. Leaves the test site and state in place.
set -euo pipefail
deb=${1:?Give the path of the built package}
dpkg-deb --info "$deb"
dpkg-deb --contents "$deb"
test "$(dpkg-deb -f "$deb" Package)" = pitu
test "$(dpkg-deb -f "$deb" Architecture)" = "$(dpkg --print-architecture)"
test -d /run/systemd/system
override=/etc/needrestart/conf.d/pitu.conf
for path in /etc/pitu "$override" /var/lib/pitu /usr/bin/pitu \
    /{etc,run,usr/local/lib,usr/lib}/systemd/system/pitu.service; do
    if sudo test -e "$path" || sudo test -L "$path"; then
        echo "Found $path. Use a fresh test machine." >&2
        exit 1
    fi
done

# Use the same payload with an earlier version so dpkg runs the upgrade hooks.
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
dpkg-deb -R "$deb" "$work/old"
grep -Fx "$override" "$work/old/DEBIAN/conffiles"
sed -i '/^Version:/s/$/~test/' "$work/old/DEBIAN/control"
dpkg-deb --root-owner-group --build "$work/old" "$work/old.deb"
sudo dpkg -i "$work/old.deb"
test "$(systemctl is-enabled pitu.service)" = disabled
test "$(systemctl is-active pitu.service)" = inactive
uid=$(id -u pitu)
test "$uid" -ne 0
test ! -e /etc/pitu/pitu.toml
cmp crates/pitu/debian/pitu.conf "$override"
cmp crates/pitu/debian/pitu.service /usr/lib/systemd/system/pitu.service
doc=/usr/share/doc/pitu
cmp examples/pitu.toml "$doc/examples/pitu.toml"
grep -F 'Permission is hereby granted' "$doc/copyright"
grep -F 'tokio ' "$doc/licences.txt"
grep -F 'tikv-jemallocator ' "$doc/licences.txt"
sudo -u pitu /usr/bin/pitu --check "$doc/examples/pitu.toml"

cat > "$work/site" <<'SITE'
[server]
http = ["127.0.0.1:80"]
https = ["127.0.0.1:443"]
[[sites]]
host = "example.com"
port = 8001
[sites.maintenance]
SITE
config=/etc/pitu/pitu.toml
sudo install -d -o root -g pitu -m 0750 /etc/pitu
sudo install -o root -g pitu -m 0640 "$work/site" "$config"
sudo systemctl enable --now pitu.service
pid=$(systemctl show -p MainPID --value pitu.service)
test "$(awk '/^Uid:/ {print $3}' "/proc/$pid/status")" = "$uid"

maintenance() {
    local code
    code=$(curl --noproxy '*' --max-time 5 -sS -o /dev/null -w '%{http_code}' -H "Host: $1" http://127.0.0.1/)
    test "$code" = 503
}
maintenance example.com

# Pitu reports completion even if it keeps the old configuration.
sudo sed -i 's/port = 8001/port = 0/' "$config"
sudo systemctl reload pitu.service
systemctl show -p StatusText --value pitu.service | grep -F 'Reload refused'
maintenance example.com

sed -i 's/example.com/shop.example.com/' "$work/site"
sudo install -o root -g pitu -m 0640 "$work/site" "$config"
sudo -u pitu /usr/bin/pitu --check "$config"
sudo systemctl reload pitu.service
systemctl show -p StatusText --value pitu.service | grep -F 'reloaded, 1 site'
maintenance shop.example.com

for dir in /var/lib/pitu/{certs,acme}; do
    sudo -u pitu mkdir -p -m 0700 "$dir"
    sudo -u pitu install -m 0600 "$config" "$dir/kept"
done

kept() {
    test "$(id -u pitu)" = "$uid"
    test "$(sudo stat -c %U:%G:%a /etc/pitu)" = root:pitu:750
    test "$(sudo stat -c %U:%G:%a "$config")" = root:pitu:640
    sudo -u pitu cat "$config" | cmp - "$work/site"
    test "$(sudo stat -c %U:%a /var/lib/pitu)" = pitu:700
    for file in /var/lib/pitu/{certs,acme}/kept; do
        test "$(sudo stat -c %U:%a "$file")" = pitu:600
        sudo -u pitu cmp "$config" "$file"
    done
}
kept
sudo dpkg -i "$deb"
kept
test "$(systemctl show -p MainPID --value pitu.service)" = "$pid"
maintenance shop.example.com
sudo systemctl restart pitu.service
kept
maintenance shop.example.com
running=$(systemctl show -p MainPID --value pitu.service)
test "$running" != "$pid"

# Reports keep a healthy service alive beyond WatchdogSec. A frozen one starts again.
sleep 40
test "$(systemctl show -p MainPID --value pitu.service)" = "$running"
sudo kill -STOP "$running"
for _ in {1..50}; do
    sleep 1
    again=$(systemctl show -p MainPID --value pitu.service)
    [ "$again" != "$running" ] && systemctl is-active --quiet pitu.service && break
done
test "$again" != 0
test "$again" != "$running"
test "$(systemctl show -p NRestarts --value pitu.service)" = 1
running=$again
maintenance shop.example.com

sudo systemctl mask pitu.service
test -d "/proc/$running"
sudo dpkg --remove pitu
kept
cmp crates/pitu/debian/pitu.conf "$override"
test ! -e /usr/bin/pitu
test ! -e /usr/lib/systemd/system/pitu.service
test ! -L /etc/systemd/system/multi-user.target.wants/pitu.service
test ! -d "/proc/$running"
sudo dpkg --purge pitu
kept
test ! -e "$override"
test "$(readlink /etc/systemd/system/pitu.service)" = /dev/null
sudo systemctl unmask pitu.service
