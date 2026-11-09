# Capacity and other people

Estimates and considerations behind the hardware choice (summary in
`CLAUDE.md`).

## Capacity (estimates, 2026-11-08)

- **Users:** the user and their son to start; at most ~10 people.
- **Pi 4 is enough**, not just for testing. Serving files, WireGuard and
  Navidrome (~100-200 MB RAM; a 2 GB Pi is plenty) are light. The real work is
  making Opus: estimated 5-15 s per song per core (4 cores), only on a song's
  first request thanks to the cache. Real-time streaming to 10 people is far
  below that. **Measure first:** `time opusenc --bitrate 160 song.flac /tmp/t.opus`;
  under ~5 s per song and the first-play wait won't matter.
- **Network:** Fios 200/200 Mbps symmetric, public IPv4 (no CGNAT expected;
  check). Hundreds of Opus streams (160 kbps) or 100+ FLAC (~1 Mbps).
- **Streaming:** encode the whole song first (a few seconds) and serve it from
  the cache, so HTTP range requests (seeking) work; streaming the encoder's
  output directly can't seek.

## For other people later

- WireGuard plus a port forward is a real hurdle for non-network people.
  **Tailscale** is WireGuard with automatic keys and NAT traversal (no port
  forward) but needs a Tailscale account (third party); **Headscale** is its
  self-hosted coordination server.
- Copyright: copying your own CDs for yourself is fine in many places; giving
  other people access to the rips may not be. Worth knowing before inviting
  people outside the household. (The user's own call.)
- Play Store (for LocalBeat): own-server music clients are an accepted
  category (Plex, Jellyfin, Symfonium, Subsonic clients). Avoid real album
  covers/artists in store screenshots and wording like "free music" or "share
  your library with friends"; never ship a default server or server
  directory. Details in LocalBeat's design note.
