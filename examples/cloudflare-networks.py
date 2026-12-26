#!/usr/bin/env python3
"""Compare a list in pitu.toml with the ranges that Cloudflare publishes.

    cloudflare-networks.py /etc/pitu/pitu.toml [name of the list]

It changes nothing. The end is 0 if both are the same, 1 if they differ, and 2 if one of them
cannot be read. It needs Python 3.11.
"""
import ipaddress
import json
import sys
import tomllib
import urllib.request

PUBLISHED = "https://api.cloudflare.com/client/v4/ips"


def published():
    with urllib.request.urlopen(PUBLISHED, timeout=20) as answer:
        found = json.loads(answer.read(100_000))
    ranges = set()
    for kind in ("ipv4_cidrs", "ipv6_cidrs"):
        try:
            listed = found["result"][kind]
        except (KeyError, TypeError):
            listed = None
        # An answer without a list must not count as an empty one.
        if not isinstance(listed, list) or not listed:
            raise ValueError(f"{PUBLISHED} has no {kind}")
        ranges.update(ipaddress.ip_network(line) for line in listed)
    return ranges


def main():
    if len(sys.argv) not in (2, 3):
        print(__doc__, file=sys.stderr)
        return 2
    path, name = sys.argv[1], (sys.argv[2:] or ["cloudflare"])[0]
    try:
        with open(path, "rb") as file:
            networks = tomllib.load(file).get("networks", {})
        ours = networks.get(name) if isinstance(networks, dict) else None
        # A number would count as an address too.
        if not isinstance(ours, list) or not all(isinstance(text, str) for text in ours):
            raise ValueError(f"{path} has no list {name!r} of ranges in [networks]")
        ours = {ipaddress.ip_network(text) for text in ours}
        theirs = published()
    except (OSError, ValueError) as error:
        print(f"Not compared: {error}", file=sys.stderr)
        return 2
    if ours == theirs:
        print(f'{path}: "{name}" is the published list.')
        return 0
    print(f'{path}: "{name}" is not the published list.')
    in_order = {"key": lambda network: (network.version, network)}
    for network in sorted(theirs - ours, **in_order):
        print(f"  add     {network}")
    for network in sorted(ours - theirs, **in_order):
        print(f"  remove  {network}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
