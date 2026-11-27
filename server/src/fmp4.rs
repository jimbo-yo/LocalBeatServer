//! `stream?format=fmp4`: the song's own audio repacked into fragmented MP4,
//! for players that only take MP4 through MediaSource (LocalBeat TV on Vega
//! OS: its player refuses `http://` URLs and raw `.flac` / `.mp3` bytes).
//!
//! A container change only, never a re-encode: the audio frames are copied
//! bit for bit. FLAC stays FLAC (`fLaC` + `dfLa`, `codecs="flac"`), AAC and
//! ALAC keep the `.m4a`'s own sample entry, MP3 goes in as MP3
//! (`mp4a.40.34`). Done here rather than with ffmpeg, which on Fedora pulls
//! in ~200 packages (GTK, Mesa, LLVM…) for what is only a container change.
//!
//! The layout is what `ffmpeg -c:a copy -movflags
//! frag_keyframe+delay_moov+default_base_moof` writes: an init segment
//! (`ftyp`, `moov` with empty sample tables and `mvex`), then `moof` + `mdat`
//! pairs of about a second each, so a player can start at once. An edit list
//! carries the encoder delay and padding: the `.m4a`'s own, or for MP3 the
//! LAME header's (gapless, which ffmpeg leaves out).

use crate::library::Song;
use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use bytes::Bytes;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// The `format` value, and the OpenSubsonic extension that declares it.
pub const FORMAT: &str = "fmp4";
pub const EXTENSION: &str = "localbeatFmp4";

/// Each fragment holds about this much audio.
const FRAGMENT_SECONDS: u64 = 1;

/// Sources that can be repacked as they are. (The library has no Opus to
/// speak of, and LocalBeat TV never plays Opus.)
pub fn can_repack(song: &Song) -> bool {
    matches!(song.suffix.as_str(), "flac" | "m4a" | "mp3")
}

/// The one audio track: how it's described in the `moov`.
pub struct Track {
    /// Units per second of the sample durations (the sample rate).
    pub timescale: u32,
    /// The whole sample entry box (`fLaC`, `mp4a`, `alac`…).
    pub sample_entry: Vec<u8>,
    /// Edit list: skip `media_time` at the start and play `duration`
    /// (0: to the end), both in `timescale` units.
    pub edit: Option<(u64, u64)>,
}

/// One coded frame, as it was in the source.
pub struct Sample {
    pub data: Vec<u8>,
    pub duration: u32,
}

