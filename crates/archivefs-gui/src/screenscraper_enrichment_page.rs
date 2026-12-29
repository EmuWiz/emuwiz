//! Explicit, single-game ScreenScraper enrichment review.
//!
//! Search is started only by the user from the selected-game action panel.
//! Candidates remain candidates until the user chooses one, and every field
//! is independently accepted or kept. No artwork is fetched and no identity
//! evidence is touched.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use archivefs_core::identity_source::screenscraper::{
    LookupKind, LookupOutcome, ScreenScraperClient, ScreenScraperConfig, ScreenScraperCredentials,
    ScreenScraperEnrichment, ScreenScraperError, ScreenScraperLookup,
};
use archivefs_core::screenscraper_enrichment::{
    AcceptedScreenScraperMetadata, EnrichmentField, ScreenScraperEnrichmentReceipt,
};
use archivefs_core::{ArchiveMetadata, ArchiveRecord};
use eframe::egui;

use crate::screenscraper_page::ScreenScraperPageState;
use crate::ui::components as widgets;

/// What a lookup needs to know about one game: where it is, its name, and the
/// values it already has. Built from a live record, or from the library row
/// when the window holds no live records (the Blue window never loads them).
/// Nothing here is sent as it is: the request still carries only the title,
/// region and file name.
#[derive(Debug, Clone)]
pub(crate) struct EnrichmentSubject {
    pub(crate) path: PathBuf,
    pub(crate) display_name: String,
    pub(crate) metadata: ArchiveMetadata,
}

impl EnrichmentSubject {
    pub(crate) fn from_record(record: &ArchiveRecord) -> Self {
        Self {
            path: record.mount_plan.archive.path.clone(),
            display_name: record.identity.display_name.clone(),
            metadata: record.metadata.clone(),
        }
    }

    /// From a library row: its path and the name it shows. What the game
    /// already has is only what the person accepted earlier (nothing else is
    /// stored per game), so a provider value never silently replaces it.
    pub(crate) fn from_library_row(
        path: PathBuf,
        title: &str,
        existing: Option<
            &archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment,
        >,
    ) -> Self {
        // Only what was stored as accepted counts as "existing": the title a
        // row shows may be a guess from the file name, and the receipt's
        // "before" (what Undo restores) must never record a guess as stored.
        // The name is still what the search uses (`lookup_for`).
        let mut metadata = ArchiveMetadata::empty();
        if let Some(existing) = existing {
            let values = &existing.values;
            metadata.synopsis = values.synopsis.clone();
            metadata.developer = values.developer.clone();
            metadata.publisher = values.publisher.clone();
            metadata.genre = values.genre.clone();
            metadata.players = values.players.clone();
            metadata.region = values.region.clone();
            metadata.languages = values.languages.clone();
            metadata.release_year = values.release_year;
            metadata.title = values.title.clone();
        }
        Self {
            path,
            display_name: title.to_owned(),
            metadata,
        }
    }
}

/// A look that finds nothing ends here, with a way on.
const NOTHING_FOUND: &str = "ScreenScraper found nothing for this game. The library is unchanged. Check the game's name in Details, or try again later.";

// One short-lived UI message: boxing the receipt would only add `Box::new`
// at each end of a value that is built and consumed in the same frame.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub(crate) enum ScreenScraperEnrichmentAction {
    Apply {
        archive_id: i64,
        values: AcceptedScreenScraperMetadata,
        receipt: ScreenScraperEnrichmentReceipt,
    },
    /// Put back what the last Apply for this game replaced.
    /// Put back the change `receipt` (the one on screen) made.
    Undo {
        archive_id: i64,
        receipt: ScreenScraperEnrichmentReceipt,
    },
    /// Put back the change each game's batch Apply made: every entry carries
    /// the receipt that Apply returned, so a newer change is never taken back.
    UndoBatch {
        applied: Vec<(i64, ScreenScraperEnrichmentReceipt)>,
    },
}

/// The game and its earlier accepted metadata as they were when the look-up
/// started: the write is refused if either is no longer what the person saw.
#[derive(Debug, Clone)]
pub(crate) struct LookedUp {
    pub(crate) archive: archivefs_core::PersistedArchive,
    pub(crate) prior:
        Option<archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
}

