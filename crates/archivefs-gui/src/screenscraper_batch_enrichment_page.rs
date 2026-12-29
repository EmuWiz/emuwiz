//! Bounded, explicitly selected ScreenScraper enrichment.
//!
//! This is a foreground coordinator around the existing single-game lookup
//! and apply paths. It never discovers its own library selection, downloads
//! artwork, or changes identity evidence.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use archivefs_core::identity_source::screenscraper::{
    LookupKind, LookupOutcome, QuotaSnapshot, ScreenScraperClient, ScreenScraperConfig,
    ScreenScraperCredentials, ScreenScraperEnrichment, ScreenScraperError, ScreenScraperLookup,
};
use archivefs_core::screenscraper_enrichment::{
    AcceptedScreenScraperMetadata, EnrichmentField, MAX_EXPLICIT_BATCH_SIZE,
    ScreenScraperBatchLookupRoute, ScreenScraperEnrichmentReceipt, batch_lookup_route,
    validate_explicit_batch_size,
};
use archivefs_core::{ArchiveMetadata, ArchiveRecord, PersistedArchive};
use eframe::egui;

use crate::database_load::CachedLibrarySnapshot;
use crate::screenscraper_enrichment_page as single;
use crate::screenscraper_page::ScreenScraperPageState;
use crate::ui::components as widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchItemState {
    Pending,
    LookingUp,
    CandidateReviewRequired,
    Applied,
    Undone,
    Skipped,
    NoResult,
    AuthenticationFailed,
    QuotaStopped,
    ProviderUnavailable,
    ApplyFailed,
}

impl BatchItemState {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::LookingUp => "Looking up",
            Self::CandidateReviewRequired => "Candidate review required",
            Self::Applied => "Applied",
            Self::Undone => "Undone",
            Self::Skipped => "Skipped",
            Self::NoResult => "No result",
            Self::AuthenticationFailed => "Authentication failed",
            Self::QuotaStopped => "Stopped by quota",
            Self::ProviderUnavailable => "Provider unavailable",
            Self::ApplyFailed => "Apply failed",
        }
    }
}

#[derive(Debug, Clone)]
struct BatchItem {
    archive_id: i64,
    path: PathBuf,
    metadata: ArchiveMetadata,
    title: String,
    expected: Option<PersistedArchive>,
    prior_receipt: Option<ScreenScraperEnrichmentReceipt>,
    prior_values: Option<AcceptedScreenScraperMetadata>,
    provider_record_id: Option<String>,
}

#[derive(Debug)]
struct BatchSession {
    items: Vec<BatchItem>,
    states: Vec<BatchItemState>,
    current: usize,
    started: bool,
    cancelled: bool,
    reply: Option<Receiver<(Result<LookupOutcome, ScreenScraperError>, Instant)>>,
    lookup_credentials: Option<ScreenScraperCredentials>,
    candidate: Option<ScreenScraperEnrichment>,
    candidate_options: Vec<ScreenScraperEnrichment>,
    choices: [bool; 9],
    quota: Option<ObservedQuota>,
    requests_used: usize,
    message: Option<String>,
    /// What the last "Undo this batch" did, by number and by name.
    undo_message: Option<String>,
    /// What each game's batch Apply returned: Undo is checked against these.
    applied_receipts: std::collections::HashMap<i64, ScreenScraperEnrichmentReceipt>,
    /// Games whose Undo was refused for good (a newer change, the metadata
    /// changed since, an Apply from before Undo existed): offering the button
    /// again could only refuse again.
    cannot_undo: std::collections::HashSet<i64>,
}

impl BatchSession {
    /// Applied games whose Undo has not been refused for good.
    fn undoable(&self) -> Vec<(i64, ScreenScraperEnrichmentReceipt)> {
        self.items
            .iter()
            .zip(&self.states)
            .filter(|(_, state)| **state == BatchItemState::Applied)
            .filter(|(item, _)| !self.cannot_undo.contains(&item.archive_id))
            .filter_map(|(item, _)| {
                self.applied_receipts
                    .get(&item.archive_id)
                    .map(|receipt| (item.archive_id, receipt.clone()))
            })
            .collect()
    }

    /// A game's name for a sentence: its title, and its file name too when
    /// another game of the batch has the same title.
    fn label(&self, index: usize) -> String {
        let item = &self.items[index];
        let same = self.items.iter().filter(|o| o.title == item.title).count();
        match item.path.file_name().and_then(|name| name.to_str()) {
            Some(file) if same > 1 => format!("{} [{file}]", item.title),
            _ => item.title.clone(),
        }
    }
}

/// Whether an Undo refusal is final (nothing a retry could change), as the
/// database words it; any other failure may be temporary and keeps the button.
fn refusal_is_final(reason: &str) -> bool {
    [
        "no earlier step",
        "no longer the change",
        "before Undo existed",
        "has changed since that Apply",
    ]
    .iter()
    .any(|phrase| reason.contains(phrase))
}

const QUOTA_PREFLIGHT_MAX_AGE: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct ObservedQuota {
    snapshot: QuotaSnapshot,
    observed_at: Instant,
    credentials: ScreenScraperCredentials,
}

impl ObservedQuota {
    fn daily_limit_exhausted_for(
        &self,
        credentials: &ScreenScraperCredentials,
        now: Instant,
    ) -> bool {
        self.credentials == *credentials
            && now
                .checked_duration_since(self.observed_at)
                .is_some_and(|age| age <= QUOTA_PREFLIGHT_MAX_AGE)
            && self
                .snapshot
                .requests_today
                .zip(self.snapshot.max_requests_per_day)
                .is_some_and(|(used, limit)| used >= limit)
    }
}

