#!/usr/bin/env bash
# Tests localbeat-writers against a scratch authorized_keys (runs anywhere;
# needs ssh-keygen). The real check, that the key can do nothing but rsync
# inside /srv/music, is by hand on the Mac: see docs/plan.md, M6.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export KEYS_FILE=$T/ssh/authorized_keys LAN=192.168.1.0/24 LIBRARY=$T/music RRSYNC=$T/rrsync
mkdir -p "$T/music"
printf '#!/bin/sh\n' >"$T/rrsync"
chmod +x "$T/rrsync"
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
[[ $line == "restrict,from=\"192.168.1.0/24\",command=\"$T/rrsync -munge -no-del $T/music\" ssh-ed25519 "* ]] \
    && pass "line restricted to rrsync in the library, from the home network" || fail "line: $line"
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

echo
((fails == 0)) && echo "all passed" || { echo "$fails failed"; exit 1; }
