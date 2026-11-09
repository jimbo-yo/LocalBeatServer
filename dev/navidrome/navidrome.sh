#!/bin/sh
# Navidrome on the laptop: a stand-in server for developing LocalBeat's client
# side and trying Navidrome against the requirements (docs/plan.md, M5).
#   ./navidrome.sh start | stop | logs | status
# http://localhost:4533. The library is mounted read-only; Navidrome's database
# lives in ./data (not in git). Plain `docker run`: this laptop has no compose.
set -eu
cd "$(dirname "$0")"
NAME=localbeat-navidrome
IMAGE=deluan/navidrome:0.64.2
# Laptop only for now. For the phone on the LAN: BIND=0.0.0.0 ./navidrome.sh start
BIND=${BIND:-127.0.0.1}

case "${1:-}" in
start)
    mkdir -p data
    docker run -d --name "$NAME" --restart unless-stopped \
        --user "$(id -u):$(id -g)" \
        `# Fedora's SELinux blocks bind mounts; this skips labelling for this one` \
        `# container instead of relabelling ~/Music with :z.` \
        --security-opt label=disable \
        -p "$BIND:4533:4533" \
        -e ND_MUSICFOLDER=/music \
        -e ND_DATAFOLDER=/data \
        -e ND_LOGLEVEL=info \
        -e ND_SCANNER_SCHEDULE="@every 1h" \
        `# Converted Opus is served with seeking only from this cache (default 100 MB).` \
        -e ND_TRANSCODINGCACHESIZE=2GB \
        `# No data collection, no third-party services (LocalBeat's principle).` \
        `# Navidrome's anonymous usage statistics are on by default:` \
        -e ND_ENABLEINSIGHTSCOLLECTOR=false \
        `# Artist bios and images come from Last.fm, Deezer, Spotify...:` \
        -e ND_ENABLEEXTERNALSERVICES=false \
        -e ND_LASTFM_ENABLED=false \
        -e ND_ENABLEGRAVATAR=false \
        -v "$PWD/data:/data" \
        -v "$HOME/Music/FLAC:/music/FLAC:ro" \
        -v "$HOME/Music/Miscellaneous:/music/Miscellaneous:ro" \
        "$IMAGE"
    ;;
stop) docker rm -f "$NAME" ;;
logs) docker logs -f "$NAME" ;;
status) docker ps --filter "name=$NAME" ;;
*) echo "usage: $0 start|stop|logs|status" >&2; exit 2 ;;
esac