#[derive(Debug)]
enum WorkflowView {
    Idle,
    Searching {
        path: PathBuf,
    },
    Candidates {
        path: PathBuf,
        candidates: Vec<ScreenScraperEnrichment>,
        quota: Option<String>,
    },
    Review {
        path: PathBuf,
        candidate: Box<ScreenScraperEnrichment>,
        choices: [bool; 9],
    },
    Applied,
    Error(String),
}

pub(crate) struct ScreenScraperEnrichmentState {
    view: WorkflowView,
    reply: Option<Receiver<Result<LookupOutcome, ScreenScraperError>>>,
    pub(crate) looked_up: Option<LookedUp>,
    pub(crate) batch: crate::screenscraper_batch_enrichment_page::ScreenScraperBatchState,
}

impl Default for ScreenScraperEnrichmentState {
    fn default() -> Self {
        Self {
            view: WorkflowView::Idle,
            reply: None,
            looked_up: None,
            batch: Default::default(),
        }
    }
}

impl ScreenScraperEnrichmentState {
    pub(crate) fn is_running(&self) -> bool {
        self.reply.is_some()
    }

    pub(crate) fn mark_applied(&mut self) {
        self.view = WorkflowView::Applied;
    }

    /// A refused or failed write is told on the page itself, beside the button.
    pub(crate) fn mark_failed_for(&mut self, message: String) {
        self.view = WorkflowView::Error(message);
    }

    /// Back to the start after an Undo.
    pub(crate) fn mark_undone(&mut self) {
        self.view = WorkflowView::Idle;
    }

    fn start(
        &mut self,
        archive: Option<&archivefs_core::PersistedArchive>,
        record: &EnrichmentSubject,
        settings: &ScreenScraperPageState,
        existing: Option<
            &archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment,
        >,
    ) {
        self.looked_up = archive.map(|archive| LookedUp {
            archive: archive.clone(),
            prior: existing.cloned(),
        });
        self.begin_search(
            record,
            settings.credentials(),
            existing.map(|item| item.receipt.provider_record_id.as_str()),
        );
    }

    pub(crate) fn mark_applied_for(
        &mut self,
        archive_id: i64,
        stored: ScreenScraperEnrichmentReceipt,
    ) {
        if !self.batch.mark_applied(archive_id, stored) {
            self.mark_applied();
        }
    }

    fn poll(&mut self) {
        let Some(reply) = self.reply.take() else {
            return;
        };
        match reply.try_recv() {
            Ok(Ok(LookupOutcome::Candidates { candidates, quota })) => {
                let path = match &self.view {
                    WorkflowView::Searching { path } => path.clone(),
                    _ => return,
                };
                self.view = if candidates.is_empty() {
                    WorkflowView::Error(NOTHING_FOUND.into())
                } else {
                    WorkflowView::Candidates {
                        path,
                        candidates,
                        quota: quota.map(|q| format!("{:?}", q)),
                    }
                };
            }
            Ok(Ok(LookupOutcome::NoResult { .. })) => {
                self.view = WorkflowView::Error(NOTHING_FOUND.into());
            }
            Ok(Err(error)) => self.view = WorkflowView::Error(public_error(&error)),
            Err(TryRecvError::Empty) => self.reply = Some(reply),
            Err(TryRecvError::Disconnected) => {
                self.view = WorkflowView::Error("The metadata request ended unexpectedly.".into())
            }
        }
    }

    fn begin_search(
        &mut self,
        record: &EnrichmentSubject,
        credentials: Option<ScreenScraperCredentials>,
        provider_record_id: Option<&str>,
    ) {
        let Some(credentials) = credentials else {
            self.view = WorkflowView::Error(
                "Configure ScreenScraper credentials in Settings › Metadata Providers first."
                    .into(),
            );
            return;
        };
        let path = record.path.clone();
        // Nothing about a linked game outside the game folders is sent
        // unless its link is authorised for online lookups. Answered off
        // this thread (asked ahead when the page is shown).
        if let Err(reason) = crate::online_permission::online_allowed(&path) {
            self.view = WorkflowView::Error(reason);
            return;
        }
        let lookup = lookup_for(record);
        let (sender, receiver) = mpsc::channel();
        self.view = WorkflowView::Searching { path };
        self.reply = Some(receiver);
        let lookup_kind = provider_record_id
            .and_then(|value| value.parse::<u64>().ok())
            .map_or(LookupKind::Search, |game_id| LookupKind::GameById {
                game_id,
            });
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
            let result = client.lookup(lookup_kind, &lookup);
            archivefs_core::metadata_engine::limiter::note_screenscraper_answer(&result);
            let _ = sender.send(result);
        });
    }
}

