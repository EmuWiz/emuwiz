//! The status words every provider card shows, so they never contradict.

use crate::screenscraper_page::local_date_time_text;
use std::path::Path;

/// `verified` is this run's last test: `None` when no test was made.
pub(super) fn status_words(
    configured: bool,
    verified: Option<bool>,
    last_success: Option<u64>,
) -> String {
    match (configured, verified, last_success) {
        (false, ..) => "Not configured".to_string(),
        (true, Some(false), _) => "Needs attention".to_string(),
        (true, _, Some(at)) => format!(
            "Ready · last successful connection {}",
            local_date_time_text(at)
        ),
        (true, Some(true), None) => "Ready".to_string(),
        (true, None, None) => "Configured — connection not verified".to_string(),
    }
}

/// A success counts only for the key that is stored now: one from before the
/// key was last saved says nothing about it.
pub(super) fn success_for_key(last_success: Option<u64>, key_file: &Path) -> Option<u64> {
    let saved = std::fs::metadata(key_file)
        .and_then(|data| data.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    match saved {
        Some(saved) => last_success.filter(|at| *at >= saved.as_secs()),
        None => last_success,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_follow_what_is_known() {
        assert_eq!(status_words(false, Some(true), Some(1)), "Not configured");
        assert_eq!(
            status_words(true, None, None),
            "Configured — connection not verified"
        );
        assert_eq!(status_words(true, Some(true), None), "Ready");
        assert_eq!(status_words(true, Some(false), Some(1)), "Needs attention");
        assert!(status_words(true, None, Some(86_400)).starts_with("Ready · last successful"));
    }
}
