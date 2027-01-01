use crate::core::subsonic::login;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use symphonia::core::io::MediaSource;

const PAGE_SIZE: usize = 256 * 1024;
const MAX_CACHED_PAGES: usize = 96;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(750),
    Duration::from_millis(1500),
    Duration::from_secs(3),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpAudioError {
    Forbidden,
    Gone,
    Expired,
    RateLimited,
    Status(u16),
    Network,
    InvalidRange,
    /// The server answered with words instead of a song.
    NotAudio,
    Timeout,
    Cancelled,
}

impl HttpAudioError {
    pub fn from_io(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref::<Self>().copied()
    }

    pub fn needs_refresh(self) -> bool {
        matches!(self, Self::Gone | Self::Expired)
    }

    /// The server is away for a moment, and the song may go on after it.
    pub fn passes(self) -> bool {
        matches!(self, Self::Network | Self::Timeout | Self::Status(500..))
    }

    /// Nothing wrong with the server: the next song may play.
    pub fn only_this_song(self) -> bool {
        matches!(self, Self::NotAudio | Self::Status(400 | 404))
    }

    pub fn rejects_url(self) -> bool {
        self.needs_refresh() || matches!(self, Self::Forbidden | Self::InvalidRange)
    }
}

impl std::fmt::Display for HttpAudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden => f.write_str("The server rejected the audio request (403). Try playing again"),
            Self::Gone | Self::Expired => f.write_str("Audio link has expired"),
            Self::RateLimited => f.write_str("Too many requests to the server. Try again later"),
            Self::Status(code) => {
                write!(f, "The audio server returned HTTP {code}. Try playing again")
            }
            Self::Network => {
                f.write_str("Could not reach the audio server. Check your network")
            }
            Self::InvalidRange => {
                f.write_str("Invalid HTTP Range response (206 / Content-Range)")
            }
            Self::NotAudio => f.write_str("The server has no audio for this song"),
            Self::Timeout => f.write_str("The audio server timed out. Try playing again"),
            Self::Cancelled => f.write_str("Audio request cancelled"),
        }
    }
}

impl std::error::Error for HttpAudioError {}

impl From<HttpAudioError> for io::Error {
    fn from(error: HttpAudioError) -> Self {
        let kind = match error {
            HttpAudioError::Forbidden | HttpAudioError::Gone | HttpAudioError::Expired => {
                io::ErrorKind::PermissionDenied
            }
            HttpAudioError::InvalidRange => io::ErrorKind::InvalidData,
            HttpAudioError::Timeout => io::ErrorKind::TimedOut,
            HttpAudioError::Cancelled => io::ErrorKind::Interrupted,
            _ => io::ErrorKind::Other,
        };
        Self::new(kind, error)
    }
}

pub fn signed_expiry(url: &str) -> Option<SystemTime> {
    let url = url::Url::parse(url).ok()?;
    let timestamp = url
        .query_pairs()
        .find(|(key, _)| key == "expire")?
        .1
        .parse()
        .ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(timestamp))
}

fn check_open(cancel: Option<&AtomicBool>, deadline: Instant) -> io::Result<Duration> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(HttpAudioError::Cancelled.into());
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| HttpAudioError::Timeout.into())
}

fn body_error(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::UnexpectedEof => HttpAudioError::InvalidRange,
        io::ErrorKind::TimedOut => HttpAudioError::Timeout,
        _ => HttpAudioError::Network,
    }
    .into()
}

#[derive(Debug, Clone)]
pub struct HttpOpenOptions {
    pub cancel: Arc<AtomicBool>,
    pub retry_initial_403: bool,
}

/// Where the song comes from.
#[derive(Clone)]
struct Origin {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    expiry: Option<SystemTime>,
}

/// Pages on their way before they are needed.
struct Ahead {
    from: u64,
    pages: crossbeam_channel::Receiver<Option<Vec<u8>>>,
}

/// So many at once: two seconds of the largest files there are.
const AHEAD_PAGES: u64 = 4;

pub struct RangeMediaSource {
    origin: Origin,
    reads_ahead: bool,
    ahead: Option<Ahead>,
    total_len: Option<u64>,
    sequential: Option<Mutex<ureq::BodyReader<'static>>>,
    pos: u64,
    cache: HashMap<u64, Vec<u8>>,
    lru: VecDeque<u64>,
}

