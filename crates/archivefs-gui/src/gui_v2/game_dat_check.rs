//! Game Details "Verify this game" / "Re-check this game": the existing
//! library verification engine bound to exactly one library row. Only that
//! game's file (and the companions its own descriptor names) is read, and only
//! its evidence is saved, under the same strict proof rules as a platform
//! check. If the game cannot be resolved to one eligible file the check stops;
//! it never widens to the platform. The platform-wide check stays a separate,
//! separately labelled action.
use super::library::Game;
use crate::dat_catalogue_picker::CatalogueInventorySnapshot;
use archivefs_core::Database;
use archivefs_core::dat::catalogue_recognition::{CatalogueRecognition, same_platform};
use archivefs_core::dat::catalogue_selection::{
    CatalogueAvailability, CatalogueRef, EvidenceValue, InstalledCatalogueSummary,
    list_installed_catalogues, resolve_catalogue,
};
use archivefs_core::dat::library_identity_summary::DatProvenanceFreshness;
use archivefs_core::dat::library_verification::{
    VerificationPreview, VerificationTotals, preview_game_verification,
};
use archivefs_core::dat::other_version::{OtherVersion, other_version_of_game};
use archivefs_core::dat::sources::DatSourceEntry;
use archivefs_core::dat::sources::audit_run::DatAuditProgress;
use archivefs_core::dat::sources::recognition::{RecognitionState, recognition_state};
use archivefs_core::safe_read::TrustedRoots;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[cfg(test)]
mod tests;

/// What the worker found out before a catalogue is chosen.
type Loaded = (
    Inputs,
    Vec<InstalledCatalogueSummary>,
    Vec<HeaderMatch>,
    Option<Unused>,
);

/// Everything a check reads from outside the page, loaded once per check.
#[derive(Clone)]
pub(super) struct Inputs {
    pub database: PathBuf,
    pub inventory: CatalogueInventorySnapshot,
    pub trusted: TrustedRoots,
}

/// The game a check is bound to: its library row and the path shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub archive_id: i64,
    pub title: String,
    pub platform: String,
    pub path: PathBuf,
}

impl Target {
    pub(super) fn of(game: &Game) -> Self {
        Self {
            archive_id: game.archive.id,
            title: game.title.clone(),
            // The engine takes a canonical system; an unknown one fails at
            // preview with nothing checked.
            platform: archivefs_core::canonical_platform_for_alias(&game.platform)
                .map(str::to_string)
                .unwrap_or_else(|| game.platform.clone()),
            path: game.archive.absolute_path.clone(),
        }
    }
}

/// What one finished check found for this game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Finding {
    Verified,
    NoMatch,
    Ambiguous,
    /// Hashed but with no definitive result; the reason comes from the engine.
    NotChecked(String),
}

pub(super) struct Finished {
    pub finding: Finding,
    pub totals: VerificationTotals,
    /// What a match is called for a game on storage that cannot show every
    /// later change. `None` on ordinary storage.
    pub weak_storage: Option<&'static str>,
    /// Another version of the game in the catalogue, going by the names.
    pub other_version: Option<OtherVersion>,
    /// This catalogue has no entry for it, and an earlier confirmed result
    /// from another check still holds for the file.
    pub still_confirmed: bool,
    /// Catalogues skipped because they could not be used, for the details
    /// line. Empty almost always.
    pub skipped: Vec<String>,
}

#[derive(Default)]
pub(super) enum Stage {
    #[default]
    Loading,
    Choose,
    Previewing,
    Ready(Box<VerificationPreview>),
    Running(String),
    Finished(Box<Finished>),
    Failed(String),
}

/// What the game page and the result page say of a check that settled nothing.
pub(super) const CHECKED_NO_CERTAIN_MATCH: &str = "Checked, no certain match";
/// After the name of the catalogue, or "The catalogue".
pub(super) const NO_CERTAIN_ENTRY: &str = "has no entry that is certainly this file. It may list another version, or other kinds of files. That does not mean the file is damaged.";
const STILL_CONFIRMED: &str = "An earlier check confirmed this game, and that result stays.";

type Done = (
    VerificationTotals,
    Option<&'static str>,
    Option<OtherVersion>,
    bool,
);

enum Message {
    Catalogues(Result<Box<Loaded>, String>),
    Preview(Result<Box<VerificationPreview>, String>),
    Progress(String),
    Done(Result<Box<Done>, String>),
}

