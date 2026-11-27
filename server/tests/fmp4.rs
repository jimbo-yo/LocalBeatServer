//! `stream?format=fmp4` (LocalBeat TV): the song's own audio repacked into
//! fragmented MP4, never re-encoded. Needs only ffmpeg and ffprobe: the
//! library here is made with ffmpeg (not tests/make-fixtures.sh).

mod common;

use std::path::Path;
use std::process::Command;

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg").args(["-nostdin", "-v", "error", "-y"]).args(args).output().expect("running ffmpeg");
    assert!(out.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A small library: a FLAC with an embedded cover, an AAC .m4a, an MP3 and a
/// DRM .m4p (junk), 3 s sine waves.
fn library(name: &str) -> std::path::PathBuf {
    let root = common::scratch(&format!("{name}-lib"));
    let (flac, misc) = (root.join("FLAC/Someone/Album"), root.join("Miscellaneous"));
    std::fs::create_dir_all(&flac).unwrap();
    std::fs::create_dir_all(&misc).unwrap();
    let s = |p: &Path| p.to_str().unwrap().to_string();
    let tone = s(&root.join("tone.wav"));
    let cover = s(&root.join("cover.jpg"));
    ffmpeg(&["-f", "lavfi", "-i", "sine=f=440:d=3:sample_rate=44100", "-ac", "2", "-c:a", "pcm_s16le", &tone]);
    ffmpeg(&["-f", "lavfi", "-i", "color=c=red:s=64x64", "-frames:v", "1", &cover]);
    let tags = |t: &str| ["-metadata".to_string(), format!("title={t}"), "-metadata".into(), "artist=Someone".into(), "-metadata".into(), format!("album={t} album")];
    let run = |pre: &[&str], t: &str, post: &[&str], out: &Path| {
        let mut a: Vec<String> = pre.iter().map(|x| x.to_string()).collect();
        a.extend(tags(t));
        a.extend(post.iter().map(|x| x.to_string()));
        a.push(s(out));
        ffmpeg(&a.iter().map(String::as_str).collect::<Vec<_>>());
    };
    run(&["-i", &tone, "-i", &cover, "-map", "0", "-map", "1", "-c:a", "flac", "-c:v", "copy", "-disposition:v", "attached_pic"], "A FLAC", &[], &flac.join("01. Someone - A FLAC.flac"));
    run(&["-i", &tone, "-c:a", "aac", "-b:a", "128k"], "An AAC", &[], &misc.join("An AAC.m4a"));
    run(&["-i", &tone, "-c:a", "libmp3lame", "-b:a", "128k"], "An MP3", &[], &misc.join("An MP3.mp3"));
    std::fs::write(misc.join("Protected.m4p"), [7u8; 4096]).unwrap();
    std::fs::remove_file(&tone).unwrap();
    root
}

fn ffprobe(path: &Path, args: &[&str]) -> String {
    let out = Command::new("ffprobe").args(["-v", "error"]).args(args).arg(path).output().expect("running ffprobe");
    assert!(out.status.success(), "ffprobe {}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// The audio packets' bytes, one hash each, in order: equal lists mean the
/// audio was copied bit for bit.
fn packet_hashes(path: &Path) -> Vec<String> {
    ffprobe(path, &["-select_streams", "a:0", "-show_entries", "packet=data_hash", "-show_data_hash", "md5", "-of", "csv=p=0"])
        .lines()
        .map(|l| l.trim_end_matches(',').to_string())
        .collect()
}

/// The decoded audio (16-bit PCM, as decoded: no resampling).
fn decoded(path: &Path) -> Vec<u8> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "s16le", "-"])
        .output()
        .expect("running ffmpeg");
    assert!(out.status.success(), "decoding {}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// The top-level MP4 boxes, in order.
fn boxes(data: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= data.len() {
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        out.push(String::from_utf8_lossy(&data[at + 4..at + 8]).into_owned());
        assert!(size >= 8, "box size {size} at {at}");
        at += size;
    }
    assert_eq!(at, data.len(), "boxes end with the file");
    out
}

/// Fetches the song as fmp4, checks the container and that the packets are
/// the source's; returns the saved file.
async fn repacked(s: &common::Server, title: &str, source: &Path, codec: &str, name: &str) -> std::path::PathBuf {
    let r = s.call(&format!("stream?id={}&format=fmp4", s.song_id(title))).await;
    assert_eq!(r.status, 200, "{title}");
    assert_eq!(r.header("content-type"), Some("audio/mp4"), "{title}: {}", String::from_utf8_lossy(&r.body[..r.body.len().min(300)]));
    assert_eq!(r.header("accept-ranges"), Some("none"));
    assert_eq!(r.header("content-length"), None, "streamed as it's made");

    // Fragmented: an init segment (ftyp, moov) then moof + mdat pairs, more
    // than one for a 3 s song (1 s fragments), so a player can start early.
    let b = boxes(&r.body);
    assert_eq!(&b[..2], ["ftyp", "moov"], "{title}: {b:?}");
    let moofs = b.iter().filter(|x| *x == "moof").count();
    assert!(moofs >= 2, "{title}: {b:?}");
    assert!(b[2..].chunks(2).all(|p| p == ["moof", "mdat"] || p == ["mfra"]), "{title}: {b:?}");

    let out = common::scratch(&format!("fmp4-{name}")).join("out.mp4");
    std::fs::write(&out, &r.body).unwrap();
    let probe = ffprobe(&out, &["-show_entries", "stream=codec_type,codec_name:format=format_name", "-of", "default=nw=1"]);
    let mut lines: Vec<&str> = probe.lines().collect();
    lines.sort();
    let want = [format!("codec_name={codec}"), "codec_type=audio".into(), "format_name=mov,mp4,m4a,3gp,3g2,mj2".into()];
    assert_eq!(lines, want, "{title}: one audio stream, nothing else (no cover)");

    let (src, dst) = (packet_hashes(source), packet_hashes(&out));
    assert!(!src.is_empty());
    assert_eq!(src, dst, "{title}: the audio packets, bit for bit");
    out
}

#[tokio::test]
async fn flac_aac_and_mp3_repacked_without_reencoding() {
    let root = library("fmp4");
    let s = common::server_over(&root, "fmp4");

    // FLAC (with an embedded cover, left out): decodes to exactly the source's samples.
    let flac = root.join("FLAC/Someone/Album/01. Someone - A FLAC.flac");
    let out = repacked(&s, "A FLAC", &flac, "flac", "flac").await;
    assert_eq!(decoded(&out), decoded(&flac), "FLAC: same samples");

    // AAC: same samples too (the edit list trims the encoder priming as the .m4a does).
    let m4a = root.join("Miscellaneous/An AAC.m4a");
    let out = repacked(&s, "An AAC", &m4a, "aac", "aac").await;
    assert_eq!(decoded(&out), decoded(&m4a), "AAC: same samples");

    // MP3 goes in as MP3 (mp4a.40.34), and the LAME header's encoder delay
    // and padding become an edit list (gapless). ffmpeg doesn't apply edit
    // lists to MP3 in MP4, so it decodes every frame: the source's samples
    // must sit exactly where the edit list says.
    let mp3 = root.join("Miscellaneous/An MP3.mp3");
    let out = repacked(&s, "An MP3", &mp3, "mp3", "mp3").await;
    let (want, got) = (decoded(&mp3), decoded(&out));
    let (skip, play) = edit_list(&std::fs::read(&out).unwrap()).expect("MP3: an edit list");
    let frame = 4; // 16-bit stereo
    assert_eq!(play as usize * frame, want.len(), "MP3: plays the source's length");
    let at = skip as usize * frame;
    assert!(got[at..at + want.len()] == want[..], "MP3: the source's samples, unchanged, at the edit list's start");
}

/// The (skip, play) of the first edit list entry (version 1, as written here).
fn edit_list(mp4: &[u8]) -> Option<(u64, u64)> {
    let at = mp4.windows(4).position(|w| w == b"elst")? + 4;
    let b = &mp4[at..];
    assert_eq!(b[0], 1, "elst version 1");
    let play = u64::from_be_bytes(b[8..16].try_into().unwrap());
    let skip = u64::from_be_bytes(b[16..24].try_into().unwrap());
    Some((skip, play))
}

#[tokio::test]
async fn fmp4_extension_raw_and_refusals() {
    let root = library("fmp4-misc");
    let s = common::server_over(&root, "fmp4-misc");
    let ext = s.call("getOpenSubsonicExtensions").await.json();
    assert!(ext["openSubsonicExtensions"].as_array().unwrap().iter().any(|e| e["name"] == "localbeatFmp4"), "{ext}");

    // format=raw is still the file itself.
    let id = s.song_id("A FLAC");
    let r = s.call(&format!("stream?id={id}&format=raw")).await;
    assert_eq!(r.header("content-type"), Some("audio/flac"));
    assert_eq!(r.body, std::fs::read(root.join("FLAC/Someone/Album/01. Someone - A FLAC.flac")).unwrap());

    // HEAD: the headers, no ffmpeg.
    let req = axum::http::Request::head(format!("/rest/stream?id={id}&format=fmp4&{}", common::auth())).body(axum::body::Body::empty()).unwrap();
    let resp = tower::ServiceExt::oneshot(s.app.clone(), req).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "audio/mp4");

    // DRM .m4p stays out of the library, so there is nothing to stream.
    let cat = s.state.catalogue.read().unwrap().clone();
    assert!(cat.songs.values().all(|x| x.suffix != "m4p"));
    let none = s.call("stream?id=nope&format=fmp4").await.json();
    assert_eq!(none["error"]["code"], 70);
}