#[derive(Debug, Default)]
pub(crate) struct ScreenScraperBatchState {
    session: Option<Box<BatchSession>>,
}

impl ScreenScraperBatchState {
    /// The games of this batch whose change is still applied and can still be
    /// undone, each with the receipt its Apply returned.
    fn applied_items(&self) -> Vec<(i64, ScreenScraperEnrichmentReceipt)> {
        self.session
            .as_ref()
            .map_or_else(Vec::new, |session| session.undoable())
    }

    /// Adds a sentence to what the last Undo said.
    pub(crate) fn note_undo(&mut self, text: &str) {
        if let Some(session) = self.session.as_mut() {
            let note = session.undo_message.get_or_insert_with(String::new);
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(text);
        }
    }

    /// Records the outcome of "Undo this batch": a partly done undo says how
    /// many, and names each game that was left as it is, with its reason.
    pub(crate) fn finish_undo(&mut self, results: &[(i64, Result<(), String>)]) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let mut refused = Vec::new();
        for (id, result) in results {
            let Some(index) = session.items.iter().position(|item| item.archive_id == *id) else {
                continue;
            };
            match result {
                Ok(()) => session.states[index] = BatchItemState::Undone,
                Err(reason) => {
                    if refusal_is_final(reason) {
                        session.cannot_undo.insert(*id);
                    }
                    refused.push(format!("{} ({reason})", session.label(index)));
                }
            }
        }
        session.undo_message = Some(undo_summary(results.len(), &refused));
    }

    pub(crate) fn mark_applied(
        &mut self,
        archive_id: i64,
        stored: ScreenScraperEnrichmentReceipt,
    ) -> bool {
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        if session.cancelled {
            return false;
        }
        let Some(item) = session.items.get(session.current) else {
            return false;
        };
        if item.archive_id != archive_id {
            return false;
        }
        session.states[session.current] = BatchItemState::Applied;
        session.applied_receipts.insert(archive_id, stored);
        session.current += 1;
        session.candidate = None;
        session.reply = None;
        session.message = Some(
            "Metadata applied for this game; identity and source files were unchanged.".into(),
        );
        true
    }

    fn prepare(
        &mut self,
        selected: &std::collections::HashSet<PathBuf>,
        records: &[ArchiveRecord],
        cached: &CachedLibrarySnapshot,
    ) -> Result<(), String> {
        validate_explicit_batch_size(selected.len())?;
        let mut paths: Vec<_> = selected.iter().cloned().collect();
        paths.sort();
        let mut items = Vec::with_capacity(paths.len());
        for path in paths {
            let record = records
                .iter()
                .find(|record| record.mount_plan.archive.path == path)
                .cloned()
                .ok_or_else(|| {
                    format!("{} is not in the current library snapshot.", path.display())
                })?;
            let persisted: &PersistedArchive = cached
                .archives
                .iter()
                .find(|archive| archive.absolute_path == path)
                .ok_or_else(|| format!("{} has no persisted catalogue ID.", path.display()))?;
            let provider_record_id = cached
                .screenscraper_enrichments
                .get(&persisted.id)
                .map(|item| item.receipt.provider_record_id.clone());
            items.push(BatchItem {
                archive_id: persisted.id,
                path,
                metadata: record.metadata,
                title: record.identity.display_name,
                expected: None,
                prior_receipt: None,
                prior_values: None,
                provider_record_id,
            });
        }
        self.session = Some(Box::new(BatchSession {
            states: vec![BatchItemState::Pending; items.len()],
            items,
            current: 0,
            started: false,
            cancelled: false,
            reply: None,
            lookup_credentials: None,
            candidate: None,
            candidate_options: Vec::new(),
            choices: [false; 9],
            quota: None,
            requests_used: 0,
            message: None,
            undo_message: None,
            applied_receipts: Default::default(),
            cannot_undo: Default::default(),
        }));
        Ok(())
    }

    pub(crate) fn prepare_blue(
        &mut self,
        games: Vec<(
            PersistedArchive,
            Option<archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
        )>,
    ) -> Result<(), String> {
        validate_explicit_batch_size(games.len())?;
        let items = games
            .into_iter()
            .map(|(archive, existing)| {
                let prior_values = existing.as_ref().map(|item| item.values.clone());
                let prior_receipt = existing.as_ref().map(|item| item.receipt.clone());
                let mut metadata = ArchiveMetadata {
                    title: Some(archive.display_name.clone()),
                    region: None,
                    ..ArchiveMetadata::empty()
                };
                if let Some(saved) = &existing {
                    saved.values.apply_to(&mut metadata);
                }
                BatchItem {
                    archive_id: archive.id,
                    path: archive.absolute_path.clone(),
                    title: archive.display_name.clone(),
                    metadata,
                    provider_record_id: existing
                        .as_ref()
                        .map(|item| item.receipt.provider_record_id.clone()),
                    prior_receipt,
                    prior_values,
                    expected: Some(archive),
                }
            })
            .collect::<Vec<_>>();
        self.session = Some(Box::new(BatchSession {
            states: vec![BatchItemState::Pending; items.len()],
            items,
            current: 0,
            started: false,
            cancelled: false,
            reply: None,
            lookup_credentials: None,
            candidate: None,
            candidate_options: Vec::new(),
            choices: [false; 9],
            quota: None,
            requests_used: 0,
            message: None,
            undo_message: None,
            applied_receipts: Default::default(),
            cannot_undo: Default::default(),
        }));
        Ok(())
    }

    pub(crate) fn current_blue_write(
        &self,
        archive_id: i64,
    ) -> Option<(
        PersistedArchive,
        Option<AcceptedScreenScraperMetadata>,
        Option<ScreenScraperEnrichmentReceipt>,
    )> {
        let session = self.session.as_ref()?;
        if session.cancelled {
            return None;
        }
        let item = session.items.get(session.current)?;
        if item.archive_id != archive_id {
            return None;
        }
        Some((
            item.expected.clone()?,
            item.prior_values.clone(),
            item.prior_receipt.clone(),
        ))
    }

    pub(crate) fn mark_apply_failed(&mut self, archive_id: i64, message: String) {
        if let Some(session) = self.session.as_mut()
            && session
                .items
                .get(session.current)
                .is_some_and(|item| item.archive_id == archive_id)
        {
            session.states[session.current] = BatchItemState::ApplyFailed;
            session.message = Some(message);
            session.candidate = None;
            session.candidate_options.clear();
            session.reply = None;
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.session.is_some()
    }

    fn cancel_remaining(session: &mut BatchSession) {
        session.cancelled = true;
        session.reply = None;
        session.lookup_credentials = None;
        session.candidate = None;
        session.candidate_options.clear();
        session.message.get_or_insert_with(|| {
            "Remaining games were cancelled without applying metadata.".into()
        });
    }

    fn begin_current(session: &mut BatchSession, credentials: ScreenScraperCredentials) {
        let Some(item) = session.items.get(session.current) else {
            return;
        };
        if session.reply.is_some() || session.candidate.is_some() || session.cancelled {
            return;
        }
        if session
            .quota
            .as_ref()
            .is_some_and(|quota| quota.daily_limit_exhausted_for(&credentials, Instant::now()))
        {
            session.states[session.current] = BatchItemState::QuotaStopped;
            session.message = Some("A recent ScreenScraper quota report says the daily request limit is exhausted. No request was sent for this game.".into());
            Self::cancel_remaining(session);
            return;
        }
        // Nothing about a linked game outside the game folders is sent
        // unless its link is authorised for online lookups: skipped, with
        // the reason, and the rest of the batch goes on. Answered off this
        // thread; until then the game stays pending and this is asked
        // again on the next frame.
        match crate::online_permission::online_answer(&item.path) {
            crate::online_permission::OnlineAnswer::Allowed => {}
            crate::online_permission::OnlineAnswer::Checking => {
                session.message = Some(crate::online_permission::CHECKING.into());
                return;
            }
            crate::online_permission::OnlineAnswer::Refused(reason) => {
                session.states[session.current] = BatchItemState::Skipped;
                session.message = Some(reason);
                return;
            }
        }
        let title = item
            .metadata
            .title
            .clone()
            .or_else(|| Some(item.title.clone()));
        let region = item.metadata.region.clone();
        let rom_name = item
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned);
        let lookup_kind = match batch_lookup_route(item.provider_record_id.as_deref()) {
            ScreenScraperBatchLookupRoute::DirectProviderId(game_id) => {
                LookupKind::GameById { game_id }
            }
            ScreenScraperBatchLookupRoute::Search => LookupKind::Search,
        };
        let (sender, receiver) = mpsc::channel();
        session.states[session.current] = BatchItemState::LookingUp;
        session.reply = Some(receiver);
        session.lookup_credentials = Some(credentials.clone());
        session.requests_used += 1;
        thread::spawn(move || {
            let client = ScreenScraperClient::new(
                ScreenScraperConfig {
                    enabled: true,
                    ..ScreenScraperConfig::default()
                },
                Some(credentials),
                archivefs_core::metadata_engine::limiter::limited_screenscraper_transport(
                    archivefs_core::metadata_engine::limiter::Priority::Foreground,
                ),
            );
            let result = client.lookup(
                lookup_kind,
                &ScreenScraperLookup {
                    title,
                    region,
                    rom_name,
                    ..ScreenScraperLookup::default()
                },
            );
            archivefs_core::metadata_engine::limiter::note_screenscraper_answer(&result);
            let _ = sender.send((result, Instant::now()));
        });
    }

    fn poll(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.cancelled {
            session.reply = None;
            session.lookup_credentials = None;
            return;
        }
        let Some(reply) = session.reply.take() else {
            return;
        };
        match reply.try_recv() {
            Ok((Ok(LookupOutcome::Candidates { candidates, quota }), observed_at)) => {
                session.quota =
                    quota
                        .zip(session.lookup_credentials.take())
                        .map(|(snapshot, credentials)| ObservedQuota {
                            snapshot,
                            observed_at,
                            credentials,
                        });
                if candidates.len() == 1 {
                    let candidate = candidates.into_iter().next().expect("length checked");
                    session.choices = single::default_choices(
                        &candidate,
                        &session.items[session.current].metadata,
                    );
                    session.candidate = Some(candidate);
                    session.states[session.current] = BatchItemState::CandidateReviewRequired;
                } else if candidates.len() > 1 {
                    session.candidate_options = candidates;
                    session.states[session.current] = BatchItemState::CandidateReviewRequired;
                } else {
                    session.states[session.current] = BatchItemState::NoResult;
                    session.message =
                        Some("No metadata candidate was returned. The game was unchanged.".into());
                }
            }
            Ok((Ok(LookupOutcome::NoResult { quota }), observed_at)) => {
                session.quota =
                    quota
                        .zip(session.lookup_credentials.take())
                        .map(|(snapshot, credentials)| ObservedQuota {
                            snapshot,
                            observed_at,
                            credentials,
                        });
                session.states[session.current] = BatchItemState::NoResult;
                session.message =
                    Some("No metadata candidate was returned. The game was unchanged.".into());
            }
            Ok((Err(error), _)) => {
                session.lookup_credentials = None;
                session.states[session.current] = match error {
                    ScreenScraperError::Authentication { .. } => {
                        BatchItemState::AuthenticationFailed
                    }
                    ScreenScraperError::QuotaExhausted { .. } => BatchItemState::QuotaStopped,
                    ScreenScraperError::Network { .. } | ScreenScraperError::Temporary { .. } => {
                        BatchItemState::ProviderUnavailable
                    }
                    _ => BatchItemState::ApplyFailed,
                };
                session.message = Some(
                    single::public_error(&error)
                        .replace("The library is unchanged.", "This game was unchanged."),
                );
            }
            Err(TryRecvError::Empty) => session.reply = Some(reply),
            Err(TryRecvError::Disconnected) => {
                session.lookup_credentials = None;
                session.states[session.current] = BatchItemState::ProviderUnavailable;
                session.message =
                    Some("The metadata request ended unexpectedly. The game was unchanged.".into());
            }
        }
    }

    fn advance(session: &mut BatchSession) {
        if session.current < session.items.len()
            && matches!(
                session.states[session.current],
                BatchItemState::NoResult
                    | BatchItemState::Skipped
                    | BatchItemState::AuthenticationFailed
                    | BatchItemState::ProviderUnavailable
                    | BatchItemState::ApplyFailed
            )
        {
            session.current += 1;
            session.message = None;
        }
    }
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    state: &mut ScreenScraperBatchState,
    settings: &ScreenScraperPageState,
    records: &[ArchiveRecord],
    cached: Option<&CachedLibrarySnapshot>,
    selected: &std::collections::HashSet<PathBuf>,
) -> Option<crate::screenscraper_enrichment_page::ScreenScraperEnrichmentAction> {
    let mut action = None;
    let mut close_session = false;
    let mut undo_batch = false;
    widgets::card(ui, |ui| {
        widgets::section_header(
            ui,
            "Batch metadata enrichment",
            Some("Explicit selection only; identity and source files are unchanged."),
        );
        if state.session.is_none() {
            let count = selected.len();
            ui.label(format!(
                "{count} game(s) selected. Maximum per batch: {MAX_EXPLICIT_BATCH_SIZE}."
            ));
            if count > MAX_EXPLICIT_BATCH_SIZE {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!(
                        "Reduce the selection to {MAX_EXPLICIT_BATCH_SIZE} games before starting."
                    ),
                );
            }
            let enabled = count > 0
                && count <= MAX_EXPLICIT_BATCH_SIZE
                && settings.credentials().is_some()
                && cached.is_some();
            if ui
                .add_enabled(enabled, egui::Button::new("Prepare enrichment batch"))
                .clicked()
                && let Some(snapshot) = cached
                && let Err(error) = state.prepare(selected, records, snapshot)
            {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if settings.credentials().is_none() {
                ui.weak(
                    "Configure ScreenScraper credentials in Settings › Metadata Providers first.",
                );
            }
            return;
        }

        state.poll();
        let Some(session) = state.session.as_mut() else {
            return;
        };
        let total = session.items.len();
        if !session.started {
            ui.label(format!("Selected: {total}"));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        settings.credentials().is_some(),
                        egui::Button::new("Start selected enrichment"),
                    )
                    .clicked()
                {
                    session.started = true;
                }
                if ui.button("Cancel batch").clicked() {
                    close_session = true;
                }
            });
            ui.label("Preview ready. Each game will be processed one at a time and reviewed before its own atomic apply.");
            let direct = session
                .items
                .iter()
                .filter(|item| {
                    matches!(
                        batch_lookup_route(item.provider_record_id.as_deref()),
                        ScreenScraperBatchLookupRoute::DirectProviderId(_)
                    )
                })
                .count();
            ui.label(format!("Direct provider-ID lookups: {direct}    Search required: {}    Minimum requests: {total}", total - direct));
            ui.weak("Provider quota is reported and updated by responses.");
            if settings.credentials().is_none() {
                ui.weak(
                    "Configure ScreenScraper credentials in Settings › Metadata Providers first.",
                );
            }
            return;
        }
        let applied = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::Applied)
            .count();
        let review = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::CandidateReviewRequired)
            .count();
        let skipped = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::Skipped)
            .count();
        let no_result = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::NoResult)
            .count();
        let quota_stopped = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::QuotaStopped)
            .count();
        let not_processed = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::Pending)
            .count();
        let undone = session
            .states
            .iter()
            .filter(|state| **state == BatchItemState::Undone)
            .count();
        ui.label(format!(
            "Selected: {total}    Applied: {applied}    Undone: {undone}    Skipped: {skipped}    Review: {review}    No result: {no_result}    Requests used: {}",
            session.requests_used
        ));
        if quota_stopped > 0 || not_processed > 0 {
            ui.weak(format!(
                "Stopped by quota: {quota_stopped}    Not processed: {not_processed}"
            ));
        }
        if let Some(quota) = &session.quota {
            ui.weak(format!(
                "Last reported provider quota (may change): {:?}",
                quota.snapshot
            ));
        }

        if let Some(note) = &session.undo_message {
            ui.label(note);
        }
        let undoable = session.undoable().len();
        if undoable > 0 && session.reply.is_none() {
            ui.horizontal(|ui| {
                if ui.button(format!("Undo this batch ({undoable})")).clicked() {
                    undo_batch = true;
                }
                ui.weak("Puts back what this batch applied. A game changed since is left as it is and named. After closing the batch, each game has its own \"Undo the last change\".");
            });
        }
        if session.current >= total {
            widgets::banner(
                ui,
                "Batch complete",
                "All selected games have a recorded outcome. No identity or source files were changed.",
                widgets::StatusTone::Success,
            );
            if ui.button("Close batch").clicked() {
                close_session = true;
            }
        } else if session.cancelled {
            ui.label(
                "Batch stopped. Completed games remain committed; remaining games were untouched.",
            );
            if let Some(message) = &session.message {
                ui.weak(message);
            }
            if ui.button("Close batch").clicked() {
                close_session = true;
            }
        } else {
            let current = session.current;
            let item = session.items[current].clone();
            ui.label(format!(
                "Game {}/{}: {}",
                current + 1,
                total,
                item.path.display()
            ));
            if session.reply.is_none()
                && session.candidate.is_none()
                && session.states[current] == BatchItemState::Pending
                && let Some(credentials) = settings.credentials()
            {
                let current_identity = item
                    .expected
                    .as_ref()
                    .map(|expected| {
                        archivefs_core::default_database_path()
                            .and_then(|path| archivefs_core::Database::open_read_only(&path))
                            .and_then(|db| db.screenscraper_batch_game_is_current(expected))
                            .unwrap_or(false)
                    })
                    .unwrap_or(true);
                if current_identity {
                    ScreenScraperBatchState::begin_current(session, credentials);
                } else {
                    session.states[current] = BatchItemState::Skipped;
                    session.message = Some(
                        "This saved game was removed or changed. No lookup or write was made."
                            .into(),
                    );
                }
            }
            if !session.candidate_options.is_empty() {
                ui.label("Multiple metadata candidates require review. Choose one; none is accepted automatically.");
                let options = session.candidate_options.clone();
                for (index, option) in options.iter().enumerate() {
                    let title = option
                        .title
                        .as_ref()
                        .map(|field| field.value.as_str())
                        .unwrap_or("Untitled provider result");
                    if ui
                        .button(format!(
                            "Review candidate {} — {} ({})",
                            index + 1,
                            title,
                            option.provider_game_id
                        ))
                        .clicked()
                    {
                        session.choices = single::default_choices(option, &item.metadata);
                        session.candidate = Some(option.clone());
                        session.candidate_options.clear();
                    }
                }
                if ui.button("Skip this game").clicked() {
                    session.states[current] = BatchItemState::Skipped;
                    session.candidate_options.clear();
                    ScreenScraperBatchState::advance(session);
                }
            } else if let Some(candidate) = session.candidate.clone() {
                ui.label("Candidate review required. No candidate is accepted automatically.");
                ui.label(format!("Provider record: {}", candidate.provider_game_id));
                for (index, field) in EnrichmentField::ALL.into_iter().enumerate() {
                    let Some(provider) = single::field_value(&candidate, field) else {
                        continue;
                    };
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(field.label());
                            ui.checkbox(&mut session.choices[index], "Use this field");
                        });
                        ui.label(format!(
                            "Current: {}",
                            single::existing_value(&item.metadata, field).unwrap_or("(empty)")
                        ));
                        ui.label(format!("ScreenScraper: {provider}"));
                    });
                }
                ui.horizontal(|ui| {
                    if ui.button("Skip this game").clicked() {
                        session.states[current] = BatchItemState::Skipped;
                        session.candidate = None;
                        ScreenScraperBatchState::advance(session);
                    }
                    let accepted = single::selected_values(&candidate, &session.choices);
                    let provenance = EnrichmentField::ALL.into_iter()
                        .find(|field| accepted.has_field(*field))
                        .and_then(|field| single::field_provenance(&candidate, field));
                    let has_selection = provenance.is_some();
                    if widgets::action_button(ui, "Apply selected fields", widgets::ActionStyle::Primary, has_selection).clicked() {
                        let values = merge_accepted(item.prior_values.as_ref(), &accepted);
                        let provenance = provenance.expect("enabled only with an accepted field");
                        let mut field_sources = archivefs_core::screenscraper_enrichment::retained_field_sources(
                            item.prior_values.as_ref(), item.prior_receipt.as_ref(), &accepted,
                        );
                        field_sources.extend(accepted_field_sources(&candidate, &accepted));
                        let receipt = ScreenScraperEnrichmentReceipt {
 undo: None,
                            provider: "ScreenScraper".into(),
                            provider_record_id: candidate.provider_game_id.clone(),
                            retrieved_at_unix_seconds: provenance.retrieved_at_unix_seconds,
                            match_basis: provenance.match_basis.clone(),
                            before: AcceptedScreenScraperMetadata::from_existing(&item.metadata),
                            accepted,
                            media_reference_count: candidate.media_references.len(),
                            field_sources,
                        };
                        action = Some(crate::screenscraper_enrichment_page::ScreenScraperEnrichmentAction::Apply { archive_id: item.archive_id, values, receipt });
                    }
                });
            } else if session.reply.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking up this game…");
                });
            } else {
                ui.label(session.states[current].label());
                if let Some(message) = &session.message {
                    ui.weak(message);
                }
                if matches!(
                    session.states[current],
                    BatchItemState::NoResult
                        | BatchItemState::Skipped
                        | BatchItemState::ApplyFailed
                ) && ui.button("Continue").clicked()
                {
                    ScreenScraperBatchState::advance(session);
                }
                if matches!(
                    session.states[current],
                    BatchItemState::AuthenticationFailed
                        | BatchItemState::QuotaStopped
                        | BatchItemState::ProviderUnavailable
                ) {
                    ScreenScraperBatchState::cancel_remaining(session);
                }
            }
            if ui.button("Cancel remaining games").clicked() {
                ScreenScraperBatchState::cancel_remaining(session);
            }
        }
        ui.collapsing("Per-game outcomes", |ui| {
            for (item, status) in session.items.iter().zip(&session.states) {
                ui.label(format!("{} — {}", item.title, status.label()));
            }
        });
    });
    if close_session {
        state.session = None;
    }
    if undo_batch {
        let applied = state.applied_items();
        if !applied.is_empty() {
            action = Some(single::ScreenScraperEnrichmentAction::UndoBatch { applied });
        }
    }
    action
}

