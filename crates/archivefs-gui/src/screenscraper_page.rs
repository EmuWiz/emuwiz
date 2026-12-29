//! ScreenScraper configuration, optional Secret Service storage, and connection testing.
//!
//! ScreenScraper is intentionally presented under Settings as optional
//! metadata enrichment. It writes credentials only through the system secret
//! store. It never starts a library job, changes identity, or downloads media.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use archivefs_core::identity_source::screenscraper::{
    IdentityContribution, LookupKind, LookupOutcome, ScreenScraperClient, ScreenScraperConfig,
    ScreenScraperCredentials, ScreenScraperError, ScreenScraperLookup, ScreenScraperSecret,
    now_unix,
};

use eframe::egui;

use crate::screenscraper_secret_store::{SecretStore, StoreError, StoreNotices, StoredCredentials};
use crate::ui::components as widgets;

#[cfg(test)]
const TEST_TITLE: &str = "EmuWiz";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScreenScraperUiStatus {
    NotConfigured,
    /// Credentials are saved, but no connection test has passed yet.
    ConfiguredNotVerified,
    Testing,
    Ready,
    AuthenticationError,
    QuotaExhausted,
    TemporarilyUnavailable,
    /// The service answered, but EmuWiz could not read the answer.
    UnreadableAnswer,
    Offline,
}

impl ScreenScraperUiStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NotConfigured => "Not configured",
            Self::ConfiguredNotVerified => "Configured — connection not verified",
            Self::Testing => "Testing connection…",
            Self::Ready => "Ready",
            Self::AuthenticationError => "Authentication error",
            Self::QuotaExhausted => "Quota exhausted",
            Self::TemporarilyUnavailable => "Temporarily unavailable",
            Self::UnreadableAnswer => "Answer not understood",
            Self::Offline => "Offline",
        }
    }

    fn tone(self) -> widgets::StatusTone {
        match self {
            Self::NotConfigured | Self::ConfiguredNotVerified => widgets::StatusTone::Info,
            Self::Testing => widgets::StatusTone::Active,
            Self::Ready => widgets::StatusTone::Success,
            Self::AuthenticationError | Self::QuotaExhausted | Self::UnreadableAnswer => {
                widgets::StatusTone::Warning
            }
            Self::TemporarilyUnavailable | Self::Offline => widgets::StatusTone::Blocked,
        }
    }
}

/// Secret Service credentials are loaded when available. The custom Debug
/// implementation keeps entered secrets out of diagnostics.
pub(crate) struct ScreenScraperPageState {
    pub(crate) developer_id: String,
    pub(crate) developer_password: String,
    pub(crate) user_id: String,
    pub(crate) user_password: String,
    status: ScreenScraperUiStatus,
    quota: Option<QuotaView>,
    last_success_unix_seconds: Option<u64>,
    last_error: Option<String>,
    candidate_count: Option<usize>,
    request: Option<Receiver<Result<LookupOutcome, ScreenScraperError>>>,
    stored: bool,
    invalid_stored: bool,
    store_available: bool,
    file_mode: bool,
    file_storage_acknowledged: bool,
    storage_message: Option<&'static str>,
    storage_warning: Option<&'static str>,
    unsaved_edits: bool,
    storage_request: Option<Receiver<StorageOutcome>>,
    edit_generation: u64,
}