pub trait Source: Send {
    fn track(&self) -> &Track;
    fn next_sample(&mut self) -> io::Result<Option<Sample>>;
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Opens a song for repacking (reads its headers; fails here, before any
/// reply is sent, if it can't be done).
pub fn open(path: &Path, suffix: &str) -> io::Result<Box<dyn Source>> {
    let file = File::open(path)?;
    Ok(match suffix {
        "flac" => Box::new(Flac::open(file)?),
        "mp3" => Box::new(Mp3::open(file)?),
        "m4a" => Box::new(M4a::open(file)?),
        other => return Err(bad(format!("can't repack .{other}"))),
    })
}

/// Repacks a whole source, calling `out` with the init segment and then each
/// fragment (`out` returns false to stop: the player hung up).
pub fn repack(src: &mut dyn Source, mut out: impl FnMut(Vec<u8>) -> bool) -> io::Result<()> {
    if !out(init_segment(src.track())) {
        return Ok(());
    }
    let per_fragment = src.track().timescale as u64 * FRAGMENT_SECONDS;
    let (mut seq, mut time) = (1u32, 0u64);
    let mut samples = Vec::new();
    let mut span = 0u64;
    loop {
        let next = src.next_sample()?;
        let end = next.is_none();
        if let Some(s) = next {
            span += s.duration as u64;
            samples.push(s);
        }
        if (span >= per_fragment || end) && !samples.is_empty() {
            if !out(fragment(seq, time, &samples)) {
                return Ok(());
            }
            seq += 1;
            time += span;
            samples.clear();
            span = 0;
        }
        if end {
            return Ok(());
        }
    }
}

/// `localbeat-server fmp4 FILE`: the repacked file on stdout, for checking
/// by hand (`| ffprobe -`) or over a whole library (`> /dev/null`).
pub fn cli(args: &[String]) -> anyhow::Result<()> {
    use std::io::Write;
    let [file] = args else { anyhow::bail!("usage: localbeat-server fmp4 FILE") };
    let path = Path::new(file);
    let suffix = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    let mut src = open(path, &suffix)?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut failed = None;
    repack(src.as_mut(), |chunk| match out.write_all(&chunk) {
        Ok(()) => true,
        Err(e) => {
            failed = Some(e);
            false
        }
    })?;
    if let Some(e) = failed {
        return Err(e.into());
    }
    out.flush()?;
    Ok(())
}

/// The repacked song, sent as it's made (no length, no seeking).
pub async fn stream(song: &Song) -> io::Result<Response> {
    let (path, suffix, id) = (song.path.clone(), song.suffix.clone(), song.id.clone());
    let mut src = tokio::task::spawn_blocking(move || open(&path, &suffix)).await.map_err(io::Error::other)??;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        let result = repack(src.as_mut(), |chunk| tx.blocking_send(Ok(Bytes::from(chunk))).is_ok());
        if let Err(e) = result {
            tracing::warn!("fmp4 of song {id} failed: {e}");
            // Cut the reply short so the player sees an error, not a whole song.
            let _ = tx.blocking_send(Err(e));
        }
    });
    let mut r = Response::new(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mp4"));
    r.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    Ok(r)
}

// ---- Writing MP4 boxes ----

fn bx(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut b = Vec::with_capacity(len);
    b.extend_from_slice(&(len as u32).to_be_bytes());
    b.extend_from_slice(kind);
    for p in parts {
        b.extend_from_slice(p);
    }
    b
}

/// A FullBox: version and flags first.
fn full(kind: &[u8; 4], version: u8, flags: u32, parts: &[&[u8]]) -> Vec<u8> {
    let vf = ((version as u32) << 24 | flags).to_be_bytes();
    let mut all: Vec<&[u8]> = vec![&vf];
    all.extend_from_slice(parts);
    bx(kind, &all)
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000];

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// An AudioSampleEntry around `children`.
fn audio_entry(kind: &[u8; 4], channels: u16, bits: u16, rate: u32, children: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    b.extend_from_slice(&[0; 8]);
    b.extend_from_slice(&channels.to_be_bytes());
    b.extend_from_slice(&bits.to_be_bytes());
    b.extend_from_slice(&[0; 4]);
    // 16.16 fixed point; a rate above 65535 Hz doesn't fit (the codec's own
    // header has the real one).
    let fixed = if rate <= 0xFFFF { rate << 16 } else { 0 };
    b.extend_from_slice(&fixed.to_be_bytes());
    bx(kind, &[&b, children])
}

pub fn init_segment(t: &Track) -> Vec<u8> {
    let ftyp = bx(b"ftyp", &[b"iso5", &0x200u32.to_be_bytes(), b"iso5iso6mp41"]);
    let mut mvhd = u32s(&[0, 0, t.timescale, 0, 0x10000]);
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd.extend_from_slice(&[0; 10]);
    mvhd.extend_from_slice(&u32s(&MATRIX));
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend_from_slice(&2u32.to_be_bytes()); // next track ID
    let mvhd = full(b"mvhd", 0, 0, &[&mvhd]);

    let mut tkhd = u32s(&[0, 0, 1, 0, 0, 0, 0]);
    tkhd.extend_from_slice(&[0, 0, 0, 1, 1, 0, 0, 0]); // layer, alternate group 1, volume 1.0
    tkhd.extend_from_slice(&u32s(&MATRIX));
    tkhd.extend_from_slice(&[0; 8]);
    let tkhd = full(b"tkhd", 0, 3, &[&tkhd]);
    let edts = t.edit.map(|(skip, play)| {
        let elst = full(b"elst", 1, 0, &[&1u32.to_be_bytes(), &play.to_be_bytes(), &(skip as i64).to_be_bytes(), &0x10000u32.to_be_bytes()]);
        bx(b"edts", &[&elst])
    });

    let mdhd = full(b"mdhd", 0, 0, &[&u32s(&[0, 0, t.timescale, 0]), &[0x55, 0xc4, 0, 0]]);
    let hdlr = full(b"hdlr", 0, 0, &[&[0; 4], b"soun", &[0; 12], b"SoundHandler\0"]);
    let smhd = full(b"smhd", 0, 0, &[&[0; 4]]);
    let dinf = bx(b"dinf", &[&full(b"dref", 0, 0, &[&1u32.to_be_bytes(), &full(b"url ", 0, 1, &[])])]);
    let stsd = full(b"stsd", 0, 0, &[&1u32.to_be_bytes(), &t.sample_entry]);
    let none = 0u32.to_be_bytes();
    let stbl = bx(
        b"stbl",
        &[&stsd, &full(b"stts", 0, 0, &[&none]), &full(b"stsc", 0, 0, &[&none]), &full(b"stsz", 0, 0, &[&none, &none]), &full(b"stco", 0, 0, &[&none])],
    );
    let minf = bx(b"minf", &[&smhd, &dinf, &stbl]);
    let mdia = bx(b"mdia", &[&mdhd, &hdlr, &minf]);
    let trak = match &edts {
        Some(e) => bx(b"trak", &[&tkhd, e, &mdia]),
        None => bx(b"trak", &[&tkhd, &mdia]),
    };
    let mvex = bx(b"mvex", &[&full(b"trex", 0, 0, &[&u32s(&[1, 1, 0, 0, 0])])]);
    let moov = bx(b"moov", &[&mvhd, &trak, &mvex]);
    [ftyp, moov].concat()
}

/// One `moof` + `mdat`.
pub fn fragment(seq: u32, base_time: u64, samples: &[Sample]) -> Vec<u8> {
    let mfhd = full(b"mfhd", 0, 0, &[&seq.to_be_bytes()]);
    // default-base-is-moof + default sample flags (every audio frame is a sync sample).
    let tfhd = full(b"tfhd", 0, 0x020020, &[&u32s(&[1, 0x02000000])]);
    let tfdt = full(b"tfdt", 1, 0, &[&base_time.to_be_bytes()]);
    let mut entries = Vec::with_capacity(samples.len() * 8);
    for s in samples {
        entries.extend_from_slice(&u32s(&[s.duration, s.data.len() as u32]));
    }
    // trun: data offset, then a duration and size per sample. Its size is
    // known up front, so the moof's size (for the data offset) is too.
    let trun_len = 8 + 4 + 4 + 4 + entries.len();
    let moof_len = 8 + mfhd.len() + 8 + tfhd.len() + tfdt.len() + trun_len;
    let data_offset = (moof_len + 8) as u32;
    let trun = full(b"trun", 0, 0x000301, &[&(samples.len() as u32).to_be_bytes(), &data_offset.to_be_bytes(), &entries]);
    let traf = bx(b"traf", &[&tfhd, &tfdt, &trun]);
    let moof = bx(b"moof", &[&mfhd, &traf]);
    debug_assert_eq!(moof.len(), moof_len);
    let data_len: usize = samples.iter().map(|s| s.data.len()).sum();
    let mut out = Vec::with_capacity(moof.len() + 8 + data_len);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&((8 + data_len) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    for s in samples {
        out.extend_from_slice(&s.data);
    }
    out
}

// ---- A forward-only reader with lookahead ----

/// The file read ahead into a buffer, so frames can be found by looking at
/// the bytes after them.
struct Ahead {
    file: BufReader<File>,
    buf: Vec<u8>,
    /// Where `buf[0]` is in the file.
    start: u64,
    eof: bool,
}

impl Ahead {
    fn new(file: BufReader<File>, at: u64) -> Ahead {
        Ahead { file, buf: Vec::new(), start: at, eof: false }
    }

    /// Makes `buf` at least `n` long, unless the file ends first.
    fn fill(&mut self, n: usize) -> io::Result<()> {
        while self.buf.len() < n && !self.eof {
            let mut chunk = [0u8; 64 * 1024];
            let got = self.file.read(&mut chunk)?;
            if got == 0 {
                self.eof = true;
            }
            self.buf.extend_from_slice(&chunk[..got]);
        }
        Ok(())
    }

    /// Drops the first `n` bytes.
    fn consume(&mut self, n: usize) {
        self.buf.drain(..n);
        self.start += n as u64;
    }
}

// ---- FLAC ----

struct Flac {
    track: Track,
    ahead: Ahead,
}

fn crc8(data: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in data {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 };
        }
    }
    c
}

