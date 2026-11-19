# Whole-house audio from the server (idea, 2026-11-19)

An idea, not a plan: nothing here is decided or built. The server always sits
in the same place and is always on, so it could also *play*: lossless, to
speakers anywhere in the house, controlled from a web page, the LocalBeat app
and LocalBeat Studio. Started from "could the server stream FLAC over
Bluetooth (LDAC / aptX Lossless)?".

## Why not Bluetooth

Checked 2026-11-19:

- **LDAC would work on the Mac as it is.** Its Bluetooth controller is
  Apple's (USB 05ac:828a, Broadcom inside, Bluetooth 4.0 with EDR), and
  Fedora 45 ships `libldac` for PipeWire. A USB Bluetooth 5.x adapter (Intel
  or Realtek chip) would be better supported and reach further. But LDAC is
  lossy (990 kbps at best, against CD's 1,411 kbps, and that rate drops out
  at a distance: 660 or 330 kbps in practice).
- **aptX Lossless is out on any Linux computer.** It's part of Qualcomm's
  Snapdragon Sound: a certified Qualcomm chip at both ends, no encoder Linux
  could use, no add-on that brings it. (The Pixel 9, a Tensor phone, can't
  send it either; it does send LDAC.) Plain aptX / aptX HD have an open
  encoder (libfreeaptx), in RPM Fusion rather than Fedora.
- **Range:** about 10 m in the open, less through walls and floors: from one
  fixed spot, a room or two, not the house.
- **Several speakers don't stay in sync:** one adapter can drive more than
  one, but Bluetooth has nothing to keep them together. Brands that group
  their own speakers do it from their phone apps.
- Bluetooth is off on purpose (`host/setup.sh`), and a player needs PipeWire
  running with nobody logged in.

The phone already streams from the server and sends LDAC to headphones, so
Bluetooth from the server adds little.

## Network speakers instead

The server sends the real FLAC (or the exact PCM) over the house network:
Wi-Fi range, truly lossless, rooms in sync.

| | How it works | Lossless | Rooms in sync | Hardware per room | Notes |
|---|---|---|---|---|---|
| **Snapcast** | `snapserver` on the server; a `snapclient` per room | yes (FLAC or PCM) | yes, sample-accurate | Raspberry Pi Zero 2 W (~$15) + a DAC board, into powered speakers | Free and open; per-room volume; all Linux. The most "ours" option |
| **UPnP/DLNA renderers** | the server tells the speaker which URL to play | yes (FLAC) | no (each plays on its own) | many off-the-shelf Wi-Fi speakers and streamers | LocalBeat's Cast/DLNA output is built, parked on branch `cast-dlna` (untested on real devices) |
| **Chromecast speakers** | the same, Google's protocol | yes (FLAC), up to 24/96 | Google's own speaker groups only | Chromecast built-in speakers, or a Chromecast Audio-style receiver | Same `cast-dlna` branch |
| **AirPlay 2 speakers** | the server sends to them (OwnTone does this on Linux) | yes (ALAC) | yes | widely sold speakers | Apple's protocol, reverse-engineered on Linux |

**Leaning:** Snapcast. It keeps everything on our own Linux code, matches the
"no accounts, no cloud" principle, gives true multi-room sync, and reuses
whatever powered speakers are around. Network speakers bought later could
join through DLNA or AirPlay.

## What we'd build

- **Server: a player.** A queue and transport (play, pause, next, seek,
  volume) per room or room group. With Snapcast, the server decodes FLAC
  (the libraries are already here: no Opus) and feeds `snapserver`'s input;
  rooms are Snapcast clients joined into groups. The Subsonic API has a
  `jukeboxControl` call for exactly this ("play on the server"); LocalBeat
  would use it, or our own extension if it falls short (detect capabilities,
  as with the other extensions).
- **Server: a "Player" web page.** Rooms, what's playing, the queue, volume;
  browse and search the library; playlists (they live here already). Home
  network only, like the admin page (and a login: the people's own, not the
  admin password). Python standard library like `host/localbeat-admin`, or
  served by the Rust server.
- **LocalBeat (phone): "Play on…".** Pick a room instead of the phone: the
  controls at the top then drive the server's player. The Connected edition
  only. (The Cast/DLNA work on `cast-dlna` is the phone sending to speakers
  itself; this is the server playing.)
- **LocalBeat Studio: the same "Play on…"**, and the queue in its player
  bar.
- **Per room (Snapcast):** a Pi Zero 2 W image or setup script (snapclient,
  the DAC board, Wi-Fi, joins the server automatically). Our own powered
  speaker for this: "A room speaker of our own" below.

## A room speaker of our own (sketch, 2026-11-19)

Designed alongside this note (the user's `Projects/speakers`): a powered
speaker with the Snapcast client and the amplifier inside, so a room needs
nothing but a power socket and the house Wi-Fi. Still an idea: nothing bought
or built.

### What it is

```
Mac Mini                                            each speaker (one per channel)
/srv/music -> player -> snapserver == Wi-Fi ==>  snapclient -> CamillaDSP -> DAC + amp -> woofer
              (queue)   FLAC codec,              (~1 s buffer,  (picks L or R,             -> tweeter
                        44100:16:2               in sync)        2-way crossover)
```

- **The speaker only plays.** No library, no login, no queue on it: snapclient
  plays what snapserver sends. Nothing on the speaker changes when the server
  or LocalBeat does.
- **Not a Subsonic client.** One was considered (Mopidy with a Subsonic
  plugin on each speaker) and set aside: a login per box, no control screen,
  rooms not in sync, and our `stream` turns FLAC into Opus unless the
  client asks for `format=raw` (or uses `download`), which plugins
  generally don't.
- **A stereo pair = two speakers, one Pi each.** Both get the same stereo
  stream; each one's CamillaDSP settings say which channel it plays (left or
  right). Same CamillaDSP settings on both, so both add the same delay.
