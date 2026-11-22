# LocalBeatServer

A lightweight self-hosted music server for the LocalBeat suite (with
[LocalBeat](https://github.com/jimbo-yo/LocalBeat) on Android and
[LocalBeatStudio](https://github.com/jimbo-yo/LocalBeatStudio) on Linux/Windows).

- **Subsonic / OpenSubsonic API** (`server/`): Rust HTTP server that indexes a
  FLAC + Miscellaneous music library, serves albums/covers/playlists, and
  transcodes to Opus on demand with a size-limited cache.
- **Self-hosted & private**: no accounts, no cloud, no telemetry. Designed to run
  on a small Linux home server behind WireGuard.
- **Host tooling (`host/`)**:
  - `setup.sh`: idempotent Fedora Server setup (firewalld, WireGuard, systemd).
  - `localbeat-people`: manages WireGuard peers, Subsonic logins, and QR onboarding.
  - `localbeat-admin`: LAN-only HTTPS admin UI for approving device join requests.
  - `localbeat-writers` / `localbeat-writer-session`: restricted SSH writer keys
    for pushing rips and removing old copies from LocalBeat Studio.

## Build & test

```sh
cd server
cargo test
cargo build --release
```

Host script tests (Linux):

```sh
host/test-writers.sh
host/test-admin.sh
```

Notes for working on the code are in [CLAUDE.md](CLAUDE.md) and [docs/](docs/).

## License

MIT: see [LICENSE](LICENSE).
