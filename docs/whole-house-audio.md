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
  the DAC board, Wi-Fi, joins the server automatically).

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