/// What leaves the computer: the title, the region and the file's own name.
/// Never the folder it is in, never a path.
pub(crate) fn lookup_for(subject: &EnrichmentSubject) -> ScreenScraperLookup {
    ScreenScraperLookup {
        title: subject
            .metadata
            .title
            .clone()
            .or_else(|| Some(subject.display_name.clone())),
        region: subject.metadata.region.clone(),
        rom_name: subject
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned),
        ..ScreenScraperLookup::default()
    }
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    state: &mut ScreenScraperEnrichmentState,
    settings: &ScreenScraperPageState,
    record: &EnrichmentSubject,
    archive_id: i64,
    archive: Option<&archivefs_core::PersistedArchive>,
    existing: Option<&archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
) -> Option<ScreenScraperEnrichmentAction> {
    state.poll();
    // Asked ahead, off this thread, so a click finds the answer ready.
    let _ = crate::online_permission::online_answer(&record.path);
    let mut action = None;
    let mut next_view = None;
    ui.add_space(6.0);
    widgets::section_header(
        ui,
        "Metadata enrichment",
        Some("Optional ScreenScraper suggestions. Identity is unchanged."),
    );
    match &mut state.view {
        WorkflowView::Idle => {
            if widgets::action_button(
                ui,
                "Enrich metadata",
                widgets::ActionStyle::Secondary,
                state.reply.is_none() && archive_id != 0,
            )
            .clicked()
            {
                state.start(archive, record, settings, existing);
            }
        }
        WorkflowView::Applied => {
            widgets::banner(
                ui,
                "Metadata applied",
                "The selected fields were saved. Identity and source files were not changed.",
                widgets::StatusTone::Success,
            );
            if widgets::action_button(
                ui,
                "Enrich metadata",
                widgets::ActionStyle::Secondary,
                state.reply.is_none() && archive_id != 0,
            )
            .clicked()
            {
                state.start(archive, record, settings, existing);
            }
        }
        WorkflowView::Error(message) => {
            widgets::banner(
                ui,
                "Metadata enrichment",
                message,
                widgets::StatusTone::Warning,
            );
            if widgets::action_button(
                ui,
                "Enrich metadata",
                widgets::ActionStyle::Secondary,
                state.reply.is_none() && archive_id != 0,
            )
            .clicked()
            {
                state.start(archive, record, settings, existing);
            }
        }
        WorkflowView::Searching { .. } => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Searching ScreenScraper…");
            });
        }
        WorkflowView::Candidates {
            path,
            candidates,
            quota,
        } => {
            ui.label(format!("ScreenScraper found {} metadata candidate(s). Choose one to review; none is accepted automatically.", candidates.len()));
            if let Some(quota) = quota {
                ui.weak(format!("Provider quota: {quota}"));
            }
            for (index, candidate) in candidates.iter().enumerate() {
                let title = candidate
                    .title
                    .as_ref()
                    .map(|field| field.value.as_str())
                    .unwrap_or("Untitled provider result");
                let id = &candidate.provider_game_id;
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!("Metadata candidate {}", index + 1));
                    ui.label(title);
                    ui.weak(format!("Provider ID {id}"));
                    if ui.button("Review").clicked() {
                        let choices = default_choices(candidate, &record.metadata);
                        next_view = Some(WorkflowView::Review {
                            path: path.clone(),
                            candidate: Box::new(candidate.clone()),
                            choices,
                        });
                    }
                });
            }
        }
        WorkflowView::Review {
            path,
            candidate,
            choices,
        } => {
            ui.label("Review the proposed changes before applying them. Keep existing values unless you explicitly select a provider value.");
            ui.label(format!("Provider result: {}", candidate.provider_game_id));
            egui::Grid::new("screenscraper_enrichment_diff")
                .num_columns(4)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Field");
                    ui.strong("Existing");
                    ui.strong("ScreenScraper");
                    ui.strong("Use provider");
                    ui.end_row();
                    for (index, field) in EnrichmentField::ALL.into_iter().enumerate() {
                        let provider = field_value(candidate, field);
                        if provider.is_none() {
                            continue;
                        }
                        ui.label(field.label());
                        ui.label(existing_value(&record.metadata, field).unwrap_or("(empty)"));
                        ui.label(provider.unwrap_or("(empty)"));
                        ui.checkbox(&mut choices[index], "Use");
                        ui.end_row();
                    }
                });
            ui.label("Identity is unchanged. Media references are retained as provider references only; artwork is not downloaded.");
            ui.horizontal(|ui| {
                if ui.button("Back to candidates").clicked() {
                    // Preserve a reviewable state without silently applying.
                    next_view = Some(WorkflowView::Candidates {
                        path: path.clone(),
                        candidates: vec![candidate.as_ref().clone()],
                        quota: None,
                    });
                }
                // Only ticked fields change; everything already stored stays,
                // and with nothing ticked there is nothing to apply.
                let prior = state
                    .looked_up
                    .as_ref()
                    .map(|looked_up| looked_up.prior.as_ref())
                    .unwrap_or(existing);
                let proposal = build_apply(candidate, choices, prior, &record.metadata);
                if widgets::action_button(
                    ui,
                    "Apply selected fields",
                    widgets::ActionStyle::Primary,
                    proposal.is_some(),
                )
                .clicked()
                    && let Some((values, receipt)) = proposal
                {
                    action = Some(ScreenScraperEnrichmentAction::Apply {
                        archive_id,
                        values,
                        receipt,
                    });
                }
            });
        }
    }
    if let Some(next_view) = next_view {
        state.view = next_view;
    }
    // Keep the compiler honest about the selected path being part of the
    // session identity; it also prevents a result for another selection from
    // being presented as this game.
    if let WorkflowView::Review { path, .. } | WorkflowView::Candidates { path, .. } = &state.view
        && path != &record.path
    {
        state.view = WorkflowView::Idle;
    }
    if let Some(existing) = existing {
        ui.weak(format!(
            "Last accepted ScreenScraper metadata: provider record {}.",
            existing.receipt.provider_record_id
        ));
        let can_undo = existing.receipt.undo.is_some()
            && archive_id != 0
            && state.reply.is_none()
            && matches!(
                state.view,
                WorkflowView::Idle | WorkflowView::Applied | WorkflowView::Error(_)
            );
        if can_undo
            && widgets::action_button(
                ui,
                "Undo the last change",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked()
        {
            action = Some(ScreenScraperEnrichmentAction::Undo {
                archive_id,
                receipt: existing.receipt.clone(),
            });
        }
        if can_undo {
            ui.weak("Undoes the last Apply only, one step.");
        }
    }
    action
}

