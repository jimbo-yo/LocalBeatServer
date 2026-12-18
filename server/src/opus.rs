//! FLAC → Opus, with CDRipPipeline's settings (flac2phone.sh): strip the
//! ReplayGain / R128 tags (libopusenc would turn them into a bogus header gain,
//! +99.6 dB on one Kinks track), then encode in-process at 160 kbps via
//! libopusenc (with tags and embedded front cover copied).
//!
//! The whole library is converted in the background while idle, so nearly every
//! request is a finished file served with seeking. A song that isn't converted
//! yet is converted at once and streamed while it converts.

use crate::library::{Catalogue, Song};
use anyhow::{Context, Result, anyhow, bail};
use libopusenc_static_sys as ope;
use lofty::config::ParseOptions;
use lofty::flac::FlacFile;
use lofty::ogg::OggPictureStorage;
use lofty::picture::PictureType;
use lofty::prelude::*;
use opus_static_sys as _;
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Semaphore, watch};

pub const BITRATE_KBPS: u32 = 160;
const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const STALE_TMP_AGE: Duration = Duration::from_secs(2 * 3600);

fn skip_tag(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    k.starts_with("REPLAYGAIN_") || k.starts_with("R128_") || k == "METADATA_BLOCK_PICTURE"
}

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
    instance_id: String,
    seq: AtomicU64,
    prune_enabled: bool,
    prune_grace: Duration,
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
        Self::with_options(cache, workers, true, Duration::from_secs(900))
    }

    pub fn with_options(
        cache: &Path,
        workers: usize,
        prune_enabled: bool,
        prune_grace: Duration,
    ) -> Result<Converter> {
        let dir = cache.join("opus");
        let tmp = cache.join("tmp");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        std::fs::create_dir_all(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        // Remove only stale temporary files so sibling instances' active jobs stay untouched.
        cleanup_stale_tmp(&tmp, STALE_TMP_AGE);
        let startup_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let instance_id = format!("{}-{:x}", std::process::id(), startup_nanos);
        Ok(Converter {
            dir,
            tmp,
            instance_id,
            seq: AtomicU64::new(0),
            prune_enabled,
            prune_grace,
            jobs: Mutex::new(HashMap::new()),
            background: Arc::new(Semaphore::new(workers)),
        })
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
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let part = self
            .tmp
            .join(format!("{}-{}-{seq}.opus.part", song.id, self.instance_id));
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
        let src = src.to_path_buf();
        let part = part.to_path_buf();
        let out = out.to_path_buf();
        tokio::task::spawn_blocking(move || encode_flac_to_opus(&src, &part, &out))
            .await
            .context("opus encoder task panicked")?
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
        if !self.prune_enabled {
            return;
        }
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
        let cutoff = (!self.prune_grace.is_zero())
            .then(|| SystemTime::now().checked_sub(self.prune_grace))
            .flatten();
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                let path = e.path();
                if keep.contains(&path) {
                    continue;
                }
                if let Some(cutoff) = cutoff
                    && let Ok(meta) = e.metadata()
                    && let Ok(mtime) = meta.modified()
                    && mtime > cutoff
                {
                    continue;
                }
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

fn cleanup_stale_tmp(tmp: &Path, max_age: Duration) {
    let Some(cutoff) = SystemTime::now().checked_sub(max_age) else { return };
    let Ok(entries) = std::fs::read_dir(tmp) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|mtime| mtime < cutoff);
        if is_old && path.is_file() {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct Sink {
    out: BufWriter<File>,
    error: Option<std::io::Error>,
}

unsafe extern "C" fn write_cb(user: *mut c_void, ptr: *const u8, len: i32) -> c_int {
    let sink = unsafe { &mut *(user as *mut Sink) };
    let data = if ptr.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
    };
    match sink.out.write_all(data) {
        Ok(()) => 0,
        Err(e) => {
            sink.error = Some(e);
            1
        }
    }
}

unsafe extern "C" fn close_cb(user: *mut c_void) -> c_int {
    let sink = unsafe { &mut *(user as *mut Sink) };
    match sink.out.flush() {
        Ok(()) => 0,
        Err(e) => {
            sink.error = Some(e);
            1
        }
    }
}

struct Comments(*mut ope::OggOpusComments);
impl Drop for Comments {
    fn drop(&mut self) {
        unsafe { ope::ope_comments_destroy(self.0) }
    }
}

struct Encoder(*mut ope::OggOpusEnc);
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { ope::ope_encoder_destroy(self.0) }
    }
}

fn ope_check(code: c_int, what: &str) -> Result<()> {
    if code == 0 {
        return Ok(());
    }
    let msg = unsafe { std::ffi::CStr::from_ptr(ope::ope_strerror(code)) }
        .to_string_lossy()
        .into_owned();
    bail!("libopusenc: {what}: {msg}")
}

