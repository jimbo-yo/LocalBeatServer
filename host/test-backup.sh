#!/usr/bin/env bash
# Tests localbeat-backup against a real local scratch Restic repository, as a
# normal user (no root, nothing real touched).
# Usage: D=path/to/host bash host/test-backup.sh  (needs python3, restic, flock).
set -u
D=${D:-$(cd "$(dirname "$0")" && pwd)}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

export BACKUP_CONF="$T/etc/backup.conf"
export BACKUP_PASSWORD_FILE="$T/etc/backup-password"
export RCLONE_CONF="$T/etc/rclone.conf"
export BACKUP_SEED_FILE="$T/lib/backup-seed.json"
export BACKUP_STATUS_FILE="$T/lib/backup-status.json"
export BACKUP_LOCK_FILE="$T/run/backup.lock"
export MUSIC_DIR="$T/music"
export PLAYLISTS_DIR="$T/lib/playlists"
export USERS_FILE="$T/etc/users"
export RESTIC_CACHE_DIR="$T/cache"
export NO_SYSTEMD=1

mkdir -p "$MUSIC_DIR/FLAC/ArtistA/Album1" \
         "$MUSIC_DIR/FLAC/ArtistB/Album1" \
         "$MUSIC_DIR/FLAC/ArtistC/Album1" \
         "$MUSIC_DIR/FLAC/ArtistD/Album1" \
         "$MUSIC_DIR/Miscellaneous/Compilations" \
         "$MUSIC_DIR/Removed/OldAlbum" \
         "$PLAYLISTS_DIR" \
         "$T/etc"

# ~50 KB deterministic files per unit so batching with SEED_BATCH_BYTES=110000
# takes 3 batches (2 + 2 + 1 = 5 units).
python3 - "$MUSIC_DIR" "$PLAYLISTS_DIR" "$USERS_FILE" <<'PY'
import os, sys
music, playlists, users = sys.argv[1:4]
for rel, byte in [
    ("FLAC/ArtistA/Album1/01.flac", b"A"),
    ("FLAC/ArtistB/Album1/01.flac", b"B"),
    ("FLAC/ArtistC/Album1/01.flac", b"C"),
    ("FLAC/ArtistD/Album1/01.flac", b"D"),
    ("Miscellaneous/Compilations/01.flac", b"M"),
    ("Removed/OldAlbum/01.flac", b"X"),
]:
    with open(os.path.join(music, rel), "wb") as f:
        f.write(byte * 50000)
with open(os.path.join(playlists, "rock.m3u"), "w", encoding="utf-8") as f:
    f.write("FLAC/ArtistA/Album1/01.flac\n")
with open(users, "w", encoding="utf-8") as f:
    f.write("jim: pixel-9 surface\n")
PY

B() { python3 "$D/localbeat-backup" "$@"; }
j() { python3 -c "import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1]))" "$1"; }

pass=0; fail=0
check() {
    if [ "$2" = "$3" ]; then
        pass=$((pass+1))
        echo "ok   $1"
    else
        fail=$((fail+1))
        echo "FAIL $1: got '$2', want '$3'"
    fi
}

# 1. Status before init
st=$(B status --json)
check "unconfigured before init" "$(printf '%s' "$st" | j 'd["configured"]')" "False"
check "state is unconfigured" "$(printf '%s' "$st" | j 'd["state"]')" "unconfigured"

# 2. Init with real local Restic repo
init_out=$(B init --repo "$T/repo" --limit-upload-kbs 0 --pack-size-mb 16 2>"$T/init.err")
rc=$?
check "init exits 0" "$rc" "0"
check "init prints generated password once" "$(printf '%s' "$init_out" | grep -c '^Password: ')" "1"
check "password file mode is 600" "$(stat -c '%a' "$BACKUP_PASSWORD_FILE")" "600"
check "backup.conf mode is 640" "$(stat -c '%a' "$BACKUP_CONF")" "640"

st=$(B status --json)
check "configured after init" "$(printf '%s' "$st" | j 'd["configured"]')" "True"
check "state is configured" "$(printf '%s' "$st" | j 'd["state"]')" "configured"
check "seeded is False" "$(printf '%s' "$st" | j 'd["seeded"]')" "False"
check "seed_total_units is 5" "$(printf '%s' "$st" | j 'd["seed_total_units"]')" "5"

# 3. Re-running init attaches cleanly and preserves password
pw_before=$(cat "$BACKUP_PASSWORD_FILE")
B init --repo "$T/repo" --limit-upload-kbs 0 --pack-size-mb 16 >/dev/null 2>&1
check "re-init exits 0" "$?" "0"
check "re-init keeps existing password" "$([ "$pw_before" = "$(cat "$BACKUP_PASSWORD_FILE")" ] && echo yes || echo no)" "yes"

