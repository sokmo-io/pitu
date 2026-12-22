#!/usr/bin/env bash
# Prepare one of the two machines. Run as root on a fresh Ubuntu 26.04 x86-64
# server that you will delete afterwards:
#
#   setup.sh server <private network, for example 10.0.0.0/24>
#   setup.sh load <private network>
set -euo pipefail

caddy_version=2.11.9
caddy_sha256=5b8cb7faf8726a2028ad96a66e54e6e81e8f361bc6175e5d22bbd997cc5177fb
oha_version=1.17.0
oha_sha256=85c6eb98066b8c8bd513b2dd96fafd8f9863249ea653606bae1ca2e3a75c43d2

role=${1:-}
network=${2:-}
if [[ ! $role =~ ^(server|load)$ || -z $network ]]; then
    echo "usage: setup.sh <server|load> <private network>" >&2
    exit 2
fi

# Updates in the background would disturb a run.
systemctl disable --now apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service || true

export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y ca-certificates curl ufw procps iproute2

# Only SSH is public. The rest is open to the other machine alone.
ufw default deny incoming
ufw allow OpenSSH
ufw allow from "$network"
ufw --force enable

# 1,000 connections need more files than the default of 1,024.
printf '* soft nofile 65536\n* hard nofile 65536\nroot soft nofile 65536\nroot hard nofile 65536\n' \
    > /etc/security/limits.d/pitu-bench.conf

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ $role == server ]]; then
    # The stable release from nginx.org. Ubuntu's own package is older.
    curl -fsSL https://nginx.org/keys/nginx_signing.key -o /etc/apt/keyrings/nginx.asc
    # shellcheck source=/dev/null
    codename=$(. /etc/os-release && echo "$VERSION_CODENAME")
    echo "deb [signed-by=/etc/apt/keyrings/nginx.asc] https://nginx.org/packages/ubuntu $codename nginx" \
        > /etc/apt/sources.list.d/nginx.list
    apt-get update
    apt-get install -y nginx
    systemctl disable --now nginx

    curl -fsSL -o "$work/caddy.tar.gz" \
        "https://github.com/caddyserver/caddy/releases/download/v$caddy_version/caddy_${caddy_version}_linux_amd64.tar.gz"
    echo "$caddy_sha256  $work/caddy.tar.gz" | sha256sum --check
    tar -xzf "$work/caddy.tar.gz" -C /usr/local/bin caddy
else
    curl -fsSL -o "$work/oha" \
        "https://github.com/hatoo/oha/releases/download/v$oha_version/oha-linux-amd64"
    echo "$oha_sha256  $work/oha" | sha256sum --check
    install -m 755 "$work/oha" /usr/local/bin/oha

    # The handshake scenario opens thousands of connections a second from one
    # address. The defaults allow about 470 before it runs out of ports.
    printf 'net.ipv4.ip_local_port_range = 1024 65535\nnet.ipv4.tcp_tw_reuse = 1\n' \
        > /etc/sysctl.d/90-pitu-bench.conf
    sysctl --system > /dev/null

    # The larger machine also builds the programs. Pingora needs CMake.
    apt-get install -y build-essential cmake git rustup
fi
echo "ready: $role"
