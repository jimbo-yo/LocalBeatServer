# Plan: building and testing LocalBeatServer

First written 2026-11-08 for a Raspberry Pi 4; rewritten 2026-11-11 for the
**2012 Mac Mini on Fedora Server 44**. Requirements and decisions:
[CLAUDE.md](../CLAUDE.md) and LocalBeat's `docs/remote-access.md`.

## Where things stand (2026-11-11)

- **The server is ours, in Rust** (`server/`): the OpenSubsonic subset
  LocalBeat uses, FLAC converted to Opus in the background. Navidrome stays
  on the laptop as the reference (`dev/navidrome/`).
- **Tests:** `cargo test` with a generated fixture library, plus a scan of
  the real library.
- **The laptop is the rehearsal.** The server runs there as the same systemd
  service the Mac will run (`server/dist/`), and was tested from the Pixel 9
  through `adb reverse`: AAC served as-is, FLAC converted on demand while
  playing, ranged requests, wrong login refused.
- **Why the rehearsal holds:** laptop and Mac are both x86_64 on Fedora 44.
  The binary built here runs there unchanged, and `opusenc`/`metaflac` are
  the same packages.

## How the Mac is set up: scripts, not Ansible

There is one server, and it's the same OS as the laptop, so small idempotent
shell scripts are enough (the less the better): `server/dist/install.sh`
(done) and a `host/setup.sh` for the base system. Ansible can come back if
there are ever several servers to manage.

## Milestones

| # | Milestone | Done when |
|---|---|---|
| **M0** | **Laptop rehearsal** (**done** 2026-11-11): service installed with `install.sh`, played from the phone | Phone plays FLAC and AAC through the service |
| **M1** | Tests (**done** 2026-11-10): fixtures, API, conversion | `cargo test` passes |
| **M2** | **Mac Mini base system** (**done** 2026-11-13) (`host/setup.sh`): Fedora Server 45 on the SSD, music at `/srv/music`, SSH keys only, `dnf-automatic` for security updates, firewalld deny-by-default, power-on after a power cut, fan control, runs headless | A pulled plug and a reboot both come back unattended; a second run of the script changes nothing |
| **M3** | **Server on the Mac** (**done** 2026-11-13: 1,890 songs converted in ~25 min, ~77/min on 7 threads): copy library and cache over, `install.sh`, measure encode speed, play from the phone on the home network | Phone plays from the Mac; per-core encode speed known |
| **M4** | WireGuard and people (**done** 2026-11-13: `localbeat-people`, per-person revocable logins, two QR codes, the admin page) | VM tests pass; a peer added and removed on the Mac |
| **M5** | Dynamic DNS (**done** 2026-11-13: the ASUS router's free DDNS, `vpn.example.com`, in place of Route 53) | The name resolves to the home's public IP; phones use it as their endpoint |
| **M6** | Library push from LocalBeat Studio: rsync over SSH, key limited by `rrsync` to `/srv/music` (**server side done** 2026-11-14: `localbeat-writers`, `startScan`; Studio's outbox next, CDRipPipeline `docs/server-library.md`) | A new rip lands, gets scanned and converted |
| **M7** | Away from home (**works** 2026-11-13 from mobile data and home Wi-Fi): Fios port forward, CGNAT check (router WAN IP = public IP), phone on LTE | Plays outside the house; a port scan sees nothing |
| **M8** | Later: Fedora package (RPM), library backups, LAN discovery (mDNS), Windows service | |

### M2: the Mac Mini

- **Install:** Fedora Server 44 x86_64 on a USB stick; boot it by holding
  Option (Alt) at the chime. Wired Ethernet only (its Broadcom Wi-Fi needs a
  proprietary driver; not wanted).
- **Power-on after a power cut:** macOS's setting doesn't survive on Linux.
  The usual fix for this model is a register write at every boot
  (`setpci -s 0:1f.0 0xa4.b=0`, in a small systemd unit); prove it by
  pulling the plug.
- **Fan control:** `applesmc` plus `mbpfan`, so long conversions don't run
  hot. Check the temperature during M3's full conversion.
- **Firewall:** firewalld (Fedora's default, nftables underneath). For now
  SSH from the LAN only; later the music port on the tunnel only, plus
  WireGuard's UDP 51820.
- **Updates:** `dnf-automatic` applying security updates. A major Fedora
  upgrade about once a year, done by hand, after the laptop has gone first.

### M3: moving in

- Copy with `rsync -a` (it keeps modification times). The Opus cache is
  keyed by each song's path inside the library plus its modification time
  and size, so the laptop's `/var/cache/localbeat/opus` can be copied too and
  nothing is converted again.
- **Encode speed:** the server logs each conversion's time
  (`journalctl -u localbeat-server | grep converted`), so the first
  conversion of new songs on the Mac *is* the benchmark. Then decide
  `workers` (all cores but one, or fewer if it runs hot).
- **Reaching it before WireGuard:** listen on the Mac's LAN address with the
  port open to the home network only.
- **To decide:** at home the phone should find the server on the LAN (mDNS,
  decided), but away from home the service should only be reachable through
  the tunnel (10.8.0.1). That needs `listen` to take several addresses (LAN
  + tunnel), each one firewalled to its own network.

## Testing in layers

1. **Unit and API tests** (`cargo test`, done): fixture library (Picard and
   lowercase tag keys, ReplayGain/R128 tags, multi-disc, non-ASCII, AAC/MP3,
   duplicates, damaged tags, `.m4p`, PDF), conversion output (header gain 0,
   tags kept, RG/R128 stripped), API responses, the real library scan.
2. **Against both servers:** acceptance tests marked *core* (ours and
   Navidrome must both pass) or *per extension*, so LocalBeat only relies on
   what a server declares.
3. **The installed service on the laptop:** after each `install.sh`, a quick
   check from here and from the phone (ping, album list, ranged stream, wrong
   login). Worth turning into a script (`server/dist/check.sh`).
4. **System and network tests in a Fedora Server 44 VM** (libvirt on the
   laptop, so the laptop's own firewall and network are left alone):
   `host/setup.sh` + `install.sh` run twice with no changes the second time;
   `sshd -T` shows no password logins; the music port is reachable through
   the tunnel and not from the "WAN" side; UDP 51820 is silent to junk;
   a removed person is cut off while the others keep working; after a reboot
   everything comes back; with the music folder missing the service waits
   rather than serving an empty library.
5. **On the Mac** (by hand): pulled plug, full-library conversion with the
   temperature watched, power cut during a push (filesystem and library
   intact), LTE ↔ Wi-Fi roaming mid-song, the WireGuard app's "LocalBeat
   only" split tunnel.

## Repo layout

```
server/         the Rust server: src/, tests/, dist/ (service, install.sh)
host/           to come: setup.sh (base system), add-person, ddns-update
vm/             to come: the Fedora Server test VM (virt-install + kickstart)
dev/navidrome/  the reference server on the laptop
docs/           this plan, wireguard.md, capacity.md, brand/
```

Secrets (WireGuard keys, IAM credentials, passwords, tokens) never go in the
repo: `.gitignore` covers keys and the server's config files.