fn crc16(data: &[u8]) -> u16 {
    let table = crc16_table();
    data.iter().fold(0u16, |c, &b| (c << 8) ^ table[((c >> 8) as u8 ^ b) as usize])
}

fn crc16_table() -> &'static [u16; 256] {
    static T: std::sync::OnceLock<[u16; 256]> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0u16; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = (i as u16) << 8;
            for _ in 0..8 {
                c = if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 };
            }
            *e = c;
        }
        t
    })
}

/// A FLAC frame header at the start of `b`: (its length, the frame's
/// samples), if it is one (sync code, no reserved values, CRC-8 right).
/// Needs up to 16 bytes.
fn flac_header(b: &[u8]) -> Option<(usize, u32)> {
    if b.len() < 6 || b[0] != 0xFF || b[1] & 0xFE != 0xF8 {
        return None;
    }
    let (size_code, rate_code) = (b[2] >> 4, b[2] & 0x0F);
    let (chan, bits) = (b[3] >> 4, (b[3] >> 1) & 7);
    if size_code == 0 || rate_code == 15 || chan > 10 || bits == 3 || b[3] & 1 != 0 {
        return None;
    }
    // The frame or sample number, coded like UTF-8 (up to 7 bytes).
    let lead = b[4];
    let extra = match lead.leading_ones() {
        0 => 0,
        n @ 2..=7 => n as usize - 1,
        _ => return None,
    };
    let mut at = 5 + extra;
    if b.len() < at || !b[5..at].iter().all(|x| x & 0xC0 == 0x80) {
        return None;
    }
    let samples = match size_code {
        1 => 192,
        2..=5 => 576 << (size_code - 2),
        6 => {
            at += 1;
            *b.get(at - 1)? as u32 + 1
        }
        7 => {
            at += 2;
            u16::from_be_bytes([*b.get(at - 2)?, *b.get(at - 1)?]) as u32 + 1
        }
        _ => 256 << (size_code - 8),
    };
    at += match rate_code {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let crc = *b.get(at)?;
    (crc8(&b[..at]) == crc).then_some((at + 1, samples))
}

impl Flac {
    fn open(file: File) -> io::Result<Flac> {
        let mut f = BufReader::new(file);
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)?;
        // An ID3v2 tag before the FLAC (rare, but some taggers do it).
        let mut at = 4u64;
        if &magic[..3] == b"ID3" {
            let mut h = [0u8; 6];
            f.read_exact(&mut h)?;
            let size = h[2..6].iter().fold(0u64, |a, &x| a << 7 | (x & 0x7F) as u64);
            at = 10 + size + if h[1] & 0x10 != 0 { 10 } else { 0 };
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut magic)?;
            at += 4;
        }
        if &magic != b"fLaC" {
            return Err(bad("not a FLAC file"));
        }
        let mut streaminfo = None;
        loop {
            let mut h = [0u8; 4];
            f.read_exact(&mut h)?;
            let len = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
            at += 4 + len as u64;
            if h[0] & 0x7F == 0 {
                let mut si = vec![0u8; len];
                f.read_exact(&mut si)?;
                streaminfo = Some(si);
            } else {
                f.seek_relative(len as i64)?;
            }
            if h[0] & 0x80 != 0 {
                break;
            }
        }
        let si = streaminfo.filter(|s| s.len() == 34).ok_or_else(|| bad("FLAC without STREAMINFO"))?;
        let rate = (si[10] as u32) << 12 | (si[11] as u32) << 4 | (si[12] as u32) >> 4;
        let channels = ((si[12] >> 1) & 7) as u16 + 1;
        let bits = (((si[12] & 1) << 4) | (si[13] >> 4)) as u16 + 1;
        if rate == 0 {
            return Err(bad("FLAC with no sample rate"));
        }
        // dfLa: the STREAMINFO block alone, marked last.
        let dfla = full(b"dfLa", 0, 0, &[&[0x80, 0, 0, 34], &si]);
        let track = Track { timescale: rate, sample_entry: audio_entry(b"fLaC", channels, bits, rate, &dfla), edit: None };
        Ok(Flac { track, ahead: Ahead::new(f, at) })
    }
}

