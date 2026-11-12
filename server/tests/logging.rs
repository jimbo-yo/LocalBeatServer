//! The request log: one line per call, and never a login secret.

mod common;

use common::{PASSWORD, encode};
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Collects log output in memory.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

#[tokio::test]
async fn requests_logged_without_secrets() {
    let s = common::server("logging");
    let id = s.song_id("Some MP3");
    let log = Captured::default();
    let subscriber = tracing_subscriber::fmt().with_writer(log.clone()).with_ansi(false).with_env_filter("localbeat_server::http=info").finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let auth = common::auth();
    s.raw(&format!("/rest/getSong?id={id}&{auth}"), &[]).await;
    s.raw(&format!("/rest/stream?id={id}&{auth}"), &[("Range", "bytes=0-99")]).await;
    // A plain-text password, as some clients send it.
    s.raw(&format!("/rest/ping?u={}&p={}&v=1.16.1&c=t&f=json", common::USER, encode(PASSWORD)), &[]).await;
    s.raw(&format!("/rest/ping?u={}&p=enc:{}&v=1.16.1&c=t&f=json", common::USER, hex::encode(PASSWORD)), &[]).await;

    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].contains(&format!("getSong u={} id={id} -> 200", common::USER)), "{text}");
    assert!(lines[1].contains("stream") && lines[1].contains("-> 206") && lines[1].contains("range=bytes=0-99"), "{text}");
    for secret in [encode(PASSWORD), hex::encode(PASSWORD), " t=".into(), " s=".into(), " p=".into()] {
        assert!(!text.contains(&secret), "log contains {secret}: {text}");
    }
}