fn read_embedded_cover(src: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(src).ok()?;
    let flac = FlacFile::read_from(&mut f, ParseOptions::new().read_properties(false)).ok()?;
    let pics = flac.pictures();
    pics.iter()
        .find(|(p, _)| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pics.first())
        .map(|(p, _)| p.data().to_vec())
}

fn encode_flac_to_opus(src: &Path, part: &Path, out: &Path) -> Result<()> {
    let mut reader = claxon::FlacReader::open(src).with_context(|| format!("opening {}", src.display()))?;
    let info = reader.streaminfo();
    let (rate, ch) = (info.sample_rate, info.channels);
    if ch == 0 || ch > 2 {
        bail!("{ch} channels: only mono/stereo supported");
    }
    let scale = 1.0 / (1u64 << (info.bits_per_sample - 1)) as f32;
    let tags: Vec<(String, String)> = reader
        .tags()
        .filter(|(k, _)| !skip_tag(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let cover = read_embedded_cover(src);

    let result = encode_stream(&mut reader, rate, ch, scale, &tags, cover.as_deref(), part);
    match result {
        Ok(()) => {
            if out.exists() {
                let _ = std::fs::remove_file(part);
                return Ok(());
            }
            match std::fs::rename(part, out) {
                Ok(()) => Ok(()),
                Err(_) if out.exists() => {
                    let _ = std::fs::remove_file(part);
                    Ok(())
                }
                Err(e) => {
                    let _ = std::fs::remove_file(part);
                    Err(e).context("saving the Opus file")
                }
            }
        }
        Err(e) => {
            let _ = std::fs::remove_file(part);
            Err(e)
        }
    }
}

fn encode_stream(
    reader: &mut claxon::FlacReader<File>,
    rate: u32,
    channels: u32,
    scale: f32,
    tags: &[(String, String)],
    cover: Option<&[u8]>,
    part: &Path,
) -> Result<()> {
    let file = File::create(part).with_context(|| format!("creating {}", part.display()))?;
    let mut sink = Box::new(Sink {
        out: BufWriter::new(file),
        error: None,
    });

    unsafe {
        let comments = Comments(ope::ope_comments_create());
        if comments.0.is_null() {
            bail!("libopusenc: out of memory");
        }
        for (k, v) in tags {
            let (Ok(k), Ok(v)) = (CString::new(k.as_str()), CString::new(v.as_str())) else {
                continue;
            };
            ope_check(ope::ope_comments_add(comments.0, k.as_ptr(), v.as_ptr()), "adding a tag")?;
        }
        if let Some(img) = cover {
            let desc = CString::new("").unwrap();
            let _ = ope::ope_comments_add_picture_from_memory(
                comments.0,
                img.as_ptr() as *const c_char,
                img.len(),
                3,
                desc.as_ptr(),
            );
        }

        let callbacks = ope::OpusEncCallbacks {
            write: Some(write_cb),
            close: Some(close_cb),
        };
        let sink_ptr = &mut *sink as *mut Sink as *mut c_void;
        let mut err: c_int = 0;
        let enc_ptr = ope::ope_encoder_create_callbacks(
            &callbacks,
            sink_ptr,
            comments.0,
            rate as i32,
            channels as c_int,
            0,
            &mut err,
        );
        if enc_ptr.is_null() {
            ope_check(err, "creating encoder")?;
            bail!("libopusenc: creating encoder failed");
        }
        let enc = Encoder(enc_ptr);
        ope_check(
            ope::ope_encoder_ctl(enc.0, OPUS_SET_BITRATE_REQUEST, (BITRATE_KBPS * 1000) as i32),
            "setting bitrate",
        )?;

        let mut blocks = reader.blocks();
        let mut buf = Vec::new();
        let mut pcm: Vec<f32> = Vec::new();
        let mut wrote_audio = false;
        while let Some(block) = blocks.read_next_or_eof(buf).context("decoding FLAC")? {
            let duration = block.duration();
            if duration > 0 {
                wrote_audio = true;
                pcm.clear();
                pcm.reserve((duration * channels) as usize);
                for i in 0..duration {
                    for c in 0..channels {
                        pcm.push(block.sample(c, i) as f32 * scale);
                    }
                }
                ope_check(
                    ope::ope_encoder_write_float(enc.0, pcm.as_ptr(), duration as c_int),
                    "encoding",
                )?;
                sink.out.flush().context("flushing Opus stream")?;
            }
            buf = block.into_buffer();
        }
        if !wrote_audio {
            return Err(anyhow!("no audio in FLAC"));
        }
        ope_check(ope::ope_encoder_drain(enc.0), "finishing")?;
        drop(enc);
    }

    if let Some(e) = sink.error.take() {
        return Err(e).context("writing the Opus file");
    }
    sink.out.flush()?;
    Ok(())
}