impl Source for Flac {
    fn track(&self) -> &Track {
        &self.track
    }

    /// The next frame: from its header to the next header whose CRC-8 is right
    /// and where the CRC-16 of what's between is right too.
    fn next_sample(&mut self) -> io::Result<Option<Sample>> {
        let a = &mut self.ahead;
        a.fill(16)?;
        if a.buf.is_empty() {
            return Ok(None);
        }
        let (hdr, samples) = flac_header(&a.buf).ok_or_else(|| bad(format!("no FLAC frame at byte {}", a.start)))?;
        let table = crc16_table();
        let mut crc = 0u16;
        let mut done = 0; // crc covers buf[..done]
        let mut p = hdr + 2;
        loop {
            a.fill(p + 16)?;
            if p >= a.buf.len() {
                // The last frame runs to the end, maybe followed by an ID3v1 tag.
                let len = a.buf.len();
                let ends = [len, if len >= 128 && a.buf[len - 128..].starts_with(b"TAG") { len - 128 } else { len }];
                for e in ends {
                    if e >= hdr + 2 && crc16(&a.buf[..e - 2]) == u16::from_be_bytes([a.buf[e - 2], a.buf[e - 1]]) {
                        let data = a.buf[..e].to_vec();
                        a.consume(len);
                        return Ok(Some(Sample { data, duration: samples }));
                    }
                }
                return Err(bad(format!("damaged FLAC frame at byte {}", a.start)));
            }
            if a.buf[p] == 0xFF && a.buf[p + 1..].first().is_some_and(|x| x & 0xFE == 0xF8) && flac_header(&a.buf[p..]).is_some() {
                for &b in &a.buf[done..p - 2] {
                    crc = (crc << 8) ^ table[((crc >> 8) as u8 ^ b) as usize];
                }
                done = p - 2;
                if crc == u16::from_be_bytes([a.buf[p - 2], a.buf[p - 1]]) {
                    let data = a.buf[..p].to_vec();
                    a.consume(p);
                    return Ok(Some(Sample { data, duration: samples }));
                }
            }
            p += 1;
        }
    }
}

