#!/bin/sh
# Run from the workspace root, even on a machine without systemd.
set -eu
dir=crates/pitu/debian
sed -n '/^\[Unit\]$/,/^WantedBy=/p' docs/guides/server.md |
    sed 's|/usr/local/bin/pitu|/usr/bin/pitu|g' |
    diff -u - "$dir/pitu.service"
shellcheck "$dir"/postinst "$dir"/prerm "$dir"/postrm "$dir"/*.sh
bash "$dir/simulate.sh"
