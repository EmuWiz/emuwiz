//! One status for every key-based provider (SteamGridDB, IGDB, TheGamesDB,
//! ...): what the provider row and the credential panel both show.
//!
//! It is derived, never stored: whether a key is set, and what the request
//! limiter has seen (when an answer last came back usable, when the key was
//! last refused, whether requests are being held). ScreenScraper's richer
//! page state uses the same wording and the same last-success time.

use std::path::Path;

use super::keys::{load_provider_key_files, private_key_path};
use super::limiter::{Held, RequestLimiter};
use crate::metadata_aggregation::Provider;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderState {
    NotConfigured,
    ConfiguredNotVerified,
    Ready,
    /// The provider refused the key or sign-in, and nothing has worked since.
    KeyRefused,
    /// Requests are held until a known time (a pause, a daily limit).
    Waiting,
}

impl ProviderState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotConfigured => "Not configured",
            Self::ConfiguredNotVerified => "Configured — connection not verified",
            Self::Ready => "Ready",
            Self::KeyRefused => "The provider refused the key",
            Self::Waiting => "Waiting",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderStatus {
    pub provider: Provider,
    pub state: ProviderState,
    /// When an answer last came back usable (Unix seconds).
    pub last_success: Option<u64>,
    /// Why and until when requests are held, when `state` is `Waiting`.
    pub waiting_reason: Option<&'static str>,
    pub waiting_until: Option<u64>,
}

impl ProviderStatus {
    /// The one line every place shows. `format_time` turns Unix seconds into
    /// the person's local date and time ("28 December 2026, 01:18"); no raw
    /// stamp is ever shown.
    pub fn line(&self, format_time: impl Fn(u64) -> String) -> String {
        let mut line = self.state.label().to_string();
        if let (ProviderState::Waiting, Some(reason)) = (self.state, self.waiting_reason) {
            line.push_str(&format!(" — {reason}"));
            if let Some(until) = self.waiting_until {
                line.push_str(&format!(" until {}", format_time(until)));
            }
        }
        if let Some(when) = self.last_success
            && matches!(self.state, ProviderState::Ready | ProviderState::Waiting)
        {
            line.push_str(&format!(
                " · last successful connection {}",
                format_time(when)
            ));
        }
        line
    }
}

/// Whether a key is set for `provider`: in the private folder, or named in
/// the provider settings. Only existence is checked; the key is not read.
pub fn key_is_set(engine_root: &Path, provider: Provider) -> bool {
    let is_file = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    };
    if private_key_path(provider).is_ok_and(|path| is_file(&path)) {
        return true;
    }
    let Ok(files) = load_provider_key_files(engine_root) else {
        return false;
    };
    let named = match provider {
        Provider::TheGamesDb => files.thegamesdb_key_file,
        Provider::SteamGridDb => files.steamgriddb_key_file,
        Provider::Hasheous => files.hasheous_key_file,
        Provider::Igdb => files.igdb_key_file,
        Provider::MobyGames => files.mobygames_key_file,
        _ => None,
    };
    named.is_some_and(|path| is_file(&path))
}

