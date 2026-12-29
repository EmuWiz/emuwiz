//! The one HTTP client the metadata engine's providers and downloads share.
//!
//! Every request is a GET to an HTTPS address on a host the caller has
//! already checked against a fixed list. Redirects are not followed: a
//! provider that answers with one is treated as a failure, so an approved
//! host can never send the client somewhere else. Error text never includes
//! the request address, because some providers carry the key in the query.

use std::io::Read;
use std::time::Duration;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_HEADER_BYTES: usize = 32 * 1024;
/// Ceiling for a provider's JSON answer.
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

pub const USER_AGENT: &str = concat!("EmuWiz/", env!("CARGO_PKG_VERSION"));

pub struct HttpRequest<'a> {
    pub url: &'a str,
    /// Sent as `Authorization: Bearer ...`. Never logged or echoed.
    pub bearer: Option<&'a str>,
    /// Ask for the bytes from this offset on (resuming a download).
    pub range_start: Option<u64>,
    /// With `range_start`: the validator ([`HttpReply::validator`]) of the
    /// file the kept bytes came from, sent as `If-Range`. The server then
    /// sends the rest only when the file is still that one, and the whole
    /// new file otherwise.
    pub if_range: Option<&'a str>,
}

impl<'a> HttpRequest<'a> {
    pub fn get(url: &'a str) -> Self {
        Self {
            url,
            bearer: None,
            range_start: None,
            if_range: None,
        }
    }
}

/// A POST with a small body: the few providers whose API is only reachable
/// that way (IGDB's queries, a token request). Same rules as a GET: HTTPS to
/// an approved host, no redirects, error text never carries the address, and
/// neither the body nor a header value is ever logged or echoed.
pub struct HttpPostRequest<'a> {
    pub url: &'a str,
    /// Sent as `Authorization: Bearer ...`.
    pub bearer: Option<&'a str>,
    /// Further request headers (name, value), e.g. a client id.
    pub headers: &'a [(&'a str, &'a str)],
    pub content_type: &'a str,
    pub body: &'a [u8],
}

pub struct HttpReply {
    pub status: u16,
    pub retry_after_seconds: Option<u64>,
    /// What identifies this exact version of the file for a later resume:
    /// a strong `ETag`, else `Last-Modified`. `None` when the server gives
    /// neither; such a download is never resumed.
    pub validator: Option<String>,
    /// The first byte offset of a partial answer (`Content-Range`).
    pub content_range_start: Option<u64>,
    pub body: Box<dyn Read + Send>,
}

/// Picks the resume validator from a response's headers. A weak `ETag`
/// (`W/"..."`) says two versions are "equivalent", not identical, so it is
/// not accepted for joining bytes.
pub fn resume_validator(etag: Option<&str>, last_modified: Option<&str>) -> Option<String> {
    let usable = |value: &str| {
        let value = value.trim();
        (!value.is_empty() && value.len() <= 256 && value.is_ascii()).then(|| value.to_string())
    };
    etag.filter(|value| !value.trim_start().starts_with("W/"))
        .and_then(usable)
        .or_else(|| last_modified.and_then(usable))
}

/// The start offset in `Content-Range: bytes <start>-<end>/<total>`.
pub fn content_range_start(value: &str) -> Option<u64> {
    value
        .trim()
        .strip_prefix("bytes ")?
        .split('-')
        .next()?
        .trim()
        .parse()
        .ok()
}

impl HttpReply {
    /// The whole body, refused past `limit` bytes.
    pub fn read_limited(self, limit: usize) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        self.body
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("the response could not be read ({})", error.kind()))?;
        if bytes.len() > limit {
            return Err(format!("the response is larger than {limit} bytes"));
        }
        Ok(bytes)
    }
}

