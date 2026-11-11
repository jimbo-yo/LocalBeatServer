#!/usr/bin/env bash
# Makes a small fake music library covering the library contract (see
# ../../CLAUDE.md): short sine waves, no real music. The tests run it into a
# temporary folder; run it by hand to look at the result:
#
#   tests/make-fixtures.sh /tmp/fixtures
#
# Needs sox, flac, metaflac, ffmpeg and ImageMagick (magick).
set -euo pipefail

out=${1:?usage: make-fixtures.sh OUTDIR}
rm -rf "$out"
flacdir="$out/FLAC"
misc="$out/Miscellaneous"
mkdir -p "$flacdir" "$misc"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

magick -size 64x64 xc:'#c03020' "$tmp/red.jpg"
magick -size 64x64 xc:'#2040c0' "$tmp/blue.jpg"

# flac_song PATH SECONDS FREQ [TAG=VALUE...]: a sine wave with exactly these tags.
flac_song() {
    local path=$1 secs=$2 freq=$3
    shift 3
    mkdir -p "$(dirname "$path")"
    sox -n -r 44100 -c 2 -b 16 "$tmp/tone.wav" synth "$secs" sine "$freq" vol 0.5
    flac --silent --force -o "$path" "$tmp/tone.wav"
    metaflac --remove-all-tags "$path"
    local t
    for t in "$@"; do metaflac --set-tag="$t" "$path"; done
}

# 1. Picard-style (whipper, uppercase keys): MusicBrainz IDs, ORIGINALDATE,
#    two GENRE values, ReplayGain + R128 tags (must never reach the Opus copy),
#    embedded cover and cover.jpg.
d="$flacdir/Bruce Springsteen/Born to Run"
mb=aaaaaaaa-0000-4000-8000-000000000001
for n in 1 2; do
    title=$([ $n = 1 ] && echo "Thunder Road" || echo "Tenth Avenue Freeze‐Out")
    f="$d/0$n. Bruce Springsteen - $title.flac"
    flac_song "$f" 3 $((400 + n * 40)) \
        "TITLE=$title" "ARTIST=Bruce Springsteen" "ALBUMARTIST=Bruce Springsteen" \
        "ALBUM=Born to Run" "TRACKNUMBER=$n" "TRACKTOTAL=8" "DISCNUMBER=1" \
        "DATE=2014-08-18" "ORIGINALDATE=1975-08-25" "GENRE=Rock" "GENRE=Heartland Rock" \
        "MUSICBRAINZ_ALBUMID=$mb" "MUSICBRAINZ_TRACKID=bbbbbbbb-0000-4000-8000-00000000000$n" \
        "REPLAYGAIN_TRACK_GAIN=-8.20 dB" "REPLAYGAIN_TRACK_PEAK=0.98" \
        "REPLAYGAIN_ALBUM_GAIN=-8.50 dB" "REPLAYGAIN_ALBUM_PEAK=0.99" \
        "R128_TRACK_GAIN=-1234" "R128_ALBUM_GAIN=-1300"
    metaflac --import-picture-from="3|image/jpeg|||$tmp/red.jpg" "$f"
done
cp "$tmp/red.jpg" "$d/cover.jpg"

# 2. cyanrip-style lowercase keys, non-ASCII names, one ARTIST value per artist,
#    ORIGINALYEAR instead of ORIGINALDATE, cover.jpg only (no embedded cover).
d="$flacdir/Björk/Homogénic"
flac_song "$d/01. Björk - Jóga.flac" 2 500 \
    "title=Jóga" "artist=Björk" "albumartist=Björk" "album=Homogénic" \
    "tracknumber=1" "discnumber=1" "date=1997" "originalyear=1997" "genre=Electronic"
flac_song "$d/02. Björk & Mark Bell - Hunter.flac" 2 520 \
    "title=Hunter" "artist=Björk" "artist=Mark Bell" "albumartist=Björk" "album=Homogénic" \
    "tracknumber=2" "discnumber=1" "date=1997" "originalyear=1997" "genre=Electronic"
cp "$tmp/blue.jpg" "$d/cover.jpg"