// ---- MP3 ----

struct Mp3 {
    track: Track,
    ahead: Ahead,
}

/// An MPEG audio Layer III frame header: (frame length, samples, rate,
/// channels, kbps, MPEG-1?).
fn mp3_header(b: &[u8]) -> Option<(usize, u32, u32, u16, u32, bool)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (b[1] >> 3) & 3; // 0: MPEG 2.5, 2: MPEG 2, 3: MPEG 1
    let layer = (b[1] >> 1) & 3; // 1: Layer III
    if version == 1 || layer != 1 {
        return None;
    }
    let (rate_i, kbps_i) = (((b[2] >> 2) & 3) as usize, (b[2] >> 4) as usize);
    if rate_i == 3 || kbps_i == 0 || kbps_i == 15 {
        return None; // reserved, or free format (not supported)
    }
    let mpeg1 = version == 3;
    const V1: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const V2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let kbps = if mpeg1 { V1[kbps_i] } else { V2[kbps_i] };
    let rate = [44100, 48000, 32000][rate_i] >> match version {
        3 => 0,
        2 => 1,
        _ => 2,
    };
    let pad = ((b[2] >> 1) & 1) as usize;
    let (len, samples) = if mpeg1 { (144_000 * kbps as usize / rate as usize + pad, 1152) } else { (72_000 * kbps as usize / rate as usize + pad, 576) };
    let channels = if b[3] >> 6 == 3 { 1 } else { 2 };
    Some((len, samples, rate, channels, kbps, mpeg1))
}

impl Mp3 {
    fn open(file: File) -> io::Result<Mp3> {
        let mut a = Ahead::new(BufReader::new(file), 0);
        a.fill(10)?;
        // ID3v2 tags (there can be more than one).
        while a.buf.starts_with(b"ID3") && a.buf.len() >= 10 {
            let size = a.buf[6..10].iter().fold(0usize, |x, &y| x << 7 | (y & 0x7F) as usize);
            let total = 10 + size + if a.buf[5] & 0x10 != 0 { 10 } else { 0 };
            a.fill(total + 10)?;
            a.consume(total.min(a.buf.len()));
        }
        let first = resync(&mut a)?.ok_or_else(|| bad("no MP3 frames"))?;
        let (len, spf, rate, channels, kbps, mpeg1) = first;
        a.fill(len)?;
        // A Xing/Info (or VBRI) frame describes the file; it isn't audio, and
        // its LAME extension has the encoder delay and padding.
        let side = match (mpeg1, channels) {
            (true, 1) | (false, 2) => 17,
            (true, _) => 32,
            (false, _) => 9,
        };
        let mut edit = None;
        let tag = a.buf.get(4 + side..4 + side + 4);
        if tag == Some(b"Xing") || tag == Some(b"Info") {
            let x = &a.buf[4 + side + 4..len.min(a.buf.len())];
            let flags = x.get(..4).map(|f| u32::from_be_bytes(f.try_into().unwrap())).unwrap_or(0);
            let mut at = 4;
            let frames = (flags & 1 != 0).then(|| x.get(at..at + 4).map(|f| u32::from_be_bytes(f.try_into().unwrap()))).flatten();
            at += 4 * (flags & 1 != 0) as usize + 4 * (flags & 2 != 0) as usize + 100 * (flags & 4 != 0) as usize + 4 * (flags & 8 != 0) as usize;
            // LAME tag: 9-byte encoder name, then delay and padding at +21 (12 bits each).
            if let Some(l) = x.get(at..at + 24)
                && (l.starts_with(b"LAME") || l.starts_with(b"Lavf") || l.starts_with(b"Lavc"))
            {
                let delay = ((l[21] as u64) << 4) | (l[22] as u64 >> 4);
                let padding = (((l[22] & 0x0F) as u64) << 8) | l[23] as u64;
                // The decoder adds 529 samples of its own delay.
                let skip = delay + 529;
                let play = frames.map(|n| (n as u64 * spf as u64).saturating_sub(delay + padding)).unwrap_or(0);
                if delay > 0 || padding > 0 {
                    edit = Some((skip, play));
                }
            }
            a.consume(len.min(a.buf.len()));
        } else if a.buf.get(4 + 32..4 + 36) == Some(b"VBRI") {
            a.consume(len.min(a.buf.len()));
        }
        // esds: MPEG-4 ES descriptor, object type 0x6B (MPEG-1/2 audio).
        let bps = (kbps * 1000).to_be_bytes();
        let dec = [&[0x6B, 0x15, 0, 0, 0][..], &bps, &bps].concat();
        let dec = [&[0x04, dec.len() as u8][..], &dec].concat();
        let sl = [0x06, 0x01, 0x02];
        let es_body = [&[0, 1, 0][..], &dec, &sl].concat();
        let es = [&[0x03, es_body.len() as u8][..], &es_body].concat();
        let esds = full(b"esds", 0, 0, &[&es]);
        let track = Track { timescale: rate, sample_entry: audio_entry(b"mp4a", channels, 16, rate, &esds), edit };
        Ok(Mp3 { track, ahead: a })
    }
}

