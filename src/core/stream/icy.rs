use crossbeam_channel::Sender;
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use symphonia::core::io::MediaSource;

const MAX_LIVE_BUF: usize = 512 * 1024; // 512 KiB bounded ring for live radio

struct LiveShared {
    buf: Mutex<VecDeque<u8>>,
    eof: AtomicBool,
    cancel: AtomicBool,
    cv: Condvar,
}

/// Sequential MediaSource for live Internet Radio with ICY metadata stripping.
pub struct LiveIcySource {
    shared: Arc<LiveShared>,
    pub mime_hint: Option<String>,
}

impl LiveIcySource {
    pub fn open(url: String, title_tx: Option<Sender<String>>) -> Result<Self, String> {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(12)))
            .timeout_per_call(None)
            .user_agent("term-player/0.1")
            .build()
            .new_agent();

        let resp = agent
            .get(&url)
            .header("Icy-MetaData", "1")
            .call()
            .map_err(|error| {
                format!(
                    "Could not connect to radio: {}",
                    crate::core::diagnostics::redact(&error.to_string())
                )
            })?;

        let mime_hint = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase());

        let metaint: Option<usize> = resp
            .headers()
            .get("icy-metaint")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0);

        let shared = Arc::new(LiveShared {
            buf: Mutex::new(VecDeque::with_capacity(64 * 1024)),
            eof: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            cv: Condvar::new(),
        });

        let shared_bg = shared.clone();
        std::thread::Builder::new()
            .name("icy-radio-reader".into())
            .spawn(move || {
                let mut body = resp.into_body();
                let mut reader = body.as_reader();
                let mut chunk = [0u8; 8192];
                let mut bytes_until_meta = metaint.unwrap_or(usize::MAX);
                let mut meta_len_remaining = 0usize;
                let mut meta_buf = Vec::<u8>::new();
                let mut reading_meta_len = false;

                while !shared_bg.cancel.load(Ordering::Relaxed) {
                    let n = match reader.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };

                    let mut audio_out = Vec::with_capacity(n);
                    if metaint.is_none() {
                        audio_out.extend_from_slice(&chunk[..n]);
                    } else {
                        let mi = metaint.unwrap();
                        let mut i = 0;
                        while i < n {
                            if reading_meta_len {
                                meta_len_remaining = (chunk[i] as usize) * 16;
                                meta_buf.clear();
                                reading_meta_len = false;
                                if meta_len_remaining == 0 {
                                    bytes_until_meta = mi;
                                }
                                i += 1;
                            } else if meta_len_remaining > 0 {
                                let take = (n - i).min(meta_len_remaining);
                                meta_buf.extend_from_slice(&chunk[i..i + take]);
                                i += take;
                                meta_len_remaining -= take;
                                if meta_len_remaining == 0 {
                                    if let Some(title) = parse_icy_stream_title(&meta_buf)
                                        && let Some(ref tx) = title_tx
                                    {
                                        let _ = tx.try_send(title);
                                    }
                                    bytes_until_meta = mi;
                                }
                            } else {
                                let take = (n - i).min(bytes_until_meta);
                                audio_out.extend_from_slice(&chunk[i..i + take]);
                                i += take;
                                bytes_until_meta -= take;
                                if bytes_until_meta == 0 {
                                    reading_meta_len = true;
                                }
                            }
                        }
                    }

                    if !audio_out.is_empty() {
                        let mut guard = shared_bg.buf.lock().unwrap();
                        while guard.len() > MAX_LIVE_BUF
                            && !shared_bg.cancel.load(Ordering::Relaxed)
                        {
                            let (g, _) = shared_bg
                                .cv
                                .wait_timeout(guard, Duration::from_millis(50))
                                .unwrap();
                            guard = g;
                        }
                        if shared_bg.cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        guard.extend(audio_out);
                        shared_bg.cv.notify_all();
                    }
                }

                shared_bg.eof.store(true, Ordering::Release);
                shared_bg.cv.notify_all();
            })
            .map_err(|e| format!("Could not start radio stream: {e}"))?;

        Ok(Self { shared, mime_hint })
    }
}

impl Drop for LiveIcySource {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.cv.notify_all();
    }
}

impl Read for LiveIcySource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut guard = self.shared.buf.lock().unwrap();
        loop {
            if !guard.is_empty() {
                let n = guard.len().min(buf.len());
                for b in buf.iter_mut().take(n) {
                    *b = guard.pop_front().unwrap();
                }
                self.shared.cv.notify_all();
                return Ok(n);
            }
            if self.shared.eof.load(Ordering::Acquire) || self.shared.cancel.load(Ordering::Acquire)
            {
                return Ok(0);
            }
            let (g, _) = self
                .shared
                .cv
                .wait_timeout(guard, Duration::from_millis(100))
                .unwrap();
            guard = g;
        }
    }
}

impl Seek for LiveIcySource {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Live radio stream is not seekable",
        ))
    }
}

impl MediaSource for LiveIcySource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

fn parse_icy_stream_title(raw: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(raw);
    let marker = "StreamTitle='";
    let start = s.find(marker)? + marker.len();
    let rest = &s[start..];
    let end = rest.find("';")?;
    let title = rest[..end].trim();
    if title.is_empty() {
        None
    } else {
        Some(title.to_string())
    }
}
