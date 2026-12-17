#!/usr/bin/env bash
# Install LocalBeat Podman Quadlet units on Fedora Server.
#
#   sudo ./install.sh dev        # install dev container only (safe alongside existing host prod service)
#   sudo ./install.sh prod       # install prod container (requires removing old host localbeat-server.service first)
#   sudo ./install.sh both       # install both dev and prod Quadlets
#
# Safe to run again: preserves existing /etc/localbeat/dev.toml, caches, and playlists.
set -euo pipefail

[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
command -v podman >/dev/null || { echo "podman not found: dnf install podman" >&2; exit 1; }

mode=${1:-}
case "$mode" in
    dev|prod|both) ;;
    *) echo "usage: sudo $0 <dev|prod|both>" >&2; exit 2 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)

# Ensure the `localbeat` system user exists (same as server/dist/install.sh).
if ! id localbeat &>/dev/null; then
    install -Dm644 /dev/stdin /etc/sysusers.d/localbeat.conf <<'EOF'
u localbeat - "LocalBeat server" - -
EOF
    systemd-sysusers /etc/sysusers.d/localbeat.conf
fi

uid=$(id -u localbeat)
gid=$(id -g localbeat)

install -d -m 755 /etc/containers/systemd
install -d -m 750 -o root -g localbeat /etc/localbeat /etc/localbeat/people
if [[ ! -e /etc/localbeat/users ]]; then
    install -m 640 -o root -g localbeat /dev/null /etc/localbeat/users
fi

render_quadlet() {
    local name=$1
    sed -e "s/__LOCALBEAT_UID__/$uid/g" \
        -e "s/__LOCALBEAT_GID__/$gid/g" \
        "$here/$name" >"/etc/containers/systemd/$name"
    chmod 644 "/etc/containers/systemd/$name"
}

if [[ $mode == dev || $mode == both ]]; then
    install -d -m 750 -o localbeat -g localbeat \
        /var/cache/localbeat-dev \
        /var/lib/localbeat-dev \
        /var/lib/localbeat-dev/playlists \
        /var/lib/localbeat-dev/kept \
        /var/lib/localbeat-dev/soundfonts
    install -d -m 750 -o root -g localbeat /etc/localbeat
    if [[ ! -e /etc/localbeat/dev.toml ]]; then
        install -m 640 -o root -g localbeat "$here/dev.example.toml" /etc/localbeat/dev.toml
        echo "Created /etc/localbeat/dev.toml (review settings before starting)."
    fi
    render_quadlet localbeat-server-dev.container
    echo "Installed /etc/containers/systemd/localbeat-server-dev.container"
fi

if [[ $mode == prod || $mode == both ]]; then
    if [[ -e /etc/systemd/system/localbeat-server.service ]]; then
        cat >&2 <<'EOF'
Warning: /etc/systemd/system/localbeat-server.service still exists and will
shadow the Quadlet unit. When you are ready to cut prod over to the container:
  sudo systemctl disable --now localbeat-server
  sudo mv /etc/systemd/system/localbeat-server.service /etc/systemd/system/localbeat-server.service.bak
  sudo systemctl daemon-reload
  sudo systemctl start localbeat-server
EOF
    fi
    install -d -m 750 -o localbeat -g localbeat \
        /var/cache/localbeat \
        /var/lib/localbeat \
        /var/lib/localbeat/playlists \
        /var/lib/localbeat/kept \
        /var/lib/localbeat/soundfonts
    render_quadlet localbeat-server.container
    echo "Installed /etc/containers/systemd/localbeat-server.container"
fi

systemctl daemon-reload
echo
echo "Done (localbeat UID:GID = $uid:$gid)."
if [[ $mode == dev || $mode == both ]]; then
    echo "Dev next steps:"
    echo "  1. Load image:  podman save localhost/localbeat-server:dev | ssh <server> sudo podman load"
    echo "  2. Start dev:   sudo systemctl start localbeat-server-dev"
    echo "  3. Logs:        journalctl -u localbeat-server-dev -f"
fi
if [[ $mode == prod || $mode == both ]]; then
    echo "Prod next steps:"
    echo "  1. Load image:  podman save localhost/localbeat-server:prod | ssh <server> sudo podman load"
    echo "  2. Start prod:  sudo systemctl start localbeat-server"
    echo "  3. Logs:        journalctl -u localbeat-server -f"
fi