# 4. Multi-batch initial seeding (50 KB * 5 units, batch limit 110 KB -> 2, 4, 5)
export SEED_BATCH_BYTES=110000

B run 2>"$T/run1.err"
check "seed batch 1 exits 0" "$?" "0"
st=$(B status --json)
check "  batch 1 state is seeding" "$(printf '%s' "$st" | j 'd["state"]')" "seeding"
check "  batch 1 seeded is False" "$(printf '%s' "$st" | j 'd["seeded"]')" "False"
check "  batch 1 included 2/5 units" "$(printf '%s' "$st" | j 'd["seed_included_units"]')" "2"
check "  batch 1 snapshot_count is 1" "$(printf '%s' "$st" | j 'd["snapshot_count"]')" "1"
check "  batch 1 last_run_ok is True" "$(printf '%s' "$st" | j 'd["last_run_ok"]')" "True"

B run 2>"$T/run2.err"
check "seed batch 2 exits 0" "$?" "0"
st=$(B status --json)
check "  batch 2 state is seeding" "$(printf '%s' "$st" | j 'd["state"]')" "seeding"
check "  batch 2 included 4/5 units" "$(printf '%s' "$st" | j 'd["seed_included_units"]')" "4"
check "  batch 2 snapshot_count is 2" "$(printf '%s' "$st" | j 'd["snapshot_count"]')" "2"

B run 2>"$T/run3.err"
check "seed batch 3 exits 0" "$?" "0"
st=$(B status --json)
check "  batch 3 seeded is True" "$(printf '%s' "$st" | j 'd["seeded"]')" "True"
check "  batch 3 seed_percent is 100.0" "$(printf '%s' "$st" | j 'd["seed_percent"]')" "100.0"
check "  batch 3 state is ok" "$(printf '%s' "$st" | j 'd["state"]')" "ok"
check "  batch 3 included 5/5 units" "$(printf '%s' "$st" | j 'd["seed_included_units"]')" "5"
check "  batch 3 snapshot_count is 3" "$(printf '%s' "$st" | j 'd["snapshot_count"]')" "3"

# 5. Full incremental run after seeding completes (picks up brand-new ArtistE)
mkdir -p "$MUSIC_DIR/FLAC/ArtistE/Album1"
python3 -c "open('$MUSIC_DIR/FLAC/ArtistE/Album1/01.flac','wb').write(b'E'*20000)"
B run 2>"$T/run4.err"
check "full incremental run exits 0" "$?" "0"
st=$(B status --json)
check "  state is ok" "$(printf '%s' "$st" | j 'd["state"]')" "ok"
check "  last_run_ok is True" "$(printf '%s' "$st" | j 'd["last_run_ok"]')" "True"
snaps=$(B snapshots --json)
check "  latest snapshot tagged full" "$(printf '%s' "$snaps" | j '"full" in d[-1].get("tags", [])')" "True"

# 6. Pause and resume
B pause 2>/dev/null
st=$(B status --json)
check "pause sets paused=True" "$(printf '%s' "$st" | j 'd["paused"]')" "True"
check "pause sets state=paused" "$(printf '%s' "$st" | j 'd["state"]')" "paused"
before_snap=$(printf '%s' "$st" | j 'd["last_snapshot_id"]')

B run 2>"$T/run_paused.err"
check "run while paused exits 0" "$?" "0"
st=$(B status --json)
check "run while paused skips backup" "$(printf '%s' "$st" | j 'd["last_snapshot_id"]')" "$before_snap"

B run --force --no-prune 2>"$T/run_force.err"
check "run --force while paused exits 0" "$?" "0"
st=$(B status --json)
check "run --force creates new snapshot" "$([ "$(printf '%s' "$st" | j 'd["last_snapshot_id"]')" != "$before_snap" ] && echo yes || echo no)" "yes"

B resume 2>/dev/null
st=$(B status --json)
check "resume sets paused=False" "$(printf '%s' "$st" | j 'd["paused"]')" "False"
check "resume sets state=ok" "$(printf '%s' "$st" | j 'd["state"]')" "ok"

# 7. Lockfile prevents overlapping runs
(
    flock -x 9
    sleep 1
) 9>"$BACKUP_LOCK_FILE" &
LOCK_PID=$!
sleep 0.2
lock_msg=$(B run 2>&1)
check "locked run exits 0" "$?" "0"
check "locked run reports already running" "$(printf '%s' "$lock_msg" | grep -c 'already running')" "1"
wait "$LOCK_PID"