#[derive(Default)]
pub(super) struct State {
    pub target: Option<Target>,
    /// Whether the Library holds a confirmed result for the target now.
    pub confirmed: bool,
    pub stage: Stage,
    inputs: Option<Inputs>,
    pub catalogues: Vec<InstalledCatalogueSummary>,
    /// Ready local catalogues whose header names this system among others.
    /// They are offered only for explicit confirmation, never preselected.
    pub suggested: Vec<InstalledCatalogueSummary>,
    /// This system's own list, when it is installed but not used for it.
    pub unused: Option<Unused>,
    /// The last "use for this system" save, as the existing setup reported it.
    pub assignment: Option<Result<String, String>>,
    /// `(local source id, system, catalogue name)` for the check now running:
    /// the core preview proved this catalogue is for this system and no
    /// system is saved for it yet (the existing post-verification rule).
    executing: Option<(String, String, String)>,
    /// Offered after a Verified result only; nothing is saved until Yes.
    pub assignable: Option<(String, String, String)>,
    pub choice: Option<CatalogueRef>,
    /// The other ready catalogues for this system, in the order to try them
    /// when the one just used has no match.
    fallbacks: Vec<CatalogueRef>,
    /// The next catalogue is being tried because the previous had no match:
    /// its preview is confirmed without asking again (the same file is read).
    auto_next: bool,
    /// The person pressed one button for "check this game now": the best
    /// catalogue is chosen and the preview confirmed without asking again.
    by_itself: bool,
    /// The best answer so far, kept while other catalogues are tried: a clean
    /// "No match", or else that the game is not in what a catalogue lists. A
    /// catalogue that cannot be read never replaces it with an error.
    held: Option<Box<Finished>>,
    /// Why the first catalogue could not be used, for when none answers.
    refused: Option<String>,
    /// Catalogues that could not be used and were skipped.
    skipped: Vec<String>,
    receiver: Option<Receiver<Message>>,
    cancel: Option<Arc<AtomicBool>>,
    /// Set once evidence was saved, so the library reloads current evidence.
    saved: bool,
}

/// Enabled, ready, verify-capable catalogues confirmed for this system: the
/// same rule Game Details guidance uses to decide a check is possible.
pub(super) fn ready_catalogues(
    rows: Vec<InstalledCatalogueSummary>,
    platform: &str,
) -> Vec<InstalledCatalogueSummary> {
    let Some(platform) = archivefs_core::canonical_platform_for_alias(platform) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|row| {
            row.enabled
                && row.availability == CatalogueAvailability::Ready
                && row.capabilities.verify
                && row
                    .platform
                    .confirmed()
                    .and_then(|p| archivefs_core::canonical_platform_for_alias(p))
                    == Some(platform)
        })
        .collect()
}

/// `(local source id, system)` for each catalogue whose validated header the
/// existing "Apply recognised systems" rule recognises as one games system
/// and that has no system saved yet. Read from saved validation; no file is
/// opened and nothing is written.
pub(super) type HeaderMatch = (String, &'static str);

fn header_matches(inputs: &Inputs) -> Vec<HeaderMatch> {
    archivefs_core::dat::sources::recognition::safe_matches(&inputs.inventory.local_registry)
        .into_iter()
        .map(|found| (found.source_id, found.platform))
        .collect()
}

/// Enabled, ready, verify-capable local catalogues with no saved system
/// whose own header names this game's system. Offered for an explicit,
/// one-game trial only: never preselected, never saved from here. The core
/// preview re-proves the header before anything is read.
pub(super) fn suggested_catalogues(
    rows: &[InstalledCatalogueSummary],
    matches: &[HeaderMatch],
    platform: &str,
) -> Vec<InstalledCatalogueSummary> {
    let Some(platform) = archivefs_core::canonical_platform_for_alias(platform) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| {
            row.enabled
                && row.availability == CatalogueAvailability::Ready
                && row.capabilities.verify
                && matches!(row.platform, EvidenceValue::Unknown)
                && local_source_id(row).is_some_and(|id| {
                    matches.iter().any(|(source, system)| {
                        source == id
                            && archivefs_core::canonical_platform_for_alias(system)
                                == Some(platform)
                    })
                })
        })
        .cloned()
        .collect()
}

/// A game list of the wanted system that is installed, but not used for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Unused {
    pub name: String,
    pub why: NotUsed,
    /// EmuWiz downloaded it: getting that list again would change nothing.
    pub downloaded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotUsed {
    SwitchedOff,
    OtherSystem(String),
}

/// Looks for one by the header of every catalogue, also of those that are
/// switched off. Only a list whose file is there, unchanged since its header
/// was read, counts. Looks at the files' size and time: for a worker.
fn unused_catalogue(inventory: &CatalogueInventorySnapshot, platform: &str) -> Option<Unused> {
    let platform = archivefs_core::canonical_platform_for_alias(platform)?;
    // Where the downloaded libretro lists are kept.
    let downloads = inventory.managed_root.join("custom");
    let unused = |entry: &DatSourceEntry| {
        let RecognitionState::Recognised(list) = recognition_state(entry) else {
            return None;
        };
        let named = list
            .safe_platform()
            .is_some_and(|own| same_platform(own, platform));
        let why = match entry.platform.as_deref() {
            Some(system)
                if !archivefs_core::canonical_platform_for_alias(system)
                    .is_some_and(|set| same_platform(set, platform)) =>
            {
                named.then(|| NotUsed::OtherSystem(system.to_string()))
            }
            _ if entry.enabled => None,
            set => {
                let chosen = set.is_some()
                    && list.allows_choice(platform)
                    && !matches!(list, CatalogueRecognition::Extras { .. });
                (named || chosen).then_some(NotUsed::SwitchedOff)
            }
        }?;
        Some(Unused {
            name: entry.display_name.clone(),
            why,
            downloaded: entry.path.starts_with(&downloads),
        })
    };
    let entries = inventory.local_registry.entries();
    let mut found: Vec<Unused> = entries.iter().filter_map(unused).collect();
    // The list EmuWiz chose for this system first; then the smaller step.
    found.sort_by_key(|unused| (!unused.downloaded, unused.why != NotUsed::SwitchedOff));
    found.into_iter().next()
}

