"""Collect the texts for the crates in this build, including bundled C libraries."""
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

# Cargo reports the same crate again for a build script or another target.
crates = {}
finished = False
for line in sys.stdin:
    message = json.loads(line)
    if message["reason"] == "compiler-artifact":
        crates[message["package_id"]] = Path(message["manifest_path"]).parent
    elif message["reason"] == "build-finished":
        finished = message["success"]
if not crates or not finished:
    sys.exit("No complete build of Pitu. Build again before packaging.")

notice = re.compile(r"(licen[cs]e|copying|notice|copyright|authors)([-._].*)?", re.I)
texts = defaultdict(set)
for package, folder in crates.items():
    # Local workspace crates share the repository licence.
    part = package.rsplit("#", 1)[1]
    name, _, version = part.rpartition("@")
    if folder.parent == Path("crates").resolve():
        name = folder.name
        files = [Path("LICENSE")]
    else:
        files = [f for f in folder.rglob("*") if notice.fullmatch(f.name) and f.is_file()]
    if not name or not any(re.match("licen[cs]e|copying", f.name, re.I) for f in files):
        sys.exit(f"No licence found for {part}. Check the source of this crate.")
    for file in files:
        text = file.read_text(encoding="utf-8").strip()
        if not text:
            sys.exit(f"Empty notice in {part}. Check {file.name}.")
        texts[text].add(f"{name} {version}")

for text, parts in sorted(texts.items(), key=lambda item: (sorted(item[1]), item[0])):
    print("=" * 72)
    for part in sorted(parts):
        print(f"  {part}")
    print(f"\n{text}\n")