impl RangeMediaSource {
    pub fn open(
        url: String,
        headers: Vec<(String, String)>,
        options: Option<&HttpOpenOptions>,
    ) -> io::Result<Self> {
        let cancel = options
            .map(|options| Arc::clone(&options.cancel))
            .unwrap_or_default();
        let delays = if options.is_some_and(|options| options.retry_initial_403) {
            RETRY_DELAYS.as_slice()
        } else {
            &[]
        };
        let worker_cancel = Arc::clone(&cancel);
        let deadline = Instant::now() + OPEN_TIMEOUT;
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::Builder::new()
            .name("youtube-audio-open".into())
            .spawn(move || {
                let _ = tx.send(Self::open_with_retry(
                    url,
                    headers,
                    Some(&worker_cancel),
                    deadline,
                    delays,
                ));
            })
            .map_err(|_| io::Error::from(HttpAudioError::Network))?;
        loop {
            let left = check_open(Some(&cancel), deadline)?;
            match rx.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(result) => return result,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(HttpAudioError::Network.into());
                }
            }
        }
    }

    fn open_with_retry(
        url: String,
        headers: Vec<(String, String)>,
        cancel: Option<&AtomicBool>,
        deadline: Instant,
        delays: &[Duration],
    ) -> io::Result<Self> {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(Duration::from_secs(10)))
            .build()
            .new_agent();
        // A hi-res song needs several pages a second, and the user's own
        // server may be slow or far away.
        let reads_ahead = login::has_login(&url);
        let mut source = Self {
            origin: Origin { agent, expiry: signed_expiry(&url), url, headers },
            reads_ahead,
            ahead: None,
            total_len: None,
            sequential: None,
            pos: 0,
            cache: HashMap::new(),
            lru: VecDeque::new(),
        };
        let end = PAGE_SIZE as u64 - 1;
        let mut delays = delays.iter();
        let mut response = loop {
            let time_left = check_open(cancel, deadline)?;
            match source.origin.request(0, end, Some(time_left.min(REQUEST_TIMEOUT))) {
                Err(error)
                    if HttpAudioError::from_io(&error) == Some(HttpAudioError::Forbidden) =>
                {
                    let Some(&delay) = delays.next() else {
                        return Err(error);
                    };
                    if delay >= check_open(cancel, deadline)? {
                        return Err(error);
                    }
                    let until = Instant::now() + delay;
                    while let Some(left) = until.checked_duration_since(Instant::now()) {
                        check_open(cancel, deadline)?;
                        std::thread::sleep(left.min(Duration::from_millis(50)));
                    }
                }
                result => break result?,
            }
        };
        check_open(cancel, deadline)?;
        let header = |name| response.headers().get(name).and_then(|value| value.to_str().ok());
        let kind = header("content-type").unwrap_or_default();
        if ["application/json", "text/", "application/xml"].iter().any(|words| kind.starts_with(words)) {
            return Err(HttpAudioError::NotAudio.into());
        }
        if response.status().as_u16() == 200 {
            source.total_len = response
                .headers()
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok());
            source.sequential = Some(Mutex::new(response.into_body().into_reader()));
        } else {
            let (total, data) = read_range(&mut response, 0, end, None, || {
                check_open(cancel, deadline).map(drop)
            })?;
            source.total_len = Some(total);
            source.insert_page(0, data);
        }
        check_open(cancel, deadline)?;
        Ok(source)
    }

    fn insert_page(&mut self, index: u64, data: Vec<u8>) {
        if self.lru.len() == MAX_CACHED_PAGES
            && let Some(old) = self.lru.pop_front()
        {
            self.cache.remove(&old);
        }
        self.cache.insert(index, data);
        self.lru.push_back(index);
    }

    fn fetch_page(&mut self, index: u64) -> io::Result<&[u8]> {
        if self.lru.back() != Some(&index) {
            if !self.cache.contains_key(&index)
                && let Some(ahead) = self.ahead.take_if(|ahead| (ahead.from..ahead.from + AHEAD_PAGES).contains(&index))
            {
                self.take_pages(ahead.from, ahead.pages.recv().ok().flatten());
            }
            if let Some(position) = self.lru.iter().position(|&page| page == index) {
                self.lru.remove(position);
                self.lru.push_back(index);
            } else {
                let data = self.origin.pages(index, 1, self.total_len.unwrap())?;
                self.insert_page(index, data);
            }
        }
        if self.reads_ahead {
            self.read_ahead(index);
        }
        Ok(&self.cache[&index])
    }

    fn take_pages(&mut self, from: u64, data: Option<Vec<u8>>) {
        for (index, page) in (from..).zip(data.iter().flat_map(|data| data.chunks(PAGE_SIZE))) {
            if !self.cache.contains_key(&index) {
                self.insert_page(index, page.to_vec());
            }
        }
    }

    fn read_ahead(&mut self, index: u64) {
        if let Some(ahead) = &self.ahead {
            let Ok(data) = ahead.pages.try_recv() else { return };
            let from = ahead.from;
            self.ahead = None;
            self.take_pages(from, data);
        }
        let total = self.total_len.unwrap();
        let missing = (index + 1..=index + 2).find(|page| !self.cache.contains_key(page));
        let Some(from) = missing.filter(|page| page * (PAGE_SIZE as u64) < total) else {
            return;
        };
        let origin = self.origin.clone();
        let (tell, pages) = crossbeam_channel::bounded(1);
        let worker = std::thread::Builder::new().name("audio-read-ahead".into());
        let started = worker.spawn(move || {
            // what fails here is asked for again when it is needed
            let _ = tell.send(origin.pages(from, AHEAD_PAGES, total).ok());
        });
        self.ahead = started.is_ok().then_some(Ahead { from, pages });
    }
}

