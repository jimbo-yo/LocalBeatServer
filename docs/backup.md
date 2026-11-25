# Encrypted, incremental library backup (2026-11-25)

Generalized client-side-encrypted backup for `LocalBeatServer` (dedicated
Linux server or future co-located desktop server). Uses **Restic** for
encryption, deduplication, snapshots, and integrity checks, and **Rclone**
as an optional transport backend for cloud storage (Google Drive, OneDrive,
Dropbox, etc.) alongside Restic's native local-disk, USB, SFTP, and S3/B2
targets. Zero custom cryptography.

## Decisions

- **What is backed up:**
  - `/srv/music/FLAC`
  - `/srv/music/Miscellaneous`
  - `/var/lib/localbeat/playlists`
  - `/etc/localbeat/users`
  - **Skipped:** `/var/cache/localbeat` (disposable Opus cache, rebuilds
    automatically) and `/srv/music/Removed`.
- **Client-side encryption:** Restic (AES-256-CTR + Poly1305-AES + scrypt).
  Cloud providers see only opaque 64 MB encrypted pack files — no artist
  names, album titles, tags, or folder structure.
- **Generalized destinations:** Any Restic repository string works:
  - Google Drive (or OneDrive / Dropbox / Proton Drive): `rclone:gdrive:LocalBeatBackup`
  - Local folder / USB drive / NAS mount: `/mnt/backup/localbeat`
  - S3 / Backblaze B2: `s3:https://...` or `b2:bucket:path`
  - SFTP: `sftp:user@host:/path`
- **Batch initial seeding ("a bit at a time until caught up"):**
  - During the initial seed, each run adds the next **25–50 GB** batch of
    artist folders (configurable `SEED_BATCH_GB=35`) to the included set and
    commits a real, restorable Restic snapshot (tagged `seeding`).
  - Once 100% of folders are seeded, switches permanently to full-tree
    incremental snapshots (tagged `full`) and enables retention pruning.
  - Because every batch commits a real snapshot, progress is never lost on
    interruption or Google Drive's 750 GB/day cap, and `prune` never deletes
    in-progress seed packs.
- **Schedule & triggers:**
  - **Nightly timer** (2:00 AM via `localbeat-backup.timer`, `Nice=10`,
    `IOSchedulingClass=idle`, default `--limit-upload 8000` KB/s,
    `--pack-size 64` MB for FLAC/Google Drive friendliness).
  - **Post-push trigger:** 15 minutes after a new album is pushed to the
    server (debounced via a systemd path/timer unit or `localbeat-backup
    schedule-soon`), once initial seeding is complete.
  - **Weekly integrity check:** `restic check --read-data-subset=1%` every
    Sunday night to catch bit-rot or corrupted remote packs early.
- **Retention:** `restic forget --keep-daily 7 --keep-weekly 4 --keep-monthly 6 --prune`
  (runs only after initial seeding is 100% complete).
- **Visibility & controls:**
  - `localbeat-backup` CLI (`init`, `run`, `status --json`, `check`,
    `pause`, `resume`, `restore`).
  - **Admin web page (`localbeat-admin`)**: Backup status card (last run,
    seed progress %, backed-up size, snapshot count, last verify, error if
    any) + **"Back up now"** and **"Pause / Resume"** buttons.
  - **Studio "Server status" window**: summary line via `getServerStatus`
    (reads `/var/lib/localbeat/backup-status.json`, written atomically by
    `localbeat-backup`).

---

## Files on the server

| Path | Mode | Purpose |
|---|---|---|
| `/etc/localbeat/backup.conf` | `640` root:localbeat | Repo URI, `LIMIT_UPLOAD_KBS`, `SEED_BATCH_GB`, `PACK_SIZE_MB`, `PAUSED` |
| `/etc/localbeat/backup-password` | `600` root:root | Restic repository password (**save a copy in your password manager!**) |
| `/etc/localbeat/rclone.conf` | `600` root:root | Rclone OAuth token (only when using an `rclone:` backend) |
| `/var/lib/localbeat/backup-seed.json` | `644` root:root | Tracks artist folders already included during initial batch seeding |
| `/var/lib/localbeat/backup-status.json` | `644` root:root | Latest run summary (read by `localbeat-server` `getServerStatus` and `localbeat-admin`) |

---

## Google Drive one-time setup (headless Mac Mini)

1. On your Windows laptop (has a browser):
   ```powershell
   rclone authorize "drive"
   ```
   Sign in to Google in Edge → copy the printed JSON token.
2. On the Mac Mini:
   ```sh
   sudo localbeat-backup init --repo rclone:gdrive:LocalBeatBackup
   ```
   Pastes the `rclone` token into `/etc/localbeat/rclone.conf`, generates
   (or accepts) a strong Restic repository password in
   `/etc/localbeat/backup-password` (printed **once** so you can save it in
   your password manager), runs `restic init`, and enables
   `localbeat-backup.timer`.

*(For a local USB drive or S3/B2, skip step 1 and pass `--repo /mnt/usb/localbeat` or `--repo s3:...` directly.)*

---

## Step-by-step build plan

1. **Step 1 — `localbeat-backup` CLI + batch seeding + status JSON + unit tests (`LocalBeatServer/host/`)** *(Small–Medium)*
   - Implement `host/localbeat-backup` (`init`, `run`, `check`, `status --json`, `pause`, `resume`, `restore`) with batch artist-folder seeding, lock file (no overlapping runs), atomic `backup-status.json`, and `host/test-backup.sh` using a local scratch Restic repo.
   - **🛑 Stop & checkpoint**
2. **Step 2 — Systemd units, 15-min post-push debounce & `host/setup.sh` (`LocalBeatServer/host/`)** *(Small)*
   - Add `localbeat-backup.service`, `localbeat-backup.timer` (2 AM nightly), `localbeat-backup-check.timer` (weekly 1% verify), and 15-min debounced post-push trigger in `setup.sh` (installs `restic` + `rclone` packages on Fedora).
   - **🛑 Stop & checkpoint**
3. **Step 3 — Admin web UI card + `getServerStatus` + Studio "Server status" line (`LocalBeatServer` + `LocalBeatStudio`)** *(Small–Medium)*
   - Add Backup status card + **"Back up now"** / **"Pause"** buttons to `host/localbeat-admin`.
   - Include `backup` summary in `LocalBeatServer`'s `getServerStatus` and display it in `LocalBeatStudio/gui/src/server_status.rs`.
   - **🛑 Stop & checkpoint**
4. **Step 4 — Deploy to Mac Mini & initialize Google Drive backup** *(Small)*
   - Authorize `rclone` for Google Drive, run `sudo localbeat-backup init`, save the Restic password in your password manager, and kick off the first seed batch!