/// How a request is performed: a trait so tests use a local server or an
/// in-memory fake and never the real provider.
pub trait EngineTransport {
    fn get(&self, request: &HttpRequest<'_>) -> Result<HttpReply, String>;

    /// A POST. A transport that does not do POST says so, so a provider that
    /// needs it is unavailable there and never silently skips a limit.
    fn post(&self, _request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
        Err("this transport does not send POST requests".to_string())
    }
}

/// The production transport.
pub struct UreqEngineTransport {
    agent: ureq::Agent,
}

impl UreqEngineTransport {
    pub fn new() -> Self {
        let config = crate::http_agent::config(|builder| {
            builder
                .timeout_connect(Some(CONNECT_TIMEOUT))
                .timeout_global(Some(REQUEST_TIMEOUT))
                .max_redirects(0)
                // Plain HTTP is only ever spoken to the local test server.
                .https_only(!cfg!(test))
                .http_status_as_error(false)
                .max_response_header_size(MAX_HEADER_BYTES)
                .user_agent(USER_AGENT)
        });
        Self {
            agent: config.into(),
        }
    }
}

impl Default for UreqEngineTransport {
    fn default() -> Self {
        Self::new()
    }
}

/// What a failed request is called, without the address.
fn transport_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "the request timed out".to_string(),
        ureq::Error::ConnectionFailed => "the connection failed".to_string(),
        ureq::Error::HostNotFound => "the host could not be found".to_string(),
        ureq::Error::Io(io) => format!("an I/O error occurred ({})", io.kind()),
        ureq::Error::Tls(_) => "the TLS handshake failed".to_string(),
        _ => "an unexpected transport error occurred".to_string(),
    }
}

impl EngineTransport for UreqEngineTransport {
    fn post(&self, request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
        let mut builder = self
            .agent
            .post(request.url)
            .header("Content-Type", request.content_type);
        if let Some(bearer) = request.bearer {
            builder = builder.header("Authorization", format!("Bearer {bearer}"));
        }
        for (name, value) in request.headers {
            builder = builder.header(*name, *value);
        }
        let response = builder.send(request.body).map_err(transport_error)?;
        let status = response.status().as_u16();
        let retry_after_seconds = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        Ok(HttpReply {
            status,
            retry_after_seconds,
            validator: None,
            content_range_start: None,
            body: Box::new(response.into_body().into_reader()),
        })
    }

