#!/usr/bin/env bash
# Tests localbeat-writers against a scratch authorized_keys (runs anywhere;
# needs ssh-keygen). The real check, that the key can do nothing but rsync
# inside /srv/music, is by hand on the Mac: see docs/plan.md, M6.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export KEYS_FILE=$T/ssh/authorized_keys LAN=192.168.1.0/24 LIBRARY=$T/music RRSYNC=$T/rrsync SESSION=$T/session
mkdir -p "$T/music"
# A stand-in rrsync that says how it was called.
printf '#!/bin/sh\necho "rrsync $* [$SSH_ORIGINAL_COMMAND]"\n' >"$T/rrsync"
printf '#!/bin/sh\n' >"$T/session"
chmod +x "$T/rrsync" "$T/session"
W=$HERE/localbeat-writers
fails=0
pass() { echo "ok   $*"; }
fail() { echo "FAIL $*"; fails=$((fails + 1)); }
check() { local what=$1; shift; if "$@" >/dev/null 2>&1; then pass "$what"; else fail "$what"; fi; }
refuse() { local what=$1; shift; if "$@" >/dev/null 2>&1; then fail "$what (should be refused)"; else pass "$what"; fi; }

ssh-keygen -q -t ed25519 -N '' -C someone@laptop -f "$T/k1"
ssh-keygen -q -t ed25519 -N '' -C other -f "$T/k2"
mkdir -p "$T/ssh"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwn musicuser@own-login" >"$KEYS_FILE"
own=$(cat "$KEYS_FILE")

check "add from stdin" "$W" add my-laptop <"$T/k1.pub"
line=$(grep 'localbeat-writer:my-laptop' "$KEYS_FILE")
[[ $line == "restrict,from=\"192.168.1.0/24\",command=\"$T/session $T/music\" ssh-ed25519 "* ]] \
    && pass "line restricted to the session script in the library, from the home network" || fail "line: $line"
[[ $line != *someone@laptop* ]] && pass "computer's own comment dropped" || fail "comment kept"
[[ $(head -1 "$KEYS_FILE") == "$own" ]] && pass "own login key left alone" || fail "own key changed"
refuse "same name twice" "$W" add my-laptop <"$T/k2.pub"
refuse "same key under another name" "$W" add other-name <"$T/k1.pub"
refuse "bad name" "$W" add "Jim Laptop" <"$T/k2.pub"
refuse "not a key" "$W" add junk <<<"hello world"
refuse "a private key" "$W" add junk "$T/k2"
refuse "two keys at once" "$W" add two < <(cat "$T/k1.pub" "$T/k2.pub")
check "add from a file" "$W" add ubuntu-laptop "$T/k2.pub"
list=$("$W" list)
[[ $(wc -l <<<"$list") -eq 2 && $list == *my-laptop*"from 192.168.1.0/24"*SHA256:* && $list == *ubuntu-laptop* ]] \
    && pass "list" || fail "list: $list"
check "remove" "$W" remove my-laptop
! grep -q my-laptop "$KEYS_FILE" && grep -q ubuntu-laptop "$KEYS_FILE" && [[ $(head -1 "$KEYS_FILE") == "$own" ]] \
    && pass "removed only that one" || fail "remove touched other lines"
refuse "remove twice" "$W" remove my-laptop
[[ $(stat -c %a "$KEYS_FILE") == 600 ]] && pass "authorized_keys stays 600" || fail "mode $(stat -c %a "$KEYS_FILE")"
RRSYNC=$T/missing refuse "no rrsync installed" "$W" add x <"$T/k1.pub"
SESSION=$T/missing refuse "no session script installed" "$W" add x <"$T/k1.pub"

# upgrade: lines from before the session script ran rrsync themselves.
blob=$(cut -d' ' -f2 "$T/k1.pub")
echo "restrict,from=\"192.168.1.0/24\",command=\"/usr/bin/rrsync -munge -no-del /srv/music\" ssh-ed25519 $blob localbeat-writer:old-one" >>"$KEYS_FILE"
echo "restrict,from=\"192.168.1.0/24\",command=\"/usr/bin/rrsync -munge-links -no-del /srv/music\" ssh-ed25519 $blob localbeat-writer:older" >>"$KEYS_FILE"
echo "command=\"/usr/bin/rrsync -munge -no-del /srv/music\" ssh-ed25519 $blob not-a-writer" >>"$KEYS_FILE"
out=$("$W" upgrade)
[[ $out == "2 writer(s)"* ]] && pass "upgrade counts the old lines" || fail "upgrade: $out"
[[ $(grep -c "command=\"$T/session /srv/music\" ssh-ed25519 $blob localbeat-writer:old" "$KEYS_FILE") == 2 ]] \
    && pass "upgrade points them at the session script, same library" || fail "upgrade: $(cat "$KEYS_FILE")"
grep -q "rrsync -munge -no-del /srv/music\" ssh-ed25519 $blob not-a-writer" "$KEYS_FILE" \
    && pass "upgrade leaves other lines alone" || fail "upgrade touched another line"
[[ $(head -1 "$KEYS_FILE") == "$own" ]] && pass "upgrade keeps the own login key" || fail "own key changed"
[[ $("$W" upgrade) == "all writers use"* ]] && pass "upgrade twice changes nothing" || fail "second upgrade"

