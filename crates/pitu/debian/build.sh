#!/bin/bash
# Run from the workspace root. Take the notices and the program from the same build.
set -euo pipefail
mkdir -p target
cargo build --locked --release -p pitu --message-format=json-render-diagnostics |
    python3 crates/pitu/debian/licences.py > target/pitu-licences.txt
cargo deb -p pitu --no-build --output "$PWD/target/pitu.deb"
