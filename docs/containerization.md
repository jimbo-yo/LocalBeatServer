# Containerization & Multi-Instance Deployment

`localbeat-server` is packaged as a self-contained OCI image (`server/Containerfile`) with built-in FLAC-to-Opus conversion (`claxon` + `libopusenc`) and a built-in `/healthz` probe (`localbeat-server healthcheck`).

## Deployment Topologies

### 1. Single Container (Environment-Variable Config)
Run without writing a `server.toml`:
```sh
podman run -d --name localbeat \
  -p 4533:4533 \
  -v /srv/music:/srv/music:ro \
  -v localbeat-cache:/var/cache/localbeat \
  -v localbeat-state:/var/lib/localbeat \
  -e LOCALBEAT_MUSIC=/srv/music \
  -e LOCALBEAT_USER=jim \
  -e LOCALBEAT_PASSWORD=a-long-random-secret \
  localhost/localbeat-server:latest
```

### 2. Prod + Dev Sharing the Same Library / Store
- **Compose**: `MUSIC_DIR=/srv/music LOCALBEAT_USER=dev LOCALBEAT_PASSWORD=secret podman compose --profile dev up --build`
- **Podman Quadlets** (`server/dist/quadlets/`): `sudo ./install.sh both`
- Setting `read_only_state = true` (`LOCALBEAT_READ_ONLY_STATE=true`) and `prune_cache = false` (`LOCALBEAT_PRUNE_CACHE=false`) lets a dev container share production playlists, kept lists, soundfonts, and the Opus cache without ever mutating prod state or deleting prod's Opus files.

### 3. Redundant / HA Multi-Instance (Shared Data Store)
Multiple `localbeat-server` instances can share the exact same `music` (`:ro`), `cache` (`:rw`), `state` (`:rw`), and `people`/`users` (`:ro`) directories:
- **Playlists, Kept, and SoundFonts/Mixes** coordinate across processes via `DirLock` (`<dir>/.<name>.lock` advisory file locks), unique `.<name>.<pid>.<seq>.tmp` atomic writes, and mtime/size-based live disk sync on every request.
- **Opus Cache**: each instance uses a unique `<song>-<pid>-<startup>-<seq>.opus.part` temp filename, cleans only temp files older than 2 hours on startup, and skips pruning cache entries newer than `cache_prune_grace_secs` (default 900 s).
- **Logins & Users**: polled every 5 s (plus `SIGHUP` on Unix) so added/revoked devices propagate to all replicas automatically.
- **Compose HA profile**: `MUSIC_DIR=/srv/music LOCALBEAT_USER=dev LOCALBEAT_PASSWORD=secret podman compose --profile ha up --build` starts `localbeat-a` and `localbeat-b` behind Caddy (`server/dist/ha/Caddyfile`) with active `/healthz` failover.
- **Shared NAS note**: NFSv4 (with `lockd`/`rpc.statd` or NFSv4 leases) and modern SMB support `flock`/`fcntl` advisory locks. Always keep `music` mounted `:ro` on serving containers.

## Environment Variables
All TOML fields can be provided or overridden via `LOCALBEAT_*`:
- `LOCALBEAT_CONFIG` — path to TOML config file (optional when `LOCALBEAT_MUSIC` or `LOCALBEAT_FLAC_DIR` is set)
- `LOCALBEAT_LISTEN` — bind address (default `0.0.0.0:4533`)
- `LOCALBEAT_MUSIC`, `LOCALBEAT_FLAC_DIR`, `LOCALBEAT_MISC_DIR`
- `LOCALBEAT_CACHE`, `LOCALBEAT_STATE`, `LOCALBEAT_PLAYLISTS`, `LOCALBEAT_KEPT`, `LOCALBEAT_SOUNDFONTS`
- `LOCALBEAT_PEOPLE`, `LOCALBEAT_USERS`, `LOCALBEAT_USER`, `LOCALBEAT_PASSWORD`
- `LOCALBEAT_WORKERS`, `LOCALBEAT_RESCAN_MINUTES`
- `LOCALBEAT_READ_ONLY_STATE`, `LOCALBEAT_PRUNE_CACHE`, `LOCALBEAT_CACHE_PRUNE_GRACE_SECS`
