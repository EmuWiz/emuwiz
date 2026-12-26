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

pub(crate) fn load(dir: &Path, url: &str) -> Option<Entry> {
    let bytes = std::fs::read(file_for(dir, url)).ok()?;
    let entry: Entry = serde_json::from_slice(&bytes).ok()?;
    (now().saturating_sub(entry.fetched) < KEEP_SECONDS).then_some(entry)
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

/// Reads one feed through the saved copy. `agent` must be one of EmuWiz's own
/// HTTPS agents (no redirects, statuses not turned into errors).
pub(crate) fn fetch(
    agent: &ureq::Agent,
    dir: Option<&Path>,
    url: &str,
    accept: &str,
    maximum_bytes: usize,
) -> Result<Vec<u8>, FeedError> {
    let kept = dir.and_then(|dir| load(dir, url));
    if let Some(entry) = &kept
        && now().saturating_sub(entry.fetched) < FRESH_SECONDS
    {
        return Ok(entry.body.clone().into_bytes());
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
            fetched: now(),
            ..entry
        };
        store(dir, url, &refreshed);
        return Ok(refreshed.body.into_bytes());
    }
    if is_rate_limited(
        status,
        header("x-ratelimit-remaining").as_deref(),
        header("retry-after").as_deref(),
    ) {
        if let Some(entry) = kept {
            return Ok(entry.body.into_bytes());
        }
        let reset = header("x-ratelimit-reset").and_then(|v| v.trim().parse().ok());
        let retry = header("retry-after").and_then(|v| v.trim().parse().ok());
        return Err(FeedError::RateLimited(wait_sentence(reset, retry, now())));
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
    if let (Some(dir), Ok(body)) = (dir, std::str::from_utf8(&bytes))
        && serde_json::from_str::<serde_json::Value>(body).is_ok()
    {
        store(
            dir,
            url,
            &Entry {
                etag,
                fetched: now(),
                body: body.to_string(),
            },
        );
    }
    Ok(bytes)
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
        assert!(load(dir.path(), url).is_none());
        let entry = Entry {
            etag: Some("\"x\"".into()),
            fetched: now(),
            body: "{\"tag_name\":\"v1\"}".into(),
        };
        store(dir.path(), url, &entry);
        let back = load(dir.path(), url).unwrap();
        assert_eq!(back.body, entry.body);
        assert_eq!(back.etag, entry.etag);
        assert!(
            load(
                dir.path(),
                "https://api.github.com/repos/a/c/releases/latest"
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
        assert!(load(dir.path(), url).is_none());
    }
}