/// Skips to the next frame header that's followed by another (or the end),
/// past junk; stops at the tags at the end (ID3v1, APE, Lyrics3).
#[allow(clippy::type_complexity)]
fn resync(a: &mut Ahead) -> io::Result<Option<(usize, u32, u32, u16, u32, bool)>> {
    loop {
        a.fill(4)?;
        if a.buf.len() < 4 || a.buf.starts_with(b"TAG") || a.buf.starts_with(b"APETAGEX") || a.buf.starts_with(b"LYRICS") {
            return Ok(None);
        }
        if let Some(h) = mp3_header(&a.buf) {
            a.fill(h.0 + 4)?;
            let after = &a.buf[h.0.min(a.buf.len())..];
            if after.len() < 4 || mp3_header(after).is_some() || after.starts_with(b"TAG") || after.starts_with(b"APETAGEX") {
                return Ok(Some(h));
            }
        }
        a.consume(1);
    }
}

impl Source for Mp3 {
    fn track(&self) -> &Track {
        &self.track
    }

    fn next_sample(&mut self) -> io::Result<Option<Sample>> {
        let a = &mut self.ahead;
        a.fill(4)?;
        let h = match mp3_header(&a.buf) {
            Some(h) => h,
            None => match resync(a)? {
                Some(h) => h,
                None => return Ok(None),
            },
        };
        a.fill(h.0)?;
        if a.buf.len() < h.0 {
            return Ok(None); // cut off at the end: leave the partial frame out
        }
        let data = a.buf[..h.0].to_vec();
        a.consume(h.0);
        Ok(Some(Sample { data, duration: h.1 }))
    }
}

// ---- MP4 / M4A (AAC, ALAC) ----

struct M4a {
    track: Track,
    file: BufReader<File>,
    pos: u64,
    /// (offset, size, duration) of each sample, in order.
    samples: std::vec::IntoIter<(u64, u32, u32)>,
}

