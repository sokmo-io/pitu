#!/bin/bash
# Exercise the hooks without root, dpkg or a running service manager.
set -euo pipefail
dir=crates/pitu/debian
root=$(mktemp -d)
trap 'rm -r "$root"' EXIT
etc=$root/etc/systemd/system
run=$root/run/systemd/system
local_units=$root/usr/local/lib/systemd/system
vendor=$root/usr/lib/systemd/system
unit=$vendor/pitu.service
link=$etc/multi-user.target.wants/pitu.service
mkdir -p "$etc/multi-user.target.wants" "$run" "$local_units" "$vendor"
cp "$dir/pitu.service" "$unit"
grep -qx 'Type=notify-reload' "$unit"
if grep -q '^ExecReload=' "$unit"; then exit 1; fi
for script in postinst prerm postrm; do
    sed "s|/etc|$root/etc|g; s|/run|$root/run|g; s|/usr/lib|$root/usr/lib|g" "$dir/$script" > "$root/$script"
done

addgroup() { echo "addgroup $*"; }
adduser() { echo "adduser $*"; }
deb-systemd-invoke() { echo "invoke $*"; }
systemctl() {
    case "$*" in
        "show -p FragmentPath --value pitu.service") echo "$loaded" ;;
        "show -p LoadState --value pitu.service") echo "$state" ;;
        "show -p UnitPath --value") echo "$etc $run $local_units $vendor" ;;
        *) echo "systemctl $*" ;;
    esac
}
hook() (
    script=$1
    shift
    # The copies above use only the temporary tree.
    # shellcheck source=/dev/null
    . "$root/$script"
)

expect() {
    hook "${@:2}" > "$root/events"
    test "$(cat "$root/events")" = "$1"
}

# An existing system user makes adduser --system return without creating a group.
hook postinst configure > "$root/first"
diff -u - "$root/first" <<'CALLS'
addgroup --system pitu
adduser --system --ingroup pitu --home /var/lib/pitu --no-create-home --shell /usr/sbin/nologin pitu
adduser --quiet pitu pitu
systemctl daemon-reload
CALLS
hook postinst configure 0.0.1 > "$root/upgrade"
cmp "$root/first" "$root/upgrade"
expect '' prerm upgrade 0.0.2
expect '' postrm upgrade 0.0.2
expect 'systemctl daemon-reload' postrm remove
expect '' postrm purge

state=loaded
ln -s "$unit" "$link"
for loaded in "$etc/pitu.service" "$run/pitu.service" "$local_units/pitu.service"; do
    echo manual > "$loaded"
    expect '' prerm remove
    test -L "$link"
    unlink "$loaded"
done
loaded=$unit
expect 'invoke stop pitu.service' prerm remove
test ! -L "$link"
ln -s "$etc/pitu.service" "$link"
expect 'invoke stop pitu.service' prerm remove
test -L "$link"
unlink "$link"

state=masked
loaded=$etc/pitu.service
ln -s /dev/null "$loaded"
echo manual > "$local_units/pitu.service"
ln -s "$local_units/pitu.service" "$link"
expect '' prerm remove
test -L "$link"
unlink "$local_units/pitu.service"
ln -sf "$unit" "$link"
expect 'invoke stop pitu.service' prerm remove
test ! -L "$link"
test "$(readlink "$loaded")" = /dev/null

echo manual > "$local_units/pitu.service"
rmdir "$run"
ln -s "$unit" "$link"
expect '' prerm remove
test ! -L "$link"
ln -s "$local_units/pitu.service" "$link"
expect '' prerm remove
test -L "$link"

perl -e '
    defined do "./crates/pitu/debian/pitu.conf" or die $@ || $!;
    die unless keys %{$nrconf{override_rc}} == 1;
    my ($pattern) = keys %{$nrconf{override_rc}};
    die unless $nrconf{override_rc}{$pattern} == 0 && "pitu.service" =~ $pattern;
    die if grep { /$pattern/ } qw(other-pitu.service pituXservice pitu.service.extra);
'

# Keep the caller's ownership but exercise the guide's modes and no-clobber guard.
sed -n '/^sudo install -d /,/^fi$/p' docs/guides/debian.md > "$root/setup"
test "$(grep -c -- '-o root -g pitu' "$root/setup")" -eq 2
sed 's|sudo ||g; s|/etc/pitu|etc/pitu|g; s|-o root -g pitu ||g' "$root/setup" > "$root/first-start"
(
    cd "$root"
    umask 077
    # shellcheck source=/dev/null
    . ./first-start
    test -n "$(find etc/pitu -type d -perm 0750)"
    test -n "$(find etc/pitu/pitu.toml -type f -perm 0640)"
    echo existing > etc/pitu/pitu.toml
    # shellcheck source=/dev/null
    . ./first-start
    grep -qx existing etc/pitu/pitu.toml
)

# A failed transfer can still print 503. Run with the same errexit as the Ubuntu test.
sed -n '/^maintenance() {/,/^}/p; /^kept() {/,/^}/p' "$dir/test.sh" > "$root/checks"
curl() { echo 503; return "$RESULT"; }
export -f curl
RESULT=0 bash -ec '. "$1"; maintenance example.com' _ "$root/checks"
if RESULT=18 bash -ec '. "$1"; maintenance example.com' _ "$root/checks"; then exit 1; fi

# The fixture must be readable as the service user even after purge.
export uid=101 config=/etc/pitu/pitu.toml work=$root
echo site > "$work/site"
id() { echo "$uid"; }
sudo() {
    case "$*" in
        'stat -c %U:%G:%a /etc/pitu') echo root:pitu:750 ;;
        'stat -c %U:%G:%a /etc/pitu/pitu.toml') echo root:pitu:640 ;;
        'stat -c %U:%a /var/lib/pitu') echo pitu:700 ;;
        'stat -c %U:%a /var/lib/pitu/'*/kept) echo "$OWNER:600" ;;
        '-u pitu cat /etc/pitu/pitu.toml') cat "$work/site" ;;
        '-u pitu cmp /etc/pitu/pitu.toml /var/lib/pitu/'*/kept) echo "$5" >> "$work/read" ;;
        *) exit 1 ;;
    esac
}
export -f id sudo
OWNER=pitu bash -euc '. "$work/checks"; kept'
if OWNER=root bash -euc '. "$work/checks"; kept'; then exit 1; fi
grep -qx /var/lib/pitu/certs/kept "$root/read"
grep -qx /var/lib/pitu/acme/kept "$root/read"