/// What Apply would store: the ticked provider fields merged into what is
/// already stored (nothing already stored is dropped), with the receipt.
/// `None` when no field is ticked.
pub(crate) fn build_apply(
    candidate: &ScreenScraperEnrichment,
    choices: &[bool; 9],
    prior: Option<&archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
    before: &ArchiveMetadata,
) -> Option<(
    AcceptedScreenScraperMetadata,
    ScreenScraperEnrichmentReceipt,
)> {
    let accepted = selected_values(candidate, choices);
    let provenance = EnrichmentField::ALL
        .into_iter()
        .find(|field| accepted.has_field(*field))
        .and_then(|field| field_provenance(candidate, field))?;
    let values = crate::screenscraper_batch_enrichment_page::merge_accepted(
        prior.map(|item| &item.values),
        &accepted,
    );
    let mut field_sources = archivefs_core::screenscraper_enrichment::retained_field_sources(
        prior.map(|item| &item.values),
        prior.map(|item| &item.receipt),
        &accepted,
    );
    field_sources.extend(
        crate::screenscraper_batch_enrichment_page::accepted_field_sources(candidate, &accepted),
    );
    let receipt = ScreenScraperEnrichmentReceipt {
        undo: None,
        provider: "ScreenScraper".into(),
        provider_record_id: candidate.provider_game_id.clone(),
        retrieved_at_unix_seconds: provenance.retrieved_at_unix_seconds,
        match_basis: provenance.match_basis.clone(),
        before: AcceptedScreenScraperMetadata::from_existing(before),
        accepted,
        media_reference_count: candidate.media_references.len(),
        field_sources,
    };
    Some((values, receipt))
}