/// The child boxes of `b`: (type, body).
fn children(mut b: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while b.len() >= 8 {
        let size = u32::from_be_bytes(b[..4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = b[4..8].try_into().unwrap();
        let (hdr, size) = match size {
            1 if b.len() >= 16 => (16, u64::from_be_bytes(b[8..16].try_into().unwrap()) as usize),
            0 => (8, b.len()),
            s => (8, s),
        };
        if size < hdr || size > b.len() {
            break;
        }
        out.push((kind, &b[hdr..size]));
        b = &b[size..];
    }
    out
}

fn child<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(b).into_iter().find(|(k, _)| k == kind).map(|(_, v)| v)
}

fn be32(b: &[u8], at: usize) -> io::Result<u32> {
    b.get(at..at + 4).map(|x| u32::from_be_bytes(x.try_into().unwrap())).ok_or_else(|| bad("short MP4 box"))
}

fn be64(b: &[u8], at: usize) -> io::Result<u64> {
    b.get(at..at + 8).map(|x| u64::from_be_bytes(x.try_into().unwrap())).ok_or_else(|| bad("short MP4 box"))
}

impl M4a {
    fn open(file: File) -> io::Result<M4a> {
        let mut f = BufReader::new(file);
        let len = f.get_ref().metadata()?.len();
        // The top-level boxes: find the moov (often after the mdat).
        let mut at = 0u64;
        let mut moov = None;
        while at + 8 <= len {
            f.seek(SeekFrom::Start(at))?;
            let mut h = [0u8; 16];
            f.read_exact(&mut h[..8])?;
            let mut size = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
            let mut hdr = 8;
            if size == 1 {
                f.read_exact(&mut h[8..16])?;
                size = u64::from_be_bytes(h[8..16].try_into().unwrap());
                hdr = 16;
            } else if size == 0 {
                size = len - at;
            }
            if size < hdr {
                return Err(bad("damaged MP4 box"));
            }
            match &h[4..8] {
                b"moov" => {
                    let mut m = vec![0u8; (size - hdr) as usize];
                    f.read_exact(&mut m)?;
                    moov = Some(m);
                }
                b"moof" => return Err(bad("fragmented MP4 source (not supported)")),
                _ => {}
            }
            at += size;
        }
        let moov = moov.ok_or_else(|| bad("MP4 without moov"))?;
        let mvhd = child(&moov, b"mvhd").ok_or_else(|| bad("no mvhd"))?;
        let movie_scale = if mvhd[0] == 1 { be32(mvhd, 20)? } else { be32(mvhd, 12)? };
        let trak = children(&moov)
            .into_iter()
            .filter(|(k, _)| k == b"trak")
            .map(|(_, v)| v)
            .find(|t| child(t, b"mdia").and_then(|m| child(m, b"hdlr")).is_some_and(|h| h.get(8..12) == Some(b"soun")))
            .ok_or_else(|| bad("no audio track"))?;
        let mdia = child(trak, b"mdia").unwrap();
        let mdhd = child(mdia, b"mdhd").ok_or_else(|| bad("no mdhd"))?;
        let timescale = if mdhd[0] == 1 { be32(mdhd, 20)? } else { be32(mdhd, 12)? };
        let stbl = child(mdia, b"minf").and_then(|m| child(m, b"stbl")).ok_or_else(|| bad("no stbl"))?;
        let stsd = child(stbl, b"stsd").ok_or_else(|| bad("no stsd"))?;
        let entry_len = be32(stsd, 8)? as usize;
        let sample_entry = stsd.get(8..8 + entry_len).ok_or_else(|| bad("short stsd"))?.to_vec();
        match &sample_entry[4..8] {
            b"mp4a" | b"alac" => {}
            other => return Err(bad(format!("can't repack {} audio (DRM or unknown)", String::from_utf8_lossy(other)))),
        }
        // The edit list: the first entry that plays something.
        let mut edit = None;
        if let Some(elst) = child(trak, b"edts").and_then(|e| child(e, b"elst")) {
            let (v1, n) = (elst[0] == 1, be32(elst, 4)? as usize);
            let step = if v1 { 20 } else { 12 };
            for i in 0..n {
                let e = 8 + i * step;
                let (dur, media) = if v1 { (be64(elst, e)?, be64(elst, e + 8)? as i64) } else { (be32(elst, e)? as u64, be32(elst, e + 4)? as i32 as i64) };
                if media >= 0 {
                    let play = if movie_scale > 0 { (dur as u128 * timescale as u128 / movie_scale as u128) as u64 } else { 0 };
                    edit = Some((media as u64, play));
                    break;
                }
            }
        }

        // iTunes keeps the encoder delay and padding in an iTunSMPB tag
        // instead (" 00000000 00000840 00000230 0000000000BD9990": delay,
        // padding, length in samples).
        if edit.is_none()
            && let Some((delay, length)) = itunsmpb(&moov)
        {
            let rate = be32(&sample_entry, 32)? >> 16;
            let scale = |x: u64| if rate == 0 || rate == timescale { x } else { (x as u128 * timescale as u128 / rate as u128) as u64 };
            edit = Some((scale(delay), scale(length)));
        }

        // The sample table.
        let table = |kind: &[u8; 4]| child(stbl, kind);
        let mut durations = Vec::new();
        if let Some(stts) = table(b"stts") {
            for i in 0..be32(stts, 4)? as usize {
                let (count, delta) = (be32(stts, 8 + i * 8)?, be32(stts, 12 + i * 8)?);
                durations.extend(std::iter::repeat_n(delta, count as usize));
            }
        }
        let stsz = table(b"stsz").ok_or_else(|| bad("no stsz"))?;
        let (fixed, count) = (be32(stsz, 4)?, be32(stsz, 8)? as usize);
        let sizes: Vec<u32> = if fixed != 0 { vec![fixed; count] } else { (0..count).map(|i| be32(stsz, 12 + i * 4)).collect::<io::Result<_>>()? };
        let chunks: Vec<u64> = if let Some(stco) = table(b"stco") {
            (0..be32(stco, 4)? as usize).map(|i| be32(stco, 8 + i * 4).map(u64::from)).collect::<io::Result<_>>()?
        } else if let Some(co64) = table(b"co64") {
            (0..be32(co64, 4)? as usize).map(|i| be64(co64, 8 + i * 8)).collect::<io::Result<_>>()?
        } else {
            return Err(bad("no chunk offsets"));
        };
        let stsc = table(b"stsc").ok_or_else(|| bad("no stsc"))?;
        let runs: Vec<(usize, u32)> = (0..be32(stsc, 4)? as usize).map(|i| Ok((be32(stsc, 8 + i * 12)? as usize, be32(stsc, 12 + i * 12)?))).collect::<io::Result<_>>()?;
        if durations.len() != count {
            return Err(bad("sample table counts disagree"));
        }
        let mut samples = Vec::with_capacity(count);
        let mut n = 0;
        for (ci, &offset) in chunks.iter().enumerate() {
            let per = runs.iter().rev().find(|(first, _)| *first <= ci + 1).map(|r| r.1).unwrap_or(0);
            let mut off = offset;
            for _ in 0..per {
                if n == count {
                    break;
                }
                samples.push((off, sizes[n], durations[n]));
                off += sizes[n] as u64;
                n += 1;
            }
        }
        if n != count {
            return Err(bad("sample table counts disagree"));
        }
        let track = Track { timescale, sample_entry, edit };
        Ok(M4a { track, file: f, pos: u64::MAX, samples: samples.into_iter() })
    }
}

/// The delay and length from an iTunSMPB tag, if any.
fn itunsmpb(moov: &[u8]) -> Option<(u64, u64)> {
    let at = moov.windows(8).position(|w| w == b"iTunSMPB")?;
    let rest = &moov[at + 8..];
    let d = rest.windows(4).take(32).position(|w| w == b"data")?;
    let size = u32::from_be_bytes(rest.get(d - 4..d)?.try_into().ok()?) as usize;
    let text = std::str::from_utf8(rest.get(d + 12..d - 4 + size)?).ok()?;
    let f: Vec<u64> = text.split_whitespace().map(|x| u64::from_str_radix(x, 16)).collect::<Result<_, _>>().ok()?;
    let (delay, length) = (*f.get(1)?, *f.get(3)?);
    (delay > 0 && length > 0).then_some((delay, length))
}

impl Source for M4a {
    fn track(&self) -> &Track {
        &self.track
    }

    fn next_sample(&mut self) -> io::Result<Option<Sample>> {
        let Some((offset, size, duration)) = self.samples.next() else { return Ok(None) };
        if offset != self.pos {
            self.file.seek(SeekFrom::Start(offset))?;
        }
        let mut data = vec![0u8; size as usize];
        self.file.read_exact(&mut data)?;
        self.pos = offset + size as u64;
        Ok(Some(Sample { data, duration }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itunes_gapless_tag() {
        let text = b" 00000000 00000840 00000230 0000000000BD9990 00000000";
        let data = bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], text]);
        let moov = [&b"....----....mean....com.apple.iTunes....nameiTunSMPB"[..], &data].concat();
        assert_eq!(itunsmpb(&moov), Some((0x840, 0xBD9990)));
        assert_eq!(itunsmpb(b"no tag here"), None);
    }

    #[test]
    fn flac_frame_headers() {
        // 4096 samples (code 12), 44.1 kHz (code 9), stereo, 16 bit, frame 0.
        let mut h = vec![0xFF, 0xF8, 0xC9, 0x18, 0x00];
        h.push(crc8(&h));
        assert_eq!(flac_header(&h), Some((6, 4096)));
        h[5] ^= 1;
        assert_eq!(flac_header(&h), None, "wrong CRC-8");
    }
}