    fn get(&self, request: &HttpRequest<'_>) -> Result<HttpReply, String> {
        let mut builder = self.agent.get(request.url);
        if let Some(bearer) = request.bearer {
            builder = builder.header("Authorization", format!("Bearer {bearer}"));
        }
        if let Some(start) = request.range_start {
            builder = builder.header("Range", format!("bytes={start}-"));
            if let Some(validator) = request.if_range {
                builder = builder.header("If-Range", validator);
            }
        }
        let response = builder.call().map_err(|error| match error {
            ureq::Error::Timeout(_) => "the request timed out".to_string(),
            ureq::Error::ConnectionFailed => "the connection failed".to_string(),
            ureq::Error::HostNotFound => "the host could not be found".to_string(),
            ureq::Error::Io(io) => format!("an I/O error occurred ({})", io.kind()),
            ureq::Error::Tls(_) => "the TLS handshake failed".to_string(),
            _ => "an unexpected transport error occurred".to_string(),
        })?;
        let status = response.status().as_u16();
        let retry_after_seconds = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        let validator = resume_validator(header("etag"), header("last-modified"));
        let content_range_start = header("content-range").and_then(content_range_start);
        Ok(HttpReply {
            status,
            retry_after_seconds,
            validator,
            content_range_start,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

/// Checks that `url` is a plain HTTPS address on exactly one of `hosts`: no
/// credentials, default port, no IP literal. Returns the parsed address.
pub fn approved_https_url(url: &str, hosts: &[&str]) -> Result<url::Url, String> {
    let parsed = url::Url::parse(url).map_err(|_| "the address is not valid".to_string())?;
    if parsed.scheme() != "https" {
        return Err("the address must use HTTPS".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("the address must not contain credentials".to_string());
    }
    let host = parsed.host_str().unwrap_or_default();
    if host.parse::<std::net::IpAddr>().is_ok() || !hosts.contains(&host) {
        return Err(format!(
            "the host {} is not one of this provider's approved hosts",
            if host.is_empty() { "(none)" } else { host }
        ));
    }
    if parsed.port_or_known_default() != Some(443) {
        return Err("the address must use the default HTTPS port".to_string());
    }
    if parsed.as_str().len() > 2048 {
        return Err("the address is too long".to_string());
    }
    Ok(parsed)
}

#[cfg(test)]
pub(crate) mod test_server {
    //! A tiny HTTP/1.1 server on 127.0.0.1 for tests. One request per
    //! connection; the handler sees the request line and headers.

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    pub struct Request {
        pub path: String,
        pub headers: Vec<(String, String)>,
    }

    impl Request {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    pub struct Response {
        pub status: u16,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
        /// Close the connection after this many body bytes, to simulate a
        /// dropped download. `Content-Length` still names the full body.
        pub cut_after: Option<usize>,
    }

    impl Response {
        pub fn ok(body: impl Into<Vec<u8>>) -> Self {
            Self {
                status: 200,
                headers: Vec::new(),
                body: body.into(),
                cut_after: None,
            }
        }

        pub fn status(status: u16) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: Vec::new(),
                cut_after: None,
            }
        }
    }

    pub struct TestServer {
        pub origin: String,
        pub requests: Arc<Mutex<Vec<Request>>>,
        stop: Arc<AtomicBool>,
        address: std::net::SocketAddr,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl TestServer {
        pub fn start(handler: impl Fn(&Request) -> Response + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&requests);
            let stopping = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else { continue };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let mut headers = Vec::new();
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                            break;
                        }
                        if let Some((key, value)) = header.split_once(':') {
                            headers.push((key.trim().to_string(), value.trim().to_string()));
                        }
                    }
                    let request = Request { path, headers };
                    let response = handler(&request);
                    seen.lock().unwrap().push(request);
                    let mut head = format!(
                        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                        response.status,
                        response.body.len()
                    );
                    for (key, value) in &response.headers {
                        head.push_str(&format!("{key}: {value}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes());
                    let end = response.cut_after.unwrap_or(response.body.len());
                    let _ = stream.write_all(&response.body[..end.min(response.body.len())]);
                    let _ = stream.flush();
                }
            });
            Self {
                origin: format!("http://{address}"),
                requests,
                stop,
                address,
                thread: Some(thread),
            }
        }

        pub fn paths(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| request.path.clone())
                .collect()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(self.address);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_https_on_an_approved_host_is_allowed() {
        let hosts = ["cdn.example.org"];
        assert!(approved_https_url("https://cdn.example.org/a/b.png", &hosts).is_ok());
        for refused in [
            "http://cdn.example.org/a.png",
            "https://user:pw@cdn.example.org/a.png",
            "https://cdn.example.org:8443/a.png",
            "https://evil.example.org/a.png",
            "https://cdn.example.org.evil.test/a.png",
            "https://127.0.0.1/a.png",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(approved_https_url(refused, &hosts).is_err(), "{refused}");
        }
    }

    #[test]
    fn the_real_transport_sends_range_and_bearer_and_never_follows_a_redirect() {
        let server = test_server::TestServer::start(|request| {
            if request.path == "/moved" {
                let mut response = test_server::Response::status(302);
                response
                    .headers
                    .push(("Location".to_string(), "/elsewhere".to_string()));
                response
            } else {
                test_server::Response::ok(b"hello".to_vec())
            }
        });
        let transport = UreqEngineTransport::new();
        let url = format!("{}/file", server.origin);
        let reply = transport
            .get(&HttpRequest {
                url: &url,
                bearer: Some("test-value"),
                range_start: Some(7),
                if_range: Some("\"v1\""),
            })
            .unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.read_limited(16).unwrap(), b"hello");
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests[0].header("range"), Some("bytes=7-"));
            assert_eq!(requests[0].header("if-range"), Some("\"v1\""));
            assert_eq!(
                requests[0].header("authorization"),
                Some("Bearer test-value")
            );
            assert!(
                requests[0]
                    .header("user-agent")
                    .unwrap()
                    .starts_with("EmuWiz/")
            );
        }
        let moved = format!("{}/moved", server.origin);
        let reply = transport.get(&HttpRequest::get(&moved)).unwrap();
        assert_eq!(reply.status, 302);
        assert_eq!(server.paths(), vec!["/file", "/moved"]);
    }

    #[test]
    fn an_oversized_body_is_refused() {
        let reply = HttpReply {
            status: 200,
            retry_after_seconds: None,
            validator: None,
            content_range_start: None,
            body: Box::new(std::io::Cursor::new(vec![0u8; 32])),
        };
        assert!(reply.read_limited(16).is_err());
    }

    #[test]
    fn only_a_strong_validator_and_a_plain_range_start_are_accepted_for_resuming() {
        assert_eq!(
            resume_validator(Some("\"abc\""), Some("Tue, 01 Dec 2026 10:00:00 GMT")).as_deref(),
            Some("\"abc\"")
        );
        assert_eq!(
            resume_validator(Some("W/\"abc\""), Some("Tue, 01 Dec 2026 10:00:00 GMT")).as_deref(),
            Some("Tue, 01 Dec 2026 10:00:00 GMT")
        );
        assert_eq!(resume_validator(Some("W/\"abc\""), None), None);
        assert_eq!(resume_validator(Some("  "), None), None);
        assert_eq!(content_range_start("bytes 1000-4999/5000"), Some(1000));
        assert_eq!(content_range_start("bytes */5000"), None);
        assert_eq!(content_range_start("items 0-1/2"), None);
    }
}