/// The existing post-verification rule (Check My Games): only a local
/// catalogue the core preview proved is for the selected system, with no
/// system saved for it yet, may be offered for a later explicit assignment.
pub(super) fn assignment_candidate(
    row: &InstalledCatalogueSummary,
    preview_platform: &str,
    target_platform: &str,
) -> Option<(String, String, String)> {
    let source_id = local_source_id(row)?;
    (preview_platform == target_platform
        && row.platform_origin == archivefs_core::dat::sources::PlatformProvenance::NotSet)
        .then(|| {
            (
                source_id.to_string(),
                target_platform.to_string(),
                row.display_name.clone(),
            )
        })
}

/// Stricter than Check My Games: only a Verified result offers "from now
/// on". No match, more than one match and not-checked results offer nothing.
pub(super) fn assignable_after(
    finding: &Finding,
    executing: Option<(String, String, String)>,
) -> Option<(String, String, String)> {
    matches!(finding, Finding::Verified)
        .then_some(executing)
        .flatten()
}

/// The registry source a suggested catalogue's confirmation is saved to.
pub(super) fn local_source_id(row: &InstalledCatalogueSummary) -> Option<&str> {
    match &row.reference {
        CatalogueRef::Local {
            source_id,
            member: None,
        } => Some(source_id),
        _ => None,
    }
}

fn progress_text(progress: DatAuditProgress) -> String {
    match progress {
        DatAuditProgress::Hashing { file_name, .. } => format!("Reading {file_name}…"),
        DatAuditProgress::ReadingCatalogue { .. } => "Reading the confirmed catalogue…".into(),
        DatAuditProgress::CatalogueReady { .. } => "Catalogue ready; preparing this game…".into(),
        DatAuditProgress::Comparing { .. } => "Comparing this game with the catalogue…".into(),
        _ => "Preparing this game…".into(),
    }
}

/// The one finding for the one game, from the engine's totals.
pub(super) fn finding(totals: &VerificationTotals) -> Finding {
    if totals.verified == 1 {
        Finding::Verified
    } else if totals.no_match == 1 {
        Finding::NoMatch
    } else if totals.ambiguous == 1 {
        Finding::Ambiguous
    } else {
        Finding::NotChecked(
            totals
                .unchecked
                .first()
                .map(|item| item.reason.clone())
                .unwrap_or_else(|| "No definitive result was produced.".into()),
        )
    }
}

/// Whether a saved confirmed result still fits the file.
fn has_confirmed_result(database: &Database, archive_id: i64) -> bool {
    database
        .library_dat_identities_for_item(archive_id)
        .unwrap_or_default()
        .iter()
        .any(|check| {
            let source = &check.source.source_id;
            database
                .library_dat_identity_summary_for_item(archive_id, source, None, None, true)
                .ok()
                .flatten()
                .is_some_and(|saved| {
                    saved.is_verified()
                        && saved.provenance_freshness == DatProvenanceFreshness::Current
                })
        })
}

impl Finding {
    /// How much a check that verified nothing still tells about the game.
    fn weight(&self) -> u8 {
        use archivefs_core::dat::library_verification::EXACT_NOT_WHOLE;
        match self {
            Self::NotChecked(reason) if reason == EXACT_NOT_WHOLE => 2,
            Self::NoMatch => 1,
            _ => 0,
        }
    }