/// "Undone for 7 of 9 games. Left as they are: A (reason); B (reason)."
fn undo_summary(total: usize, refused: &[String]) -> String {
    if refused.is_empty() {
        return format!("Undone for all {total} games. What this batch applied was put back.");
    }
    format!(
        "Undone for {} of {total} games. {} left as they are: {}.",
        total - refused.len(),
        refused.len(),
        refused.join("; ")
    )
}

pub(crate) fn merge_accepted(
    prior: Option<&AcceptedScreenScraperMetadata>,
    accepted: &AcceptedScreenScraperMetadata,
) -> AcceptedScreenScraperMetadata {
    let mut metadata = ArchiveMetadata::empty();
    if let Some(prior) = prior {
        prior.apply_to(&mut metadata);
    }
    accepted.apply_to(&mut metadata);
    AcceptedScreenScraperMetadata::from_existing(&metadata)
}

pub(crate) fn accepted_field_sources(
    candidate: &ScreenScraperEnrichment,
    accepted: &AcceptedScreenScraperMetadata,
) -> BTreeMap<EnrichmentField, archivefs_core::screenscraper_enrichment::ScreenScraperFieldSource> {
    EnrichmentField::ALL
        .into_iter()
        .filter(|field| accepted.has_field(*field))
        .filter_map(|field| {
            single::field_provenance(candidate, field).map(|source| {
                (
                    field,
                    archivefs_core::screenscraper_enrichment::ScreenScraperFieldSource {
                        provider_record_id: source.provider_record_id.clone(),
                        retrieved_at_unix_seconds: source.retrieved_at_unix_seconds,
                        match_basis: source.match_basis.clone(),
                    },
                )
            })
        })
        .collect()
}

