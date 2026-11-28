# LocalBeatServer: Project Notes

A small home server for **LocalBeat** (the user's Android music player,
`~/development/LocalBeat`): a minimal Linux system, meant to become an
installable image for a **Raspberry Pi**, that holds the FLAC music library and
serves it to LocalBeat's Connected edition from anywhere. Started 2026-11-08.

**Two ways to run it (user, 2026-11-09):** the dedicated box (Pi image) and a
**desktop server**: something a person installs on an existing Linux or
Windows computer that runs in the background. Same protocol, same tests.

The design so far is in LocalBeat's **`docs/remote-access.md`** (read it
first); the parts this repo builds are summarised below. If a decision changes
here, update that note too (and the other way round).

## Principles

- Self-hosted only: no accounts, no third-party cloud, no data collection.
- Optional for LocalBeat: the player stays fully usable with no server.
- Keep the system minimal and boring; security updates automatic.

## Decided so far (from the design note)

- **Hardware (user, 2026-11-11):** the server is a **Mac Mini (2012)**
  (Intel x86_64), upgraded to a 1 TB SSD, music on the SSD under
  `/srv/music`, wired Ethernet. Replaces the Raspberry Pi 4 plan (no Pi
  image, Raspberry Pi OS or Imager any more). To check on it: encode speed
  (replaces M0), power-on after a power cut, fan control (`mbpfan`), runs
  headless.
- **OS: Fedora Server 45** (installed 2026-11-13; the laptop is still on
  44 and will follow: a binary built on 44 runs on 45, not the other way
  round, so build on the laptop until it upgrades). `dnf5-automatic`:
  security updates daily, reboot when needed. Then OpenSSH (key-only, LAN),
  WireGuard, the dynamic-DNS updater; nothing else.
- **The Mac Mini setup:** Macmini6,2 (i7-3615QM, 8 GB, 1 TB SSD), host
  `LocalBeatServer`. Personal LAN/WAN IPs, MAC address, router details, and
  DDNS hostname live in `CLAUDE.local.md` (gitignored). Base system by
  **`host/setup.sh`** (idempotent): LVM root 100 GB, `fedora/music` 800 GB XFS
  at `/srv/music` (nofail), SSH keys only, no root; firewalld zone
  FedoraServer: SSH from home LAN only, Cockpit closed; power on after a power
  cut (`power-on-after-power-cut.service`: HM77 register 0xa4 bit 0 clear);
  Cockpit, Bluetooth, ModemManager, VM guest tools, iSCSI, multipath switched
  off; `localbeat-server` drop-in `RequiresMountsFor=/srv/music`.
  Fan control: **`host/macfan`** + `macfan.service` (installed by setup.sh).
  Under Linux the SMC keeps the fan at 1800 RPM however hot the CPU gets
  (85-90 °C under full conversion load), and mbpfan left Fedora after 42; it
  does honour a raised `fan1_min`. macfan raises it with the CPU package
  temperature: 1800 RPM up to 55 °C, linear to 5500 at 80 °C, down only 400
  RPM at a time; back to 1800 on stop. With it the full conversion holds
  ~79 °C at ~5000 RPM.
- **Remote access: WireGuard, never open SSH.** Server tunnel address
  `10.8.0.1/24`; one peer (key) per phone/computer; split tunnel on clients
  (`AllowedIPs = 10.8.0.1/32`, LocalBeat only). Configs: `docs/wireguard.md`.
  - Router forwards UDP `51820` to the server's LAN IP.
  - On the server: `wg-quick@wg0` and firewalld rules from `host/setup.sh`;
    clients added with **`sudo localbeat-people add NAME [--endpoint HOST]`**
    (also `remove`, `list`): next free `10.8.0.N`, preshared key, `wg
    syncconf`, the phone's config shown once as a QR code, its private key
    never on disk. Endpoint kept in `/etc/localbeat/wireguard-endpoint`.
  - The server listens on `0.0.0.0:4533`; firewalld lets `4533` in from the
    home LAN and `10.8.0.0/24` only; the router forwards only UDP `51820`.
  - **One address everywhere: `http://10.8.0.1:4533` with the tunnel on.**
    With router NAT loopback, the tunnel works on home Wi-Fi too; the LAN
    address (`<server>:4533`) still works at home without the tunnel.
- **Dynamic DNS:** updated by the router (no daemon needed on the server);
  hostname stored in `/etc/localbeat/wireguard-endpoint`.
- **Library:** FLAC only, the master copies, pushed from the laptop by
  CDRipPipeline (LocalBeat Studio, formerly ripshelf) over SSH on the LAN. No stored Opus copies.
- **Opus on demand:** made when the phone asks for a song, with
  CDRipPipeline's settings (160 kbps, tags + cover copied, ReplayGain/R128
  tags stripped: opusenc turns them into a bogus +99.6 dB header gain), kept
  in a size-limited cache so repeats and seeking are instant. HTTP range
  requests on cached files.