impl Origin {
    fn pages(&self, index: u64, count: u64, total: u64) -> io::Result<Vec<u8>> {
        let start = index * PAGE_SIZE as u64;
        let end = start.saturating_add(count * PAGE_SIZE as u64 - 1).min(total - 1);
        let mut response = self.request(start, end, None)?;
        Ok(read_range(&mut response, start, end, Some(total), || Ok(()))?.1)
    }

    fn request(
        &self,
        start: u64,
        end: u64,
        timeout: Option<Duration>,
    ) -> io::Result<ureq::http::Response<ureq::Body>> {
        if self
            .expiry
            .is_some_and(|expiry| expiry <= SystemTime::now())
        {
            return Err(HttpAudioError::Expired.into());
        }
        let mut req = self
            .agent
            .get(&self.url)
            .header("Accept-Encoding", "identity");
        if login::has_login(&self.url) {
            req = req.header("User-Agent", login::USER_AGENT);
        }
        // How long a song gets that the server converts, it can only guess.
        if !login::is_converted(&self.url) {
            req = req.header("Range", &format!("bytes={start}-{end}"));
        }
        for (key, value) in &self.headers {
            if !key.eq_ignore_ascii_case("accept-encoding") && !key.eq_ignore_ascii_case("range") {
                req = req.header(key.as_str(), value.as_str());
            }
        }
        let result = if let Some(timeout) = timeout {
            req.config()
                .timeout_resolve(Some(timeout))
                .timeout_connect(Some(timeout))
                .timeout_send_request(Some(timeout))
                .timeout_recv_response(Some(timeout))
                .timeout_per_read(Some(timeout))
                .max_redirects(3)
                .build()
                .call()
        } else {
            req.call()
        };
        result.map_err(|error| {
            let error = match error {
                ureq::Error::StatusCode(403) => HttpAudioError::Forbidden,
                ureq::Error::StatusCode(410) => HttpAudioError::Gone,
                ureq::Error::StatusCode(429) => HttpAudioError::RateLimited,
                ureq::Error::StatusCode(code) => HttpAudioError::Status(code),
                ureq::Error::Timeout(_) => HttpAudioError::Timeout,
                _ => HttpAudioError::Network,
            };
            error.into()
        })
    }

}