# The session script itself, against a scratch library.
S=$HERE/localbeat-writer-session
M=$T/lib
mkdir -p "$M/FLAC/Artist/Album" "$M/FLAC/Artist/Other" "$M/Miscellaneous/Artist/Album" "$T/outside"
for f in "01. Artist - One.flac" "02. Artist - Two.flac" cover.jpg Album.log; do echo x >"$M/FLAC/Artist/Album/$f"; done
echo x >"$M/FLAC/Artist/Other/01. Artist - Else.flac"
echo x >"$M/Miscellaneous/Artist/Album/01. Artist - One.flac"
echo x >"$T/outside/secret.flac"
ln -s "$T/outside" "$M/FLAC/Escape"
session() { SSH_ORIGINAL_COMMAND=$1 RRSYNC=$T/rrsync "$S" "$M"; }

out=$(session "rsync --server -logDtpre.iLsfxCIvu . FLAC/x" </dev/null)
[[ $out == "rrsync -munge -no-del $M [rsync --server"* ]] && pass "rsync goes to rrsync -munge -no-del" || fail "rsync: $out"
out=$(session "rm -rf /" </dev/null)
[[ $out == "rrsync -munge -no-del $M [rm -rf /]" ]] && pass "other commands go to rrsync (which refuses them)" || fail "other: $out"
out=$(session "localbeat-remove Artist/Album/02. Artist - Two.flac" </dev/null)
[[ $out == rrsync* && -f "$M/FLAC/Artist/Album/02. Artist - Two.flac" ]] \
    && pass "paths only on stdin, not in the command" || fail "args: $out"

out=$(printf '%s\n' "Artist/Album/02. Artist - Two.flac" "Artist/Album/03. Nope.flac" "../outside/secret.flac" \
    "/etc/passwd.flac" "Escape/secret.flac" "Artist/Album/cover.jpg" "Artist/./Album/01. Artist - One.flac" | session localbeat-remove)
[[ $out == *"removed FLAC/Artist/Album/02. Artist - Two.flac"* ]] && pass "remove a song" || fail "remove: $out"
[[ ! -e "$M/FLAC/Artist/Album/02. Artist - Two.flac" && -f "$M/FLAC/Artist/Album/01. Artist - One.flac" ]] \
    && pass "only that song left the album" || fail "album: $(ls "$M/FLAC/Artist/Album")"
moved=("$M"/Removed/*/FLAC/Artist/Album/"02. Artist - Two.flac")
((${#moved[@]} == 1)) && pass "moved to Removed/<date>/FLAC/<path>" || fail "Removed: $(find "$M/Removed")"
[[ -f "$M/FLAC/Artist/Album/cover.jpg" ]] && pass "cover stays while the album has music" || fail "cover moved early"
[[ $out == *"missing Artist/Album/03. Nope.flac"* ]] && pass "missing song reported" || fail "missing: $out"
[[ $out == *"refused ../outside/secret.flac"* && $out == *"refused /etc/passwd.flac"* && $out == *"refused Artist/./Album"* ]] \
    && pass "refused: .., absolute, ./" || fail "refused: $out"
[[ $out == *"refused Artist/Album/cover.jpg"* ]] && pass "refused: not a music file" || fail "cover: $out"
[[ $out == *"missing Escape/secret.flac"* && -f "$T/outside/secret.flac" ]] \
    && pass "a symlink out of the library is not followed" || fail "symlink: $out"

out=$(printf '%s\r\n' "Artist/Album/01. Artist - One.flac" | session localbeat-remove)
[[ $out == *"removed FLAC/Artist/Album/01. Artist - One.flac"* && $out == *"removed Miscellaneous/Artist/Album/01. Artist - One.flac"* ]] \
    && pass "the same path in both library folders: both removed (CRLF ok)" || fail "both: $out"
[[ ! -e "$M/FLAC/Artist/Album" ]] && pass "album folder with no music left goes too" || fail "left: $(ls -A "$M/FLAC/Artist/Album" 2>&1)"
covers=("$M"/Removed/*/FLAC/Artist/Album/cover.jpg)
((${#covers[@]} == 1)) && [[ -f "${covers[0]%/*}/Album.log" ]] && pass "its cover and log moved with it" || fail "cover: $(find "$M/Removed")"
[[ -d "$M/FLAC/Artist/Other" ]] && pass "the artist's other album stays" || fail "other album gone"
[[ ! -e "$M/Miscellaneous/Artist" && -d "$M/Miscellaneous" ]] \
    && pass "empty artist folder removed, library folder kept" || fail "misc: $(find "$M/Miscellaneous")"

# localbeat-retag: hands off to SERVER_BIN retag LIBRARY, never takes args in the command.
printf '#!/bin/sh\necho "retag $* [$(cat)]"\n' >"$T/server"
chmod +x "$T/server"
out=$(printf '{"path":"Artist/Other/01. Artist - Else.flac","genres":["Rock"]}\n' | SERVER_BIN=$T/server session localbeat-retag)
[[ $out == "retag retag $M ["*'"genres":["Rock"]'* ]] && pass "localbeat-retag hands stdin to server retag" || fail "retag: $out"
out=$(SERVER_BIN=$T/server session "localbeat-retag --extra" </dev/null)
[[ $out == rrsync* ]] && pass "localbeat-retag refuses command-line args" || fail "retag args: $out"

echo
((fails == 0)) && echo "all passed" || { echo "$fails failed"; exit 1; }
