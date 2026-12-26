//! One careful way to read an emulator project's "latest release" feed.
//!
//! GitHub answers anonymous API requests for 60 an hour per internet address.
//! One "Check for emulator updates" asks about every installed emulator and the
//! update review asks again, so a few presses used the whole allowance and every
//! later request came back as HTTP 403, which was shown as "no internet
//! connection". This module keeps what was already learned on disk, asks GitHub
//! "has it changed?" (a 304 answer is free), uses the saved copy when the limit
//! is reached, and says in plain words when to try again.
//!
//! Nothing here sends a credential, and nothing is trusted more than before:
//! the saved copy is the same JSON the server sent, parsed by the same code.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A saved answer younger than this is used without asking GitHub at all.
pub(crate) const FRESH_SECONDS: u64 = 15 * 60;
/// A saved answer older than this is never used in place of a live one.
const KEEP_SECONDS: u64 = 14 * 24 * 60 * 60;

/// Begins every message about the limit, so the summary can tell it apart from
/// a lost connection.
pub const RATE_LIMITED_PREFIX: &str = "GitHub's hourly limit for anonymous requests was reached";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub etag: Option<String>,
    pub fetched: u64,
    pub body: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FeedError {
    /// The hourly limit is used up. The sentence says when to try again.
    RateLimited(String),
    Status(u16),
    Io(String),
    TooLarge,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Where answers are kept: inside EmuWiz's own data folder.
pub(crate) fn default_dir() -> Option<PathBuf> {
    crate::app_dirs::data_path("release-feed-cache").ok()
}

/// Only the project release feeds are kept, never an asset download.
pub(crate) fn is_release_feed(url: &str) -> bool {
    url.starts_with("https://api.github.com/repos/") && url.ends_with("/releases/latest")
}

fn file_for(dir: &Path, url: &str) -> PathBuf {
    let digest = Sha256::digest(url.as_bytes());
    let name: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{name}.json"))
}

pub(crate) fn load(dir: &Path, url: &str, at: u64) -> Option<Entry> {
    let bytes = std::fs::read(file_for(dir, url)).ok()?;
    let entry: Entry = serde_json::from_slice(&bytes).ok()?;
    (at.saturating_sub(entry.fetched) < KEEP_SECONDS).then_some(entry)
}

pub(crate) fn store(dir: &Path, url: &str, entry: &Entry) {
    use std::os::unix::fs::DirBuilderExt;
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_err()
    {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(entry) else {
        return;
    };
    let target = file_for(dir, url);
    let temporary = target.with_extension("tmp");
    if std::fs::write(&temporary, bytes).is_ok() && std::fs::rename(&temporary, &target).is_err() {
        // Nothing saved is better than a half-written file left behind.
        let _ = std::fs::remove_file(&temporary);
    }
}

/// True for the answers GitHub gives when the allowance is used up: 429, or a
/// 403 that says nothing is left or asks to wait.
pub(crate) fn is_rate_limited(
    status: u16,
    remaining: Option<&str>,
    retry_after: Option<&str>,
) -> bool {
    status == 429
        || (status == 403 && (remaining.is_some_and(|v| v.trim() == "0") || retry_after.is_some()))
}

/// The sentence for the person: what happened, when to try again, what is kept.
pub(crate) fn wait_sentence(
    reset_epoch: Option<u64>,
    retry_after_seconds: Option<u64>,
    now: u64,
) -> String {
    let wait = retry_after_seconds.or_else(|| reset_epoch.map(|reset| reset.saturating_sub(now)));
    let when = match wait {
        Some(seconds) => {
            let minutes = seconds.div_ceil(60).max(1);
            if minutes == 1 {
                "Try again in about a minute.".to_string()
            } else {
                format!("Try again in about {minutes} minutes.")
            }
        }
        None => "Try again in about an hour.".to_string(),
    };
    format!(
        "{RATE_LIMITED_PREFIX} (60 an hour from one internet address, shared with every other \
         program on this computer). {when} What EmuWiz already found is kept, so asking again \
         afterwards uses almost nothing."
    )
}

/// What one read of a feed returned and how old it is.
#[derive(Debug)]
pub(crate) struct Fetched {
    pub bytes: Vec<u8>,
    /// When GitHub last answered for this feed (seconds since 1970).
    pub fetched: u64,
}

/// One read at a time in this program: an automatic check and a manual one
/// that start together send one request between them, the second finds the
/// first one's answer saved.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn block_file(dir: &Path) -> PathBuf {
    dir.join("limit-until")
}

/// The moment GitHub said it would answer again, if that is still ahead.
fn blocked_until(dir: &Path, now: u64) -> Option<u64> {
    let until: u64 = std::fs::read_to_string(block_file(dir))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (until > now).then_some(until)
}

fn remember_block(dir: &Path, until: u64) {
    use std::os::unix::fs::DirBuilderExt;
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_ok()
    {
        let _ = std::fs::write(block_file(dir), until.to_string());
    }
}

/// Reads one feed through the saved copy. `agent` must be one of EmuWiz's own
/// agents (no redirects, statuses not turned into errors).
pub(crate) fn fetch(
    agent: &ureq::Agent,
    dir: Option<&Path>,
    url: &str,
    accept: &str,
    maximum_bytes: usize,
) -> Result<Fetched, FeedError> {
    fetch_at(agent, dir, url, accept, maximum_bytes, now)
}

/// [`fetch`] with the clock passed in (tests move it past the reset time).
pub(crate) fn fetch_at(
    agent: &ureq::Agent,
    dir: Option<&Path>,
    url: &str,
    accept: &str,
    maximum_bytes: usize,
    clock: fn() -> u64,
) -> Result<Fetched, FeedError> {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let started = clock();
    let kept = dir.and_then(|dir| load(dir, url, started));
    let saved = |entry: Entry| Fetched {
        fetched: entry.fetched,
        bytes: entry.body.into_bytes(),
    };
    if let Some(entry) = &kept
        && started.saturating_sub(entry.fetched) < FRESH_SECONDS
    {
        return Ok(saved(entry.clone()));
    }
    // GitHub has said when it will answer again: no request until then.
    if let Some(until) = dir.and_then(|dir| blocked_until(dir, started)) {
        return match kept {
            Some(entry) => Ok(saved(entry)),
            None => Err(FeedError::RateLimited(wait_sentence(
                Some(until),
                None,
                started,
            ))),
        };
    }
    let mut request = agent
        .get(url)
        .header("Accept", accept)
        .header("Accept-Encoding", "identity")
        .header(
            "User-Agent",
            concat!("archivefs/", env!("CARGO_PKG_VERSION")),
        );
    if let Some(etag) = kept.as_ref().and_then(|entry| entry.etag.as_deref()) {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request
        .call()
        .map_err(|error| FeedError::Io(error.to_string()))?;
    let status = response.status().as_u16();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    if status == 304
        && let (Some(entry), Some(dir)) = (kept.clone(), dir)
    {
        let refreshed = Entry {
            fetched: clock(),
            ..entry
        };
        store(dir, url, &refreshed);
        return Ok(saved(refreshed));
    }
    if is_rate_limited(
        status,
        header("x-ratelimit-remaining").as_deref(),
        header("retry-after").as_deref(),
    ) {
        let reset: Option<u64> = header("x-ratelimit-reset").and_then(|v| v.trim().parse().ok());
        let retry: Option<u64> = header("retry-after").and_then(|v| v.trim().parse().ok());
        // Not asked again before then (at most an hour and a minute: a wrong
        // header must never lock the check for good).
        let until = retry
            .map(|seconds| started + seconds)
            .or(reset)
            .unwrap_or(started + 3600)
            .min(started + 3660);
        if let Some(dir) = dir {
            remember_block(dir, until);
        }
        return match kept {
            Some(entry) => Ok(saved(entry)),
            None => Err(FeedError::RateLimited(wait_sentence(reset, retry, started))),
        };
    }
    if !(200..300).contains(&status) {
        return Err(FeedError::Status(status));
    }
    let etag = header("etag");
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(maximum_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| FeedError::Io(error.to_string()))?;
    if bytes.len() > maximum_bytes {
        return Err(FeedError::TooLarge);
    }
    let fetched = clock();
    if let (Some(dir), Ok(body)) = (dir, std::str::from_utf8(&bytes))
        && serde_json::from_str::<serde_json::Value>(body).is_ok()
    {
        store(
            dir,
            url,
            &Entry {
                etag,
                fetched,
                body: body.to_string(),
            },
        );
        // A good answer ends any earlier wait.
        let _ = std::fs::remove_file(block_file(dir));
    }
    Ok(Fetched { bytes, fetched })
}

/// The newest non-prerelease tag, read from the project's public releases page
/// (GitHub's "latest" address answers with a redirect to the tag). That page is
/// not under the API allowance. It carries no file list or checksums, so it
/// only ever answers "what is the newest version", never an update.
pub(crate) fn newest_tag_from_web(agent: &ureq::Agent, api_url: &str) -> Option<(String, String)> {
    let project = api_url
        .strip_prefix("https://api.github.com/repos/")?
        .strip_suffix("/releases/latest")?;
    if project.split('/').count() != 2
        || project.contains(|c: char| !(c.is_ascii_alphanumeric() || "/-_.".contains(c)))
    {
        return None;
    }
    let page = format!("https://github.com/{project}/releases/latest");
    let response = agent
        .get(&page)
        .header(
            "User-Agent",
            concat!("archivefs/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .ok()?;
    if !(300..400).contains(&response.status().as_u16()) {
        return None;
    }
    let location = response
        .headers()
        .get("location")?
        .to_str()
        .ok()?
        .to_string();
    let prefix = format!("https://github.com/{project}/releases/tag/");
    let tag = location.strip_prefix(&prefix)?;
    (!tag.is_empty() && !tag.contains(['/', '?', '#', '%'])).then(|| (tag.to_string(), page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_project_release_feeds_are_kept() {
        assert!(is_release_feed(
            "https://api.github.com/repos/BlitterStudio/amiberry/releases/latest"
        ));
        assert!(!is_release_feed(
            "https://github.com/BlitterStudio/amiberry/releases/download/v1/x.AppImage"
        ));
    }

    #[test]
    fn the_limit_is_told_apart_from_other_refusals() {
        assert!(is_rate_limited(403, Some("0"), None));
        assert!(is_rate_limited(403, None, Some("60")));
        assert!(is_rate_limited(429, None, None));
        assert!(!is_rate_limited(403, Some("12"), None));
        assert!(!is_rate_limited(404, Some("0"), None));
    }

    #[test]
    fn the_sentence_says_when_and_what_is_kept() {
        let text = wait_sentence(Some(1_000 + 9 * 60 + 5), None, 1_000);
        assert!(text.starts_with(RATE_LIMITED_PREFIX), "{text}");
        assert!(text.contains("about 10 minutes"), "{text}");
        assert!(text.contains("is kept"), "{text}");
        assert!(wait_sentence(None, None, 0).contains("about an hour"));
        assert!(wait_sentence(None, Some(30), 0).contains("about a minute"));
    }

    #[test]
    fn a_saved_answer_round_trips_and_a_missing_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://api.github.com/repos/a/b/releases/latest";
        assert!(load(dir.path(), url, now()).is_none());
        let entry = Entry {
            etag: Some("\"x\"".into()),
            fetched: now(),
            body: "{\"tag_name\":\"v1\"}".into(),
        };
        store(dir.path(), url, &entry);
        let back = load(dir.path(), url, now()).unwrap();
        assert_eq!(back.body, entry.body);
        assert_eq!(back.etag, entry.etag);
        assert!(
            load(
                dir.path(),
                "https://api.github.com/repos/a/c/releases/latest",
                now()
            )
            .is_none()
        );
    }

    #[test]
    fn a_very_old_saved_answer_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://api.github.com/repos/a/b/releases/latest";
        store(
            dir.path(),
            url,
            &Entry {
                etag: None,
                fetched: now() - KEEP_SECONDS - 5,
                body: "{}".into(),
            },
        );
        assert!(load(dir.path(), url, now()).is_none());
    }

    // A tiny local server standing in for GitHub: answers each connection with
    // the next canned reply and counts the requests it saw.
    fn serve(replies: Vec<String>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line.to_ascii_lowercase());
                }
                log.lock().unwrap().push(request);
                let mut stream = stream;
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (format!("http://{address}/repos/a/b/releases/latest"), seen)
    }

    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn plain_agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .new_agent()
    }

    thread_local! {
        static CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    fn clock() -> u64 {
        CLOCK.with(std::cell::Cell::get)
    }
    fn set_clock(seconds: u64) {
        CLOCK.with(|c| c.set(seconds));
    }

    #[test]
    fn normal_cached_limited_and_recovered_routes() {
        let dir = tempfile::tempdir().unwrap();
        let body = "{\"tag_name\":\"v2.0\"}";
        let (url, seen) = serve(vec![
            reply("200 OK", "etag: \"e1\"\r\n", body),
            reply("304 Not Modified", "", ""),
            reply(
                "403 Forbidden",
                "x-ratelimit-remaining: 0\r\nx-ratelimit-reset: 1003000\r\n",
                "{}",
            ),
            reply("200 OK", "etag: \"e2\"\r\n", "{\"tag_name\":\"v3.0\"}"),
        ]);
        let agent = plain_agent();
        let ask = || fetch_at(&agent, Some(dir.path()), &url, "x", 1 << 20, clock);

        // Normal route: one request, answer saved with its time.
        set_clock(1_000_000);
        let first = ask().unwrap();
        assert_eq!(first.bytes, body.as_bytes());
        assert_eq!(first.fetched, 1_000_000);
        assert_eq!(seen.lock().unwrap().len(), 1);

        // Cached route: a second look soon after sends nothing.
        set_clock(1_000_300);
        assert_eq!(ask().unwrap().fetched, 1_000_000);
        assert_eq!(seen.lock().unwrap().len(), 1);

        // Older: asks "has it changed?" with the saved tag; 304 renews the time.
        set_clock(1_000_900);
        let renewed = ask().unwrap();
        assert_eq!(renewed.fetched, 1_000_900);
        assert!(seen.lock().unwrap()[1].contains("if-none-match: \"e1\""));

        // Limited route: the saved answer is served, the wait is remembered.
        set_clock(1_001_900);
        let limited = ask().unwrap();
        assert_eq!(limited.bytes, body.as_bytes());
        assert_eq!(limited.fetched, 1_000_900);
        assert_eq!(seen.lock().unwrap().len(), 3);

        // While the wait lasts nothing is sent, however often it is asked.
        set_clock(1_002_000);
        for _ in 0..5 {
            assert_eq!(ask().unwrap().bytes, body.as_bytes());
        }
        assert_eq!(seen.lock().unwrap().len(), 3);

        // Recovery: after the reset time the next look gets the new release.
        set_clock(1_010_000);
        let again = ask().unwrap();
        assert_eq!(again.bytes, "{\"tag_name\":\"v3.0\"}".as_bytes());
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_limit_with_nothing_saved_says_when_and_is_not_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = serve(vec![reply(
            "403 Forbidden",
            "x-ratelimit-remaining: 0\r\nx-ratelimit-reset: 2000600\r\n",
            "{}",
        )]);
        let agent = plain_agent();
        set_clock(2_000_000);
        let ask = || fetch_at(&agent, Some(dir.path()), &url, "x", 1 << 20, clock);
        let FeedError::RateLimited(first) = ask().unwrap_err() else {
            panic!("expected the limit");
        };
        assert!(first.contains("about 10 minutes"), "{first}");
        let FeedError::RateLimited(second) = ask().unwrap_err() else {
            panic!("expected the limit");
        };
        assert!(second.starts_with(RATE_LIMITED_PREFIX), "{second}");
        assert_eq!(seen.lock().unwrap().len(), 1, "no second request");
    }

    #[test]
    fn other_refusals_are_not_called_the_limit_and_are_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = serve(vec![
            reply("404 Not Found", "", "{}"),
            reply("200 OK", "", "{\"tag_name\":\"v1\"}"),
        ]);
        let agent = plain_agent();
        set_clock(3_000_000);
        let ask = || fetch_at(&agent, Some(dir.path()), &url, "x", 1 << 20, clock);
        assert_eq!(ask().unwrap_err(), FeedError::Status(404));
        assert!(ask().is_ok());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }
}