fn read_range(
    response: &mut ureq::http::Response<ureq::Body>,
    start: u64,
    requested_end: u64,
    expected_total: Option<u64>,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, Vec<u8>)> {
    let invalid = || io::Error::from(HttpAudioError::InvalidRange);
    if response.status().as_u16() != 206 {
        return Err(invalid());
    }
    let value = response
        .headers()
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes "))
        .ok_or_else(invalid)?;
    let (interval, total) = value.split_once('/').ok_or_else(invalid)?;
    let (from, to) = interval.split_once('-').ok_or_else(invalid)?;
    let total: u64 = total.parse().map_err(|_| invalid())?;
    let end = requested_end.min(total.saturating_sub(1));
    if total <= start
        || expected_total.is_some_and(|known| known != total)
        || from.parse() != Ok(start)
        || to.parse() != Ok(end)
    {
        return Err(invalid());
    }
    let length = end - start + 1;
    let mut bytes = Vec::with_capacity(length as usize);
    let mut reader = response.body_mut().as_reader().take(length + 1);
    let mut chunk = [0; 8192];
    loop {
        check()?;
        let read = reader.read(&mut chunk).map_err(body_error)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    if bytes.len() as u64 != length {
        return Err(invalid());
    }
    Ok((total, bytes))
}

impl Read for RangeMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(body) = &mut self.sequential {
            return body
                .get_mut()
                .map_err(|_| io::Error::from(HttpAudioError::Network))?
                .read(buf)
                .map_err(|error| match error.kind() {
                    io::ErrorKind::TimedOut => HttpAudioError::Timeout.into(),
                    _ => HttpAudioError::Network.into(),
                });
        }
        if buf.is_empty() || self.total_len.is_some_and(|len| self.pos >= len) {
            return Ok(0);
        }
        let offset = (self.pos % PAGE_SIZE as u64) as usize;
        let page = self.fetch_page(self.pos / PAGE_SIZE as u64)?;
        let count = (page.len() - offset).min(buf.len());
        buf[..count].copy_from_slice(&page[offset..offset + count]);
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for RangeMediaSource {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        if !self.is_seekable() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "HTTP stream without seeking",
            ));
        }
        self.pos = match style {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.total_len.unwrap().checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid position"))?;
        Ok(self.pos)
    }
}

impl MediaSource for RangeMediaSource {
    fn is_seekable(&self) -> bool {
        self.sequential.is_none()
    }

    fn byte_len(&self) -> Option<u64> {
        self.total_len
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};

