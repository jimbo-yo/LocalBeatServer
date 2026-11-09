# WireGuard and phone setup

Reference for LocalBeatServer's remote access; the decisions are summarised
in `CLAUDE.md`, the overall design in LocalBeat's `docs/remote-access.md`.

## WireGuard in brief (the user knows IPsec / SSL VPNs, not WireGuard)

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