- **Active 2-way, no passive crossover.** The amp's two channels drive the
  woofer and the tweeter separately; CamillaDSP splits the one channel into
  both (Linkwitz-Riley crossover, level matching, room/driver correction
  later). Cheaper than crossover inductors and capacitors, and tuning is an
  edit to a settings file.
- **44100:16:2 everywhere.** The FLAC library is CD rips, so snapserver's
  stream at 44.1 kHz / 16 bit is bit-perfect for it; the player resamples
  anything else (Miscellaneous). Snapcast's default is 48000:16:2: set it.
- **Bandwidth is no issue:** FLAC at CD quality is ~1 Mbps per stream.

### Hardware per speaker

Rough prices, November 2026:

| Part | Choice | ~Cost |
|---|---|---|
| Computer | Raspberry Pi Zero 2 W (not the original Zero: one slow core) + 16 GB card | $25 |
| DAC + amp | Raspberry Pi DigiAMP+ (formerly IQaudio): I²S DAC and 2×35 W class-D on a HAT; takes 12–24 V and powers the Pi through the header | $30 |
| Power | one 19–24 V brick (higher = more headroom); the only cord | $15–20 |
| Drivers | a budget woofer + tweeter (Dayton, SB Acoustics entry level); chosen by room size | $30–70 |
| Cabinet | MDF/plywood, terminals, port, damping; electronics on a removable back plate | $20–30 |

About **$120–175 a speaker**, $250–350 a stereo pair. Cheaper but fiddlier:
a PCM5102A DAC board + a TPA3116 amp board (~$20) and a separate 5 V supply
for the Pi (more wiring, more chance of hum). The HiFiBerry Amp2/Amp4
(~$50–60) is the well-supported alternative to the DigiAMP+.

### Software per speaker

- Raspberry Pi OS Lite (64-bit), **read-only root** (raspi-config's overlay
  file system), so pulling the plug can't damage the card. A speaker gets
  switched off at the wall.
- `dtoverlay=iqaudio-dacplus,unmute_amp` in `config.txt` (DigiAMP+), the
  onboard audio off.
- `snapclient` (server address fixed, or found by mDNS) → an ALSA loopback
  → `camilladsp` → the DigiAMP+. Per-speaker settings: name, channel (L/R),
  crossover.
- Wi-Fi power saving off (`iw wlan0 set power_save off`): the Pi's
  default causes dropouts.
- A setup script (or image) like `host/setup.sh`: idempotent, plain shell.

### Wi-Fi

The Zero 2 W has 2.4 GHz only and a small antenna on the board. Plenty for
1 Mbps, but a cabinet full of damping blocks it: Pi near the back panel or
the port, away from the wadding. If the 2.4 GHz band is crowded, a Pi 3A+
(~$25) adds 5 GHz. The RT-AX55 serves both bands.

### Server side, first version: MPD as a stand-in player

The player in "What we'd build" is the real work. To get speakers playing
before it exists:

- **MPD on the Mac** reading `/srv/music` directly (no Subsonic in the
  path), output a FIFO at 44100:16:2, controlled from any MPD app on the
  phone.
- **snapserver** with that FIFO as its source:
  `pipe:///run/snapserver/snapfifo?name=House&sampleformat=44100:16:2&codec=flac`.
  Both services must see the same FIFO: not under `/tmp` if either unit has
  `PrivateTmp`.
- **firewalld:** 1704 (audio), 1705 (control, JSON-RPC) and 1780 (snapserver's
  web page and control over HTTP) from 192.168.1.0/24 only, like 4533.
- LocalBeat's own player (and "Play on…" in LocalBeat and Studio) replaces
  MPD later, feeding the same snapserver: the speakers don't change.

### Open questions (speaker)

- Room sizes and budget: these choose the drivers, and the drivers choose
  the crossover.
- Volume: Snapcast's per-room volume (in software, before CamillaDSP) for
  everyday use, with the DigiAMP+'s hardware volume set once as the
  ceiling? Or the hardware volume driven from Snapcast?
- One speaker with both channels (a single box, mono or narrow stereo) for
  small rooms, as well as pairs?
- How a new speaker joins: a fixed server address, or mDNS, which the
  server is to announce anyway (LAN discovery, still to do).

## Open questions

- Which rooms, and which speakers are already there (powered speakers with a
  line input suit Snapcast best).
- One stream for the whole house, or different music in different rooms
  (Snapcast does both; the player then needs a queue per group).
- Whose queue is it: anyone at home can change what plays in a room, or only
  the person who started it?
- Latency: Snapcast buffers about a second, fine for music, noticeable when
  pressing pause. Acceptable?
- Power and noise: the Mac Mini runs the player all day (decoding FLAC is
  light, a few percent of one core).