# 3. Multi-disc album in one folder ("2.07. …"), TRACKNUMBER as "n/total".
d="$flacdir/Various Artists/Two Discs"
for t in "1 1 One-One" "1 2 One-Two" "2 1 Two-One" "2 7 Two-Seven"; do
    set -- $t
    f="$d/$1.0$2. Various - $3.flac"
    flac_song "$f" 1 $((300 + $1 * 100 + $2 * 10)) \
        "TITLE=$3" "ARTIST=Artist $1" "ALBUMARTIST=Various Artists" "ALBUM=Two Discs" \
        "TRACKNUMBER=$2/12" "DISCNUMBER=$1" "DATE=2001"
done

# 4. Rippers disagree on apostrophes: no MusicBrainz ID, curly and straight
#    quotes, different case. One album.
d="$flacdir/Oasis/(What’s the Story) Morning Glory"
flac_song "$d/01. Oasis - Hello.flac" 1 600 \
    "TITLE=Hello" "ARTIST=Oasis" "ALBUMARTIST=Oasis" "ALBUM=(What’s the Story) Morning Glory?" \
    "TRACKNUMBER=1" "DATE=1995"
flac_song "$d/02. Oasis - Roll With It.flac" 1 620 \
    "TITLE=Roll With It" "ARTIST=Oasis" "ALBUMARTIST=oasis" "ALBUM=(What's The Story) Morning Glory?" \
    "TRACKNUMBER=2" "DATE=1995"

# 5. A loose file with no album.
flac_song "$flacdir/Loose Song.flac" 1 700 "TITLE=Loose Song" "ARTIST=Nobody"

# Miscellaneous: served as they are.
# 6. An old fre:ac AAC album (folder "Artist - Album", no cover).
d="$misc/The Kinks - Something Else"
sox -n -r 44100 -c 2 -b 16 "$tmp/tone.wav" synth 2 sine 330 vol 0.5
ffmpeg -loglevel error -y -i "$tmp/tone.wav" -c:a aac -b:a 128k \
    -metadata title="Waterloo Sunset" -metadata artist="The Kinks" -metadata album_artist="The Kinks" \
    -metadata album="Something Else" -metadata track=13 -metadata date=1967 \
    "$(mkdir -p "$d"; echo "$d/13 - The Kinks - Waterloo Sunset.m4a")"

# 7. The same Born to Run song as an old AAC rip: the FLAC album wins.
d="$misc/Bruce Springsteen - Born to Run"
mkdir -p "$d"
ffmpeg -loglevel error -y -i "$tmp/tone.wav" -c:a aac -b:a 128k \
    -metadata title="Thunder Road" -metadata artist="Bruce Springsteen" \
    -metadata album_artist="Bruce Springsteen" -metadata album="Born to Run" -metadata track=1 \
    "$d/01 - Bruce Springsteen - Thunder Road.m4a"

# 8. A loose MP3.
ffmpeg -loglevel error -y -i "$tmp/tone.wav" -c:a libmp3lame -b:a 128k \
    -metadata title="Some MP3" -metadata artist="Somebody" "$misc/Somebody - Some MP3.mp3"

# 8b. An MP3 whose ID3v2.3 year frame says "19__" (as in a real old rip),
#     which makes lofty refuse the whole file: its other tags must still be read.
#     ffmpeg won't write such a year, so the tag is built by hand.
byte() { printf "\\x$(printf %02x "$1")"; }
id3_frame() { # ID TEXT (Latin-1, under 127 bytes)
    printf '%s\0\0\0' "$1"; byte $(( ${#2} + 1 )); printf '\0\0\0%s' "$2"
}
{
    id3_frame TIT2 "Bad Year"; id3_frame TPE1 "Somebody"; id3_frame TYER "19__"
} > "$tmp/frames"
{
    printf 'ID3\3\0\0\0\0\0'; byte 64
    cat "$tmp/frames"
    head -c $(( 64 - $(stat -c %s "$tmp/frames") )) /dev/zero
    ffmpeg -loglevel error -i "$tmp/tone.wav" -c:a libmp3lame -b:a 128k -map_metadata -1 \
        -id3v2_version 0 -write_id3v1 0 -write_xing 0 -f mp3 -
} > "$misc/Somebody - Bad Year.mp3"

# 9. Things that aren't playable music: skipped quietly.
head -c 4096 /dev/urandom > "$misc/Protected Song.m4p"
printf '%%PDF-1.4\n%%EOF\n' > "$misc/Booklet.pdf"