    /// The file was read, and this catalogue does not list it as a whole game:
    /// another one of the system may.
    fn not_in_this_catalogue(&self) -> bool {
        use archivefs_core::dat::library_verification::{
            EXACT_NOT_WHOLE, MEMBERS_WITHOUT_RESULT, NO_DEFINITIVE_RESULT, NOT_IN_CATALOGUE_FORMATS,
        };
        match self {
            Self::NoMatch => true,
            Self::NotChecked(reason) => [
                EXACT_NOT_WHOLE,
                NOT_IN_CATALOGUE_FORMATS,
                MEMBERS_WITHOUT_RESULT,
                NO_DEFINITIVE_RESULT,
            ]
            .contains(&reason.as_str()),
            Self::Verified | Self::Ambiguous => false,
        }
    }
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.receiver.is_some()
    }

    /// Binds the page to `target`. Only a confirmed, running check keeps its
    /// own game; catalogue loading or a preview for another game is dropped
    /// (both are read-only). A pending library reload is never lost.
    pub(super) fn open(
        &mut self,
        target: Target,
        load: impl FnOnce() -> Result<Inputs, String> + Send + 'static,
    ) {
        if self.target.as_ref() == Some(&target) || matches!(self.stage, Stage::Running(_)) {
            return;
        }
        let platform = target.platform.clone();
        *self = Self {
            target: Some(target),
            saved: self.saved,
            ..Default::default()
        };
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let result = load().map(|inputs| {
                let rows = list_installed_catalogues(inputs.inventory.inputs());
                let matches = header_matches(&inputs);
                let unused = unused_catalogue(&inputs.inventory, &platform);
                Box::new((inputs, rows, matches, unused))
            });
            let _ = sender.send(Message::Catalogues(result));
        });
    }

    /// Checks `target` from start to finish; the button that calls this says
    /// so. False while a confirmed check still runs.
    pub(super) fn check_by_itself(
        &mut self,
        target: Target,
        load: impl FnOnce() -> Result<Inputs, String> + Send + 'static,
    ) -> bool {
        if matches!(self.stage, Stage::Running(_)) {
            return false;
        }
        self.target = None;
        self.open(target, load);
        self.by_itself = true;
        true
    }

    /// Whether such a check of game `id` is under way or has just ended.
    pub(super) fn checks_by_itself(&self, id: i64) -> bool {
        self.by_itself && self.target.as_ref().is_some_and(|t| t.archive_id == id)
    }

    /// The game such a check has ended for, once.
    pub(super) fn take_ended_by_itself(&mut self) -> Option<i64> {
        let ended = self.by_itself
            && !self.busy()
            && matches!(
                self.stage,
                Stage::Choose | Stage::Finished(_) | Stage::Failed(_)
            );
        if !ended {
            return None;
        }
        self.by_itself = false;
        self.target.as_ref().map(|target| target.archive_id)
    }

    /// This catalogue's system is saved: nothing is left to ask about it.
    pub(super) fn system_was_saved(&mut self, source_id: &str) {
        if matches!(&self.assignable, Some((asked, ..)) if asked == source_id) {
            self.assignable = None;
        }
    }

    /// A check that ended by itself with `stage`, for the page that shows it.
    #[cfg(test)]
    pub(super) fn ended_by_itself(target: Target, stage: Stage) -> Self {
        Self {
            target: Some(target),
            stage,
            by_itself: true,
            ..Default::default()
        }
    }

    pub(super) fn take_saved(&mut self) -> bool {
        std::mem::take(&mut self.saved)
    }

    pub(super) fn preview(&mut self) {
        let (Some(target), Some(inputs), Some(choice)) = (
            self.target.clone(),
            self.inputs.clone(),
            self.choice.clone(),
        ) else {
            return;
        };
        if self.busy() {
            return;
        }
        if !self.auto_next {
            // A check the person started: nothing carries over from before.
            self.held = None;
            self.refused = None;
            self.skipped.clear();
        }
        self.stage = Stage::Previewing;
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let result = resolve_catalogue(&choice, inputs.inventory.inputs())
                .map_err(|e| e.to_string())
                .and_then(|resolved| {
                    preview_game_verification(
                        resolved,
                        inputs.database,
                        target.platform,
                        target.archive_id,
                        target.path,
                    )
                })
                .map(Box::new);
            let _ = sender.send(Message::Preview(result));
        });
    }

    pub(super) fn confirm(&mut self) {
        if self.busy() {
            return;
        }
        let Stage::Ready(_) = &self.stage else {
            return;
        };
        let Stage::Ready(preview) =
            std::mem::replace(&mut self.stage, Stage::Running("Starting…".into()))
        else {
            unreachable!()
        };
        self.assignable = None;
        self.executing = self.target.as_ref().and_then(|target| {
            let row = self
                .catalogues
                .iter()
                .chain(&self.suggested)
                .find(|row| Some(&row.reference) == self.choice.as_ref())?;
            assignment_candidate(row, &preview.platform, &target.platform)
        });
        let Some(trusted) = self.inputs.as_ref().map(|inputs| inputs.trusted.clone()) else {
            self.stage = Stage::Failed("Check inputs are unavailable. Nothing was checked.".into());
            return;
        };
        let path = self.target.as_ref().map(|target| target.path.clone());
        let looked_for = self.target.clone().zip(self.inputs.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let progress = sender.clone();
            let result = preview.execute_reading_afresh(&trusted, &cancel, &|p| {
                let _ = progress.send(Message::Progress(progress_text(p)));
            });
            let result = result.map(|totals| {
                use archivefs_core::identity_source::hashing::{session_read, storage_is_weak};
                let weak = path.filter(|path| storage_is_weak(path)).map(|path| {
                    // A disc is more than the sheet that was read.
                    let disc = path
                        .extension()
                        .is_some_and(|e| ["cue", "gdi"].iter().any(|d| e.eq_ignore_ascii_case(d)));
                    if !disc && session_read(&path).is_some() {
                        super::library::VERIFIED_THIS_SESSION
                    } else {
                        "Matched when read"
                    }
                });
                let unmatched = looked_for
                    .filter(|_| finding(&totals).not_in_this_catalogue())
                    .and_then(|(target, inputs)| {
                        let database = Database::open_read_only(&inputs.database).ok()?;
                        Some((target, inputs, database))
                    });
                let confirmed = unmatched.as_ref().is_some_and(|(target, _, database)| {
                    has_confirmed_result(database, target.archive_id)
                });
                // Catalogues are read for it, so here on the worker.
                let other =
                    unmatched
                        .filter(|_| !confirmed)
                        .and_then(|(target, inputs, database)| {
                            other_version_of_game(
                                &database,
                                target.archive_id,
                                target.path.file_name()?.to_str()?,
                                &target.platform,
                                inputs.inventory.inputs(),
                            )
                            .ok()?
                        });
                (totals, weak, other, confirmed)
            });
            let _ = sender.send(Message::Done(result.map(Box::new)));
        });
    }

    pub(super) fn cancel(&mut self) {
        match &self.stage {
            Stage::Running(_) => {
                if let Some(cancel) = &self.cancel {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            Stage::Ready(_) => self.stage = Stage::Choose,
            // Nothing of the game is read yet: the worker's answer is dropped.
            Stage::Previewing => {
                self.receiver = None;
                self.auto_next = false;
                self.by_itself = false;
                self.stage = Stage::Choose;
            }
            Stage::Loading => {
                self.receiver = None;
                self.by_itself = false;
                self.target = None;
            }
            _ => {}
        }
    }

    pub(super) fn poll(&mut self) {
        loop {
            let Some(receiver) = &self.receiver else {
                return;
            };
            let message = match receiver.try_recv() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.receiver = None;
                    self.cancel = None;
                    if matches!(
                        self.stage,
                        Stage::Loading | Stage::Previewing | Stage::Running(_)
                    ) {
                        self.stage = Stage::Failed(
                            "The check stopped unexpectedly. Nothing new was confirmed.".into(),
                        );
                    }
                    return;
                }
            };
            match message {
                Message::Progress(text) => {
                    if let Stage::Running(current) = &mut self.stage {
                        *current = text;
                    }
                }
                Message::Catalogues(result) => {
                    self.receiver = None;
                    match result {
                        Ok(loaded) => {
                            let (inputs, rows, matches, unused) = *loaded;
                            let platform = self
                                .target
                                .as_ref()
                                .map(|t| t.platform.clone())
                                .unwrap_or_default();
                            self.unused = unused;
                            self.suggested = suggested_catalogues(&rows, &matches, &platform);
                            self.catalogues = ready_catalogues(rows, &platform);
                            // Preselect only one unambiguous eligible choice.
                            self.choice = if self.suggested.is_empty() {
                                archivefs_core::dat::catalogue_selection::preferred_catalogue(
                                    &platform,
                                    &self.catalogues,
                                )
                                .map(|index| self.catalogues[index].reference.clone())
                            } else {
                                None
                            };
                            // The others, to try one at a time if the chosen
                            // one has no match. Only when EmuWiz made the
                            // choice, never after a person's own pick.
                            self.fallbacks = match &self.choice {
                                Some(chosen) => {
                                    archivefs_core::dat::catalogue_selection::ranked_catalogues(
                                        &platform,
                                        &self.catalogues,
                                    )
                                    .into_iter()
                                    .map(|index| self.catalogues[index].reference.clone())
                                    .filter(|reference| reference != chosen)
                                    .collect()
                                }
                                None => Vec::new(),
                            };
                            self.inputs = Some(inputs);
                            self.stage = Stage::Choose;
                            if self.by_itself {
                                self.choose_and_preview(&platform);
                            }
                        }
                        Err(error) => {
                            self.stage = Stage::Failed(format!("{error}. Nothing was checked."))
                        }
                    }
                }
                Message::Preview(result) => {
                    self.receiver = None;
                    let next = std::mem::take(&mut self.auto_next);
                    match result {
                        Ok(preview) => {
                            self.stage = Stage::Ready(preview);
                            if next || self.by_itself {
                                self.confirm();
                            }
                        }
                        // A catalogue that cannot be read, or lists other
                        // kinds of files, is skipped; an earlier one's answer
                        // stands.
                        Err(error) if next || self.by_itself => {
                            if let Some(name) = self.choice_name() {
                                self.skipped.push(name);
                            }
                            self.refused.get_or_insert(error);
                            if !self.try_next() {
                                self.finish_held();
                            }
                        }
                        Err(error) => self.stage = Stage::Failed(error),
                    }
                }
                Message::Done(result) => {
                    self.receiver = None;
                    // Pressed while the last of it ran: no other is tried.
                    let cancelled = self
                        .cancel
                        .take()
                        .is_some_and(|cancel| cancel.load(Ordering::Relaxed));
                    match result.map(|done| *done) {
                        Ok((totals, weak_storage, other_version, still_confirmed)) => {
                            self.saved |= totals.saved > 0;
                            let finding = finding(&totals);
                            self.assignable = assignable_after(&finding, self.executing.take());
                            if finding.not_in_this_catalogue() {
                                // Keep the first catalogue's answer: exact
                                // files before a no match, that before any
                                // other; try the next ready catalogue for
                                // this system.
                                let better = self
                                    .held
                                    .as_ref()
                                    .is_none_or(|held| finding.weight() > held.finding.weight());
                                if better {
                                    self.held = Some(Box::new(Finished {
                                        finding,
                                        totals,
                                        weak_storage,
                                        other_version,
                                        still_confirmed,
                                        skipped: Vec::new(),
                                    }));
                                }
                                if cancelled || !self.try_next() {
                                    self.finish_held();
                                }
                            } else {
                                self.held = None;
                                self.stage = Stage::Finished(Box::new(Finished {
                                    finding,
                                    totals,
                                    weak_storage,
                                    other_version,
                                    still_confirmed,
                                    skipped: std::mem::take(&mut self.skipped),
                                }));
                            }
                        }
                        // Errors and cancellation never offer an assignment.
                        Err(error) => {
                            self.executing = None;
                            self.assignable = None;
                            if self.held.is_some() {
                                // A later catalogue failed: the first one's
                                // no match is still the honest answer.
                                self.finish_held();
                            } else {
                                self.stage = Stage::Failed(error);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Every catalogue for this system in the order to try them, those whose
    /// own header names it last. They are tried for this game only; the
    /// engine proves each header again before anything is read.
    fn choose_and_preview(&mut self, platform: &str) {
        let mut order: Vec<CatalogueRef> =
            archivefs_core::dat::catalogue_selection::ranked_catalogues(platform, &self.catalogues)
                .into_iter()
                .map(|index| self.catalogues[index].reference.clone())
                .collect();
        for row in self.catalogues.iter().chain(&self.suggested) {
            if !order.contains(&row.reference) {
                order.push(row.reference.clone());
            }
        }
        if order.is_empty() {
            return;
        }
        self.choice = Some(order.remove(0));
        self.fallbacks = order;
        self.preview();
    }

    /// The catalogue now chosen, by name.
    fn choice_name(&self) -> Option<String> {
        self.catalogues
            .iter()
            .chain(&self.suggested)
            .find(|row| Some(&row.reference) == self.choice.as_ref())
            .map(|row| row.display_name.clone())
    }

    /// Starts the next ready catalogue for this system, if there is one.
    fn try_next(&mut self) -> bool {
        if self.fallbacks.is_empty() {
            return false;
        }
        self.choice = Some(self.fallbacks.remove(0));
        self.auto_next = true;
        self.stage = Stage::Previewing;
        self.preview();
        true
    }

    /// Ends with the first catalogue's kept result.
    fn finish_held(&mut self) {
        self.auto_next = false;
        match self.held.take() {
            Some(mut held) => {
                held.skipped = std::mem::take(&mut self.skipped);
                self.stage = Stage::Finished(held);
            }
            None => {
                let why = self.refused.take();
                self.stage = Stage::Failed(why.unwrap_or_else(|| "No result was produced.".into()));
            }
        }
    }
}

/// Loads the real inputs: the library database, the configured catalogues and
/// the configured game folders as trusted roots. Run on the worker.
pub(super) fn load_inputs() -> Result<Inputs, String> {
    let database = archivefs_core::default_database_path().map_err(|e| e.to_string())?;
    // A catalogue nobody has checked yet is checked now, here on the worker,
    // instead of being left out of the choice.
    let _ = crate::dat_catalogue_picker::check_unchecked_catalogues(
        &AtomicBool::new(false),
        &mut |_| {},
    );
    let inventory =
        crate::dat_catalogue_picker::load_inventory_snapshot().map_err(|e| e.to_string())?;
    let trusted = archivefs_core::Config::load_default()
        .ok()
        .as_ref()
        .map(TrustedRoots::from_config)
        .unwrap_or_else(TrustedRoots::none);
    Ok(Inputs {
        database,
        inventory,
        trusted,
    })
}

/// Why an installed catalogue may still not be offered here, in plain words.
/// The one-game check's start button (it opens the confirm step first).
pub(super) const CHECK_THIS_GAME: &str = "Check this game";
/// Verification never gates Play; this keeps that visible on every outcome.
pub(super) const NOT_NEEDED_TO_PLAY: &str = "Checking is optional. You do not need it to play: Play is on Game Details and runs its own launch check.";

/// Suggested catalogues: shown, never selected, never saved from here. The
/// engine refuses a several-system header until its system is chosen.
fn show_suggested(
    ui: &mut eframe::egui::Ui,
    suggested: &[InstalledCatalogueSummary],
    choice: &mut Option<CatalogueRef>,
    platform: &str,
) {
    if suggested.is_empty() {
        return;
    }
    ui.strong("Suggested — needs your confirmation");
    ui.small(suggested_reason(platform));
    for row in suggested {
        ui.radio_value(choice, Some(row.reference.clone()), &row.display_name);
    }
}

pub(super) fn suggested_reason(platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    format!(
        "Its header says {platform}, but no system is saved for it. Choosing it here tries it for this game only; this check saves that system only if the game is verified and you say Yes."
    )
}

pub(super) fn remember_question(name: &str, platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    format!("Use {name} for {platform} from now on?")
}

pub(super) fn use_for_system_label(platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    format!("Yes — use for {platform}")
}

pub(super) fn choose_for_system_label(platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    format!("Choose a catalogue for {platform}")
}

/// Why a catalogue is (or is not) already chosen. With several, the one from
/// the system's primary provider is preselected when it is clearly the best;
/// otherwise the person is asked.
pub(super) fn catalogue_choice_note(count: usize, platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    if count == 1 {
        format!("Selected for you: the only catalogue confirmed for {platform}.")
    } else {
        format!(
            "{count} ready catalogues cover {platform}. Choose one; EmuWiz does not guess between them."
        )
    }
}

pub(super) const MISSING_CATALOGUE_HELP: &str = "A catalogue is offered here only when it is enabled, has passed its catalogue check, is set to this game's system, and can check individual games (a folder of catalogues cannot). Choose a catalogue uses one you already installed. Set up verification opens DAT Catalogues, where you can add a catalogue or choose its system. Having a catalogue installed does not verify any game.";

pub(super) enum PageAction {
    BackToGame,
    CheckWholePlatform,
    SetUpCatalogues,
    /// The person confirmed a suggested catalogue for this game's system.
    UseCatalogueForSystem {
        source_id: String,
        platform: String,
    },
}

/// `opened` is the game whose page this is; while a confirmed check of
/// another game runs, the page says so rather than show that game as this one.
pub(super) fn show(
    ui: &mut eframe::egui::Ui,
    state: &mut State,
    opened: i64,
) -> Option<PageAction> {
    use crate::ui::theme;
    state.poll();
    let Some(target) = state.target.clone() else {
        ui.label("Open a game first.");
        return None;
    };
    let mut action = None;
    if target.archive_id != opened {
        ui.colored_label(
            theme::WARNING,
            format!(
                "Still checking {}. This page switches to the game you opened when that check finishes or is cancelled.",
                target.title
            ),
        );
    }
    ui.heading("Check this game against a DAT");
    ui.label(format!(
        "{} · {}",
        target.title,
        archivefs_core::platform::display_name_for(&target.platform)
    ));
    ui.small(target.path.display().to_string());
    ui.label("Only this game's file is read. No other game is checked or changed, and the file itself is never modified.");
    ui.add_space(8.0);
    match &state.stage {
        Stage::Loading => {
            ui.label("Reading the catalogues set up for this system…");
        }
        Stage::Choose => {
            if let Some(result) = &state.assignment {
                match result {
                    Ok(message) => ui.colored_label(theme::SUCCESS, message),
                    Err(message) => ui.colored_label(theme::WARNING, message),
                };
            }
            if state.catalogues.is_empty() && state.suggested.is_empty() {
                ui.label(format!(
                    "No ready catalogue covers {}. Set one up first; nothing has been checked.",
                    archivefs_core::platform::display_name_for(&target.platform)
                ));
                ui.label(NOT_NEEDED_TO_PLAY);
                ui.label(MISSING_CATALOGUE_HELP);
                // Two different next steps, side by side: use a catalogue that
                // is already installed (asks before saving any system for it),
                // or open DAT Catalogues to add one.
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(choose_for_system_label(&target.platform))
                        .on_hover_text("Opens this system's check, which offers installed catalogues and asks before saving any system for them. Nothing is checked until you confirm.")
                        .clicked()
                    {
                        action = Some(PageAction::CheckWholePlatform);
                    }
                    if ui.button("Set up verification").clicked() {
                        action = Some(PageAction::SetUpCatalogues);
                    }
                });
            } else {
                if !state.catalogues.is_empty() {
                    ui.strong("Confirmed for this system");
                    ui.label(catalogue_choice_note(
                        state.catalogues.len(),
                        &target.platform,
                    ));
                }
                for row in &state.catalogues {
                    let label = match &row.revision {
                        Some(version) => format!("{} · version {version}", row.display_name),
                        None => row.display_name.clone(),
                    };
                    ui.radio_value(&mut state.choice, Some(row.reference.clone()), label);
                }
                show_suggested(ui, &state.suggested, &mut state.choice, &target.platform);
                let ready = state.choice.is_some();
                if ui
                    .add_enabled(ready, eframe::egui::Button::new(CHECK_THIS_GAME))
                    .clicked()
                {
                    state.preview();
                }
                ui.small("You see exactly what will be read first. Nothing is checked until you confirm.");
                ui.label(NOT_NEEDED_TO_PLAY);
            }
        }
        Stage::Previewing => {
            ui.label("Preparing the preview. No game content is read yet.");
        }
        Stage::Ready(preview) => {
            ui.strong("Ready to check this game");
            ui.label(format!(
                "Catalogue: {} · version {}",
                preview.catalogue_name,
                preview.version.as_deref().unwrap_or("not stated")
            ));
            ui.small(format!("Catalogue SHA-256: {}", preview.sha256));
            for path in preview.eligible_paths() {
                ui.label(format!("File: {}", path.display()));
            }
            ui.label(format!("Bytes to read: {}", preview.bytes));
            ui.label("The file is read now from start to end, also when it was read before. A large disc can take several minutes.");
            ui.label("Only this game's result is saved. Its previous saved result for this catalogue is replaced.");
            ui.horizontal(|ui| {
                if ui.button("Confirm check").clicked() {
                    state.confirm();
                }
                if ui.button("Cancel").clicked() {
                    state.cancel();
                }
            });
        }
        Stage::Running(progress) => {
            ui.label(progress);
            if ui.button("Cancel check").clicked() {
                state.cancel();
            }
            ui.small("Cancelling stops before anything is saved. A save already committing finishes as one step.");
        }
        Stage::Finished(finished) => {
            let (headline, detail) = match (&finished.finding, finished.weak_storage) {
                (Finding::Verified, Some(headline)) => (
                    headline.to_string(),
                    format!(
                        "This file matches one entry in {}. Its network or archive-mounted storage cannot show every later change, so after EmuWiz restarts it counts as previously matched.",
                        finished.totals.catalogue
                    ),
                ),
                (Finding::Verified, None) => (
                    "Verified".to_string(),
                    format!("This file matches one entry in {}.", finished.totals.catalogue),
                ),
                (Finding::NoMatch, _) => (
                    "No match".to_string(),
                    format!(
                        "This file matches no entry in {}. That does not prove the file is damaged.",
                        finished.totals.catalogue
                    ),
                ),
                (Finding::Ambiguous, _) => (
                    "Needs review".to_string(),
                    "The file matches several catalogue entries, so no single identity was recorded. Review identity to choose the right one.".to_string(),
                ),
                (Finding::NotChecked(_), _) if finished.finding.not_in_this_catalogue() => (
                    CHECKED_NO_CERTAIN_MATCH.to_string(),
                    format!("{} {NO_CERTAIN_ENTRY}", finished.totals.catalogue),
                ),
                (Finding::NotChecked(reason), _) => (
                    "Not checked".to_string(),
                    format!("{reason}. Nothing new was confirmed for this game."),
                ),
            };
            ui.strong(theme::card_title(headline));
            ui.label(detail);
            if let Some(found) = &finished.other_version {
                ui.label(found.sentence());
                ui.label(found.next_step());
            }
            if finished.still_confirmed && state.confirmed {
                ui.label(STILL_CONFIRMED);
            }
            if finished.totals.errors > 0 {
                ui.colored_label(theme::WARNING, "The file could not be read completely.");
            }
            crate::ui::components::technical_details(ui, "game-check-result", |ui| {
                if let Finding::NotChecked(reason) = &finished.finding {
                    ui.label(reason);
                }
                ui.label(format!(
                    "Catalogue SHA-256: {}",
                    finished.totals.catalogue_sha256
                ));
            });
            if !finished.skipped.is_empty() {
                ui.small(format!(
                    "Not used: could not be read, or lists other kinds of files: {}.",
                    finished.skipped.join(", ")
                ));
            }
            if ui.button("Check again").clicked() {
                state.stage = Stage::Choose;
            }
            if let Some(result) = &state.assignment {
                match result {
                    Ok(message) => ui.colored_label(theme::SUCCESS, message),
                    Err(message) => ui.colored_label(theme::WARNING, message),
                };
            }
            if let Some((source_id, platform, name)) = state.assignable.clone() {
                ui.group(|ui| {
                    ui.strong(remember_question(&name, &platform));
                    ui.label(format!(
                        "Its catalogue header identifies {} and the check you confirmed verified this game. Saving keeps it selected after a restart and lets launch checks use it. Your games are not changed.",
                        archivefs_core::platform::display_name_for(&platform)
                    ));
                    ui.horizontal(|ui| {
                        if ui.button(use_for_system_label(&platform)).clicked() {
                            action = Some(PageAction::UseCatalogueForSystem {
                                source_id: source_id.clone(),
                                platform: platform.clone(),
                            });
                        }
                        if ui.button("Not now").clicked() {
                            state.assignable = None;
                        }
                    });
                });
            }
            ui.label(NOT_NEEDED_TO_PLAY);
        }
        Stage::Failed(error) => {
            ui.colored_label(theme::WARNING, error);
            if ui.button("Try again").clicked() {
                if state.inputs.is_none() {
                    // Catalogues never loaded: the page reloads them on its next frame.
                    state.target = None;
                } else {
                    state.stage = Stage::Choose;
                }
            }
        }
    }
    if state.busy() {
        ui.ctx().request_repaint();
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        if ui.button("Back to Game Details").clicked() {
            action = Some(PageAction::BackToGame);
        }
        if ui
            .add_enabled(
                !state.busy(),
                eframe::egui::Button::new(format!(
                    "Check this system's games ({})",
                    target.platform
                )),
            )
            .on_hover_text("Opens the platform check, which reads every game on this system.")
            .clicked()
        {
            action = Some(PageAction::CheckWholePlatform);
        }
    });
    action
}
