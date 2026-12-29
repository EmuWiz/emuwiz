//! The provider cards' status line: the engine's one status function, with
//! what this window also knows (the key file's age and this run's test).

use crate::screenscraper_page::local_date_time_text;
use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    limiter::RequestLimiter,
    provider_status::{ProviderState, ProviderStatus, provider_status},
};
use std::path::Path;

/// Successes and refusals from before the key was last saved say nothing
/// about the key that is stored now.
fn for_this_key(
    mut status: ProviderStatus,
    refused: Option<u64>,
    saved: Option<u64>,
) -> ProviderStatus {
    let Some(saved) = saved else {
        return status;
    };
    status.last_success = status.last_success.filter(|at| *at >= saved);
    let stale = match status.state {
        ProviderState::Ready => status.last_success.is_none(),
        ProviderState::KeyRefused => refused.is_none_or(|at| at < saved),
        _ => false,
    };
    if stale {
        status.state = if status.last_success.is_some() {
            ProviderState::Ready
        } else {
            ProviderState::ConfiguredNotVerified
        };
    }
    status
}

/// `verified` is this run's last test: `None` when no test was made.
fn line(status: ProviderStatus, verified: Option<bool>) -> String {
    match (status.state, verified) {
        (ProviderState::Ready | ProviderState::ConfiguredNotVerified, Some(false)) => {
            "Needs attention".to_string()
        }
        (ProviderState::ConfiguredNotVerified, Some(true)) => {
            ProviderState::Ready.label().to_string()
        }
        _ => status.line(local_date_time_text),
    }
}

pub(super) fn status_words(
    root: Option<&Path>,
    provider: Provider,
    configured: bool,
    key_file: Option<&Path>,
    verified: Option<bool>,
) -> String {
    let Some(root) = root else {
        return ProviderState::NotConfigured.label().to_string();
    };
    let limiter = RequestLimiter::shared(root);
    let saved = key_file
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|data| data.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| age.as_secs());
    let status = for_this_key(
        provider_status(&limiter, provider, configured),
        limiter.status(provider).last_refused,
        saved,
    );
    line(status, verified)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: ProviderState, last_success: Option<u64>) -> ProviderStatus {
        ProviderStatus {
            provider: Provider::Igdb,
            state,
            last_success,
            waiting_reason: None,
            waiting_until: None,
        }
    }

    #[test]
    fn what_the_old_key_did_does_not_speak_for_a_new_one() {
        let ready = status(ProviderState::Ready, Some(10));
        assert_eq!(
            for_this_key(ready, None, Some(20)).state,
            ProviderState::ConfiguredNotVerified
        );
        assert_eq!(
            for_this_key(ready, None, Some(5)).state,
            ProviderState::Ready
        );
        let refused = status(ProviderState::KeyRefused, None);
        assert_eq!(
            for_this_key(refused, Some(10), Some(20)).state,
            ProviderState::ConfiguredNotVerified
        );
        assert_eq!(
            for_this_key(refused, Some(30), Some(20)).state,
            ProviderState::KeyRefused
        );
    }

    #[test]
    fn this_runs_test_is_believed() {
        let saved = status(ProviderState::ConfiguredNotVerified, None);
        assert_eq!(line(saved, None), "Configured — connection not verified");
        assert_eq!(line(saved, Some(true)), "Ready");
        assert_eq!(line(saved, Some(false)), "Needs attention");
        let none = status(ProviderState::NotConfigured, None);
        assert_eq!(line(none, Some(false)), "Not configured");
    }
}