pub(crate) fn default_choices(
    candidate: &ScreenScraperEnrichment,
    current: &ArchiveMetadata,
) -> [bool; 9] {
    EnrichmentField::ALL.map(|field| {
        existing_value(current, field).is_none() && field_value(candidate, field).is_some()
    })
}

pub(crate) fn existing_value(metadata: &ArchiveMetadata, field: EnrichmentField) -> Option<&str> {
    match field {
        EnrichmentField::Title => metadata.title.as_deref(),
        EnrichmentField::Synopsis => metadata.synopsis.as_deref(),
        EnrichmentField::Developer => metadata.developer.as_deref(),
        EnrichmentField::Publisher => metadata.publisher.as_deref(),
        EnrichmentField::Genre => metadata.genre.as_deref(),
        EnrichmentField::Players => metadata.players.as_deref(),
        EnrichmentField::Region => metadata.region.as_deref(),
        EnrichmentField::Languages => metadata.languages.as_ref().map(|_| "(set)"),
        EnrichmentField::ReleaseYear => metadata.release_year.map(|_| "(set)"),
    }
}

pub(crate) fn field_value(
    candidate: &ScreenScraperEnrichment,
    field: EnrichmentField,
) -> Option<&str> {
    match field {
        EnrichmentField::Title => candidate.title.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Synopsis => candidate.description.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Developer => candidate.developer.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Publisher => candidate.publisher.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Genre => candidate.genre.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Players => candidate.players.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Region => candidate.region.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::Languages => candidate.language.as_ref().map(|v| v.value.as_str()),
        EnrichmentField::ReleaseYear => candidate.release_date.as_ref().map(|v| v.value.as_str()),
    }
}

pub(crate) fn selected_values(
    candidate: &ScreenScraperEnrichment,
    choices: &[bool; 9],
) -> AcceptedScreenScraperMetadata {
    let value = |field| field_value(candidate, field).map(str::to_owned);
    let languages = value(EnrichmentField::Languages).map(|value| {
        value
            .split(',')
            .map(|part| part.trim().to_owned())
            .filter(|part| !part.is_empty())
            .collect()
    });
    let release_year = value(EnrichmentField::ReleaseYear)
        .and_then(|value| value.get(0..4).and_then(|year| year.parse().ok()));
    AcceptedScreenScraperMetadata {
        title: choices[0].then(|| value(EnrichmentField::Title)).flatten(),
        synopsis: choices[1]
            .then(|| value(EnrichmentField::Synopsis))
            .flatten(),
        developer: choices[2]
            .then(|| value(EnrichmentField::Developer))
            .flatten(),
        publisher: choices[3]
            .then(|| value(EnrichmentField::Publisher))
            .flatten(),
        genre: choices[4].then(|| value(EnrichmentField::Genre)).flatten(),
        players: choices[5]
            .then(|| value(EnrichmentField::Players))
            .flatten(),
        region: choices[6].then(|| value(EnrichmentField::Region)).flatten(),
        languages: choices[7].then_some(languages).flatten(),
        release_year: choices[8].then_some(release_year).flatten(),
    }
}

pub(crate) fn field_provenance(
    candidate: &ScreenScraperEnrichment,
    field: EnrichmentField,
) -> Option<&archivefs_core::identity_source::screenscraper::MetadataProvenance> {
    let value = match field {
        EnrichmentField::Title => candidate.title.as_ref(),
        EnrichmentField::Synopsis => candidate.description.as_ref(),
        EnrichmentField::Developer => candidate.developer.as_ref(),
        EnrichmentField::Publisher => candidate.publisher.as_ref(),
        EnrichmentField::Genre => candidate.genre.as_ref(),
        EnrichmentField::Players => candidate.players.as_ref(),
        EnrichmentField::Region => candidate.region.as_ref(),
        EnrichmentField::Languages => candidate.language.as_ref(),
        EnrichmentField::ReleaseYear => candidate.release_date.as_ref(),
    };
    value.map(|value| &value.provenance)
}