pub fn provider_status(
    limiter: &RequestLimiter,
    provider: Provider,
    configured: bool,
) -> ProviderStatus {
    let status = limiter.status(provider);
    let waiting = match status.held {
        Some(
            held @ (Held::Paused { .. }
            | Held::PerDay { .. }
            | Held::PerMinute { .. }
            | Held::Unsuccessful { .. }),
        ) => Some(held),
        _ => None,
    };
    let refused = match (status.last_refused, status.last_success) {
        (Some(refused), Some(success)) => refused > success,
        (Some(_), None) => true,
        _ => false,
    };
    let state = if !configured {
        ProviderState::NotConfigured
    } else if refused {
        ProviderState::KeyRefused
    } else if waiting.is_some() {
        ProviderState::Waiting
    } else if status.last_success.is_some() {
        ProviderState::Ready
    } else {
        ProviderState::ConfiguredNotVerified
    };
    ProviderStatus {
        provider,
        state,
        last_success: status.last_success,
        waiting_reason: waiting.map(Held::describe),
        waiting_until: waiting.and_then(Held::resume_at),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata_engine::http::{EngineTransport, HttpReply, HttpRequest};
    use crate::metadata_engine::limiter::{
        LimitedEngineTransport, Priority, RequestOutcome, SystemClock,
    };
    use std::sync::Arc;

    struct Answering(u16);

    impl EngineTransport for Answering {
        fn get(&self, _request: &HttpRequest<'_>) -> Result<HttpReply, String> {
            Ok(HttpReply {
                status: self.0,
                retry_after_seconds: None,
                validator: None,
                content_range_start: None,
                body: Box::new(std::io::Cursor::new(b"{}".to_vec())),
            })
        }
    }

    fn ask(limiter: &RequestLimiter, provider: Provider, status: u16) {
        let transport = LimitedEngineTransport::new(
            Answering(status),
            limiter.clone(),
            provider,
            Priority::Foreground,
        );
        let mut reply = transport
            .get(&HttpRequest::get("https://example.invalid/x"))
            .unwrap();
        let mut sink = String::new();
        std::io::Read::read_to_string(&mut reply.body, &mut sink).unwrap();
    }

    fn stamp(seconds: u64) -> String {
        format!("T{seconds}")
    }

    #[test]
    fn every_provider_reads_the_same_state_from_the_same_evidence() {
        for provider in [Provider::SteamGridDb, Provider::Igdb, Provider::TheGamesDb] {
            let limiter = RequestLimiter::with_clock(Arc::new(SystemClock), None);
            assert_eq!(
                provider_status(&limiter, provider, false).state,
                ProviderState::NotConfigured
            );
            let saved = provider_status(&limiter, provider, true);
            assert_eq!(saved.state, ProviderState::ConfiguredNotVerified);
            assert_eq!(saved.line(stamp), "Configured — connection not verified");
            // A refused key says so.
            ask(&limiter, provider, 401);
            assert_eq!(
                provider_status(&limiter, provider, true).state,
                ProviderState::KeyRefused
            );
            // A good answer afterwards: Ready, with the last success, and no
            // "not verified" beside it.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            ask(&limiter, provider, 200);
            let ready = provider_status(&limiter, provider, true);
            assert_eq!(ready.state, ProviderState::Ready);
            let line = ready.line(stamp);
            assert!(
                line.starts_with("Ready · last successful connection T"),
                "{line}"
            );
            assert!(!line.contains("not verified"));
        }
    }

    #[test]
    fn a_held_provider_says_why_and_until_when() {
        let limiter = RequestLimiter::with_clock(Arc::new(SystemClock), None);
        limiter
            .try_acquire(Provider::Igdb, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::RateLimited {
                retry_after: Some(std::time::Duration::from_secs(120)),
            });
        let status = provider_status(&limiter, Provider::Igdb, true);
        assert_eq!(status.state, ProviderState::Waiting);
        let line = status.line(stamp);
        assert!(
            line.starts_with("Waiting — the provider asked EmuWiz to wait until T"),
            "{line}"
        );
    }

    #[test]
    fn a_key_is_set_when_its_file_exists_and_never_read() {
        let engine = tempfile::tempdir().unwrap();
        assert!(!key_is_set(engine.path(), Provider::SteamGridDb));
        let file = engine.path().join("somewhere/key");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "not-a-real-key\n").unwrap();
        let mut files = load_provider_key_files(engine.path()).unwrap();
        files.steamgriddb_key_file = Some(file);
        super::super::keys::save_provider_key_files(engine.path(), &files).unwrap();
        assert!(key_is_set(engine.path(), Provider::SteamGridDb));
        assert!(!key_is_set(engine.path(), Provider::Igdb));
    }
}
