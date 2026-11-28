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