pub(crate) fn public_error(error: &ScreenScraperError) -> String {
    match error {
        ScreenScraperError::Authentication { .. } => {
            "ScreenScraper rejected the credentials. The library is unchanged.".into()
        }
        ScreenScraperError::QuotaExhausted { .. } => {
            "ScreenScraper quota is exhausted. The library is unchanged.".into()
        }
        ScreenScraperError::Network { .. } => {
            "ScreenScraper is unavailable offline. The library is unchanged.".into()
        }
        _ => format!(
            "ScreenScraper could not provide metadata ({error:?}). The library is unchanged."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_row_stands_in_for_the_live_record() {
        let subject = EnrichmentSubject::from_library_row(
            PathBuf::from("/private/Alice/Games/Super Example (USA).sfc"),
            "Super Example",
            None,
        );
        assert_eq!(subject.display_name, "Super Example");
        // The shown name is not "stored": the receipt's "before" stays empty.
        assert_eq!(subject.metadata.title, None);
        let before =
            archivefs_core::screenscraper_enrichment::AcceptedScreenScraperMetadata::from_existing(
                &subject.metadata,
            );
        assert_eq!(before, Default::default());
    }

    /// What was accepted before is what the game already has: a provider
    /// value is not ticked over it, and the receipt's "before" holds it.
    #[test]
    fn what_was_accepted_before_is_kept_by_default() {
        use archivefs_core::screenscraper_enrichment::{
            AcceptedScreenScraperMetadata, PersistedScreenScraperEnrichment,
            ScreenScraperEnrichmentReceipt,
        };
        let values = AcceptedScreenScraperMetadata {
            developer: Some("Earlier Dev".into()),
            ..Default::default()
        };
        let existing = PersistedScreenScraperEnrichment {
            archive_id: 3,
            values: values.clone(),
            receipt: ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: "1".into(),
                retrieved_at_unix_seconds: 0,
                match_basis: "test".into(),
                before: Default::default(),
                accepted: values,
                media_reference_count: 0,
                field_sources: Default::default(),
            },
        };
        let subject = EnrichmentSubject::from_library_row(
            PathBuf::from("/x/Game.sfc"),
            "Game",
            Some(&existing),
        );
        assert_eq!(subject.metadata.developer.as_deref(), Some("Earlier Dev"));
        let before = AcceptedScreenScraperMetadata::from_existing(&subject.metadata);
        assert_eq!(before.developer.as_deref(), Some("Earlier Dev"));
    }

    /// The request carries the title, the region and the file's own name:
    /// no path, and no folder name of the person.
    #[test]
    fn the_lookup_sends_no_path_and_no_folder_name() {
        let subject = EnrichmentSubject::from_library_row(
            PathBuf::from("/private/Alice/Games/Super Example (USA).sfc"),
            "Super Example",
            None,
        );
        let lookup = lookup_for(&subject);
        let sent = format!("{lookup:?}");
        assert!(
            !sent.contains("Alice") && !sent.contains("/private"),
            "{sent}"
        );
        assert_eq!(lookup.rom_name.as_deref(), Some("Super Example (USA).sfc"));
        assert_eq!(lookup.title.as_deref(), Some("Super Example"));
    }

    /// A look that finds nothing ends in a sentence with a way on.
    #[test]
    fn nothing_found_says_what_to_do_next() {
        assert!(NOTHING_FOUND.contains("try again") || NOTHING_FOUND.contains("Check"));
        assert!(NOTHING_FOUND.contains("unchanged"));
    }
    use archivefs_core::identity_source::screenscraper::{
        EnrichedField, IdentityContribution, MetadataProvenance,
    };

    fn candidate() -> ScreenScraperEnrichment {
        let field = |value: &str| EnrichedField {
            value: value.into(),
            provenance: MetadataProvenance {
                provider: "ScreenScraper",
                provider_record_id: "7".into(),
                retrieved_at_unix_seconds: 9,
                match_basis: "search".into(),
            },
        };
        ScreenScraperEnrichment {
            identity_contribution: IdentityContribution::None,
            provider_game_id: "7".into(),
            title: Some(field("Provider title")),
            alternative_title: None,
            description: Some(field("Description")),
            release_date: Some(field("1998-01-01")),
            developer: Some(field("Developer")),
            publisher: None,
            genre: None,
            players: None,
            rating: None,
            region: Some(field("Europe")),
            language: Some(field("English,French")),
            external_url: None,
            media_references: Vec::new(),
        }
    }

    #[test]
    fn empty_fields_default_to_provider_and_existing_fields_default_to_keep() {
        let mut current = ArchiveMetadata::empty();
        current.title = Some("Local title".into());
        let choices = default_choices(&candidate(), &current);
        assert!(
            !choices[0],
            "stronger existing title is not silently replaced"
        );
        assert!(choices[1], "an empty description may be explicitly filled");
        assert!(choices[8], "a missing year may be explicitly filled");
    }

    #[test]
    fn selected_fields_are_the_only_values_in_the_apply_proposal() {
        let values = selected_values(
            &candidate(),
            &[false, true, false, false, false, false, false, true, false],
        );
        assert_eq!(values.title, None);
        assert_eq!(values.synopsis.as_deref(), Some("Description"));
        assert_eq!(
            values.languages,
            Some(vec!["English".into(), "French".into()])
        );
        assert_eq!(values.region, None);
    }

    #[test]
    fn titleless_candidate_keeps_accepted_field_provenance() {
        let mut candidate = candidate();
        candidate.title = None;
        let values = selected_values(
            &candidate,
            &[false, true, false, false, false, false, false, false, false],
        );
        assert!(values.has_field(EnrichmentField::Synopsis));
        let provenance = field_provenance(&candidate, EnrichmentField::Synopsis).unwrap();
        assert_eq!(provenance.retrieved_at_unix_seconds, 9);
        assert_eq!(provenance.match_basis, "search");
    }

    /// Applying a second time keeps what the first stored: only the ticked
    /// field is added; with nothing ticked there is nothing to apply.
    #[test]
    fn a_second_apply_keeps_what_is_stored_and_needs_a_ticked_field() {
        use archivefs_core::screenscraper_enrichment::{
            PersistedScreenScraperEnrichment, ScreenScraperEnrichmentReceipt,
        };
        let stored = AcceptedScreenScraperMetadata {
            developer: Some("Earlier Dev".into()),
            genre: Some("Puzzle".into()),
            synopsis: Some("Earlier text".into()),
            ..Default::default()
        };
        let prior = PersistedScreenScraperEnrichment {
            archive_id: 3,
            values: stored.clone(),
            receipt: ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: "1".into(),
                retrieved_at_unix_seconds: 1,
                match_basis: "old".into(),
                before: Default::default(),
                accepted: stored.clone(),
                media_reference_count: 0,
                field_sources: Default::default(),
            },
        };
        let mut found = candidate();
        found.players = Some(EnrichedField {
            value: "2".into(),
            provenance: MetadataProvenance {
                provider: "ScreenScraper",
                provider_record_id: "7".into(),
                retrieved_at_unix_seconds: 9,
                match_basis: "search".into(),
            },
        });
        let before =
            EnrichmentSubject::from_library_row(PathBuf::from("/x/G.sfc"), "G", Some(&prior))
                .metadata;
        let only_players = [false, false, false, false, false, true, false, false, false];
        let (values, receipt) = build_apply(&found, &only_players, Some(&prior), &before).unwrap();
        // What is stored after this Apply: the earlier three plus players.
        assert_eq!(values.developer.as_deref(), Some("Earlier Dev"));
        assert_eq!(values.genre.as_deref(), Some("Puzzle"));
        assert_eq!(values.synopsis.as_deref(), Some("Earlier text"));
        assert_eq!(values.players.as_deref(), Some("2"));
        // The receipt names the new field's provider and keeps the old sources.
        assert_eq!(receipt.accepted.players.as_deref(), Some("2"));
        assert!(
            receipt
                .field_sources
                .contains_key(&EnrichmentField::Developer)
        );
        assert!(
            receipt
                .field_sources
                .contains_key(&EnrichmentField::Players)
        );
        // Nothing ticked: no Apply.
        assert!(build_apply(&found, &[false; 9], Some(&prior), &before).is_none());
    }
}