pub(crate) fn show_blue(
    ui: &mut egui::Ui,
    state: &mut ScreenScraperBatchState,
    settings: &ScreenScraperPageState,
) -> Option<single::ScreenScraperEnrichmentAction> {
    show(
        ui,
        state,
        settings,
        &[],
        None,
        &std::collections::HashSet::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::identity_source::screenscraper::{
        EnrichedField, IdentityContribution, MetadataProvenance, ScreenScraperSecret,
    };
    use archivefs_core::screenscraper_enrichment::MAX_EXPLICIT_BATCH_SIZE;

    fn two_game_session() -> BatchSession {
        let item = |archive_id| BatchItem {
            archive_id,
            path: PathBuf::from(format!("/synthetic/{archive_id}.zip")),
            metadata: ArchiveMetadata::empty(),
            title: format!("Game {archive_id}"),
            expected: None,
            prior_receipt: None,
            prior_values: None,
            provider_record_id: None,
        };
        BatchSession {
            items: vec![item(1), item(2)],
            states: vec![BatchItemState::LookingUp, BatchItemState::Pending],
            current: 0,
            started: true,
            cancelled: false,
            reply: None,
            lookup_credentials: None,
            candidate: None,
            candidate_options: Vec::new(),
            choices: [false; 9],
            quota: None,
            requests_used: 1,
            message: None,
            undo_message: None,
            applied_receipts: Default::default(),
            cannot_undo: Default::default(),
        }
    }

    #[test]
    fn batch_limit_is_conservative_and_explicit() {
        assert_eq!(MAX_EXPLICIT_BATCH_SIZE, 25);
    }

    #[test]
    fn states_remain_per_game() {
        assert_ne!(BatchItemState::Applied, BatchItemState::QuotaStopped);
        assert_ne!(BatchItemState::Skipped, BatchItemState::NoResult);
    }

    #[test]
    fn cancellation_discards_queued_candidate_and_blocks_acceptance() {
        let mut state = ScreenScraperBatchState {
            session: Some(Box::new(two_game_session())),
        };
        let (sender, receiver) = mpsc::channel();
        state.session.as_mut().unwrap().reply = Some(receiver);
        sender
            .send((
                Ok(LookupOutcome::Candidates {
                    candidates: vec![ScreenScraperEnrichment {
                        identity_contribution: IdentityContribution::None,
                        provider_game_id: "42".into(),
                        title: None,
                        alternative_title: None,
                        description: None,
                        release_date: None,
                        developer: None,
                        publisher: None,
                        genre: None,
                        players: None,
                        rating: None,
                        region: None,
                        language: None,
                        external_url: None,
                        media_references: Vec::new(),
                    }],
                    quota: None,
                }),
                Instant::now(),
            ))
            .unwrap();
        ScreenScraperBatchState::cancel_remaining(state.session.as_mut().unwrap());
        state.poll();
        let session = state.session.as_ref().unwrap();
        assert!(session.cancelled);
        assert!(session.reply.is_none());
        assert!(session.candidate.is_none());
        assert_eq!(
            session.states,
            vec![BatchItemState::LookingUp, BatchItemState::Pending]
        );
        assert!(!state.mark_applied(
            1,
            archivefs_core::screenscraper_enrichment::ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: "1".into(),
                retrieved_at_unix_seconds: 0,
                match_basis: "test".into(),
                before: Default::default(),
                accepted: Default::default(),
                media_reference_count: 0,
                field_sources: Default::default(),
            }
        ));
        assert_eq!(state.session.as_ref().unwrap().current, 0);
    }

    fn credentials(secret: &str) -> ScreenScraperCredentials {
        ScreenScraperCredentials::new(
            "fixture-developer",
            ScreenScraperSecret::parse(secret).unwrap(),
            None,
            None,
        )
        .unwrap()
    }

    fn daily_quota(used: Option<u64>, limit: Option<u64>) -> QuotaSnapshot {
        QuotaSnapshot {
            requests_today: used,
            negative_requests_today: None,
            max_requests_per_minute: None,
            max_requests_per_day: limit,
            max_negative_requests_per_day: None,
            max_threads: None,
        }
    }

    #[test]
    fn fresh_matched_exhausted_quota_stops_before_next_request() {
        let credentials = credentials("fixture-secret");
        let mut session = two_game_session();
        session.current = 1;
        session.quota = Some(ObservedQuota {
            snapshot: daily_quota(Some(25), Some(25)),
            observed_at: Instant::now(),
            credentials: credentials.clone(),
        });
        ScreenScraperBatchState::begin_current(&mut session, credentials);
        assert_eq!(session.states[1], BatchItemState::QuotaStopped);
        assert!(session.cancelled);
        assert!(session.reply.is_none());
        assert_eq!(session.requests_used, 1);
    }

    #[test]
    fn provider_daily_quota_response_stops_next_lookup_without_dispatch() {
        let credentials = credentials("fixture-secret");
        let mut state = ScreenScraperBatchState {
            session: Some(Box::new(two_game_session())),
        };
        let (sender, receiver) = mpsc::channel();
        let session = state.session.as_mut().unwrap();
        session.reply = Some(receiver);
        session.lookup_credentials = Some(credentials.clone());
        sender
            .send((
                Ok(LookupOutcome::NoResult {
                    quota: Some(daily_quota(Some(25), Some(25))),
                }),
                Instant::now(),
            ))
            .unwrap();
        state.poll();
        let session = state.session.as_mut().unwrap();
        assert_eq!(session.states[0], BatchItemState::NoResult);
        ScreenScraperBatchState::advance(session);
        ScreenScraperBatchState::begin_current(session, credentials);
        assert_eq!(session.states[1], BatchItemState::QuotaStopped);
        assert!(session.cancelled);
        assert_eq!(session.requests_used, 1);
    }

    #[test]
    fn stale_incomplete_or_other_account_quota_does_not_preflight_refuse() {
        let current_credentials = credentials("fixture-secret");
        let now = Instant::now();
        let mut observed = ObservedQuota {
            snapshot: daily_quota(Some(25), Some(25)),
            observed_at: now - QUOTA_PREFLIGHT_MAX_AGE - Duration::from_secs(1),
            credentials: current_credentials.clone(),
        };
        assert!(!observed.daily_limit_exhausted_for(&current_credentials, now));
        observed.observed_at = now;
        observed.snapshot = daily_quota(Some(25), None);
        assert!(!observed.daily_limit_exhausted_for(&current_credentials, now));
        observed.snapshot = daily_quota(None, Some(25));
        assert!(!observed.daily_limit_exhausted_for(&current_credentials, now));
        observed.snapshot = daily_quota(Some(25), Some(25));
        assert!(!observed.daily_limit_exhausted_for(&credentials("different-secret"), now));
    }

    #[test]
    fn blue_acceptance_preserves_unselected_saved_fields() {
        let prior = AcceptedScreenScraperMetadata {
            synopsis: Some("Earlier description".into()),
            genre: Some("Adventure".into()),
            ..Default::default()
        };
        let accepted = AcceptedScreenScraperMetadata {
            genre: Some("Puzzle".into()),
            ..Default::default()
        };
        let merged = merge_accepted(Some(&prior), &accepted);
        assert_eq!(merged.synopsis.as_deref(), Some("Earlier description"));
        assert_eq!(merged.genre.as_deref(), Some("Puzzle"));
    }

    #[test]
    fn accepted_fields_keep_distinct_candidate_match_basis() {
        let field = |value: &str, basis: &str| EnrichedField {
            value: value.into(),
            provenance: MetadataProvenance {
                provider: "ScreenScraper",
                provider_record_id: "42".into(),
                retrieved_at_unix_seconds: 100,
                match_basis: basis.into(),
            },
        };
        let candidate = ScreenScraperEnrichment {
            identity_contribution: IdentityContribution::None,
            provider_game_id: "42".into(),
            title: Some(field("Game", "search result")),
            alternative_title: None,
            description: Some(field("Description", "provider description")),
            release_date: None,
            developer: None,
            publisher: None,
            genre: None,
            players: None,
            rating: None,
            region: None,
            language: None,
            external_url: None,
            media_references: Vec::new(),
        };
        let accepted = AcceptedScreenScraperMetadata {
            title: Some("Game".into()),
            synopsis: Some("Description".into()),
            ..Default::default()
        };
        let sources = accepted_field_sources(&candidate, &accepted);
        assert_eq!(sources.len(), 2);
        assert_eq!(
            sources[&EnrichmentField::Title].match_basis,
            "search result"
        );
        assert_eq!(
            sources[&EnrichmentField::Synopsis].match_basis,
            "provider description"
        );
    }

    /// A partly done undo says how many, and names each game left as it is.
    #[test]
    fn a_partly_undone_batch_says_how_many_and_which() {
        assert_eq!(
            undo_summary(3, &[]),
            "Undone for all 3 games. What this batch applied was put back."
        );
        let text = undo_summary(
            9,
            &[
                "Game A (The metadata has changed since that Apply, so nothing was undone.)".into(),
                "Game B (This metadata was applied before Undo existed, so it cannot be undone here.)".into(),
            ],
        );
        assert!(
            text.starts_with("Undone for 7 of 9 games. 2 left as they are: Game A"),
            "{text}"
        );
        assert!(text.contains("Game B"));
    }

    /// The batch keeps each game's own receipt; after an Undo that restored one
    /// game and refused the other (a newer change), the counts, the states and
    /// the sentence say exactly that, by number and by name.
    #[test]
    fn batch_undo_outcome_is_kept_per_game_with_the_receipts() {
        let receipt =
            |id: &str| archivefs_core::screenscraper_enrichment::ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: id.into(),
                retrieved_at_unix_seconds: 0,
                match_basis: "test".into(),
                before: Default::default(),
                accepted: Default::default(),
                media_reference_count: 0,
                field_sources: Default::default(),
            };
        let mut state = ScreenScraperBatchState {
            session: Some(Box::new(two_game_session())),
        };
        {
            let session = state.session.as_mut().unwrap();
            session.states = vec![BatchItemState::Pending, BatchItemState::Pending];
            session.current = 0;
        }
        assert!(state.mark_applied(1, receipt("a")));
        assert!(state.mark_applied(2, receipt("b")));
        let applied = state.applied_items();
        assert_eq!(applied.len(), 2);
        assert_eq!(applied[1].1.provider_record_id, "b");
        // Game 1 restored, game 2 refused because a newer change exists.
        state.finish_undo(&[
            (1, Ok(())),
            (
                2,
                Err("This is no longer the change you are undoing.".into()),
            ),
        ]);
        let session = state.session.as_ref().unwrap();
        assert_eq!(session.states[0], BatchItemState::Undone);
        assert_eq!(session.states[1], BatchItemState::Applied);
        let note = session.undo_message.as_deref().unwrap();
        assert!(
            note.starts_with("Undone for 1 of 2 games. 1 left as they are: "),
            "{note}"
        );
        assert!(note.contains("no longer the change"), "{note}");
        // That refusal is final: the button is not offered for it again.
        assert!(state.applied_items().is_empty());
        assert_eq!(session.states[1], BatchItemState::Applied);
    }

    fn receipt_for_test(id: &str) -> ScreenScraperEnrichmentReceipt {
        ScreenScraperEnrichmentReceipt {
            undo: None,
            provider: "ScreenScraper".into(),
            provider_record_id: id.into(),
            retrieved_at_unix_seconds: 0,
            match_basis: "test".into(),
            before: Default::default(),
            accepted: Default::default(),
            media_reference_count: 0,
            field_sources: Default::default(),
        }
    }

    /// Two games with the same title are told apart in the sentence by their
    /// file name; a title that is alone stays as the title.
    #[test]
    fn games_with_the_same_title_are_named_by_file_too() {
        let mut state = ScreenScraperBatchState {
            session: Some(Box::new(two_game_session())),
        };
        {
            let session = state.session.as_mut().unwrap();
            session.items[1].title = session.items[0].title.clone();
            session.states = vec![BatchItemState::Pending, BatchItemState::Pending];
        }
        assert!(state.mark_applied(1, receipt_for_test("a")));
        assert!(state.mark_applied(2, receipt_for_test("b")));
        let refusal = "This is no longer the change you are undoing.".to_string();
        state.finish_undo(&[(1, Err(refusal.clone())), (2, Err(refusal))]);
        let note = state
            .session
            .as_ref()
            .unwrap()
            .undo_message
            .clone()
            .unwrap();
        assert!(note.contains("Game 1 [1.zip]"), "{note}");
        assert!(note.contains("Game 1 [2.zip]"), "{note}");
    }

    /// The batch's Undo button is offered only where an Undo can still work:
    /// a final refusal takes the game out of its count; a failure that may be
    /// temporary keeps it.
    #[test]
    fn the_undo_button_is_not_offered_again_for_a_final_refusal() {
        let mut state = ScreenScraperBatchState {
            session: Some(Box::new(two_game_session())),
        };
        state.session.as_mut().unwrap().states = vec![BatchItemState::Pending; 2];
        assert!(state.mark_applied(1, receipt_for_test("a")));
        assert!(state.mark_applied(2, receipt_for_test("b")));
        assert_eq!(state.applied_items().len(), 2);
        state.finish_undo(&[
            (
                1,
                Err("The metadata has changed since that Apply, so nothing was undone.".into()),
            ),
            (
                2,
                Err("The database could not be written (disk busy).".into()),
            ),
        ]);
        let left = state.applied_items();
        assert_eq!(left.len(), 1, "only the temporary failure is offered again");
        assert_eq!(left[0].0, 2);
        for reason in [
            "There is no earlier step to go back to for this game.",
            "This is no longer the change you are undoing (it was undone, or a newer change was made), so nothing was undone.",
            "This metadata was applied before Undo existed, so it cannot be undone here.",
            "The metadata has changed since that Apply, so nothing was undone.",
        ] {
            assert!(refusal_is_final(reason), "{reason}");
        }
        assert!(!refusal_is_final(
            "The database could not be written (disk busy)."
        ));
    }
}