    pub struct Server {
        pub url: String,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl Server {
        pub fn start(respond: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/audio", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (record, quit) = (requests.clone(), stop.clone());
            let worker = thread::spawn(move || {
                while !quit.load(Ordering::Acquire) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(error) => panic!("{error}"),
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut buffer = BufReader::new(&stream);
                    let mut request = String::new();
                    loop {
                        let mut line = String::new();
                        match buffer.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) if line == "\r\n" => break,
                            Ok(_) => request.push_str(&line),
                        }
                    }
                    if !request.is_empty() {
                        record.lock().unwrap().push(request.clone());
                        let _ = stream.write_all(&respond(&request));
                    }
                }
            });
            Self {
                url,
                requests,
                stop,
                worker: Some(worker),
            }
        }

        pub fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.worker.take().unwrap().join().unwrap();
        }
    }

    pub fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    pub fn range(request: &str) -> (usize, usize) {
        let (start, end) = request
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("range: bytes=")
                    .and_then(|value| value.split_once('-'))
                    .map(|(start, end)| (start.parse().unwrap(), end.parse().unwrap()))
            })
            .expect("Range header");
        (start, end)
    }

    pub fn ranged_response(data: &[u8], request: &str) -> Vec<u8> {
        let (start, end) = range(request);
        let end = end.min(data.len() - 1);
        response(
            "206 Partial Content",
            &format!("Content-Range: bytes {start}-{end}/{}\r\n", data.len()),
            &data[start..=end],
        )
    }

    fn try_open(
        server: &Server,
        timeout: Duration,
        delays: &[Duration],
    ) -> Result<RangeMediaSource, HttpAudioError> {
        RangeMediaSource::open_with_retry(
            server.url.clone(),
            vec![],
            None,
            Instant::now() + timeout,
            delays,
        )
        .map_err(|error| HttpAudioError::from_io(&error).expect("typed HTTP error"))
    }

    #[test]
    fn first_range_retries_temporary_forbidden_on_the_same_url() {
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let server = Server::start(move |request| {
            assert_eq!(range(request), (0, PAGE_SIZE - 1));
            if attempts.fetch_add(1, Ordering::Relaxed) < 2 {
                return response("403 Forbidden", "", &[]);
            }
            ranged_response(b"actual first page", request)
        });
        let mut source = try_open(&server, Duration::from_secs(2), &[Duration::ZERO; 2]).unwrap();
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"actual first page");
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn accepts_the_full_range_once_and_rejects_a_one_byte_only_success() {
        let ok = Server::start(|request| ranged_response(b"audio", request));
        assert!(try_open(&ok, Duration::from_secs(2), &[Duration::ZERO]).is_ok());
        assert_eq!(ok.requests().len(), 1);
        let one_byte_only = Server::start(|request| {
            if range(request).1 == 0 {
                response(
                    "206 Partial Content",
                    "Content-Range: bytes 0-0/5\r\n",
                    b"a",
                )
            } else {
                response("403 Forbidden", "", &[])
            }
        });
        let result = try_open(&one_byte_only, Duration::from_secs(2), &[Duration::ZERO]);
        assert!(matches!(result, Err(HttpAudioError::Forbidden)));
        assert_eq!(one_byte_only.requests().len(), 2);
    }

    #[test]
    fn reports_statuses_instead_of_retrying_and_checks_expiry_before_the_request() {
        for (status, error) in [
            ("410 Gone", HttpAudioError::Gone),
            ("429 Too Many Requests", HttpAudioError::RateLimited),
            ("503 Service Unavailable", HttpAudioError::Status(503)),
        ] {
            let server = Server::start(move |_| response(status, "", &[]));
            assert!(
                matches!(try_open(&server, Duration::from_secs(2), &[Duration::ZERO]), Err(actual) if actual == error)
            );
            assert_eq!(server.requests().len(), 1);
        }
        let expired = Server::start(|_| panic!("expired URL went to network"));
        let error = RangeMediaSource::open(format!("{}?expire=1", expired.url), vec![], None)
            .err()
            .unwrap();
        assert_eq!(
            HttpAudioError::from_io(&error),
            Some(HttpAudioError::Expired)
        );

        let dropped = Server::start(|_| Vec::new());
        assert!(matches!(
            try_open(&dropped, Duration::from_secs(2), &[]),
            Err(HttpAudioError::Network)
        ));
    }

    #[test]
    fn late_forbidden_is_not_retried() {
        let server = Server::start(|request| {
            if range(request).0 == 0 {
                response(
                    "206 Partial Content",
                    &format!(
                        "Content-Range: bytes 0-{}/{}\r\n",
                        PAGE_SIZE - 1,
                        PAGE_SIZE * 2
                    ),
                    &vec![0; PAGE_SIZE],
                )
            } else {
                response("403 Forbidden", "", &[])
            }
        });
        let mut source = try_open(&server, Duration::from_secs(2), &[Duration::ZERO]).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap();
        let error = source.read(&mut [0]).unwrap_err();
        assert_eq!(
            HttpAudioError::from_io(&error),
            Some(HttpAudioError::Forbidden)
        );
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    fn bounds_the_open_and_cancels_during_the_first_request() {
        let slow = Server::start(|_| {
            std::thread::sleep(Duration::from_millis(250));
            response("200 OK", "", b"audio")
        });
        assert!(matches!(
            try_open(&slow, Duration::from_millis(50), &[]),
            Err(HttpAudioError::Timeout)
        ));

        let (seen, waiting) = crossbeam_channel::bounded(1);
        let (release, stalled) = crossbeam_channel::bounded(1);
        let server = Server::start(move |_| {
            let _ = seen.send(());
            let _ = stalled.recv_timeout(Duration::from_secs(3));
            response("403 Forbidden", "", &[])
        });
        let options = HttpOpenOptions {
            cancel: Arc::new(AtomicBool::new(false)),
            retry_initial_403: true,
        };
        let flag = Arc::clone(&options.cancel);
        let url = server.url.clone();
        let worker = thread::spawn(move || {
            RangeMediaSource::open(url, vec![], Some(&options))
                .err()
                .and_then(|error| HttpAudioError::from_io(&error))
        });
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        flag.store(true, Ordering::Release);
        let result = worker.join().unwrap();
        release.send(()).unwrap();
        assert_eq!(result, Some(HttpAudioError::Cancelled));
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn verifies_ranges_on_probe_and_every_fetch() {
        let data = [vec![11; PAGE_SIZE], vec![22; PAGE_SIZE], vec![33; 15]].concat();
        let server = Server::start(move |request| ranged_response(&data, request));
        let mut source = RangeMediaSource::open(server.url.clone(), Vec::new(), None).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64 - 2)).unwrap();
        let mut bytes = [0; 4];
        source.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [11, 11, 22, 22]);
        assert_eq!(
            source.seek(SeekFrom::End(-2)).unwrap(),
            (PAGE_SIZE * 2 + 13) as u64
        );
        source.read_exact(&mut bytes[..2]).unwrap();
        assert_eq!(&bytes[..2], &[33, 33]);
        assert_eq!(source.read(&mut bytes).unwrap(), 0);
        let starts: Vec<_> = server
            .requests()
            .iter()
            .map(|request| range(request).0)
            .collect();
        assert_eq!(starts, [0, PAGE_SIZE, 2 * PAGE_SIZE]);

        for (start, end, len, status) in [
            (1, PAGE_SIZE - 1, PAGE_SIZE * 2, "206 Partial Content"),
            (0, PAGE_SIZE - 2, PAGE_SIZE * 2, "206 Partial Content"),
            (0, PAGE_SIZE - 1, PAGE_SIZE * 2, "201 Created"),
        ] {
            let invalid = Server::start(move |_| {
                response(
                    status,
                    &format!("Content-Range: bytes {start}-{end}/{len}\r\n"),
                    &vec![0; PAGE_SIZE],
                )
            });
            assert!(
                matches!(RangeMediaSource::open(invalid.url.clone(), vec![], None), Err(error) if error.kind() == io::ErrorKind::InvalidData)
            );
        }

        let later = Server::start(move |request| {
            let (start, _) = range(request);
            let status = if start == 0 {
                "206 Partial Content"
            } else {
                "200 OK"
            };
            response(
                status,
                &format!(
                    "Content-Range: bytes 0-{}/{}\r\n",
                    PAGE_SIZE - 1,
                    2 * PAGE_SIZE
                ),
                &vec![0; PAGE_SIZE],
            )
        });
        let mut source = RangeMediaSource::open(later.url.clone(), vec![], None).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap();
        assert_eq!(
            source.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let bad_total = Server::start(move |request| {
            let (start, end) = range(request);
            let len = if start == 0 {
                2 * PAGE_SIZE
            } else {
                3 * PAGE_SIZE
            };
            response(
                "206 Partial Content",
                &format!("Content-Range: bytes {start}-{end}/{len}\r\n"),
                &vec![0; PAGE_SIZE],
            )
        });
        let mut source = RangeMediaSource::open(bad_total.url.clone(), vec![], None).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap();
        assert_eq!(
            source.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn ignored_range_streams_the_original_body_once() {
        let data = [vec![5; PAGE_SIZE], vec![6; PAGE_SIZE], vec![7; 21]].concat();
        let expected = data.clone();
        let server = Server::start(move |_| response("200 OK", "", &data));
        let mut source = RangeMediaSource::open(server.url.clone(), Vec::new(), None).unwrap();
        assert!(!source.is_seekable());
        assert_eq!(
            source.seek(SeekFrom::Start(0)).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let mut received = Vec::new();
        source.read_to_end(&mut received).unwrap();
        assert_eq!(received, expected);
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn the_users_server_is_asked_ahead_and_asked_again_if_that_fails() {
        for broken in [false, true] {
            let data: Vec<u8> = (0..9 * PAGE_SIZE + 77).map(|at| (at / 1000) as u8).collect();
            let expected = data.clone();
            let server = Server::start(move |request| {
                let (start, end) = range(request);
                if broken && end - start >= PAGE_SIZE {
                    return response("502 Bad Gateway", "", b"");
                }
                ranged_response(&data, request)
            });
            let url = format!("{}/rest/stream.view?id=1&format=raw", server.url);
            let mut source = RangeMediaSource::open(url, Vec::new(), None).unwrap();
            let mut received = vec![0; 1];
            source.read_exact(&mut received).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while server.requests().len() < 2 {
                assert!(Instant::now() < deadline, "nothing is asked for ahead");
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(range(&server.requests()[1]), (PAGE_SIZE, 5 * PAGE_SIZE - 1));
            source.read_to_end(&mut received).unwrap();
            assert!(received == expected);
            if !broken {
                let asked: Vec<_> = server.requests().iter().map(|request| range(request).0 / PAGE_SIZE).collect();
                assert_eq!(asked, [0, 1, 5, 9], "every page once");
            }
            source.seek(SeekFrom::Start(3)).unwrap();
            source.read_exact(&mut received[..1]).unwrap();
            assert_eq!(received[0], expected[3]);
        }
    }

    #[test]
    fn a_converted_song_has_no_parts_and_words_are_no_song() {
        let server = Server::start(|request| {
            assert!(!request.to_ascii_lowercase().contains("range:"));
            if request.contains("id=gone") {
                return response("200 OK", "Content-Type: application/json\r\n", b"{}");
            }
            // as Airsonic: a guess at the length, as if it knew
            response("200 OK", "Content-Type: audio/mpeg\r\n", &[7; 500])
        });
        let open = |id: &str| {
            let url = format!("{}/rest/stream.view?id={id}&format=mp3&maxBitRate=320", server.url);
            RangeMediaSource::open(url, Vec::new(), None)
        };
        let mut source = open("1").unwrap();
        assert!(!source.is_seekable());
        let mut received = Vec::new();
        source.read_to_end(&mut received).unwrap();
        assert_eq!(received.len(), 500);
        let error = open("gone").err().unwrap();
        assert_eq!(HttpAudioError::from_io(&error), Some(HttpAudioError::NotAudio));
    }

    #[test]
    fn a_hit_promotes_the_page_before_lru_eviction() {
        let server = Server::start(move |request| {
            let (start, end) = range(request);
            let total = (MAX_CACHED_PAGES + 2) * PAGE_SIZE;
            response(
                "206 Partial Content",
                &format!("Content-Range: bytes {start}-{end}/{total}\r\n"),
                &vec![(start / PAGE_SIZE) as u8; PAGE_SIZE],
            )
        });
        let mut source = RangeMediaSource::open(server.url.clone(), vec![], None).unwrap();
        fn read_page(source: &mut RangeMediaSource, page: usize) {
            source
                .seek(SeekFrom::Start((page * PAGE_SIZE) as u64))
                .unwrap();
            let mut byte = [0];
            source.read_exact(&mut byte).unwrap();
            assert_eq!(byte[0], page as u8);
        }
        for page in 1..MAX_CACHED_PAGES {
            read_page(&mut source, page);
        }
        read_page(&mut source, 0);
        read_page(&mut source, MAX_CACHED_PAGES);
        assert_eq!(source.cache.len(), MAX_CACHED_PAGES);
        read_page(&mut source, 0);
        read_page(&mut source, 1);
        let starts: Vec<_> = server
            .requests()
            .iter()
            .map(|request| range(request).0)
            .collect();
        assert_eq!(starts.iter().filter(|&&start| start == 0).count(), 1);
        assert_eq!(
            starts.iter().filter(|&&start| start == PAGE_SIZE).count(),
            2
        );
    }

    #[test]
    fn random_access_m4a_reports_missing_range() {
        use crate::core::audio::decode::TrackDecoder;
        use crate::core::types::{Playable, TrackSource};
        let mdat_before_moov = [
            b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00isomM4A ".as_slice(),
            b"\x00\x00\x00\x08mdat",
        ]
        .concat();
        let server = Server::start(move |_| response("200 OK", "", &mdat_before_moov));
        let playable = Playable {
            track_id: 1,
            duration_ms: None,
            source: TrackSource::HttpVod {
                url: server.url.clone(),
                ext: "m4a".into(),
                headers: Vec::new(),
                cover_url: None,
            },
        };
        let error = TrackDecoder::open(&playable, 48_000, 1)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("M4A") && error.to_string().contains("HTTP Range"),
            "{error}"
        );
        assert_eq!(server.requests().len(), 1);
    }
}
