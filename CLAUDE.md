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

## WireGuard (the user knows IPsec / SSL VPNs, not WireGuard)

A layer-3 VPN in the Linux kernel (since 5.6), UDP only, ~4,000 lines.

- **Fixed crypto** (Curve25519, ChaCha20-Poly1305, BLAKE2s): no negotiation;
  a broken primitive means a new protocol version. Runs fast on the Pi 4,
  which has no AES instructions.
- **Identity is a public key per peer**, like SSH: no certificates, no PKI,
  no users or MFA.
- **Cryptokey routing**: a peer's `AllowedIPs` is the routing table outbound
  (these destinations go to this peer) and the ACL inbound (a decrypted packet
  must come from an address in its sender's list).
- **No SAs**: handshake when traffic flows, rekey every 2 minutes, silent when
  idle. **Roaming built in** (endpoint follows the last authenticated packet:
  Wi-Fi → LTE mid-song just works). **Silent to scanners** (no reply to
  unauthenticated packets). **No address assignment**: tunnel IPs are static.

Server `/etc/wireguard/wg0.conf` (`systemctl enable --now wg-quick@wg0`):

```ini
[Interface]
Address    = 10.8.0.1/24
ListenPort = 51820
PrivateKey = <pi private key>

[Peer]                      # the user's phone
PublicKey  = <phone public key>
AllowedIPs = 10.8.0.2/32

[Peer]                      # the son's phone
PublicKey  = <son's phone public key>
AllowedIPs = 10.8.0.3/32
```

Phone config (loaded into the WireGuard app by QR code):

```ini
[Interface]
Address    = 10.8.0.2/32
PrivateKey = <phone private key>

[Peer]
PublicKey  = <pi public key>
Endpoint   = music.<domain>:51820
AllowedIPs = 10.8.0.1/32    # split tunnel: only the music server
```

- Keys: `wg genkey | tee phone.key | wg pubkey > phone.pub`.
- **No `PersistentKeepalive`**: the phone always starts the conversation
  (opening the NAT mapping) and the Pi only replies, so an idle tunnel sends
  nothing and costs the phone no battery.
- **One peer per person**: removing someone = delete their `[Peer]` block,
  then `wg syncconf wg0 <(wg-quick strip wg0)` (applies without dropping the
  others).
- The music service listens on 10.8.0.1 only, plus an nftables rule. From the
  internet the only open port is UDP 51820, and it's silent.

## Setting up a phone (decided 2026-11-08)

Two steps, two QR codes. The Pi stays headless: no monitor, no X session.

1. **Tunnel: the official WireGuard app** (existing, free, open source, by
   the WireGuard project; Play Store / F-Droid; nothing of ours).
   - On the Pi: make a peer for the phone, add it to `wg0.conf`, write the
     phone's config, print it as a QR code in the terminal over SSH from the
     laptop: `qrencode -t ansiutf8 < phone.conf`.
   - In the app: **+** → **Scan from QR code**. Optionally "included
     applications" = LocalBeat only, and Android's **Always-on VPN** for it
     (Settings → Network → VPN).
   - That QR holds the phone's **private key**: show it once, scan it on the
     spot, never screenshot/email/text it, then delete the config and key from
     the Pi. Leaked: remove the peer, make a new one.
2. **LocalBeat: server address + login/token.** Typed into LocalBeat's
   Settings ("Use remote server", Connected edition), or a second QR with a
   link like `localbeat://connect?server=10.8.0.1:4533&token=…`: the phone's
   normal camera app opens the link and LocalBeat fills in its settings (no
   camera permission or scanner in LocalBeat). LocalBeat never handles
   WireGuard keys.

Later (other people): a small admin page on the server, LAN-only, with "Add a
person" that makes the peer and shows both QR codes, numbered 1 and 2. Suggested
(not yet agreed): start with a script, `add-person NAME` → peer + both QRs
in the terminal.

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