# 8. Integrity check
B check --read-data-subset 100% 2>"$T/check.err"
check "integrity check exits 0" "$?" "0"
st=$(B status --json)
check "  last_check_ok is True" "$(printf '%s' "$st" | j 'd["last_check_ok"]')" "True"

# 9. Restore latest snapshot and verify contents + Removed/ excluded
B restore latest --target "$T/restored" >/dev/null 2>&1
check "restore exits 0" "$?" "0"
check "  restored ArtistA matches" "$(cmp -s "$MUSIC_DIR/FLAC/ArtistA/Album1/01.flac" "$T/restored$MUSIC_DIR/FLAC/ArtistA/Album1/01.flac" && echo yes || echo no)" "yes"
check "  restored ArtistE matches" "$(cmp -s "$MUSIC_DIR/FLAC/ArtistE/Album1/01.flac" "$T/restored$MUSIC_DIR/FLAC/ArtistE/Album1/01.flac" && echo yes || echo no)" "yes"
check "  restored Miscellaneous matches" "$(cmp -s "$MUSIC_DIR/Miscellaneous/Compilations/01.flac" "$T/restored$MUSIC_DIR/Miscellaneous/Compilations/01.flac" && echo yes || echo no)" "yes"
check "  restored playlist matches" "$(cmp -s "$PLAYLISTS_DIR/rock.m3u" "$T/restored$PLAYLISTS_DIR/rock.m3u" && echo yes || echo no)" "yes"
check "  restored users matches" "$(cmp -s "$USERS_FILE" "$T/restored$USERS_FILE" && echo yes || echo no)" "yes"
check "  Removed/ was NOT backed up" "$([ ! -e "$T/restored$MUSIC_DIR/Removed" ] && echo yes || echo no)" "yes"

# 10. Rclone drive config writer (mode 600, preserves other remotes & client_id/secret) + rclone options
python3 - "$D/localbeat-backup" "$RCLONE_CONF" <<'PY'
import importlib.machinery, importlib.util, os, sys
path, rclone_conf = sys.argv[1:3]
os.environ["RCLONE_CONF"] = rclone_conf
loader = importlib.machinery.SourceFileLoader("lb", path)
spec = importlib.util.spec_from_loader("lb", loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
mod.write_rclone_drive_conf("gdrive", '{"access_token":"tok1","token_type":"Bearer"}', client_id="cid-123", client_secret="csec-456")
mod.write_rclone_drive_conf("other", '{"access_token":"tok2"}')
mod.write_rclone_drive_conf("gdrive", '{"access_token":"tok3"}')
mod.write_rclone_drive_conf("gdrive", None, client_id="cid-999", client_secret="csec-999")
assert mod.rclone_restic_options({"REPO": "/tmp/local"}) == []
opts = mod.rclone_restic_options({"REPO": "rclone:gdrive:LocalBeatBackup"})
assert "rclone.connections=2" in opts, opts
assert "rclone.timeout=5m" in opts, opts
assert any("--tpslimit 4" in x and "--drive-pacer-min-sleep 100ms" in x for x in opts), opts
PY
check "rclone.conf mode is 600" "$(stat -c '%a' "$RCLONE_CONF")" "600"
check "rclone.conf updated gdrive token" "$(grep -c 'tok3' "$RCLONE_CONF")" "1"
check "rclone.conf kept other remote" "$(grep -c '^\[other\]$' "$RCLONE_CONF")" "1"
check "rclone.conf replaced old gdrive token" "$(grep -c 'tok1' "$RCLONE_CONF")" "0"
check "rclone.conf preserved/updated client_id" "$(grep -c '^client_id = cid-999$' "$RCLONE_CONF")" "1"
check "rclone.conf preserved/updated client_secret" "$(grep -c '^client_secret = csec-999$' "$RCLONE_CONF")" "1"

# Human-readable status smoke test
B status >/dev/null
check "human-readable status exits 0" "$?" "0"

# 11. schedule-soon (debounced post-push trigger)
soon_msg=$(B schedule-soon --delay 900 2>&1)
check "schedule-soon when seeded exits 0" "$?" "0"
check "  schedule-soon logs delay" "$(printf '%s' "$soon_msg" | grep -c '900s')" "1"
B pause 2>/dev/null
soon_paused=$(B schedule-soon --delay 900 2>&1)
check "schedule-soon when paused skips" "$(printf '%s' "$soon_paused" | grep -c 'paused')" "1"
B resume 2>/dev/null

echo "passed $pass, failed $fail"
[ "$fail" -eq 0 ]