- **Serving: Navidrome to start** (user, 2026-11-09), Subsonic/OpenSubsonic
  API; own protocol only if the trial fails something important. Navidrome
  runs natively on Linux, Windows and macOS (and installs as a service), so it
  suits the desktop server too. Client work comes first, against Navidrome
  on the laptop: `dev/navidrome/navidrome.sh` (findings below).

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

## Our own server in Rust (decided 2026-11-09)

- After the client works against Navidrome: a **Rust** server implementing the
  OpenSubsonic subset LocalBeat uses (~15 endpoints; no web UI), ~3–5k lines.
  Fixes what the trial found: encode whole songs before serving (seekable on
  first play), embed the cover, strip RG/R128, prefer FLAC over duplicates.
  One binary for the Pi, Linux and Windows (systemd / Windows service).
  Opus encoding stays libopus (via ffmpeg/opusenc first, maybe FFI later)
- **Started 2026-11-09, instead of Navidrome on the Pi** (user: don't spend
  time setting Navidrome up on the Pi; go straight to a server that does just
  what LocalBeat needs). Navidrome stays the laptop reference for the tests.
- **Opus: pre-converted in the background** (user, 2026-11-09), replacing
  "on demand + size-limited cache". Measured: `opusenc` at ~50× real time per
  core on the laptop (9.5 min song: 11 s); the Pi 4 is probably ~10×, so a
  70-min track would take ~7 min on demand, too slow for a first play. So the
  server converts the whole library while idle (~6 h of Pi time once for
  today's library, ~2.2 GB of Opus for 9.8 GB of FLAC) and new rips as they
  arrive; on-demand conversion only as a fallback (streamed while
  converting). The Opus cache is disposable: delete it any time, it rebuilds.
  Same settings as CDRipPipeline's `flac2phone.sh`: strip REPLAYGAIN_* and
  R128_* from a temporary copy, then `opusenc --bitrate 160` (tags and cover
  copied by opusenc)
- **Both servers stay supported.** LocalBeat uses only the standard subset
  both implement; extras are named OpenSubsonic extensions
  (`getOpenSubsonicExtensions`) that LocalBeat uses only when the server
  declares them, falling back otherwise. Detect capabilities, not server
  names. Acceptance tests are marked core (both must pass) or per extension

## The Rust server (`server/`)

```sh
cd server
cargo build --release
cargo test
cp localbeat-server.example.toml localbeat-server.toml   # holds passwords: not in git
./target/release/localbeat-server localbeat-server.toml
```

- Fedora's Rust (1.99, no rustup; on the Ubuntu Surface: rustup, `~/.cargo/bin`).
  Needs `opusenc` and `metaflac` on PATH (the tests also ffmpeg/ffprobe)
- Tests: `cargo test` (~10 s). `tests/make-fixtures.sh` generates a small fake
  library (sine waves: Picard and lowercase keys, ReplayGain/R128 tags,
  multi-disc, curly quotes, non-ASCII, AAC/MP3, an AAC duplicate of a FLAC
  album, a damaged ID3 year, .m4p, PDF); needs sox, flac, metaflac, ffmpeg,
  ImageMagick. `tests/real_library.rs` scans `~/Music/FLAC` and
  `~/Music/Miscellaneous` when present: no FLAC may be left out; it lists
  files with problems (e.g. no length in the header) without failing.
  The code is a library (`src/lib.rs`) plus a thin `main.rs`, so tests drive
  the router in-process
- **Ask before building** while the user runs other heavy builds (e.g. the CD
  ripper): the laptop can't take two at once (user, 2026-11-09)
- Laptop dev config: `server/localbeat-server.toml`, port 4534 (Navidrome
  keeps 4533), same `dev` login as `dev/navidrome`, `workers = 1` (the first
  start converts the whole library in the background). Phone:
  `adb reverse tcp:4534 tcp:4534`, LocalBeat address `http://127.0.0.1:4534`
- Code: `config.rs` (TOML; `music = "/srv/music"`, the old `libraries =
  [".../FLAC", ".../Miscellaneous"]` still read when it names one music
  folder), **`layout.rs`** (the library on disk, the one place for it: music
  folder, FLAC / Miscellaneous / Removed, playable vs music files, song paths
  always `/`, song ids; see `GLOSSARY.md`, `docs/adr/0001`), `remove.rs`
  (`localbeat-server remove MUSIC`), `library.rs` (scan with lofty, album grouping,
  covers, rescans reuse unchanged files), **`stamp.rs`** (the version stamp:
  size, modified time and ctime to the nanosecond; decides rereading and the
  Opus copy's name; retag keeps the modified second but moves it 1 ms, so
  Windows, with no ctime, sees retags too; the one-time rename of copies with
  the old whole-second names in `Converter::prune` goes once the Mac has
  run it), **`tags.rs`** (LocalBeat tags: genres, moods, the AI-enriched
  marker and the front cover, read and written in each format's own tag;
  `open` reads a song once for the scanner too; one rule for several values:
  split on `;` / NUL, repeats ignoring case dropped; tests `tests/tags.rs`,
  a round trip in FLAC, Opus, Ogg, MP3, M4A), `retag.rs` (`localbeat-server
  retag`: the requests, path checks, the folder's cover file), `opus.rs` (FLAC→Opus like
  flac2phone.sh; background conversion, on-demand jobs streamed while
  converting), `subsonic.rs` (auth, JSON responses like Navidrome's: ping,
  getLicense, getOpenSubsonicExtensions, getMusicFolders, getAlbumList2,
  getAlbum, getSong, search3 (empty query = everything), getCoverArt,
  stream, download; playlists: see "Users, devices and playlists"),
  `fmp4.rs` (`stream?format=fmp4`, below)
- Only FLAC is converted; Opus/AAC/MP3 are served as they are (no
  "min(160 kbps, source)" re-encoding yet). Responses are JSON only (`f=json`;
  LocalBeat's choice); no XML yet
- An album both in FLAC and as a lossy copy (same MusicBrainz release, or
  same album artist + title, folded) is served from the FLAC only. Files
  whose tags lofty rejects (an ID3 year "19__") are re-read in relaxed mode
  (broken items dropped, nothing guessed). A song's `musicBrainzId` is the
  recording (Vorbis `MUSICBRAINZ_TRACKID`)
- Request log: one line per call (`localbeat_server::http`: method, u, id,
  type, format, maxBitRate, query, status, ms to headers, Range), never the
  login (`t`/`s`/`p`); getCoverArt at debug only. Tested by `tests/logging.rs`
- Still to do: our own OpenSubsonic extensions (e.g. "converted and
  seekable"), Windows service, LAN discovery. (Done 2026-11-13: background
  conversion at low priority via the unit's Nice=10; per-person logins;
  the admin page.)

## Fragmented MP4 for LocalBeat TV (built 2026-11-27; on the Mac since 2026-11-27)

- **`stream?id=…&format=fmp4`**, declared as the extension
  **`localbeatFmp4`** (v1). For LocalBeat TV (Vega OS, LocalBeatTV repo): its
  player refuses `http://` URLs and raw FLAC/MP3 bytes through MediaSource,
  but plays fragmented MP4. Reply: `audio/mp4`, chunked, `Accept-Ranges:
  none`, no Range; HEAD sends only the headers.
- **Never re-encoded**: the coded frames are the source's bit for bit.
  FLAC stays FLAC (`fLaC` + `dfLa`, `codecs="flac"`), AAC/ALAC keep the
  `.m4a`'s own sample entry, MP3 is `mp4a` object type 0x6B
  (`mp4a.40.34`). Only `.flac`, `.m4a`, `.mp3`; others get an error, as do
  DRM/unknown `.m4a` entries; `.m4p` is never in the library. `format=raw`
  and `download` unchanged.
- **Done in Rust, not ffmpeg** (`src/fmp4.rs`, 2026-11-27): Fedora's ffmpeg
  pulls in ~200 packages (GTK, Mesa, LLVM, Tesseract), and the first try
  (ffmpeg as a subprocess) failed to install on the Mac. Readers: FLAC
  frames (header CRC-8 + frame CRC-16, ID3v1 at the end tolerated), MP3
  frames (Layer III; ID3v2/v1, APE skipped; Xing/Info/VBRI frame left out
  as ffmpeg does), MP4 sample tables (moov anywhere; fragmented sources
  refused). Writer: the layout of `ffmpeg -c:a copy -movflags
  frag_keyframe+delay_moov+default_base_moof` (ftyp iso5, moov with empty
  tables + mvex, then ~1 s moof + mdat pairs).
- **Gapless via an edit list**: the `.m4a`'s own `elst`, else iTunes'
  `iTunSMPB` tag (delay 2112 on iTunes AAC), else for MP3 the LAME header's
  delay + 529 and padding. ffmpeg itself leaves the MP3 one out and doesn't
  apply edit lists to MP3 in MP4 when decoding (it does for AAC). Whether
  Vega's player applies them is not yet known.
- `localbeat-server fmp4 FILE > out.mp4`: the same repack from the command
  line (checks by hand, or over a whole library).
- Checked 2026-11-27: 33 random songs copied from the Mac (13 FLAC, 10
  iTunes AAC, 10 MP3): packets and decoded audio identical to the source
  (ffmpeg). Then the whole library on the Mac (6285 .flac/.m4a/.mp3, 95
  min at nice 19): all repack except `Green Day/American Idiot/Letterbomb.m4a`,
  which is cut short on disk since 2019 (1 MB of a 4.9 MB mdat; the reply
  carries its first 52 s, then ends with an error). Tests: `tests/fmp4.rs` (own small library made with ffmpeg:
  packet hashes equal, decoded audio equal for FLAC/AAC, MP3 at the edit
  list's offset; boxes ftyp, moov, then moof + mdat; extension, raw, HEAD)
  and unit tests in `fmp4.rs`.

## Server status (built 2026-11-19; on the Mac since 2026-11-19)

- `getServerStatus` (extension `localbeatServerStatus`, any login; for
  LocalBeat Studio's Settings → "Server status" window), `src/status.rs`:
  fastfetch's plain text (settings written to `<cache>/fastfetch.jsonc`:
  no logo, CPU temperature, no LocalIp/Disk; fastfetch 2.x dropped
  per-module flags and exits 0 on bad options, so output starting
  "Error:" falls back to `--structure`), each file system (statvfs: total,
  used, available, which folders it holds), the libraries, `<music>/Removed`
  and the Opus cache (files, bytes), Opus copies made / needed, counts,
  scan state, version, uptime. Test: `tests/api.rs` `server_status`
- The unit no longer has `ProcSubset=pid` (fastfetch needs /proc/meminfo,
  uptime, loadavg; `ProtectProc=invisible` still hides other processes).
  setup.sh installs `fastfetch`. Deployed with a one-off
  `~/localbeat/install-status.sh` (setup.sh + install.sh; old files in
  `~/localbeat/backup-20261119-status`); checked with my-windows-pc's login:
  0.1 s, fastfetch shows the CPU at 44 °C at idle

## Logins (built 2026-11-13)

- One login per person: a random 24-character secret in
  `/etc/localbeat/people/NAME` (root:localbeat 640), settings `people =
  "/etc/localbeat/people"`. The server reads the folder at start and on
  SIGHUP (`systemctl reload localbeat-server`, the unit's ExecReload), so
  adding or revoking needs no restart. `[[user]]` in the settings still
  works and wins over a people file of the same name; the Mac has none
  since 2026-11-13 (`dev` removed: per-person logins only). Bad names, secrets under 16 characters and
  hidden files are skipped with a warning. Code `src/logins.rs` (2026-11-28):
  the logins and the users file are one snapshot, swapped whole on reload;
  its `authenticate` (token, `p`, `enc:`) returns the caller (device and
  user), which the handlers use. Tests: `tests/logins.rs`, unit tests in
  `logins.rs`
- `localbeat-people add NAME` makes the WireGuard peer *and* the login and
  shows two QR codes (1: WireGuard config; 2: the
  `localbeat://connect?server=http%3A%2F%2F10.8.0.1%3A4533&user=NAME&secret=…`
  link, also printed as text to type in); `login NAME` gives a new secret
  (old one stops working; WireGuard keys kept; also for home-only people
  without a tunnel); `remove NAME` deletes both; `list` shows both
- Subsonic token auth (md5(secret + salt)) needs the secret on the server,
  hence a random secret rather than a chosen password. LocalBeat opens the
  `localbeat://connect` link since 0.9.5 (Connected edition; asks first)

## Writers: computers that push rips (built 2026-11-14)

- **Removing from the library** (2026-11-19, for LocalBeat Studio's "Remove
  from library…"): writer keys now run **`host/localbeat-writer-session
  /srv/music`** (installed to /usr/local/bin by setup.sh) instead of rrsync
  directly. It hands rsync to `rrsync -munge -no-del` as before, and adds
  one command, `localbeat-remove`: paths on stdin, one per line, relative
  to a library folder (the Subsonic song `path`); each found in FLAC and/or
  Miscellaneous moves to **`/srv/music/Removed/<date-time>/<FLAC|Miscellaneous>/<path>`**
  (outside the libraries, so never scanned); an album folder left with no
  music goes along (cover, log), an emptied artist folder is removed.
  Refused: `..`, `.`, absolute, `\`, non-music files; symlinks not followed.
  Undo = move back + scan. `localbeat-writers upgrade` rewrites older
  rrsync lines (setup.sh runs it). Since 2026-11-28 the removing is done by
  **`localbeat-server remove /srv/music`** (`src/remove.rs`, tests
  `tests/remove.rs`); the session script only hands each command on.
  **Installing that on the Mac: the new binary first (`install.sh`), then
  `setup.sh`** (the new session script calls `localbeat-server remove`).
  Tests in `host/test-writers.sh` (29: the keys and which program each
  command reaches)

- **`host/localbeat-writers add NAME [KEY.pub]`** (also `remove`, `list`),
  run as the music owner **without sudo** (installed to /usr/local/bin by
  setup.sh, which also installs `rsync-rrsync`): one line per computer in
  musicuser's authorized_keys, `restrict,from="192.168.1.0/24",command="/usr/bin/rrsync
  -munge -no-del /srv/music" KEY localbeat-writer:NAME`. Test:
  `host/test-writers.sh` (anywhere, scratch file). For LocalBeat Studio:
  CDRipPipeline `docs/server-library.md`
- Writers: `my-laptop` (Fedora laptop, key `~/.ssh/localbeat-studio`, no
  passphrase so Studio can push unattended)
- Checked on the Mac 2026-11-14 with that key: rsync into /srv/music works
  (needs `--mkpath` for new folders; `--chmod=D755,F644` so the server can
  read); commands refused ("does not run rsync"); `..` refused; absolute
  paths land under /srv/music; `--delete` and `--remove-source-files`
  refused; port forwarding "administratively prohibited"; `--checksum
  --dry-run` lists nothing for an identical album (Studio's verify step).
  Not tested: from the tunnel (the laptop has no peer yet; the firewall and
  from= both refuse it)
- Fedora 45's rrsync (rsync 3.5) spells it **`-munge`**, not `-munge-links`;
  an unknown option makes rrsync refuse every call. The Mac's
  /usr/local/bin/localbeat-writers still has the old spelling until
  setup.sh runs again (the my-laptop line was fixed by hand; backup
  ~/.ssh/authorized_keys.bak-writers)
- `startScan` / `getScanStatus` (standard Subsonic, any login): a scan
  now instead of the 10-minute rescan; a scan asked for during one runs
  after it (`rescan` loops on `scan_again`). Tests in `tests/api.rs`. On
  the Mac since 2026-11-14 but not called there yet (needs a login for the
  laptop: step 3 of the Studio plan)

## Admin page (built 2026-11-13)

- **`host/localbeat-admin`** (Python 3, standard library only): HTTPS on
  the Mac's home address, **https://192.168.1.10:8443**, firewalled to
  the home network (not the tunnel: user's choice). Self-made certificate
  from setup.sh (10 years; the browser warns once; Let's Encrypt can't
  issue for a home-only page without opening port 80 or owning a DNS zone).
  Admin password (`sudo localbeat-admin set-password`, scrypt hash in
  /etc/localbeat/admin-password; HTTP Basic, wrong tries slowed 2 s).
- Does nothing itself: runs `localbeat-people` (`add/login --json`, `list
  --json`, `users --json`), so page and terminal agree. List of people (tunnel, last seen,
  login), Add (both QR codes, labelled 1 WireGuard app / 2 camera-LocalBeat,
  shown once, plus the login as text), New login, Remove (confirm page).
  Forms need this start's token and a same-origin request (no CSRF);
  no-store, CSP, no request logging. `localbeat-admin.service` runs as root
  (WireGuard), sandboxed to /etc/wireguard and /etc/localbeat; starts once
  the password exists. Test: `host/test-admin.sh` on the Mac (71 checks, no
  root, scratch files; `SERVER_BIN` = the server binary)
- **Devices in the server binary** (2026-11-28, `server/src/people/`,
  `docs/adr/0002`): `localbeat-people` is now a wrapper for
  **`localbeat-server people`**; same commands, output and files, plus
  `list --json` (replaces `--tsv`), `users --json` (the server's getUsers
  definition), `add --suggest TEXT [--phone]` (picks a free name: the
  claim's naming moved out of the page), `add --writer-key -` (whole device
  or nothing), and `remove` takes the writer key too (also from the
  terminal). One users-file reader (`config::parse_users`) for server and
  tool. System actions behind `people::system::System` (`Real`; tests a
  stand-in). Tests `tests/people.rs`. **On the Mac: install.sh (binary)
  first, then setup.sh, then test-admin.sh**

## Users, devices and playlists (built 2026-11-17, branch `playlists`; on the Mac since 2026-11-17)

Design: LocalBeat **`docs/control.md`** (AI control and playlists; the
order of work for the whole suite). Decided by the user 2026-11-17:
- **Playlists live on this server**, so one playlist shows on the phone, in
  Studio and to an AI (`localbeat mcp` in Studio's CLI, next step). The
  phone keeps its own playlists only for the offline edition / no server.
- **Devices belong to users.** Each login is a device; the **users file**
  (`users = "/etc/localbeat/users"`, lines `jim: my-phone my-windows-pc
  my-linux-pc`, read with the logins at start and on SIGHUP) says whose.
  A login not listed is a user of its own. Playlists belong to the user, so
  all their devices see and edit the same ones. Step 1b (built 2026-11-17,
  branch `devices`; on the Mac since 2026-11-17: host/ copied to
  ~/localbeat, old scripts in ~/localbeat/backup-20261117, test-admin.sh
  87/87 there, setup.sh run):
  `localbeat-people add DEVICE --user NAME`, `localbeat-people user DEVICE
  NAME`, `remove` drops the device from the file, `list` shows the user
  (TSV column 5); the admin page's Approve has a "whose device?" box (Studio
  may suggest one: join request `user`), the people table a User column to
  change it (`/user`). Tests in `host/test-admin.sh` (87 checks).
- **Sharing:** the owner shares with named users (`sharedWith`) or everyone
  (`public`); they see and play it, only the owner changes it (error 50).
- Calls: `getPlaylists`, `getPlaylist`, `createPlaylist` (with
  `playlistId` = replace the songs: how clients reorder), `updatePlaylist`
  (`songIndexToRemove` counts the songs shown), `deletePlaylist`, `getUsers`
  (user names, any login). Unknown song ID or user = error 70, nothing
  changed. Extensions declared: `formPost` (parameters, login included, in
  a form POST body; parameters may repeat; last value wins for single ones)
  and our `localbeatPlaylistSharing` (`sharedWith` in and out). Replies add
  `owner` (the user), `readonly`, `missing`, `sharedWith` (owner only).
- Stored in `playlists = "/var/lib/localbeat/playlists"` (unit:
  `StateDirectory=localbeat`; back it up), one `<id>.json` each (`p` + 12
  hex), written to .tmp, synced, renamed. Entries keep the song's library
  path plus MusicBrainz recording, artist, title, album, length: found by
  path, else recording, else folded artist + title (FLAC first, same album,
  closest length). After each scan, entries found under a new path get it;
  ones not found stay in the file and are left out of replies (`missing`).
- Code `src/playlists.rs`: the store, the lookup and the rules behind
  `Store::session(user, catalogue, users)` (list, get, create, replace, edit,
  delete; errors NotFound / NotOwner / UnknownSong / UnknownUser / BadIndex);
  `subsonic.rs` only reads parameters, maps errors to codes and writes JSON.
  Tests `tests/playlist_rules.rs` (the rules, no HTTP), `tests/playlists.rs` (devices of one user, sharing, editing,
  formPost, restarts, renamed / replaced / vanished songs, users file)
- On the Mac 2026-11-17: built in WSL Fedora 45 (same glibc as the Mac),
  staged in ~/localbeat (old binary kept as `localbeat-server.prev-20261117`),
  installed by a one-off `~/localbeat/install-playlists.sh` (users file,
  `users` + `playlists` added after `people` in server.toml, backup
  `server.toml.bak-20261117`, install.sh). /etc/localbeat/users: `jim:
  my-phone my-windows-pc my-linux-pc`. Checked from Windows over the tunnel
  with my-windows-pc's login: extensions, getUsers (`jim`), create (owner
  jim), update, get, delete. Not checked there: surviving a restart (the
  tests cover it)

## Joining from LocalBeat Studio (built 2026-11-16, not yet on the Mac)

Design and protocol: CDRipPipeline **`docs/joining.md`**. Studio's Settings
page sends `POST /join` to the admin page (no admin password, home network
only) with the computer's own public keys (WireGuard; for an admin also an
ssh-ed25519 key) and shows a code; the page's "Waiting to join" card shows
the same code with Approve / Approve as listener / Deny. Approve runs
`localbeat-people add NAME --public-key KEY --json` (new option: no private
key made here; the JSON now has a `tunnel` object) and, for an admin,
`localbeat-writers add NAME` as the music's owner via `setpriv`; Studio
fetches the answer (`GET /join/ID`, bearer token) including the host key to
pin, then confirms with `DELETE`. Requests: `/etc/localbeat/requests/`
(root 600, token stored hashed), an hour each, at most 5 waiting. Removing
a person on the page also removes their writer key; the people table has a
"Sends rips" column. The admin unit now has `ProtectHome=tmpfs` +
`BindPaths=<owner>/.ssh` and CAP_SETUID/CAP_SETGID (setup.sh). Tests:
`host/test-admin.sh` (join section; `D=path/to/host` to run outside
~/localbeat; needs wg, openssl, qrencode). To do on the Mac: copy host/,
run setup.sh, run test-admin.sh.

## Containerization (started 2026-11-27)

- **Goal:** package `localbeat-server` as a portable OCI image so it can run on
  the Fedora Server Mac Mini (separate **prod** and **dev** containers sharing
  `/srv/music`), natively on Windows 11 via WSL Containers (`wslc.exe`), or
  anywhere with Podman/Docker. Later: GitHub Actions CI/CD publishing to GHCR.
- **Fedora Server runner: Podman + Quadlets** (not Kubernetes — overkill for a
  single 8 GB host). Host-level pieces (`macfan`, `power-on-after-power-cut`,
  WireGuard, `firewalld`, SSH `localbeat-writer-session`, `localbeat-backup`,
  `localbeat-admin`) stay on the host.
- **Image (`server/Containerfile`, `server/.dockerignore`):** multi-stage
  `rust:1-slim-trixie` → `debian:trixie-slim`, installs `flac` (`metaflac`),
  `opus-tools` (`opusenc`), and `fastfetch`, runs as non-root `localbeat`,
  `ENTRYPOINT ["/usr/local/bin/localbeat-server"]`, default `CMD`
  `/etc/localbeat/server.toml`. First build succeeded 2026-11-27.
  `server/src/main.rs` now handles `SIGTERM`/`SIGINT` (`with_graceful_shutdown`)
  so container stops exit immediately instead of waiting 10 s for `SIGKILL`.
- **Prod + dev mounts and isolation (`server/dist/quadlets/`):**
  - `localbeat-server.container` (prod, port `4533`),
    `localbeat-server-dev.container` (dev, port `4534 -> 4533`),
    `dev.example.toml`, and `install.sh <dev|prod|both>` (stamps the host
    `localbeat` UID/GID so existing permissions work untouched).
  - `/srv/music` mounted **read-only (`:ro`)** into both containers;
    `SecurityLabelDisable=true` avoids relabeling the 800 GB XFS volume or
    disrupting SSH writers.
  - `/etc/localbeat/{server.toml|dev.toml,people,users}` mounted `:ro`;
    `ReloadSignal=SIGHUP` keeps `localbeat-people`'s
    `systemctl reload localbeat-server` working.
  - Writable mounts are separate per container: prod uses
    `/var/cache/localbeat` and `/var/lib/localbeat`; dev uses
    `/var/cache/localbeat-dev` and `/var/lib/localbeat-dev`.
  - Portable `server/compose.yml` added for local/cross-OS Compose testing.
- **Gotchas & next steps:**
  - `host/localbeat-writer-session` runs `/usr/local/bin/localbeat-server retag
    /srv/music` directly on the host — keep that host binary updated when
    `retag.rs` changes (can extract it from the prod image with `podman cp`).
  - Before cutting prod over to `localbeat-server.container`, move
    `/etc/systemd/system/localbeat-server.service` aside so it does not shadow
    the generated Quadlet unit. `localbeat-server-dev.container` can run
    side-by-side right away with zero impact on prod.
  - Next: rebuild image (picking up `SIGTERM` shutdown, e.g. on Windows), ship
    to the Mac Mini (`podman save ... | ssh <mac> sudo podman load`), test dev
    on `:4534`, then cut prod over and add GitHub Actions CI/CD (`ghcr.io`).

## Copying from a Windows checkout (2026-11-28)

- On Windows, git (`core.autocrlf=true`) checks text files out with CRLF
  line endings (seen in `host/setup.sh`, `localbeat-backup`, `macfan`,
  `test-backup.sh`, `server/dist/install.sh`); the committed files are LF.
  Copied as they are to the Mac, or run in WSL, scripts fail with `env:
  'bash\r': No such file or directory`. It happened 2026-11-28 staging an
  install from the Windows checkout (install.sh stopped before changing
  anything).
- So stage from git, not the working copy: commit first, then `git show
  HEAD:host/setup.sh | ssh … 'cat > ~/localbeat/setup.sh'` (or copy from a
  WSL clone). Before running anything staged, check on the Mac: `grep -lc
  $'\r' FILES` must list nothing (`file` would say "with CRLF line
  terminators"). Built binaries are not affected.

## Installing and onboarding (decided 2026-11-09)

**Runs as a normal background program, no containers** (user: "the less the
better").
- Linux (the Mac Mini, and the laptop as its rehearsal): a **systemd
  service**, `server/dist/` (built 2026-11-11). `localbeat-server.service`:
  own `localbeat` user (sysusers.d), binary `/usr/local/bin/localbeat-server`,
  settings `/etc/localbeat/server.toml` (root:localbeat 640), cache
  `/var/cache/localbeat`, logs `journalctl -u localbeat-server`; sandboxed
  (read-only system, no home folders, no capabilities; `systemd-analyze
  security` 1.5 OK), Nice=10 for the background conversion. `sudo
  dist/install.sh [--config FILE] [--allow-read DIR]... [--seed-cache DIR]`
  installs or updates it (rerun after every `cargo build --release`). On the
  laptop: `--allow-read` the two `~/Music` folders (drop-in: ProtectHome=tmpfs
  + BindReadOnlyPaths), `--seed-cache ~/.cache/localbeat-server` (cache files
  are keyed by path inside the library, so they carry over). Same port 4534
  as the dev config: run the service or a terminal server, not both. The
  laptop's service is disabled since 2026-11-13 (the Mac serves); the dev
  config and `cargo run` remain for development. Later a Fedora package
  (RPM)
- Windows (desktop server): a **Windows service** (starts with Windows, no
  login needed) plus an installer; macOS later via launchd
- So that it's truly one program everywhere (Windows especially), move the
  conversion in-process later: decode FLAC in Rust, encode with libopus
  linked in, same settings as flac2phone.sh, output checked against it.
  Until then it needs `opusenc` and `metaflac`

**Adding a person:** `add-person NAME` on the server makes a revocable random
login secret (not a chosen password) and a WireGuard peer, and shows two QR
codes: (1) the WireGuard config, scanned in the WireGuard app; (2) a
`localbeat://connect?server=…&user=…&token=…` link, opened by the phone's
camera, which fills in LocalBeat's settings. Not built yet: the script, the
tokens, LocalBeat's link handling.

Also decided (user, 2026-11-09):
- **Home-network discovery:** the server announces itself on the LAN (mDNS),
  and LocalBeat offers "LocalBeat server found on <computer>" in Settings:
  no address to type and no WireGuard at home. Away from home still needs
  WireGuard (or Tailscale/Headscale for other people)
- **A small admin web page**: built for Linux (see "Admin page"); a
  Windows version would come with the Windows service

## Navidrome trial (dev/navidrome, 0.64.2, 2026-11-09)

- Laptop stand-in: `dev/navidrome/navidrome.sh start` (Docker, no compose on
  this laptop; `label=disable` for SELinux; library read-only; DB in
  `dev/navidrome/data/`, which also holds the dev login, not in git)
- Its anonymous usage statistics are **on by default**: always set
  `ND_ENABLEINSIGHTSCOLLECTOR=false` and `ND_ENABLEEXTERNALSERVICES=false`
  (Last.fm, Deezer, Spotify). The scan setting is `ND_SCANNER_SCHEDULE`
- Opus via `stream?format=opus&maxBitRate=160`: the **first** request streams
  while transcoding (chunked, `Accept-Ranges: none`, no length: no seeking;
  6.8 s for a 4:50 song on the laptop); **later** requests come from the
  transcode cache with full range support. Default cache 100 MB: raise it
- `dev/navidrome/navidrome.sh` raises the transcode cache to 2 GB. LocalBeat
  fetches a server song whole as it starts, then reloads it on seek (seekable
  from the cache). That takes a while for long tracks (a ~70 min recording:
  ~1.5 min on the laptop). The proper fix belongs in the Rust server: seekable
  Opus from the first request. Navidrome's `transcodeOffset` extension
  (start converting at a time) was the alternative; not used
- Output: header gain 0 dB, tags copied, but **no embedded cover**. RG/R128
  stripping not yet proven (needs a fixture with those tags)
- It groups albums its own way (`(What’s the Story)…` curly under Oasis and
  straight under Various Artists appear as two): LocalBeat should fetch songs
  with tags and group them with its own `Library.kt`

## Plan

Build and test plan: **`docs/plan.md`** (rewritten 2026-11-11 for the Mac
Mini). Done: tests, laptop rehearsal. Next: the Mac's base system
(`host/setup.sh`: plain idempotent scripts, no Ansible), then moving the
server in (copy library + Opus cache, measure encode speed), WireGuard +
`add-person`, dynamic DNS (done: the router's), push from LocalBeat Studio
(designed 2026-11-14: CDRipPipeline `docs/server-library.md`; the server
becomes the one master copy, so backups move up), access from outside.

## Whole-house audio (idea only, 2026-11-19)

The server playing to speakers around the house, controlled from a web page,
LocalBeat and Studio: **`docs/whole-house-audio.md`**. Bluetooth ruled out
(LDAC lossy and room-range; aptX Lossless Qualcomm-only); leaning Snapcast
(Pi Zero 2 W per room). Nothing decided or built.

## Open questions

- Authentication: Subsonic token auth (md5(secret + salt)) with random
  per-person secrets, inside WireGuard (decided 2026-11-13, see Logins).
  OpenSubsonic API keys only if a reason appears.
- Backups of the library disk.
- Encode speed on the Mac Mini: ~77 songs/min with 7 workers (first full
  conversion, 2026-11-13). Now `workers = 4` (physical cores; less heat);
  measure on the next big batch.

## The LocalBeat mark (shared by the suite)

A gold disc (#F2B33D) with a navy (#1B2A3A) eighth note, on navy: the phone
app's launcher icon (`app/src/main/res/drawable/ic_launcher_foreground.xml`),
also LocalBeat Studio's app icon and sidebar logo (CDRipPipeline
`app/gui/assets/localbeat.svg`, `theme::logo`) and LocalBeatServer's.
`docs/brand/localbeat.svg` is the same mark as an SVG (108-unit space like
the adaptive icon). Change it in all three repos together.
