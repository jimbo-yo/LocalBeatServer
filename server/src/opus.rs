//! FLAC → Opus, with CDRipPipeline's settings (flac2phone.sh): strip the
//! ReplayGain / R128 tags from a temporary copy (opusenc would turn them into a
//! bogus header gain, +99.6 dB on one Kinks track), then `opusenc --bitrate 160`,
//! which copies the tags and the embedded cover.
//!
//! The whole library is converted in the background while idle, so nearly every
//! request is a finished file served with seeking. A song that isn't converted
//! yet is converted at once and streamed while it converts.

use crate::library::{Catalogue, Song};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::process::Command;
use tokio::sync::{Semaphore, watch};

pub const BITRATE_KBPS: u32 = 160;

const LOUDNESS_TAGS: &[&str] = &[
    "REPLAYGAIN_TRACK_GAIN", "REPLAYGAIN_TRACK_PEAK", "REPLAYGAIN_TRACK_RANGE",
    "REPLAYGAIN_ALBUM_GAIN", "REPLAYGAIN_ALBUM_PEAK", "REPLAYGAIN_ALBUM_RANGE",
    "REPLAYGAIN_REFERENCE_LOUDNESS", "R128_TRACK_GAIN", "R128_ALBUM_GAIN",
];

/// A conversion in progress: `part` grows until `done` says how it ended.
pub struct Job {
    pub part: PathBuf,
    /// The finished file, once `done` is `Some(true)`.
    pub out: PathBuf,
    pub done: watch::Receiver<Option<bool>>,
}

pub enum Opus {
    /// Converted: serve the file (with seeking).
    Ready(PathBuf),
    /// Converting now: stream the growing file.
    Converting(Arc<Job>),
}

pub struct Converter {
    dir: PathBuf,
    tmp: PathBuf,
    jobs: Mutex<HashMap<PathBuf, Arc<Job>>>,
    /// Background conversions; requests from players don't wait for a slot.
    background: Arc<Semaphore>,
}

/// Only FLAC is converted; Opus, AAC and MP3 are already small and are served as they are.
pub fn needs_conversion(song: &Song) -> bool {
    song.suffix == "flac"
}

impl Converter {
    pub fn new(cache: &Path, workers: usize) -> Result<Converter> {
        let dir = cache.join("opus");
        let tmp = cache.join("tmp");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        // Leftovers from a run that was stopped mid-conversion.
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        Ok(Converter { dir, tmp, jobs: Mutex::new(HashMap::new()), background: Arc::new(Semaphore::new(workers)) })
    }

    /// Where a song's Opus copy lives; the name changes with the song's stamp
    /// (the FLAC or its tags changed).
    pub fn path_for(&self, song: &Song) -> PathBuf {
        self.dir.join(format!("{}-{}.opus", song.id, song.stamp.cache_key()))
    }

    /// The song as Opus: ready, or converting right now (started if need be).
    pub fn get(self: &Arc<Self>, song: &Song) -> Opus {
        let path = self.path_for(song);
        if path.exists() {
            return Opus::Ready(path);
        }
        Opus::Converting(self.start(song, path))
    }

    fn start(self: &Arc<Self>, song: &Song, out: PathBuf) -> Arc<Job> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.get(&out) {
            return job.clone();
        }
        let part = self.tmp.join(format!("{}.opus.part", song.id));
        let (tx, rx) = watch::channel(None);
        let job = Arc::new(Job { part: part.clone(), out: out.clone(), done: rx });
        jobs.insert(out.clone(), job.clone());
        let me = self.clone();
        let src = song.path.clone();
        let title = song.title.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let result = me.convert(&src, &part, &out).await;
            match &result {
                Ok(()) => tracing::info!("converted {title} in {:.1}s", started.elapsed().as_secs_f32()),
                Err(e) => tracing::warn!("converting {}: {e:#}", src.display()),
            }
            me.jobs.lock().unwrap().remove(&out);
            let _ = tx.send(Some(result.is_ok()));
        });
        job
    }

    async fn convert(&self, src: &Path, part: &Path, out: &Path) -> Result<()> {
        // A copy without the loudness tags (see the module comment).
        let clean = part.with_extension("flac");
        tokio::fs::copy(src, &clean).await.with_context(|| format!("copying {}", src.display()))?;
        let result = async {
            let mut strip = Command::new("metaflac");
            for t in LOUDNESS_TAGS {
                strip.arg(format!("--remove-tag={t}"));
            }
            let status = strip.arg(&clean).status().await.context("running metaflac")?;
            if !status.success() {
                bail!("metaflac failed: {status}");
            }
            let status = Command::new("opusenc")
                .args(["--quiet", "--bitrate", &BITRATE_KBPS.to_string()])
                .arg(&clean)
                .arg(part)
                .kill_on_drop(true)
                .status()
                .await
                .context("running opusenc")?;
            if !status.success() {
                bail!("opusenc failed: {status}");
            }
            tokio::fs::rename(part, out).await.context("saving the Opus file")?;
            Ok(())
        }
        .await;
        let _ = tokio::fs::remove_file(&clean).await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(part).await;
        }
        result
    }

    /// Converts every FLAC that has no Opus copy yet, newest albums first, a few at a time.
    pub async fn convert_library(self: Arc<Self>, catalogue: Arc<Catalogue>) {
        let mut albums: Vec<_> = catalogue.albums.values().collect();
        albums.sort_by_key(|a| std::cmp::Reverse(a.created));
        let todo: Vec<&Song> = albums
            .iter()
            .flat_map(|a| a.songs.iter().filter_map(|id| catalogue.songs.get(id)))
            .filter(|s| needs_conversion(s) && !self.path_for(s).exists())
            .collect();
        if todo.is_empty() {
            return;
        }
        tracing::info!("converting {} songs to Opus in the background", todo.len());
        let total = todo.len();
        let mut done = 0;
        for song in todo {
            let Ok(permit) = self.background.clone().acquire_owned().await else { return };
            if self.path_for(song).exists() {
                done += 1;
                continue;
            }
            let job = self.start(song, self.path_for(song));
            let mut rx = job.done.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = rx.wait_for(|d| d.is_some()).await;
            });
            done += 1;
            if done % 100 == 0 {
                tracing::info!("background conversion: {done}/{total} started");
            }
        }
    }

    /// Deletes Opus copies of songs that are gone or were re-ripped.
    pub fn prune(&self, catalogue: &Catalogue) {
        // One-time (2026-11-28): copies named by the old key (whole seconds)
        // get the new name rather than being converted again. Remove this, and
        // Stamp::legacy_cache_key, once the server has run it.
        for s in catalogue.songs.values().filter(|s| needs_conversion(s)) {
            let new = self.path_for(s);
            if !new.exists() {
                let old = self.dir.join(format!("{}-{}.opus", s.id, s.stamp.legacy_cache_key()));
                if old.exists() {
                    let _ = std::fs::rename(&old, &new);
                }
            }
        }
        let keep: std::collections::HashSet<PathBuf> = catalogue.songs.values().map(|s| self.path_for(s)).collect();
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                if !keep.contains(&e.path()) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}
