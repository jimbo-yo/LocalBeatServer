# LocalBeatServer

The home server for LocalBeat: it holds the music library, serves it to LocalBeat and LocalBeat Studio, and takes new rips from Studio.

## The library on disk

**Music folder**:
The one folder that holds the library folders and Removed (on the Mac, `/srv/music`).
_Avoid_: music root, library (for the whole folder)

**Library folder**:
One of the two named folders in the music folder: **FLAC** (the lossless master copies) and **Miscellaneous** (everything else, kept as it is).
_Avoid_: library area, library (for one folder)

**Song path**:
Where a song lives inside its library folder, always written with `/` (`Artist/Album/01. Artist - Title.flac`). It does not say which library folder.
_Avoid_: rel, relative path

**Song id**:
The server's stable name for one song file; it stays the same as long as the file stays at its song path.

**Removed**:
The folder in the music folder where songs taken out of the library are moved, never scanned; putting a song back undoes it.
_Avoid_: trash, deleted

## Files

**Playable file**:
A song file the server serves and can retag (FLAC, Opus, Ogg, M4A, MP3).

**Music file**:
Any song file, playable or not (also DRM-protected M4P, WAV, AIFF); it can be removed, and a folder holding one still counts as holding music.

**LocalBeat tags**:
The genres, moods and AI-enriched marker LocalBeat Studio writes into songs on the server (with the front cover): the only tags the server ever changes. Genres and moods may hold several values; repeats, ignoring case, count once.

**Version stamp**:
What tells the server a song file changed (re-ripped, retagged): when it moves, the song is read again and gets a new Opus copy. A retag changes the stamp but not when the song counts as added.
_Avoid_: mtime (it is only part of it)

## People and devices

**Device**:
One phone or computer that uses the server; it has a name, and may have a tunnel, a login and a writer key.
_Avoid_: person, peer, client (for the device as a whole)

**User**:
Whoever devices belong to: everyone named as an owner in the users file, and every device not listed there, which is a user of its own. Playlists belong to users.
_Avoid_: person, account

**Login**:
A device's random secret for LocalBeat (Subsonic token auth); a new login replaces the old one.
_Avoid_: password, token

**Tunnel**:
A device's WireGuard peer: its own key and address on 10.8.0.0/24.
_Avoid_: VPN, peer (alone)

**Writer key**:
An admin computer's SSH key that may only push rips into the music folder, take songs out of it, and retag.
_Avoid_: deploy key

**Invite**:
A single-use offer to join, made on the admin page for a user and a role (listener or admin), claimed by the new device.
_Avoid_: join request

**Bootstrap tunnel**:
A short-lived WireGuard peer, outside the devices' network, that a new device uses only to claim its invite.
