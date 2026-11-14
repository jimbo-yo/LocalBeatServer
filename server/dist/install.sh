#!/usr/bin/env bash
# Install or update the LocalBeat server as a systemd service.
#
#   sudo dist/install.sh [--config FILE] [--allow-read DIR]... [--seed-cache DIR] [BINARY]
#
# BINARY       default: target/release/localbeat-server (build it first:
#              cargo build --release, as yourself, not with sudo)
# --config FILE
#              install FILE as /etc/localbeat/server.toml, replacing the one
#              there (default: keep it; the first install copies the example)
# --allow-read DIR
#              let the service read DIR although it is under /home (the
#              laptop: ~/Music/FLAC ...). Writes a drop-in; repeatable.
# --seed-cache DIR
#              copy already converted Opus (DIR/opus) into the service's
#              cache, so it isn't converted again (the laptop's dev cache).
#
# Safe to run again: replaces the binary and unit, keeps the settings, and
# restarts the service if it was running. Needs opusenc and metaflac
# (Fedora: dnf install opus-tools flac).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
binary="$here/../target/release/localbeat-server"
allow=()
seed=""
config=""
while (($#)); do
    case "$1" in
        --config) config=$(realpath -e "$2"); shift 2 ;;
        --allow-read) allow+=("$(realpath -e "$2")"); shift 2 ;;
        --seed-cache) seed=$(realpath -e "$2"); shift 2 ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        -*) echo "unknown option: $1" >&2; exit 2 ;;
        *) binary=$1; shift ;;
    esac
done

[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
[[ -x $binary ]] || { echo "no binary at $binary: cargo build --release first" >&2; exit 1; }
for tool in opusenc metaflac; do
    command -v "$tool" >/dev/null || { echo "$tool not found: dnf install opus-tools flac" >&2; exit 1; }
done

# The service's user: no login, no home.
install -Dm644 /dev/stdin /etc/sysusers.d/localbeat.conf <<'EOF'
u localbeat - "LocalBeat server" - -
EOF
systemd-sysusers /etc/sysusers.d/localbeat.conf

install -Dm755 "$binary" /usr/local/bin/localbeat-server
restorecon /usr/local/bin/localbeat-server 2>/dev/null || true
install -Dm644 "$here/localbeat-server.service" /etc/systemd/system/localbeat-server.service

new_config=no
install -d -m750 -o root -g localbeat /etc/localbeat
# Per-person logins (localbeat-people writes them; settings: people = "...").
install -d -m750 -o root -g localbeat /etc/localbeat/people
if [[ -n $config ]]; then
    install -m640 -o root -g localbeat "$config" /etc/localbeat/server.toml
elif [[ ! -e /etc/localbeat/server.toml ]]; then
    install -m640 -o root -g localbeat "$here/server.example.toml" /etc/localbeat/server.toml
    new_config=yes
fi

dropin=/etc/systemd/system/localbeat-server.service.d/read-home.conf
if ((${#allow[@]})); then
    install -d /etc/systemd/system/localbeat-server.service.d
    {
        echo "# Written by install.sh --allow-read: music folders under /home."
        echo "[Service]"
        echo "ProtectHome=tmpfs"
        for dir in "${allow[@]}"; do echo "BindReadOnlyPaths=$dir"; done
    } >"$dropin"
fi

if [[ -n $seed ]]; then
    [[ -d $seed/opus ]] || { echo "no opus/ folder in $seed" >&2; exit 1; }
    install -d -m750 -o localbeat -g localbeat /var/cache/localbeat
    cp -a --reflink=auto --no-preserve=ownership "$seed/opus" /var/cache/localbeat/
    chown -R localbeat:localbeat /var/cache/localbeat
    restorecon -R /var/cache/localbeat 2>/dev/null || true
fi

systemctl daemon-reload
if [[ $new_config == yes ]]; then
    echo
    echo "Installed. Edit /etc/localbeat/server.toml (music folders, users), then:"
    echo "  sudo systemctl enable --now localbeat-server"
elif systemctl is-active --quiet localbeat-server; then
    systemctl restart localbeat-server
    echo "Updated and restarted."
else
    echo "Updated. Start it with: sudo systemctl enable --now localbeat-server"
fi
echo "Logs: journalctl -u localbeat-server -f"
