#!/bin/sh
# Build Pebble, the test server of Let's Encrypt, and run the test that uses it.
# It needs Go. The programs go to the target folder.
set -eu

version=v2.10.3
root=$(cd "$(dirname "$0")/../../../.." && pwd)
folder="$root/target/pebble/$version"

if [ ! -x "$folder/pebble" ] || [ ! -x "$folder/pebble-challtestsrv" ]; then
    GOBIN="$folder" go install \
        "github.com/letsencrypt/pebble/v2/cmd/pebble@$version" \
        "github.com/letsencrypt/pebble/v2/cmd/pebble-challtestsrv@$version"
fi

cd "$root"
PEBBLE="$folder" exec cargo test --locked -p pitu --test acme -- --ignored