impl std::fmt::Debug for ScreenScraperPageState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScreenScraperPageState")
            .field("developer_id", &"redacted")
            .field("developer_password", &"redacted")
            .field("user_id", &"redacted")
            .field("user_password", &"redacted")
            .field("status", &self.status)
            .field("quota", &self.quota)
            .field("last_success_unix_seconds", &self.last_success_unix_seconds)
            .field("last_error", &self.last_error)
            .field("candidate_count", &self.candidate_count)
            .field("request_pending", &self.request.is_some())
            .field("stored", &self.stored)
            .field("invalid_stored", &self.invalid_stored)
            .field("store_available", &self.store_available)
            .field("file_mode", &self.file_mode)
            .field("storage_pending", &self.storage_request.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QuotaView {
    requests_today: Option<u64>,
    max_requests_per_day: Option<u64>,
    max_requests_per_minute: Option<u64>,
    max_threads: Option<u64>,
    reset_after_seconds: Option<u64>,
}

const DOTFILES_MESSAGE: &str = "Plaintext storage refused: the credentials folder looks managed by Git, yadm, chezmoi or similar dotfiles tooling and could be committed or synced. Set EMUWIZ_SCREENSCRAPER_SECRETS_DIR to a private folder outside it, or use Secret Service. Credentials remain session-only.";

enum StorageOutcome {
    Loaded(Result<Option<StoredCredentials>, StoreError>, StoreNotices),
    Saved(Result<(), StoreError>, u64, StoreNotices),
    Forgotten(Result<(), StoreError>),
}

impl Default for ScreenScraperPageState {
    fn default() -> Self {
        #[cfg(test)]
        let store = SecretStore::new(std::path::Path::new("/no-such-secret-tool"));
        #[cfg(not(test))]
        let store = SecretStore::system();
        let mut state = Self::empty(store.available());
        state.file_mode = store.uses_restricted_file();
        if state.store_available {
            state.begin_load_with(store);
        }
        state
    }
}

impl ScreenScraperPageState {
    fn empty(store_available: bool) -> Self {
        Self {
            developer_id: String::new(),
            developer_password: String::new(),
            user_id: String::new(),
            user_password: String::new(),
            status: ScreenScraperUiStatus::NotConfigured,
            quota: None,
            last_success_unix_seconds: None,
            last_error: None,
            candidate_count: None,
            request: None,
            stored: false,
            invalid_stored: false,
            store_available,
            file_mode: false,
            file_storage_acknowledged: false,
            storage_message: None,
            storage_warning: None,
            unsaved_edits: false,
            storage_request: None,
            edit_generation: 0,
        }
    }

    #[cfg(test)]
    fn load_from_store(store: &SecretStore) -> Self {
        let mut state = Self::empty(store.available());
        state.file_mode = store.uses_restricted_file();
        state.finish_load(store.load());
        state
    }

    fn begin_load_with(&mut self, store: SecretStore) {
        if self.storage_request.is_some() {
            return;
        }
        self.store_available = store.available();
        self.file_mode = store.uses_restricted_file();
        if !self.store_available {
            self.storage_message = Some(
                "Configured credential storage is unavailable. Credentials remain in this session only.",
            );
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.storage_request = Some(receiver);
        self.storage_message = Some("Checking credential storage…");
        thread::spawn(move || {
            let loaded = store.load();
            let notices = store.notices();
            let _ = sender.send(StorageOutcome::Loaded(loaded, notices));
        });
    }

    fn finish_load(&mut self, loaded: Result<Option<StoredCredentials>, StoreError>) {
        match loaded {
            Ok(Some(record)) => {
                if self.validate_loaded(&record).is_err() {
                    self.stored = false;
                    self.invalid_stored = true;
                    self.storage_message =
                        Some("Stored credentials are invalid; replace or forget them.");
                } else {
                    self.stored = true;
                    self.invalid_stored = false;
                    self.mark_unverified();
                    if self.edit_generation == 0 && !self.has_entered_credentials() {
                        let _ = self.set_loaded(record);
                        self.storage_message =
                            Some("Credentials loaded from the selected storage.");
                    } else {
                        self.unsaved_edits = true;
                        self.storage_message = Some(
                            "Stored credentials are available. Current entries were kept; save to update them.",
                        );
                    }
                }
            }
            Ok(None) => {
                self.stored = false;
                self.invalid_stored = false;
                self.storage_message = None;
            }
            Err(StoreError::InvalidRecord) => {
                self.stored = false;
                self.invalid_stored = true;
                self.storage_message = Some(if self.file_mode {
                    "Existing screenscraper.env is invalid or not EmuWiz-owned. It was not loaded; EmuWiz will not overwrite or remove an unrelated file."
                } else {
                    "Stored credentials are invalid; replace or forget them."
                });
            }
            Err(StoreError::Dotfiles) => {
                self.storage_message = Some(DOTFILES_MESSAGE);
            }
            Err(StoreError::Insecure) => {
                self.storage_message = Some(
                    "The configured credentials file has unsafe ownership, permissions, or links. Credentials remain session-only.",
                );
            }
            Err(_) => {
                self.storage_message = Some(
                    "Credential storage could not be accessed. Credentials remain in this session only; check availability and retry.",
                );
            }
        }
    }

    fn set_notices(&mut self, notices: StoreNotices) {
        self.storage_warning = match (notices.other_backend, notices.leftover_temporary_files) {
            (false, false) => None,
            (true, false) => Some(
                "Credentials also exist, or could not be ruled out, in the other storage backend (Secret Service or the private file). Forget clears both.",
            ),
            (false, true) => Some(
                "Leftover temporary credential files from an interrupted save were found in the private folder. Forget removes them.",
            ),
            (true, true) => Some(
                "Credentials may also exist in the other storage backend, and leftover temporary credential files from an interrupted save were found. Forget clears both and removes them.",
            ),
        };
    }

    fn has_entered_credentials(&self) -> bool {
        !self.developer_id.is_empty()
            || !self.developer_password.is_empty()
            || !self.user_id.is_empty()
            || !self.user_password.is_empty()
    }

    fn validate_loaded(&self, record: &StoredCredentials) -> Result<(), ()> {
        if record.developer_id.len() > 256
            || record.user_id.len() > 256
            || record.user_id.chars().any(|ch| ch.is_control())
        {
            return Err(());
        }
        let developer_password =
            ScreenScraperSecret::parse(&record.developer_password).map_err(|_| ())?;
        let user_password = if record.user_password.is_empty() {
            None
        } else {
            Some(ScreenScraperSecret::parse(&record.user_password).map_err(|_| ())?)
        };
        ScreenScraperCredentials::new(
            &record.developer_id,
            developer_password,
            Some(&record.user_id),
            user_password,
        )
        .map_err(|_| ())?;
        Ok(())
    }

    fn set_loaded(&mut self, record: StoredCredentials) -> Result<(), ()> {
        self.validate_loaded(&record)?;
        self.developer_id = record.developer_id;
        self.developer_password = record.developer_password;
        self.user_id = record.user_id;
        self.user_password = record.user_password;
        Ok(())
    }

    fn save_credentials(&mut self) {
        self.begin_save_with(SecretStore::system());
    }

    fn begin_save_with(&mut self, store: SecretStore) {
        if self.storage_request.is_some() {
            return;
        }
        self.file_mode = store.uses_restricted_file();
        if self.file_mode && !self.file_storage_acknowledged {
            self.storage_message = Some(
                "Confirm local plaintext storage and the backup policy before saving credentials.",
            );
            return;
        }
        if self.credentials().is_none()
            || self.user_id.len() > 256
            || self.user_id.chars().any(|ch| ch.is_control())
        {
            self.storage_message =
                Some("Enter valid developer and optional user credentials before saving.");
            return;
        }
        let record = StoredCredentials {
            developer_id: self.developer_id.trim().into(),
            developer_password: self.developer_password.trim().into(),
            user_id: self.user_id.trim().into(),
            user_password: self.user_password.trim().into(),
        };
        let generation = self.edit_generation;
        let (sender, receiver) = mpsc::channel();
        self.storage_request = Some(receiver);
        self.storage_message = Some("Saving credentials…");
        thread::spawn(move || {
            let saved = store.save(&record);
            let notices = store.notices();
            let _ = sender.send(StorageOutcome::Saved(saved, generation, notices));
        });
    }

    fn finish_save(&mut self, result: Result<(), StoreError>, generation: u64) {
        match result {
            Ok(()) => {
                self.stored = true;
                self.invalid_stored = false;
                self.after_save();
                self.unsaved_edits = self.edit_generation != generation;
                self.storage_message = Some(if self.unsaved_edits {
                    "Credentials saved, but newer edits remain in this session only."
                } else {
                    "Credentials saved in the selected storage."
                });
            }
            Err(StoreError::PublishedUnverified) => {
                self.stored = true;
                self.invalid_stored = false;
                self.after_save();
                self.unsaved_edits = self.edit_generation != generation;
                self.storage_message = Some(
                    "Credentials were written to the selected storage, but durability or read-back could not be verified. They may be stored; retry Save or use Forget.",
                );
            }
            Err(StoreError::Dotfiles) => {
                self.storage_message = Some(DOTFILES_MESSAGE);
            }
            Err(StoreError::TooLarge) => {
                self.storage_message = Some(
                    "Credentials are too long for the selected storage. They remain in this session only.",
                );
            }
            Err(StoreError::InvalidRecord) => {
                self.storage_message = Some(
                    "Existing screenscraper.env is invalid or not EmuWiz-owned. Save was not verified; check the file before retrying. Current entries remain in this session.",
                );
            }
            Err(StoreError::Insecure) => {
                self.storage_message = Some(
                    "The configured credentials file is unsafe. Save could not be verified; credentials may exist in the selected storage. Fix the storage and retry or Forget.",
                );
            }
            Err(_) => {
                self.storage_message = Some(
                    "Save could not be verified; credentials may exist in the selected storage. Check storage and retry or Forget.",
                )
            }
        }
    }

    fn forget_credentials(&mut self) {
        self.begin_forget_with(SecretStore::system());
    }

    fn begin_forget_with(&mut self, store: SecretStore) {
        if self.storage_request.is_some() {
            return;
        }
        self.file_mode = store.uses_restricted_file();
        self.developer_id.clear();
        self.developer_password.clear();
        self.user_id.clear();
        self.user_password.clear();
        self.edit_generation = 0;
        self.unsaved_edits = false;
        self.status = ScreenScraperUiStatus::NotConfigured;
        self.quota = None;
        self.last_error = None;
        self.storage_message = Some("Clearing stored credentials…");
        let (sender, receiver) = mpsc::channel();
        self.storage_request = Some(receiver);
        thread::spawn(move || {
            let _ = sender.send(StorageOutcome::Forgotten(store.forget()));
        });
    }

    fn finish_forget(&mut self, result: Result<(), StoreError>) {
        let removed = result.is_ok();
        if removed {
            self.stored = false;
            self.invalid_stored = false;
            self.storage_warning = None;
        }
        self.storage_message = Some(if removed {
            "Credentials forgotten from the session and every reachable storage backend."
        } else if result == Err(StoreError::Residual) {
            "Session credentials cleared. Stored credentials or temporary credential files remain in a storage backend; check Secret Service and the private folder, then retry Forget."
        } else {
            "Session credentials cleared. Stored credentials could not be removed or verified; try again when the secret store is available."
        });
    }

    fn poll_storage(&mut self) {
        let Some(receiver) = self.storage_request.take() else {
            return;
        };
        match receiver.try_recv() {
            Ok(StorageOutcome::Loaded(result, notices)) => {
                self.set_notices(notices);
                self.finish_load(result);
            }
            Ok(StorageOutcome::Saved(result, generation, notices)) => {
                self.set_notices(notices);
                self.finish_save(result, generation);
            }
            Ok(StorageOutcome::Forgotten(result)) => self.finish_forget(result),
            Err(TryRecvError::Empty) => self.storage_request = Some(receiver),
            Err(TryRecvError::Disconnected) => {
                self.storage_message = Some(
                    "The secret-store operation ended unexpectedly. Stored credentials could not be verified.",
                )
            }
        }
    }

    fn refresh_storage(&mut self) {
        self.begin_load_with(SecretStore::system());
    }

    pub(crate) fn status(&self) -> ScreenScraperUiStatus {
        self.status
    }

    #[cfg(test)]
    pub(crate) fn last_success_unix_seconds(&self) -> Option<u64> {
        self.last_success_unix_seconds
    }

    /// The one status line every place shows (the provider row, the
    /// credential panel, the provider card): the status, and when the last
    /// request succeeded as a local date and time, never a raw stamp.
    pub(crate) fn status_text(&self) -> String {
        match self.last_success_text() {
            Some(when) if self.status == ScreenScraperUiStatus::Ready => {
                format!(
                    "{} · last successful connection {when}",
                    self.status.label()
                )
            }
            _ => self.status.label().to_string(),
        }
    }

    /// "28 December 2026, 01:18" in the computer's time zone.
    pub(crate) fn last_success_text(&self) -> Option<String> {
        self.last_success_unix_seconds.map(local_date_time_text)
    }

    pub(crate) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub(crate) fn is_configured(&self) -> bool {
        self.credentials().is_some()
    }

    pub(crate) fn credentials(&self) -> Option<ScreenScraperCredentials> {
        let developer_id = self.developer_id.trim();
        let developer_password = ScreenScraperSecret::parse(&self.developer_password).ok()?;
        let user_id = (!self.user_id.trim().is_empty()).then(|| self.user_id.trim());
        let user_password = if self.user_password.trim().is_empty() {
            None
        } else {
            Some(ScreenScraperSecret::parse(&self.user_password).ok()?)
        };
        ScreenScraperCredentials::new(developer_id, developer_password, user_id, user_password).ok()
    }

    pub(crate) fn poll(&mut self) {
        // A search or quota fetch that succeeded elsewhere counts too. Not in
        // unit tests: they must not touch the real settings folder.
        #[cfg(not(test))]
        self.adopt_success(
            archivefs_core::metadata_engine::limiter::RequestLimiter::shared_default()
                .last_success_cached(archivefs_core::metadata_aggregation::Provider::ScreenScraper),
        );
        self.poll_storage();
        let Some(request) = self.request.take() else {
            return;
        };
        match request.try_recv() {
            Ok(result) => self.finish_request(result),
            Err(TryRecvError::Empty) => self.request = Some(request),
            Err(TryRecvError::Disconnected) => {
                self.status = ScreenScraperUiStatus::TemporarilyUnavailable;
                self.last_error = Some("The connection test ended unexpectedly.".into());
            }
        }
    }

    /// An ordinary request (a search, a quota fetch) succeeded somewhere
    /// else in the app: that proves the connection as much as the test
    /// button does, so every place reads the same state.
    pub(crate) fn adopt_success(&mut self, unix_seconds: Option<u64>) {
        let Some(when) = unix_seconds else {
            return;
        };
        if matches!(
            self.status,
            ScreenScraperUiStatus::ConfiguredNotVerified | ScreenScraperUiStatus::NotConfigured
        ) && self
            .last_success_unix_seconds
            .is_none_or(|known| known < when)
        {
            self.status = ScreenScraperUiStatus::Ready;
            self.last_success_unix_seconds = Some(when);
            self.last_error = None;
        }
    }

    /// New or changed credentials were saved: an older passed test says
    /// nothing about them.
    fn after_save(&mut self) {
        if self.status != ScreenScraperUiStatus::Testing {
            self.status = ScreenScraperUiStatus::ConfiguredNotVerified;
        }
    }

    /// Saved credentials with no passed test in this session: said so, not
    /// "Not configured". A passed test or a shown problem is left alone.
    fn mark_unverified(&mut self) {
        if self.status == ScreenScraperUiStatus::NotConfigured {
            self.status = ScreenScraperUiStatus::ConfiguredNotVerified;
        }
    }

    fn finish_request(&mut self, result: Result<LookupOutcome, ScreenScraperError>) {
        match result {
            Ok(LookupOutcome::Candidates { candidates, quota }) => {
                self.status = ScreenScraperUiStatus::Ready;
                self.candidate_count = Some(candidates.len());
                self.quota = quota.map(QuotaView::from);
                self.last_success_unix_seconds = Some(now_unix());
                self.last_error = None;
            }
            Ok(LookupOutcome::NoResult { quota }) => {
                self.status = ScreenScraperUiStatus::Ready;
                self.candidate_count = Some(0);
                self.quota = quota.map(QuotaView::from);
                self.last_success_unix_seconds = Some(now_unix());
                self.last_error = None;
            }
            Err(error) => {
                self.status = status_for_error(&error);
                if self.stored {
                    self.mark_unverified();
                }
                self.last_error = Some(public_error(&error));
            }
        }
    }

    fn begin_test_connection(&mut self) {
        self.poll();
        let developer_id = self.developer_id.trim().to_string();
        let developer_password = match ScreenScraperSecret::parse(&self.developer_password) {
            Ok(secret) => secret,
            Err(_) => {
                self.status = ScreenScraperUiStatus::NotConfigured;
                self.last_error = Some("Enter the developer credentials before testing.".into());
                return;
            }
        };
        let user_id = (!self.user_id.trim().is_empty()).then(|| self.user_id.trim().to_string());
        let user_password = if self.user_password.trim().is_empty() {
            None
        } else {
            match ScreenScraperSecret::parse(&self.user_password) {
                Ok(secret) => Some(secret),
                Err(_) => {
                    self.status = ScreenScraperUiStatus::NotConfigured;
                    self.last_error = Some("The optional user password is invalid.".into());
                    return;
                }
            }
        };
        let credentials = match ScreenScraperCredentials::new(
            &developer_id,
            developer_password,
            user_id.as_deref(),
            user_password,
        ) {
            Ok(credentials) => credentials,
            Err(_) => {
                self.status = ScreenScraperUiStatus::NotConfigured;
                self.last_error =
                    Some("Enter valid ScreenScraper credentials before testing.".into());
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        self.status = ScreenScraperUiStatus::Testing;
        self.last_error = None;
        self.candidate_count = None;
        self.request = Some(receiver);
        thread::spawn(move || {
            let config = ScreenScraperConfig {
                enabled: true,
                ..ScreenScraperConfig::default()
            };
            let client = ScreenScraperClient::new(
                config,
                Some(credentials),
                archivefs_core::metadata_engine::limiter::limited_screenscraper_transport(
                    archivefs_core::metadata_engine::limiter::Priority::Foreground,
                ),
            );
            // The account-information call: about 1 KB, the same allowance
            // figures, and no title search that can run for minutes.
            let result = client.lookup(LookupKind::AccountInfo, &ScreenScraperLookup::default());
            archivefs_core::metadata_engine::limiter::note_screenscraper_answer(&result);
            let _ = sender.send(result);
        });
    }
}

impl From<archivefs_core::identity_source::screenscraper::QuotaSnapshot> for QuotaView {
    fn from(quota: archivefs_core::identity_source::screenscraper::QuotaSnapshot) -> Self {
        Self {
            requests_today: quota.requests_today,
            max_requests_per_day: quota.max_requests_per_day,
            max_requests_per_minute: quota.max_requests_per_minute,
            max_threads: quota.max_threads,
            reset_after_seconds: None,
        }
    }
}

fn status_for_error(error: &ScreenScraperError) -> ScreenScraperUiStatus {
    match error {
        ScreenScraperError::Authentication { .. } => ScreenScraperUiStatus::AuthenticationError,
        ScreenScraperError::QuotaExhausted { .. } => ScreenScraperUiStatus::QuotaExhausted,
        ScreenScraperError::Network { .. } => ScreenScraperUiStatus::Offline,
        ScreenScraperError::Temporary { .. } => ScreenScraperUiStatus::TemporarilyUnavailable,
        ScreenScraperError::MalformedResponse { .. }
        | ScreenScraperError::ResponseTooLarge { .. } => ScreenScraperUiStatus::UnreadableAnswer,
        ScreenScraperError::Disabled
        | ScreenScraperError::MissingCredentials
        | ScreenScraperError::InvalidRequest { .. }
        | ScreenScraperError::NoResult => ScreenScraperUiStatus::NotConfigured,
    }
}

/// Four different texts for four different causes: the sign-in was refused,
/// the allowance is used up, the service is closed or unreachable, or the
/// service answered and EmuWiz could not read the answer.
fn public_error(error: &ScreenScraperError) -> String {
    match error {
        ScreenScraperError::Authentication { .. } => {
            "ScreenScraper refused the sign-in. Check the developer and user details.".into()
        }
        ScreenScraperError::QuotaExhausted {
            status,
            retry_after,
        } => {
            let what = match status {
                429 => "too many requests are running at once for this account",
                430 => "today's request allowance is used up",
                431 => "today's allowance of searches without a match is used up",
                _ => "the request allowance is used up",
            };
            match retry_after {
                Some(wait) => format!(
                    "ScreenScraper allowance: {what}. Try again in {} seconds.",
                    wait.as_secs()
                ),
                None => format!("ScreenScraper allowance: {what}. Try again later."),
            }
        }
        ScreenScraperError::Temporary {
            status: Some(423), ..
        } => "ScreenScraper is closed for now. EmuWiz remains usable offline.".into(),
        ScreenScraperError::Temporary { .. } | ScreenScraperError::Network { .. } => {
            "ScreenScraper is closed or could not be reached. EmuWiz remains usable offline.".into()
        }
        ScreenScraperError::MalformedResponse { .. }
        | ScreenScraperError::ResponseTooLarge { .. } => {
            "EmuWiz could not read ScreenScraper's answer. Nothing was changed.".into()
        }
        ScreenScraperError::InvalidRequest { .. } => "ScreenScraper refused this request.".into(),
        ScreenScraperError::Disabled
        | ScreenScraperError::MissingCredentials
        | ScreenScraperError::NoResult => {
            "ScreenScraper is not configured for a connection test.".into()
        }
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `28 December 2026, 01:18` for a Unix time seen from `offset`.
pub(crate) fn human_date_time(unix_seconds: u64, offset: time::UtcOffset) -> String {
    let Some(utc) = i64::try_from(unix_seconds)
        .ok()
        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
    else {
        return "an unknown time".to_string();
    };
    let local = utc.to_offset(offset);
    format!(
        "{} {} {}, {:02}:{:02}",
        local.day(),
        MONTHS[usize::from(u8::from(local.month())) - 1],
        local.year(),
        local.hour(),
        local.minute()
    )
}

/// The same in the computer's time zone; when that cannot be read safely the
/// time is given in UTC and says so.
pub(crate) fn local_date_time_text(unix_seconds: u64) -> String {
    let probe = i64::try_from(unix_seconds)
        .ok()
        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok());
    match probe.and_then(|moment| time::UtcOffset::local_offset_at(moment).ok()) {
        Some(offset) => human_date_time(unix_seconds, offset),
        None => format!(
            "{} UTC",
            human_date_time(unix_seconds, time::UtcOffset::UTC)
        ),
    }
}

pub(crate) fn show_screen_scraper_settings(
    ui: &mut egui::Ui,
    state: &mut ScreenScraperPageState,
    busy: bool,
) {
    state.poll();
    widgets::section_header(
        ui,
        "5. Optional metadata provider",
        Some("Add descriptive metadata without changing EmuWiz's authoritative identity."),
    );
    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading("ScreenScraper");
            widgets::status_badge(ui, state.status_text(), state.status.tone());
        });
        ui.label(
            "Optional online metadata enrichment for titles, descriptions, release information, and media references. EmuWiz identity remains independent.",
        );
        ui.add_space(6.0);
        ui.label(egui::RichText::new("Identity").strong());
        ui.label("EmuWiz's local and project evidence remains authoritative. ScreenScraper can only add metadata candidates.");
        ui.label(egui::RichText::new("Metadata it may add").strong());
        ui.label("Title, alternate title, description, release date, developer, publisher, genre, players, region/language, provider IDs, and media references where available.");
        ui.label("A metadata match is never shown as Verified or Exact.");
        ui.label(
            "Media references are kept as links only; EmuWiz does not automatically cache artwork.",
        );

        ui.add_space(6.0);
        ui.label(egui::RichText::new("Credentials").strong());
        ui.label("ScreenScraper asks every program that uses it to identify itself with a developer ID and password. Enter the ones you were given, then press Test connection. Your own ScreenScraper user ID and password are optional and give you higher daily limits.");
        if ui
            .link("Open screenscraper.fr (free account and developer details)")
            .clicked()
        {
            ui.ctx()
                .open_url(egui::OpenUrl::new_tab("https://screenscraper.fr/"));
        }
        if state.file_mode {
            ui.label("EmuWiz-managed private secrets/screenscraper.env under the EmuWiz config folder: Save creates an owner-only secrets directory (0700) and file (0600); the parent config folder keeps its permissions. Contents are plaintext to this account and root. Protect or exclude backups; Forget cannot erase old SSD blocks or backup copies.");
            ui.checkbox(
                &mut state.file_storage_acknowledged,
                "I accept local plaintext storage and have approved how backups handle this file.",
            );
        }
        if state.storage_request.is_some() {
            ui.label(
                "Credential storage is working in the background. You can continue using EmuWiz.",
            );
        } else if state.invalid_stored {
            if state.file_mode {
                ui.label(
                    "Existing screenscraper.env is invalid or not EmuWiz-owned; it was not loaded.",
                );
            } else {
                ui.label("Stored credentials are invalid. Replace or forget them.");
            }
        } else if state.stored {
            if state.unsaved_edits {
                ui.label(
                    "Saved credentials are available after restart. Current edits are not saved.",
                );
            } else {
                ui.label("Saved in the selected storage; available after restart.");
            }
        } else if state.store_available {
            ui.label("Session-only until saved in the selected storage.");
        } else {
            ui.label("Credential storage is unavailable. Credentials are held only while this window is open and are not saved to disk.");
        }
        let mut edited = false;
        ui.horizontal(|ui| {
            ui.label("Developer ID");
            edited |= ui
                .add(egui::TextEdit::singleline(&mut state.developer_id).desired_width(220.0))
                .changed();
        });
        ui.horizontal(|ui| {
            ui.label("Developer password");
            {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut state.developer_password)
                        .password(true)
                        .desired_width(220.0),
                );
                crate::gui_v2::mark_secret(&response);
                edited |= response.changed();
            }
        });
        ui.horizontal(|ui| {
            ui.label("User ID (optional)");
            edited |= ui
                .add(egui::TextEdit::singleline(&mut state.user_id).desired_width(220.0))
                .changed();
        });
        ui.horizontal(|ui| {
            ui.label("User password (optional)");
            {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut state.user_password)
                        .password(true)
                        .desired_width(220.0),
                );
                crate::gui_v2::mark_secret(&response);
                edited |= response.changed();
            }
        });
        if edited {
            state.unsaved_edits = true;
            state.edit_generation = state.edit_generation.wrapping_add(1);
            if state.storage_request.is_none() {
                state.storage_message = None;
            }
        }
        ui.horizontal(|ui| {
            if widgets::action_button(
                ui,
                if state.stored {
                    "Update saved credentials"
                } else {
                    "Save credentials"
                },
                widgets::ActionStyle::Secondary,
                !busy
                    && state.store_available
                    && state.storage_request.is_none()
                    && (!state.file_mode || state.file_storage_acknowledged),
            )
            .clicked()
            {
                state.save_credentials();
            }
            if widgets::action_button(
                ui,
                "Forget credentials",
                widgets::ActionStyle::Secondary,
                !busy
                    && state.request.is_none()
                    && state.storage_request.is_none()
                    && (state.store_available
                        || state.stored
                        || state.invalid_stored
                        || state.is_configured()),
            )
            .clicked()
            {
                state.forget_credentials();
            }
            if widgets::action_button(
                ui,
                "Retry secure storage",
                widgets::ActionStyle::Secondary,
                !busy && state.storage_request.is_none(),
            )
            .clicked()
            {
                state.refresh_storage();
            }
        });
        if let Some(message) = state.storage_message {
            ui.label(message);
        }
        if let Some(warning) = state.storage_warning {
            ui.label(egui::RichText::new(warning).strong());
        }
        if widgets::action_button(
            ui,
            "Test connection",
            widgets::ActionStyle::Primary,
            !busy && state.request.is_none(),
        )
        .clicked()
        {
            state.begin_test_connection();
        }
        if let Some(error) = &state.last_error {
            widgets::banner(ui, "Provider status", error, widgets::StatusTone::Warning);
        }
        if let Some(quota) = &state.quota {
            ui.label(egui::RichText::new("Quota").strong());
            let today = quota
                .requests_today
                .map_or_else(|| "unknown".into(), |value| value.to_string());
            let daily = quota
                .max_requests_per_day
                .map_or_else(|| "unknown".into(), |value| value.to_string());
            let minute = quota
                .max_requests_per_minute
                .map_or_else(|| "unknown".into(), |value| value.to_string());
            ui.label(format!(
                "Requests today: {today} / {daily}; per-minute limit: {minute}"
            ));
            if let Some(threads) = quota.max_threads {
                ui.label(format!("Requests at the same time: up to {threads}"));
            }
            if let Some(reset) = quota.reset_after_seconds {
                ui.label(format!("Quota reset information: {reset} seconds"));
            }
        }
        if let Some(when) = state.last_success_text() {
            ui.label(format!("Last successful connection: {when}"));
        }
        widgets::technical_details(ui, "screenscraper_settings_advanced", |ui| {
            ui.label("Provider endpoint: https://api.screenscraper.fr/api2");
            ui.label(
                "Connection test: one small account-information request; no library scan or identity update",
            );
            ui.label(format!(
                "Identity contribution: {:?}",
                IdentityContribution::None
            ));
            if let Some(count) = state.candidate_count {
                ui.label(format!("Metadata candidates returned: {count}"));
            }
            ui.label(
                "Media URLs are references only. EmuWiz does not cache or redistribute artwork.",
            );
            ui.label(
                "Artwork rights may vary by source; automatic artwork downloads are not enabled.",
            );
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::identity_source::screenscraper::{
        ProviderResponse, ScreenScraperTransport,
    };
    use std::time::Duration;

    // Keep endpoint validation in the public client; only this test transport
    // maps its already validated request to a disposable localhost server.
    struct LocalhostTransport {
        url: String,
        calls: std::sync::atomic::AtomicUsize,
        inner: archivefs_core::identity_source::screenscraper::UreqTransport,
    }

    impl ScreenScraperTransport for &LocalhostTransport {
        fn get(
            &self,
            url: &str,
            max_bytes: usize,
            timeout: Duration,
        ) -> Result<ProviderResponse, ScreenScraperError> {
            assert!(url.starts_with("https://api.screenscraper.fr/"));
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let response = self.inner.get(&self.url, max_bytes, timeout)?;
            assert!(!format!("{:?}", Some(&response)).contains("wire-secret"));
            Ok(response)
        }
    }

    fn localhost_response(
        status: u16,
        media: Option<&str>,
        body: &str,
    ) -> (LocalhostTransport, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/synthetic", listener.local_addr().unwrap());
        let media = media.map(str::to_owned);
        let body = body.to_owned();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let count = stream.read(&mut chunk).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&chunk[..count]);
                assert!(request.len() < 8192);
            }
            write!(stream, "HTTP/1.1 {status} Synthetic\r\nContent-Length: {}\r\nConnection: close\r\nLocation: https://invalid.example/?DeVpAsSwOrD=wire-secret\r\n", body.len()).unwrap();
            if let Some(media) = media {
                write!(stream, "Content-Type: {media}\r\n").unwrap();
            }
            write!(stream, "\r\n{body}").unwrap();
        });
        (
            LocalhostTransport {
                url,
                calls: std::sync::atomic::AtomicUsize::new(0),
                inner: archivefs_core::identity_source::screenscraper::UreqTransport::default(),
            },
            server,
        )
    }

    #[test]
    fn localhost_connection_test_refuses_challenges_without_false_ready_or_cache_changes() {
        let oversized = "x".repeat(1100);
        let challenge = "<html>Access denied: verify you are human wire-secret</html>";
        let cache = tempfile::tempdir().unwrap();
        let metadata = cache.path().join("last-known-good.json");
        let provenance = cache.path().join("provenance.json");
        let cached_bytes = br#"{"jeu":{"id":42,"nom":"Existing"}}"#;
        let provenance_bytes = br#"{"provider":"ScreenScraper","provider_record_id":"42"}"#;
        std::fs::write(&metadata, cached_bytes).unwrap();
        std::fs::write(&provenance, provenance_bytes).unwrap();
        for (status, media, body, expected) in [
            (
                404,
                Some("text/html"),
                challenge,
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
            (
                404,
                None,
                challenge,
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
            (
                404,
                Some("application/xhtml+xml"),
                challenge,
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
            (
                404,
                Some("application/json"),
                challenge,
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
            (
                404,
                Some(oversized.as_str()),
                challenge,
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
            (404, None, "", ScreenScraperUiStatus::UnreadableAnswer),
            (
                404,
                Some("application/json"),
                "",
                ScreenScraperUiStatus::Ready,
            ),
            (
                404,
                Some("text/plain; charset=utf-8"),
                "",
                ScreenScraperUiStatus::Ready,
            ),
            (
                404,
                Some("application/octet-stream"),
                "",
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
            (
                404,
                Some("application/json"),
                r#"{"jeux":[]}"#,
                ScreenScraperUiStatus::Ready,
            ),
            (
                200,
                Some("application/json"),
                r#"{"jeu":{"id":42,"nom":"Game"}}"#,
                ScreenScraperUiStatus::Ready,
            ),
            (
                401,
                Some("text/html"),
                challenge,
                ScreenScraperUiStatus::AuthenticationError,
            ),
            (
                403,
                Some("text/html"),
                challenge,
                // A 403 is the service refusing the sign-in. Never Ready.
                ScreenScraperUiStatus::AuthenticationError,
            ),
            (
                503,
                Some("text/html"),
                challenge,
                ScreenScraperUiStatus::UnreadableAnswer,
            ),
        ] {
            let (transport, server) = localhost_response(status, media, body);
            let client = ScreenScraperClient::new(
                ScreenScraperConfig {
                    enabled: true,
                    max_retries: 2,
                    ..Default::default()
                },
                Some(
                    ScreenScraperCredentials::new(
                        "synthetic-id",
                        ScreenScraperSecret::parse("synthetic-password").unwrap(),
                        None,
                        None,
                    )
                    .unwrap(),
                ),
                &transport,
            );
            let outcome = client.lookup(
                LookupKind::Search,
                &ScreenScraperLookup {
                    title: Some(TEST_TITLE.into()),
                    ..Default::default()
                },
            );
            server.join().unwrap();
            assert_eq!(transport.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            let mut state = ScreenScraperPageState {
                status: ScreenScraperUiStatus::Testing,
                last_success_unix_seconds: Some(123),
                last_error: Some("previous error".into()),
                ..Default::default()
            };
            if expected != ScreenScraperUiStatus::Ready {
                assert!(!outcome.as_ref().unwrap_err().is_retryable());
            }
            state.finish_request(outcome);
            assert_eq!(state.status, expected, "{status} {media:?}");
            if expected == ScreenScraperUiStatus::Ready {
                assert!(state.last_error.is_none());
                assert_eq!(
                    state.candidate_count,
                    Some(if status == 404 { 0 } else { 1 })
                );
            } else {
                assert_ne!(state.status, ScreenScraperUiStatus::Ready);
                assert_eq!(state.last_success_unix_seconds, Some(123));
                let error = state.last_error.clone().unwrap();
                assert!(!error.contains("wire-secret"));
                assert!(rendered_text_contains(&render(&mut state), &error));
            }
            assert!(!format!("{state:?}").contains("wire-secret"));
            assert_eq!(std::fs::read(&metadata).unwrap(), cached_bytes);
            assert_eq!(std::fs::read(&provenance).unwrap(), provenance_bytes);
        }
    }

    #[test]
    fn localhost_404_error_contract_never_sets_setup_ready() {
        let cache = tempfile::tempdir().unwrap();
        let metadata = cache.path().join("last-known-good.json");
        let bytes = br#"{"jeu":{"id":42,"nom":"Existing"}}"#;
        std::fs::write(&metadata, bytes).unwrap();
        let mut failures = Vec::new();
        for (label, media, body) in [
            (
                "authentication JSON",
                "application/json",
                r#"{"error":"authentication required wire-secret"}"#,
            ),
            (
                "temporary JSON",
                "application/json",
                r#"{"error":"temporary outage wire-secret"}"#,
            ),
            (
                "plain-text failure",
                "text/plain",
                "temporary outage wire-secret",
            ),
            ("ambiguous JSON", "application/json", "{}"),
            (
                "embedded error JSON",
                "application/json",
                r#"{"jeux":[],"ssuser":{"error":"wire-secret"}}"#,
            ),
            (
                "conflicting JSON",
                "application/json",
                r#"{"jeux":[],"error":"wire-secret"}"#,
            ),
        ] {
            let (transport, server) = localhost_response(404, Some(media), body);
            let client = ScreenScraperClient::new(
                ScreenScraperConfig {
                    enabled: true,
                    max_retries: 2,
                    ..Default::default()
                },
                Some(
                    ScreenScraperCredentials::new(
                        "synthetic-id",
                        ScreenScraperSecret::parse("synthetic-password").unwrap(),
                        None,
                        None,
                    )
                    .unwrap(),
                ),
                &transport,
            );
            let outcome = client.lookup(
                LookupKind::Search,
                &ScreenScraperLookup {
                    title: Some(TEST_TITLE.into()),
                    ..Default::default()
                },
            );
            server.join().unwrap();
            assert_eq!(transport.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            let mut state = ScreenScraperPageState {
                status: ScreenScraperUiStatus::Testing,
                last_success_unix_seconds: Some(123),
                ..Default::default()
            };
            state.finish_request(outcome);
            assert!(!format!("{state:?}").contains("wire-secret"));
            assert_eq!(std::fs::read(&metadata).unwrap(), bytes);
            if state.status == ScreenScraperUiStatus::Ready {
                failures.push(label);
                continue;
            }
            assert_eq!(state.status, ScreenScraperUiStatus::UnreadableAnswer);
            assert_eq!(state.last_success_unix_seconds, Some(123));
            let error = state.last_error.clone().unwrap();
            assert!(error.contains("could not read ScreenScraper's answer"));
            assert!(!error.contains("temporary or invalid"));
            assert!(!error.contains("wire-secret"));
            assert!(rendered_text_contains(&render(&mut state), &error));
        }
        assert!(
            failures.is_empty(),
            "404 failures incorrectly set Setup Ready: {failures:?}"
        );
    }

    fn rendered_text_contains(output: &egui::FullOutput, needle: &str) -> bool {
        fn shape_contains(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text_shape) => text_shape.galley.text().contains(needle),
                egui::Shape::Vec(nested) => {
                    nested.iter().any(|shape| shape_contains(shape, needle))
                }
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|clipped| shape_contains(&clipped.shape, needle))
    }

    fn render(state: &mut ScreenScraperPageState) -> egui::FullOutput {
        let context = egui::Context::default();
        context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                show_screen_scraper_settings(ui, state, false);
            });
        })
    }

    fn settle_storage(state: &mut ScreenScraperPageState) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state.storage_request.is_some() && std::time::Instant::now() < deadline {
            state.poll_storage();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            state.storage_request.is_none(),
            "secret-store worker did not finish"
        );
    }

    #[test]
    fn card_is_optional_metadata_and_not_identity() {
        let mut state = ScreenScraperPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "ScreenScraper"));
        assert!(rendered_text_contains(
            &output,
            "Credential storage is unavailable"
        ));
        assert!(rendered_text_contains(&output, "Optional metadata"));
        assert!(rendered_text_contains(&output, "Not configured"));
        assert!(rendered_text_contains(
            &output,
            "identity remains independent"
        ));
        assert!(!rendered_text_contains(&output, "Verified game"));
        assert!(!rendered_text_contains(&output, "Exact match"));
    }

    #[test]
    fn credentials_are_obscured_and_advanced_details_are_collapsed() {
        let mut state = ScreenScraperPageState {
            developer_password: "secret-value".into(),
            user_password: "user-secret".into(),
            ..ScreenScraperPageState::default()
        };
        let output = render(&mut state);
        assert!(!rendered_text_contains(&output, "secret-value"));
        assert!(!rendered_text_contains(&output, "user-secret"));
        assert!(rendered_text_contains(&output, "Technical details"));
        assert!(!rendered_text_contains(
            &output,
            "api.screenscraper.fr/api2"
        ));
        assert!(rendered_text_contains(
            &output,
            "does not automatically cache artwork"
        ));
    }

    #[test]
    fn status_labels_are_plain_language() {
        assert_eq!(
            ScreenScraperUiStatus::AuthenticationError.label(),
            "Authentication error"
        );
        assert_eq!(
            ScreenScraperUiStatus::QuotaExhausted.label(),
            "Quota exhausted"
        );
        assert_eq!(ScreenScraperUiStatus::Offline.label(), "Offline");
    }

    #[test]
    fn provider_states_and_quota_are_rendered_without_backend_names() {
        for (status, label) in [
            (ScreenScraperUiStatus::Ready, "Ready"),
            (
                ScreenScraperUiStatus::AuthenticationError,
                "Authentication error",
            ),
            (ScreenScraperUiStatus::QuotaExhausted, "Quota exhausted"),
            (ScreenScraperUiStatus::Offline, "Offline"),
        ] {
            let mut state = ScreenScraperPageState {
                status,
                quota: Some(QuotaView {
                    requests_today: Some(3),
                    max_requests_per_day: Some(50),
                    max_requests_per_minute: Some(5),
                    max_threads: Some(2),
                    reset_after_seconds: Some(60),
                }),
                ..ScreenScraperPageState::default()
            };
            let output = render(&mut state);
            assert!(rendered_text_contains(&output, label));
            assert!(rendered_text_contains(&output, "Requests today: 3 / 50"));
            assert!(rendered_text_contains(&output, "up to 2"));
            assert!(!rendered_text_contains(&output, "QuotaExhausted"));
        }
    }

    #[test]
    fn each_cause_has_its_own_text_and_a_reading_fault_is_never_called_temporary() {
        use std::time::Duration;
        let texts = [
            public_error(&ScreenScraperError::Authentication { status: 401 }),
            public_error(&ScreenScraperError::Authentication { status: 403 }),
            public_error(&ScreenScraperError::QuotaExhausted {
                status: 429,
                retry_after: None,
            }),
            public_error(&ScreenScraperError::QuotaExhausted {
                status: 430,
                retry_after: Some(Duration::from_secs(60)),
            }),
            public_error(&ScreenScraperError::QuotaExhausted {
                status: 431,
                retry_after: None,
            }),
            public_error(&ScreenScraperError::Temporary {
                status: Some(423),
                retry_after: None,
            }),
            public_error(&ScreenScraperError::Temporary {
                status: Some(503),
                retry_after: None,
            }),
            public_error(&ScreenScraperError::MalformedResponse { detail: "x".into() }),
        ];
        let mut sorted = texts.to_vec();
        sorted.sort();
        sorted.dedup();
        // 401 and 403 share the sign-in text; 423 and 5xx differ; the rest are single.
        assert_eq!(sorted.len(), texts.len() - 1);
        assert!(texts[0].contains("refused the sign-in"));
        assert!(texts[2].contains("at once"));
        assert!(texts[3].contains("today's request allowance"));
        assert!(texts[4].contains("without a match"));
        assert!(texts[5].contains("closed for now"));
        assert!(texts[6].contains("closed or could not be reached"));
        assert!(texts[7].contains("could not read ScreenScraper's answer"));
        assert!(
            texts
                .iter()
                .all(|text| !text.contains("temporary or invalid"))
        );
        assert_eq!(
            status_for_error(&ScreenScraperError::MalformedResponse { detail: "x".into() }),
            ScreenScraperUiStatus::UnreadableAnswer
        );
    }

    #[test]
    fn the_last_success_is_a_readable_local_date_and_time_never_a_raw_stamp() {
        let stamp = 1_798_420_680; // 28 December 2026, 01:18 UTC
        assert_eq!(
            human_date_time(stamp, time::UtcOffset::UTC),
            "28 December 2026, 01:18"
        );
        let plus_two = time::UtcOffset::from_hms(2, 0, 0).unwrap();
        assert_eq!(human_date_time(stamp, plus_two), "28 December 2026, 03:18");
        let minus_five = time::UtcOffset::from_hms(-5, 0, 0).unwrap();
        assert_eq!(
            human_date_time(stamp, minus_five),
            "27 December 2026, 20:18"
        );
        assert!(!local_date_time_text(stamp).contains("1798420680"));
    }

    #[test]
    fn every_place_reads_one_status_and_a_passed_test_never_sits_beside_not_verified() {
        let mut state = ScreenScraperPageState {
            status: ScreenScraperUiStatus::Testing,
            ..Default::default()
        };
        state.finish_request(Ok(LookupOutcome::NoResult { quota: None }));
        assert_eq!(state.status(), ScreenScraperUiStatus::Ready);
        // The credential panel's badge, the provider card's status line and
        // the provider row all use this one text.
        let text = state.status_text();
        assert!(text.starts_with("Ready"), "{text}");
        assert!(text.contains("last successful connection"), "{text}");
        assert!(!text.contains("not verified"), "{text}");
        assert!(
            !text
                .chars()
                .filter(char::is_ascii_digit)
                .collect::<String>()
                .contains(&state.last_success_unix_seconds().unwrap().to_string()),
            "a raw stamp is never shown: {text}"
        );
        // Saving new credentials makes an earlier pass say nothing about
        // them, in every place at once.
        state.after_save();
        assert_eq!(state.status(), ScreenScraperUiStatus::ConfiguredNotVerified);
        assert_eq!(state.status_text(), "Configured — connection not verified");
    }

    #[test]
    fn saved_credentials_read_configured_not_verified_and_nothing_saved_reads_not_configured() {
        let mut empty = ScreenScraperPageState::default();
        empty.finish_load(Ok(None));
        assert_eq!(empty.status(), ScreenScraperUiStatus::NotConfigured);
        let mut saved = ScreenScraperPageState {
            stored: true,
            ..ScreenScraperPageState::default()
        };
        saved.finish_request(Err(ScreenScraperError::InvalidRequest {
            detail: "x".into(),
        }));
        assert_eq!(saved.status(), ScreenScraperUiStatus::ConfiguredNotVerified);
        assert_eq!(
            ScreenScraperUiStatus::ConfiguredNotVerified.label(),
            "Configured — connection not verified"
        );
        saved.after_save();
        assert_eq!(saved.status(), ScreenScraperUiStatus::ConfiguredNotVerified);
    }

    #[test]
    fn a_successful_request_after_credentials_were_loaded_or_saved_leaves_no_not_verified_text() {
        // The order the owner met on the installed build: credentials come
        // back from storage (or are saved), then an ordinary request succeeds.
        // The storage notices used to say "Connection not yet verified" and
        // were never cleared, so "Ready" sat beside them.
        let stored = || StoredCredentials {
            developer_id: "synthetic-id".into(),
            developer_password: "synthetic-password".into(),
            user_id: String::new(),
            user_password: String::new(),
        };
        let mut loaded = ScreenScraperPageState::default();
        loaded.finish_load(Ok(Some(stored())));
        assert_eq!(
            loaded.status(),
            ScreenScraperUiStatus::ConfiguredNotVerified
        );
        let mut saved = ScreenScraperPageState::default();
        saved.finish_save(Ok(()), 0);
        for mut state in [loaded, saved] {
            state.finish_request(Ok(LookupOutcome::NoResult { quota: None }));
            assert_eq!(state.status(), ScreenScraperUiStatus::Ready);
            let output = render(&mut state);
            assert!(rendered_text_contains(&output, "Ready"));
            for wording in ["not verified", "not yet verified", "has not been verified"] {
                assert!(
                    !rendered_text_contains(&output, wording),
                    "the panel still says {wording:?}"
                );
            }
            assert!(!state.status_text().contains("not verified"));
        }
    }

    #[test]
    fn an_ordinary_request_that_succeeded_elsewhere_updates_every_place_at_once() {
        let mut state = ScreenScraperPageState::default();
        state.finish_load(Ok(Some(StoredCredentials {
            developer_id: "synthetic-id".into(),
            developer_password: "synthetic-password".into(),
            user_id: String::new(),
            user_password: String::new(),
        })));
        assert_eq!(state.status(), ScreenScraperUiStatus::ConfiguredNotVerified);
        // The single-game search succeeded; the settings page was not asked.
        state.adopt_success(Some(1_798_420_680));
        assert_eq!(state.status(), ScreenScraperUiStatus::Ready);
        assert!(state.status_text().starts_with("Ready"));
        assert!(state.last_success_text().is_some());
        // An older success never replaces a newer one, and nothing is
        // adopted over a problem being shown.
        state.adopt_success(Some(1_000));
        assert_eq!(state.last_success_unix_seconds(), Some(1_798_420_680));
        let mut failing = ScreenScraperPageState {
            status: ScreenScraperUiStatus::AuthenticationError,
            ..Default::default()
        };
        failing.adopt_success(Some(1_798_420_680));
        assert_eq!(failing.status(), ScreenScraperUiStatus::AuthenticationError);
    }

    #[test]
    fn debug_output_redacts_session_credentials() {
        let state = ScreenScraperPageState {
            developer_id: "developer-account".into(),
            developer_password: "developer-secret".into(),
            user_id: "user-account".into(),
            user_password: "user-secret".into(),
            ..ScreenScraperPageState::default()
        };
        let debug = format!("{state:?}");
        assert!(!debug.contains("developer-secret"));
        assert!(!debug.contains("developer-account"));
        assert!(!debug.contains("user-secret"));
        assert!(!debug.contains("user-account"));
    }

    #[test]
    fn connection_test_is_explicit_and_does_not_render_bulk_enrichment() {
        let mut state = ScreenScraperPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Test connection"));
        assert!(rendered_text_contains(&output, "Save credentials"));
        assert!(rendered_text_contains(&output, "Forget credentials"));
        assert!(!rendered_text_contains(&output, "enrich the whole library"));
        assert_eq!(IdentityContribution::None, IdentityContribution::None);
        assert_eq!(TEST_TITLE, "EmuWiz");
    }

    #[test]
    fn invalid_loaded_credentials_do_not_enter_session_or_debug_output() {
        let mut state = ScreenScraperPageState::default();
        state.finish_load(Ok(Some(StoredCredentials {
            developer_id: "dev".into(),
            developer_password: "invalid\nsecret".into(),
            user_id: "user".into(),
            user_password: "synthetic-secret".into(),
        })));
        assert!(!state.is_configured());
        assert!(state.invalid_stored);
        assert!(!format!("{state:?}").contains("synthetic-secret"));
        assert_eq!(
            status_for_error(&ScreenScraperError::Authentication { status: 401 }),
            ScreenScraperUiStatus::AuthenticationError
        );
        assert!(
            !public_error(&ScreenScraperError::Authentication { status: 401 })
                .contains("synthetic-secret")
        );
    }

    /// Writes a script to run, from a process of its own. If this process wrote
    /// it, a process another test starts at that moment would hold a copy of the
    /// writable descriptor until it execs, and running the script meanwhile fails
    /// with "Text file busy" (ETXTBSY, issue #479).
    #[cfg(unix)]
    fn write_script(path: &std::path::Path, body: &str) {
        let mut writer = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut writer.stdin.take().unwrap(), body.as_bytes()).unwrap();
        assert!(writer.wait().unwrap().success());
    }

    #[cfg(unix)]
    #[test]
    fn forget_removes_stale_store_item_even_when_lookup_was_unavailable() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("secret-tool");
        let stale = root.path().join("stale");
        std::fs::write(&stale, b"synthetic-stale-record").unwrap();
        write_script(
            &script,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n lookup) exit 1 ;;\n clear) rm -f '{}' ;;\nesac\n",
                stale.display()
            ),
        );
        let store = SecretStore::new(&script);
        let mut state = ScreenScraperPageState {
            developer_id: "dev".into(),
            developer_password: "synthetic-password".into(),
            ..ScreenScraperPageState::default()
        };
        assert!(!state.stored);
        state.begin_forget_with(store);
        settle_storage(&mut state);
        assert!(!stale.exists());
        assert!(state.developer_password.is_empty());
        assert_eq!(
            state.storage_message,
            Some("Credentials forgotten from the session and every reachable storage backend.")
        );
    }

    #[cfg(unix)]
    #[test]
    fn locked_store_does_not_block_ui_or_discard_session_credentials() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("secret-tool");
        write_script(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n lookup) sleep 1; echo locked >&2; exit 1 ;;\n store) cat >/dev/null; sleep 1; exit 1 ;;\n clear) sleep 1; exit 1 ;;\nesac\n",
        );
        let mut state = ScreenScraperPageState::empty(true);
        let started = std::time::Instant::now();
        state.begin_load_with(SecretStore::new(&script));
        let _ = render(&mut state);
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        settle_storage(&mut state);
        assert!(!state.is_configured());
        assert!(
            state
                .storage_message
                .unwrap()
                .contains("could not be accessed")
        );

        state.developer_id = "synthetic-dev".into();
        state.developer_password = "synthetic-dev-password".into();
        let started = std::time::Instant::now();
        state.begin_save_with(SecretStore::new(&script));
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        settle_storage(&mut state);
        assert!(state.is_configured());
        assert!(!state.stored);

        let started = std::time::Instant::now();
        state.begin_forget_with(SecretStore::new(&script));
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        settle_storage(&mut state);
        assert!(!state.is_configured());
        assert!(
            state
                .storage_message
                .unwrap()
                .contains("could not be removed")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_env_is_created_then_survives_app_restart_update_and_forget() {
        // Test HOME may sit inside the checkout, which file storage must reject.
        let root = tempfile::Builder::new()
            .prefix("emuwiz-screenscraper-file-test-")
            .tempdir()
            .unwrap();
        let directory = root.path().join(".config/emuwiz");
        assert!(!directory.exists());

        let mut first = ScreenScraperPageState::empty(true);
        first.developer_id = "synthetic-dev-id".into();
        first.developer_password = "synthetic-dev-password".into();
        first.user_id = "synthetic-user-id".into();
        first.user_password = "synthetic-user-password".into();
        first.file_storage_acknowledged = true;
        first.begin_save_with(SecretStore::restricted_file_for_test(directory.clone()));
        settle_storage(&mut first);
        assert!(first.stored);
        assert!(first.file_mode);
        assert!(directory.join("screenscraper.env").exists());

        let mut restarted = ScreenScraperPageState::empty(true);
        restarted.begin_load_with(SecretStore::restricted_file_for_test(directory.clone()));
        settle_storage(&mut restarted);
        assert_eq!(restarted.developer_id, "synthetic-dev-id");
        assert!(restarted.developer_password == "synthetic-dev-password");
        assert_eq!(restarted.user_id, "synthetic-user-id");
        assert!(restarted.user_password == "synthetic-user-password");
        assert!(rendered_text_contains(
            &render(&mut restarted),
            "plaintext to this account"
        ));
        assert!(!format!("{restarted:?}").contains("synthetic-dev-password"));

        restarted.user_password = "updated-user-password".into();
        restarted.file_storage_acknowledged = true;
        restarted.begin_save_with(SecretStore::restricted_file_for_test(directory.clone()));
        settle_storage(&mut restarted);
        let mut after_update = ScreenScraperPageState::empty(true);
        after_update.begin_load_with(SecretStore::restricted_file_for_test(directory.clone()));
        settle_storage(&mut after_update);
        assert!(after_update.developer_password == "synthetic-dev-password");
        assert!(after_update.user_password == "updated-user-password");

        after_update.begin_forget_with(SecretStore::restricted_file_for_test(directory.clone()));
        settle_storage(&mut after_update);
        assert!(!directory.join("screenscraper.env").exists());
        let mut after_forget = ScreenScraperPageState::empty(true);
        after_forget.begin_load_with(SecretStore::restricted_file_for_test(directory));
        settle_storage(&mut after_forget);
        assert!(!after_forget.is_configured());
    }

    #[test]
    fn partial_save_and_forget_failures_are_reported_truthfully() {
        let mut state = ScreenScraperPageState::empty(true);
        state.finish_save(Err(StoreError::PublishedUnverified), 0);
        assert!(state.stored);
        assert!(state.storage_message.unwrap().contains("written"));
        assert!(!state.storage_message.unwrap().contains("not saved"));

        state.finish_forget(Err(StoreError::Residual));
        assert!(state.stored, "residue means credentials may remain");
        assert!(state.storage_message.unwrap().contains("remain"));
        assert!(!state.storage_message.unwrap().contains("forgotten from"));

        state.finish_forget(Ok(()));
        assert!(!state.stored);
        assert!(state.storage_warning.is_none());
    }

    #[test]
    fn other_backend_and_leftover_files_are_surfaced_and_dotfiles_are_explained() {
        let mut state = ScreenScraperPageState::empty(true);
        state.set_notices(StoreNotices {
            other_backend: true,
            leftover_temporary_files: false,
        });
        assert!(
            state
                .storage_warning
                .unwrap()
                .contains("other storage backend")
        );
        state.set_notices(StoreNotices {
            other_backend: false,
            leftover_temporary_files: true,
        });
        assert!(state.storage_warning.unwrap().contains("temporary"));
        state.set_notices(StoreNotices::default());
        assert!(state.storage_warning.is_none());
        state.finish_save(Err(StoreError::Dotfiles), 0);
        assert!(!state.stored);
        assert!(state.storage_message.unwrap().contains("dotfiles"));
        state.finish_load(Err(StoreError::Dotfiles));
        assert!(state.storage_message.unwrap().contains("refused"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn file_storage_needs_explicit_plaintext_and_backup_acknowledgment() {
        let root = tempfile::Builder::new()
            .prefix("emuwiz-screenscraper-ack-test-")
            .tempdir()
            .unwrap();
        let directory = root.path().join(".config/emuwiz");
        let mut state = ScreenScraperPageState::empty(true);
        state.developer_id = "synthetic-dev-id".into();
        state.developer_password = "synthetic-dev-password".into();
        state.begin_save_with(SecretStore::restricted_file_for_test(directory.clone()));
        assert!(state.storage_request.is_none());
        assert!(!directory.exists());
        assert_eq!(
            state.storage_message,
            Some(
                "Confirm local plaintext storage and the backup policy before saving credentials."
            )
        );
        state.file_storage_acknowledged = true;
        state.begin_save_with(SecretStore::restricted_file_for_test(directory.clone()));
        settle_storage(&mut state);
        assert!(state.stored);
        assert!(directory.join("screenscraper.env").exists());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires an isolated, functioning Secret Service"]
    fn real_secret_service_restart_and_removal() {
        let program = std::env::var_os("EMUWIZ_REAL_SECRET_TOOL")
            .expect("set EMUWIZ_REAL_SECRET_TOOL to an isolated secret-tool executable");
        let tool_path = std::path::Path::new(&program);
        let store = SecretStore::new(tool_path);
        let record = StoredCredentials {
            developer_id: "synthetic-dev".into(),
            developer_password: "synthetic-dev-password".into(),
            user_id: "synthetic-user".into(),
            user_password: "synthetic-user-password".into(),
        };
        let mut first = ScreenScraperPageState::empty(true);
        first.set_loaded(record.clone()).unwrap();
        first.begin_save_with(store);
        settle_storage(&mut first);
        assert!(first.stored);

        let mut restarted = ScreenScraperPageState::empty(true);
        restarted.begin_load_with(SecretStore::new(tool_path));
        settle_storage(&mut restarted);
        assert!(restarted.is_configured());
        assert!(restarted.stored);
        assert_eq!(restarted.developer_id, record.developer_id);
        assert_eq!(restarted.developer_password, record.developer_password);
        assert_eq!(restarted.user_id, record.user_id);
        assert_eq!(restarted.user_password, record.user_password);
        assert!(!format!("{restarted:?}").contains("synthetic-user-password"));
        restarted.developer_password = "updated-dev-password".into();
        restarted.user_password = "updated-user-password".into();
        restarted.begin_save_with(SecretStore::new(tool_path));
        settle_storage(&mut restarted);
        assert!(restarted.stored);

        let mut after_update = ScreenScraperPageState::empty(true);
        after_update.begin_load_with(SecretStore::new(tool_path));
        settle_storage(&mut after_update);
        assert_eq!(after_update.developer_password, "updated-dev-password");
        assert_eq!(after_update.user_password, "updated-user-password");

        after_update.begin_forget_with(SecretStore::new(tool_path));
        settle_storage(&mut after_update);
        assert!(!after_update.is_configured());
        let after_removal = ScreenScraperPageState::load_from_store(&SecretStore::new(tool_path));
        assert!(!after_removal.is_configured());
    }
}
