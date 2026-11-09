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
  10.8.0.1 only, backed by nftables. Config examples are in the design note.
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

## Library layout (contract with CDRipPipeline)

`<library>/Artist/Album/NN. Artist - Title.flac` (multi-CD sets in one folder:
`2.07. Artist - Title.flac`), `cover.jpg`, embedded front cover, Vorbis
comments with MusicBrainz IDs, GENRE, ORIGINALDATE (Picard-style names; older
whipper/cyanrip rips use lowercase keys: compare case-insensitively). Some
older albums are AAC `.m4a` only. Details: CDRipPipeline's and LocalBeat's
CLAUDE.md.

## Open questions

- Build the image how: Debian + a provisioning script/Ansible, pi-gen, or
  Yocto/Buildroot for a true appliance?
- Navidrome vs own API; how LocalBeat authenticates (beyond the WireGuard key).
- Backups of the library disk.
- Measure Opus encode speed on the Pi 4 first.
