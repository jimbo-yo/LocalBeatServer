# LocalBeatServer: Project Notes

A small home server for **LocalBeat** (the user's Android music player,
`~/development/LocalBeat`): a minimal Linux system, meant to become an
installable image for a **Raspberry Pi**, that holds the FLAC music library and
serves it to LocalBeat's Connected edition from anywhere. Started 2026-11-08.

The design so far is in LocalBeat's **`docs/remote-access.md`** (read it
first); the parts this repo builds are summarised below. If a decision changes
here, update that note too (and the other way round).

## Principles

- Self-hosted only: no accounts, no third-party cloud, no data collection.
- Optional for LocalBeat: the player stays fully usable with no server.
- Keep the system minimal and boring; security updates automatic.

## Decided so far (from the design note)

- **Hardware:** the user's spare Raspberry Pi 4 to start (Pi 5 or a mini PC
  later if needed). Music on a USB 3 disk (not the SD card; powered enclosure
  for a hard drive), wired Ethernet, heatsink/fan for sustained encoding.
- **OS:** Debian minimal (or Alpine). OpenSSH (key-only, LAN), WireGuard,
  dynamic-DNS updater, unattended upgrades; nothing else.
- **Remote access: WireGuard, never open SSH.** UDP 51820 port-forwarded on
  the user's Fios router (public IPv4, 200/200 Mbps). Server tunnel address
  10.8.0.1/24; one peer (key) per phone; split tunnel on the phones
  (`AllowedIPs = 10.8.0.1/32`, LocalBeat only). The music service binds to
  10.8.0.1 only, backed by nftables. Configs: `docs/wireguard.md`.
- **Dynamic DNS via AWS Route 53** (the user works with AWS): a job on the Pi
  updates an A record when the Fios IP changes, using an IAM user allowed to
  change only that record.
- **Library:** FLAC only, the master copies, pushed from the laptop by
  CDRipPipeline (ripshelf) over SSH on the LAN. No stored Opus copies.
- **Opus on demand:** made when the phone asks for a song, with
  CDRipPipeline's settings (160 kbps, tags + cover copied, ReplayGain/R128
  tags stripped: opusenc turns them into a bogus +99.6 dB header gain), kept
  in a size-limited cache so repeats and seeking are instant. HTTP range
  requests on cached files.
- **Serving:** Navidrome (Subsonic/OpenSubsonic API) is the suggested starting
  point; or our own small catalogue + file protocol. Not decided.

## Remote access and phone setup (decided 2026-11-08; details: `docs/wireguard.md`)

- Plain WireGuard, one peer (key) per phone, no `PersistentKeepalive`;
  phones use the official WireGuard app with a split tunnel to 10.8.0.1
  only (LocalBeat only, Always-on VPN).
- Setting up a phone: two QR codes, Pi headless. (1) the phone's WireGuard
  config, printed over SSH with `qrencode -t ansiutf8` and scanned in the
  WireGuard app (holds the private key: show once, then delete it from the
  Pi); (2) LocalBeat's server address + token, typed or as a
  `localbeat://connect?...` link opened by the camera app. LocalBeat never
  handles WireGuard keys.
- Suggested (not yet agreed): an `add-person NAME` script first; an admin
  page later.

## Capacity (details: `docs/capacity.md`)

Up to ~10 users (the user and their son first). The Pi 4 is enough; the only
real work is making Opus on a song's first request (measure `opusenc` first).
Fios 200/200 is not a limit. Encode whole songs before serving so seeking
works. For other people later: Tailscale/Headscale, a copyright caution, Play
Store presentation rules (in the doc).

## Library layout (contract with CDRipPipeline)

`<library>/Artist/Album/NN. Artist - Title.flac` (multi-CD sets in one folder:
`2.07. Artist - Title.flac`), `cover.jpg`, embedded front cover, Vorbis
comments with MusicBrainz IDs, GENRE, ORIGINALDATE (Picard-style names; older
whipper/cyanrip rips use lowercase keys: compare case-insensitively). Besides the FLAC library
there's a **Miscellaneous** area (as is: AAC .m4a, MP3, some DRM .m4p that
can't be played, PDFs): served too, converted to Opus on demand like FLAC
(lossy sources at min(160 kbps, source bitrate)). An album that exists in both
is served from the FLAC. Details: CDRipPipeline's and LocalBeat's
CLAUDE.md.

## Plan

Build and test plan (milestones M0–M8, test layers): **`docs/plan.md`**.
Proposed so far, not decided: Ansible against stock Debian (tested in a
Debian VM on the laptop), image baked later; Navidrome vs own API settled
by acceptance tests. First step: M0, measure Opus encode speed on the Pi 4.

## Open questions

- Build the image how: Debian + a provisioning script/Ansible, pi-gen, or
  Yocto/Buildroot for a true appliance?
- Navidrome vs own API; how LocalBeat authenticates (beyond the WireGuard key).
- Backups of the library disk.
- Measure Opus encode speed on the Pi 4 first.
- LocalBeat login/token: what the `localbeat://connect` link carries, and
  how tokens are made and revoked on the server.
