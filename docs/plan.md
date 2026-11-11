# Plan: building and testing LocalBeatServer (2026-11-08)

Status: proposed, nothing built. Requirements come from [CLAUDE.md](../CLAUDE.md)
and LocalBeat's `docs/remote-access.md`.

## Two decisions first

**1. How to build it: provision with Ansible now, bake an image later.**
Flash a stock Debian arm64 image (or Raspberry Pi OS Lite, which is Debian
too) and set it up with an Ansible playbook run from the laptop over SSH.

- The same playbook runs against a throwaway Debian 13 VM on the laptop
  (KVM/libvirt), so every change is tested before it touches the Pi.
- Once it's stable, `pi-gen` or `debos` can wrap the same roles into a
  flashable image.
- Yocto/Buildroot is a lot of work and buys nothing until other people
  install it.

**2. Navidrome or our own API: decide with tests.**
Write the acceptance tests against the *requirements* first, then give
Navidrome a short trial against them. Requirements that may be hard for it:

- **Header gain:** ReplayGain/R128 tags must be stripped so the Opus header
  gain is 0 (Navidrome's transcode command is configurable, so probably fine).
- **Lossy sources:** Miscellaneous files encode at min(160 kbps, source
  bitrate).
- **Duplicates:** an album in both areas is served from the FLAC.
- **DRM files:** `.m4p` skipped cleanly.
- **Seeking:** HTTP range requests on transcoded files (unverified whether
  Navidrome serves transcoded output with a length and range support).
- **Tokens:** the `localbeat://connect?...token=` flow, revocable tokens.

If Navidrome fails the important ones, our own service is about 1–2k lines:
catalogue JSON, encode-to-cache, static file serving with range support. The
tests stay the same either way.

## Milestones

Each one is useful and tested on its own.

| # | Milestone | Done when |
|---|---|---|
| **M0** | **Measure the Pi 4.** Stock OS, USB 3 disk, real FLACs: time `opusenc --bitrate 160` single-threaded and 4 in parallel, watch `vcgencmd get_throttled` and temperature, measure disk read speed. | We know songs/minute per core and whether a fan is needed; decides whether the Pi 4 is enough. |
| **M1** | Repo skeleton, test fixture library, test runner (**done** 2026-11-10: `cargo test` in `server/`) | `cargo test` runs on the laptop |
| **M2** | Base OS role: SSH keys only (LAN only), unattended-upgrades, music disk mounted by UUID with `nofail`, nftables deny-by-default, service user | VM tests pass; a second playbook run changes nothing |
| **M3** | WireGuard role plus `add-peer` / `remove-peer` scripts (QR in the terminal, private key deleted afterwards, `wg syncconf`) | Simulated phone peers in network namespaces pass the network tests |
| **M4** | Route 53 dynamic-DNS updater (systemd timer) plus a least-privilege IAM policy | Updates a test record; IAM policy simulator denies every other record |
| **M5** | Music service: Navidrome trial, decide, then build or configure | Acceptance tests pass |
| **M6** | Library push from LocalBeat Studio (was ripshelf): rsync over SSH, key limited by `rrsync` to the library folder | A push from CDRipPipeline lands and the catalogue picks it up |
| **M7** | Deploy to the Pi: Fios port forward, CGNAT check (router WAN IP = public IP), test from a phone on LTE | Plays from outside the house; nothing visible to a port scan |
| **M8** | Later: image build, library-disk backups, admin page ("Add a person") | |

## Testing in layers

**1. Fixture library** (`tests/make-fixtures.sh`; generated, no real audio
committed). Short sine-wave files covering the library contract:

- Picard-style *and* lowercase whipper/cyanrip tag keys
- ReplayGain and R128 tags present (to prove they get stripped)
- embedded cover plus `cover.jpg`
- multi-disc album named `2.07. Artist - Title.flac`
- Miscellaneous area: 128 kbps AAC `.m4a`, MP3, a fake `.m4p`, a PDF
- one album present in both FLAC and Miscellaneous
- non-ASCII artist names

**2. Encoding tests** (laptop, no VM):

- Opus header gain exactly 0 (`opusinfo`/`ffprobe`): the +99.6 dB bug can't
  return
- tags and cover come through; no REPLAYGAIN/R128 tags remain
- about 160 kbps from FLAC; at most the source bitrate from lossy files
- `.m4p` gets a clear error, not a crash

**3. Service acceptance tests** (pytest + HTTP, service in a podman container):

- catalogue contents; FLAC wins for duplicates
- `Range:` requests return `206` with the right bytes; seeking works on cached
  files
- two simultaneous requests for the same song encode it once
- cache stays under its size limit, evicts least recently used; deleting it
  loses nothing
- bad or revoked token refused

**4. System and network tests** (libvirt Debian VM provisioned by the
playbook, test-only keys):

- `sshd -T` shows no password logins; unattended-upgrades enabled
- music port reachable from a WireGuard peer (10.8.0.2), not from the LAN
  address or the "WAN" side
- from outside only UDP 51820 shows up, and it's silent (`nmap -sU`
  open|filtered; junk packets get no reply)
- a removed peer is cut off while the others stay connected
- after a reboot everything comes back; with the disk missing the system
  still boots and the service waits rather than serving an empty library

**5. On the Pi** (manual checklist):

- M0 benchmarks repeated with N simultaneous users
- an hour of sustained encoding with the fan on, no throttling
- power pulled during a push: filesystem and library intact
- LTE ↔ Wi-Fi roaming mid-song
- real phone through the WireGuard app's "LocalBeat only" split tunnel

## Repo layout (proposed)

```
ansible/      inventory (pi, test-vm), roles: base, nftables, wireguard, ddns, music
scripts/      add-peer, remove-peer, ddns-update, bench-opus
service/      only if we build our own API
tests/        make-fixtures.sh, encode/, acceptance/, system/
vm/           virt-install / cloud-init for the Debian test VM
Makefile      fixtures, test, vm-up, provision-vm, provision-pi
```

Secrets (WireGuard keys, IAM credentials, tokens) never go in the repo: the
`.gitignore` covers keys; Ansible Vault or an untracked vars file holds the
rest.
