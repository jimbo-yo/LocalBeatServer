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

# The session script itself: it only decides which program a command goes
# to. What remove and retag do is tested in the server (tests/remove.rs,
# src/layout.rs, retag).
S=$HERE/localbeat-writer-session
M=$T/lib
mkdir -p "$M"
printf '#!/bin/sh\necho "server $* [$(cat)]"\n' >"$T/server"
chmod +x "$T/server"
session() { SSH_ORIGINAL_COMMAND=$1 RRSYNC=$T/rrsync SERVER_BIN=$T/server "$S" "$M"; }

out=$(session "rsync --server -logDtpre.iLsfxCIvu . FLAC/x" </dev/null)
[[ $out == "rrsync -munge -no-del $M [rsync --server"* ]] && pass "rsync goes to rrsync -munge -no-del" || fail "rsync: $out"
out=$(session "rm -rf /" </dev/null)
[[ $out == "rrsync -munge -no-del $M [rm -rf /]" ]] && pass "other commands go to rrsync (which refuses them)" || fail "other: $out"
out=$(printf '%s\n' "Artist/Album/02. Artist - Two.flac" | session localbeat-remove)
[[ $out == "server remove $M [Artist/Album/02. Artist - Two.flac]" ]] \
    && pass "localbeat-remove hands stdin to server remove MUSIC" || fail "remove: $out"
out=$(session "localbeat-remove Artist/Album/02. Artist - Two.flac" </dev/null)
[[ $out == rrsync* ]] && pass "localbeat-remove: paths only on stdin, not in the command" || fail "remove args: $out"
out=$(printf '{"path":"Artist/Other/01. Artist - Else.flac","genres":["Rock"]}\n' | session localbeat-retag)
[[ $out == "server retag $M ["*'"genres":["Rock"]'* ]] && pass "localbeat-retag hands stdin to server retag MUSIC" || fail "retag: $out"
out=$(session "localbeat-retag --extra" </dev/null)
[[ $out == rrsync* ]] && pass "localbeat-retag refuses command-line args" || fail "retag args: $out"

echo
((fails == 0)) && echo "all passed" || { echo "$fails failed"; exit 1; }
