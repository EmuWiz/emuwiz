//! Recognised systems for the registered catalogues, and the one step that
//! applies the safe ones: for the person, or by itself
//! ([`apply_automatic_matches`]).
//!
//! Validation records each file catalogue's header (see
//! [`super::RecordedDatHeader`]). [`recognition_rows`] and [`safe_matches`]
//! only describe, and [`apply_safe_matches`] is the single write that sets a
//! system. It writes nothing unless the
//! settings file is byte-for-byte what the preview was made from and every
//! catalogue in the preview is still exactly the file whose header was read.
//! It assigns systems only; it never enables a catalogue, reads a game file,
//! starts a scan or verification, or touches saved match records.

use std::collections::HashMap;
use std::path::Path;

use super::config::{
    DatSourcesRevision, DatSourcesSaveError, load_dat_sources_config_with_revision,
    save_dat_sources_config_if_unchanged,
};
use super::validation::observation_text;
use super::{
    DatHealthState, DatSourceEntry, DatSourceKind, DatSourceRegistry, ListChange,
    PlatformProvenance, RecognitionReceipt, RecordedDatHeader,
};
use crate::dat::catalogue_recognition::{CatalogueRecognition, recognise_catalogue, same_platform};
use crate::dat::model::DatEcosystem;

/// How far recognition got for one catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecognitionState {
    /// A folder holds several catalogues; it is not recognised as a whole.
    Folder,
    /// Not checked by this version yet, or its last check failed.
    NotChecked,
    /// The file changed after its last check.
    Changed,
    Recognised(CatalogueRecognition),
}

/// What the recognition means for one catalogue, in the order a summary
/// lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecognitionGroup {
    /// An ordinary game list with no system set yet. "Apply all safe
    /// matches" would set it.
    SafeMatch,
    /// A system is set and the current header does not back it: it names
    /// another system, is extras, Non-Redump or several systems for a
    /// system the person didn't choose, or names no supported game list.
    /// Never changed automatically.
    Conflict,
    /// The right system, but extras. Only set if a person chooses to.
    Extras,
    /// Discs collected outside Redump ("Non-Redump"): the system is
    /// recognised, but only a person may set it, after reviewing the
    /// catalogue. Never a safe match.
    NeedsReview,
    /// The header names more than one system.
    Ambiguous,
    /// Not checked yet, or changed since it was checked.
    NeedsCheck,
    /// A system is set and the current header backs it: an ordinary game
    /// list for that system, or extras / one of several systems the person
    /// chose themselves. Also a manual choice not checked yet.
    AlreadySet,
    /// Turned off by the person; left alone.
    TurnedOff,
    /// For several systems, not a game list, or a system EmuWiz does not
    /// support.
    CannotUse,
}

/// One catalogue, as the recognition summary shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognitionRow {
    pub source_id: String,
    pub display_name: String,
    /// The catalogue file or folder, as saved.
    pub path: std::path::PathBuf,
    /// Switched on by the person.
    pub enabled: bool,
    /// The catalogue's own header name from its current check, so a person
    /// can see exactly what they are choosing.
    pub header_name: Option<String>,
    pub state: RecognitionState,
    /// The system already set for it, as a display name.
    pub assigned: Option<String>,
    /// The set system was applied from a recognised match rather than
    /// chosen by the person. Whether the header still backs it is `group`.
    pub assigned_by_recognition: bool,
    /// Who set the system, as saved.
    pub origin: PlatformProvenance,
    pub group: RecognitionGroup,
    /// It has no checksum game files can be compared with, so it verifies
    /// nothing. Never set for arcade lists, which have their own check, nor
    /// for a list last checked before this was recorded.
    pub no_checksums: bool,
}

/// Recognition for one catalogue from its last validation, without reading
/// the catalogue again (only its size and modification time are looked at).
pub fn recognition_state(entry: &DatSourceEntry) -> RecognitionState {
    state_with(
        entry,
        |header| observation_text(&entry.path).as_deref() == Some(header.observed.as_str()),
        |header| recognise_catalogue(header.name.as_deref(), header.ecosystem),
    )
}

fn state_with(
    entry: &DatSourceEntry,
    unchanged: impl FnOnce(&RecordedDatHeader) -> bool,
    recognise: impl FnOnce(&RecordedDatHeader) -> CatalogueRecognition,
) -> RecognitionState {
    if entry.kind == DatSourceKind::Folder {
        return RecognitionState::Folder;
    }
    if !matches!(
        entry.health.state(),
        DatHealthState::Valid | DatHealthState::ValidWithWarnings
    ) {
        return RecognitionState::NotChecked;
    }
    let Some(header) = entry.health.current_header() else {
        return RecognitionState::NotChecked;
    };
    if !unchanged(header) {
        return RecognitionState::Changed;
    }
    RecognitionState::Recognised(recognise(header))
}

/// What is known of a catalogue file, looked at elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNow {
    /// Its size, and its time in seconds and nanoseconds.
    Seen(u64, Option<(i64, u32)>),
    /// It is gone or cannot be read.
    Gone,
    /// Nobody has looked yet: what its last check recorded still stands.
    NotLookedAt,
}

/// Everything a page shows of the recognition, from one pass over the list.
#[derive(Debug, Clone, Default)]
pub struct Recognition {
    /// As [`recognition_rows`].
    pub rows: Vec<RecognitionRow>,
    /// As [`safe_matches`].
    pub safe: Vec<SafeMatch>,
}

/// [`recognition_rows`] and [`safe_matches`] for a list that is shown again
/// and again: asks no drive, and works out each header name only once.
#[derive(Debug, Default)]
pub struct Recogniser {
    known: HashMap<Option<String>, Vec<(Option<DatEcosystem>, CatalogueRecognition)>>,
}

impl Recogniser {
    /// More header names than any list has; then it starts again.
    const KEPT: usize = 50_000;

    pub fn recognise(
        &mut self,
        registry: &DatSourceRegistry,
        file_now: impl Fn(&DatSourceEntry) -> FileNow,
    ) -> Recognition {
        if self.known.len() > Self::KEPT {
            self.known.clear();
        }
        let mut found = Recognition::default();
        for entry in registry.entries() {
            let state = state_with(
                entry,
                |header| match file_now(entry) {
                    FileNow::NotLookedAt => true,
                    FileNow::Gone => false,
                    FileNow::Seen(size, modified) => {
                        super::observation_of(
                            Some(size),
                            modified.map(|(seconds, _)| seconds),
                            modified.map(|(_, nanos)| nanos),
                        )
                        .as_deref()
                            == Some(header.observed.as_str())
                    }
                },
                |header| self.recognised(header),
            );
            found.safe.extend(safe_match(entry, &state));
            found.rows.push(row(entry, state));
        }
        sort_rows(&mut found.rows);
        sort_matches(&mut found.safe);
        found
    }

    fn recognised(&mut self, header: &RecordedDatHeader) -> CatalogueRecognition {
        if let Some(known) = self.known.get(&header.name)
            && let Some((_, recognition)) = known.iter().find(|(of, _)| *of == header.ecosystem)
        {
            return recognition.clone();
        }
        let recognition = recognise_catalogue(header.name.as_deref(), header.ecosystem);
        self.known
            .entry(header.name.clone())
            .or_default()
            .push((header.ecosystem, recognition.clone()));
        recognition
    }
}

/// Whether the entry's system was applied from a recognised match, not
/// chosen by the person.
fn assigned_by_recognition(entry: &DatSourceEntry) -> bool {
    entry.platform_provenance() == PlatformProvenance::AppliedFromRecognition
}

fn group(entry: &DatSourceEntry, state: &RecognitionState) -> RecognitionGroup {
    if let Some(assigned) = entry.platform.as_deref() {
        return assigned_group(entry, assigned, state);
    }
    if !entry.enabled {
        return RecognitionGroup::TurnedOff;
    }
    match state {
        RecognitionState::Folder => RecognitionGroup::CannotUse,
        RecognitionState::NotChecked | RecognitionState::Changed => RecognitionGroup::NeedsCheck,
        RecognitionState::Recognised(recognition) => match recognition {
            CatalogueRecognition::Games { .. } => RecognitionGroup::SafeMatch,
            CatalogueRecognition::Extras { .. } => RecognitionGroup::Extras,
            CatalogueRecognition::NeedsReview { .. } => RecognitionGroup::NeedsReview,
            CatalogueRecognition::Ambiguous { .. } => RecognitionGroup::Ambiguous,
            CatalogueRecognition::SeveralSystems
            | CatalogueRecognition::NotGames { .. }
            | CatalogueRecognition::NotRecognised { .. }
            | CatalogueRecognition::NoName => RecognitionGroup::CannotUse,
        },
    }
}

/// A catalogue that already has a system. Nothing here changes the setting;
/// it only says whether the catalogue's current header backs it.
///
/// A system set automatically must match an ordinary game list. One the
/// person chose also stands where the header leaves the system open
/// ([`CatalogueRecognition::allows_choice`]); a header that names another
/// system, several systems or no games never counts as agreeing.
fn assigned_group(
    entry: &DatSourceEntry,
    assigned: &str,
    state: &RecognitionState,
) -> RecognitionGroup {
    let chosen = entry.platform_provenance() == PlatformProvenance::ChosenByPerson;
    let set = crate::canonical_platform_for_alias(assigned);
    let names = |platform: &str| set.is_some_and(|set| same_platform(set, platform));
    match state {
        RecognitionState::Recognised(recognition) => {
            let backed = match recognition {
                CatalogueRecognition::Games { platform } => names(platform),
                _ => chosen && set.is_some_and(|set| recognition.allows_choice(set)),
            };
            if backed {
                RecognitionGroup::AlreadySet
            } else {
                RecognitionGroup::Conflict
            }
        }
        // Set automatically, or with no record of who set it, and the
        // header is not current: check the catalogue again before trusting
        // it. Only the person's own choice stands without a check.
        RecognitionState::NotChecked | RecognitionState::Changed if !chosen => {
            RecognitionGroup::NeedsCheck
        }
        RecognitionState::NotChecked | RecognitionState::Changed | RecognitionState::Folder => {
            RecognitionGroup::AlreadySet
        }
    }
}

/// Every registered catalogue with its recognition, sorted by group, then
/// name.
pub fn recognition_rows(registry: &DatSourceRegistry) -> Vec<RecognitionRow> {
    let mut rows: Vec<RecognitionRow> = registry
        .entries()
        .iter()
        .map(|entry| row(entry, recognition_state(entry)))
        .collect();
    sort_rows(&mut rows);
    rows
}

fn row(entry: &DatSourceEntry, state: RecognitionState) -> RecognitionRow {
    RecognitionRow {
        source_id: entry.id.clone(),
        display_name: entry.display_name.clone(),
        path: entry.path.clone(),
        enabled: entry.enabled,
        header_name: matches!(state, RecognitionState::Recognised(_))
            .then(|| entry.health.current_header()?.name.clone())
            .flatten(),
        assigned: entry.platform_display(),
        assigned_by_recognition: assigned_by_recognition(entry),
        origin: entry.platform_provenance(),
        group: group(entry, &state),
        no_checksums: entry.health.comparable_checksums == Some(false)
            && !matches!(
                entry.health.current_header().and_then(|h| h.ecosystem),
                Some(DatEcosystem::MAMEArcade | DatEcosystem::FBNeo)
            ),
        state,
    }
}

fn sort_rows(rows: &mut [RecognitionRow]) {
    rows.sort_by(|a, b| {
        a.group
            .cmp(&b.group)
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.source_id.cmp(&b.source_id))
    });
}

/// What a registered catalogue does for the library now, for a page to say.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CatalogueUse {
    /// It has a system its header allows, so that system's games are checked
    /// against it.
    InUse,
    /// Switched off by the person, or waiting for its system.
    SwitchedOff,
    /// No system is set, so no game is checked against it.
    #[default]
    NoSystem,
    /// A system is set, but the header rules it out: no game is checked
    /// against it. Holds what the header says.
    Refused { says: String },
    /// A system is set, but no entry has a checksum to compare games with.
    NoChecksums,
    /// Its file must be checked first.
    NotChecked,
}

impl RecognitionRow {
    pub fn catalogue_use(&self) -> CatalogueUse {
        if !self.enabled {
            return CatalogueUse::SwitchedOff;
        }
        match self.group {
            // A folder is read as a whole; it is never one system's list.
            _ if self.state == RecognitionState::Folder => CatalogueUse::NoSystem,
            RecognitionGroup::AlreadySet if self.no_checksums => CatalogueUse::NoChecksums,
            RecognitionGroup::AlreadySet => CatalogueUse::InUse,
            RecognitionGroup::NeedsCheck => CatalogueUse::NotChecked,
            RecognitionGroup::Conflict => CatalogueUse::Refused {
                says: match &self.state {
                    RecognitionState::Recognised(recognition) => recognition.describe(),
                    _ => String::new(),
                },
            },
            _ => CatalogueUse::NoSystem,
        }
    }
}

/// One system "Apply all safe matches" would set, with the exact evidence it
/// was decided from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeMatch {
    pub source_id: String,
    pub display_name: String,
    pub platform: &'static str,
    pub header_name: String,
    /// The `size:seconds:nanoseconds` of the file whose header was read.
    pub observed: String,
}

/// The safe matches in `registry`: enabled file catalogues with no system
/// set, whose current header is an ordinary game list for one system.
pub fn safe_matches(registry: &DatSourceRegistry) -> Vec<SafeMatch> {
    let mut matches: Vec<SafeMatch> = registry
        .entries()
        .iter()
        .filter_map(|entry| safe_match(entry, &recognition_state(entry)))
        .collect();
    sort_matches(&mut matches);
    matches
}

fn sort_matches(matches: &mut [SafeMatch]) {
    matches.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then_with(|| a.source_id.cmp(&b.source_id))
    });
}

/// Sets the system of every safe match in the saved settings without anybody
/// asking, through [`apply_safe_matches`], so Undo reverses it like any other
/// apply. Leaves out catalogues whose system the person undid or cleared
/// ([`DatSourceEntry::automatic_system_declined`]). Returns `None`, writing
/// nothing, when there is nothing to set. `wanted` is asked last, right before
/// the save: looking at the files can take long, and the person may have
/// switched this off meanwhile.
///
/// Reads the settings and looks at each unassigned catalogue's size and
/// modification time only, so it can run at every start.
pub fn apply_automatic_matches(
    config_path: &Path,
    wanted: &dyn Fn() -> bool,
) -> Result<Option<AppliedMatches>, ApplyRefusal> {
    let (config, revision) = load_dat_sources_config_with_revision(config_path)
        .map_err(|error| ApplyRefusal::Settings(DatSourcesSaveError::Failed(error)))?;
    let (registry, _) = DatSourceRegistry::from_config(&config);
    let mut matches: Vec<SafeMatch> = registry
        .entries()
        .iter()
        // Cheapest first: an assigned catalogue's file is not looked at.
        .filter(|entry| {
            (entry.platform.is_none() || refilable(entry)) && !entry.automatic_system_declined
        })
        .filter_map(|entry| safe_match(entry, &recognition_state(entry)))
        .collect();
    if matches.is_empty() || !wanted() {
        return Ok(None);
    }
    matches.sort_by(|a, b| a.source_id.cmp(&b.source_id));
    apply_safe_matches(config_path, &revision, &registry, &matches).map(Some)
}

/// Sets the systems that are certain for these catalogues, just checked, as
/// [`apply_automatic_matches`] would, for the caller to save with them.
pub(crate) fn set_certain_systems(registry: &mut DatSourceRegistry, ids: &[String], batch: &str) {
    for id in ids {
        let Some(entry) = registry.get_mut(id) else {
            continue;
        };
        if entry.platform.is_some() || entry.automatic_system_declined {
            continue;
        }
        let Some(found) = safe_match(entry, &recognition_state(entry)) else {
            continue;
        };
        entry.platform = Some(found.platform.to_string());
        entry.platform_recognised_from = Some(found.header_name);
        entry.recognition_receipt = Some(RecognitionReceipt {
            batch: batch.to_string(),
            platform: found.platform.to_string(),
        });
    }
}

/// Sets the system of one catalogue that has just proved itself on a game of
/// `platform`, as recognised by EmuWiz and with the same Undo. `None`, writing
/// nothing, when it has a system, when the person undid or cleared one, or
/// when its header does not make `platform` certain. A save by someone else in
/// between is read again, never overwritten.
pub fn apply_automatic_match_for(
    config_path: &Path,
    source_id: &str,
    platform: &str,
) -> Result<Option<ListChange>, ApplyRefusal> {
    let mut tries = 5;
    loop {
        let (config, before) = load_dat_sources_config_with_revision(config_path)
            .map_err(|error| ApplyRefusal::Settings(DatSourcesSaveError::Failed(error)))?;
        let (registry, _) = DatSourceRegistry::from_config(&config);
        let Some(found) = registry
            .get(source_id)
            .filter(|entry| entry.platform.is_none() && !entry.automatic_system_declined)
            .and_then(|entry| safe_match(entry, &recognition_state(entry)))
            .filter(|found| same_platform(found.platform, platform))
        else {
            return Ok(None);
        };
        match apply_safe_matches(config_path, &before, &registry, &[found]) {
            Ok(applied) => {
                return Ok(Some(ListChange {
                    before,
                    after: applied.revision,
                    added: Vec::new(),
                    taken_out: None,
                    recognised: applied
                        .registry
                        .get(source_id)
                        .cloned()
                        .into_iter()
                        .collect(),
                }));
            }
            Err(ApplyRefusal::Settings(DatSourcesSaveError::ChangedElsewhere)) if tries > 1 => {
                tries -= 1;
            }
            Err(refusal) => return Err(refusal),
        }
    }
}

/// The system was applied by EmuWiz from a recognised header, not chosen by a
/// person and not left by an unknown older build.
///
/// Only when the header is the very one the system was applied from: a header
/// that changed since is a disagreement, left for the person.
fn refilable(entry: &DatSourceEntry) -> bool {
    let header = entry
        .health
        .current_header()
        .and_then(|header| header.name.as_deref());
    entry.platform.is_some()
        && assigned_by_recognition(entry)
        && header.is_some()
        && header == entry.platform_recognised_from.as_deref()
}

fn safe_match(entry: &DatSourceEntry, state: &RecognitionState) -> Option<SafeMatch> {
    // A system EmuWiz itself applied from an earlier reading of the header, and
    // the header now says another one for certain (an older version filed the
    // Apple IIGS lists under Apple II): safe to file again, with Undo. A system
    // a person chose is never touched.
    let refiled = group(entry, state) == RecognitionGroup::Conflict && refilable(entry);
    if group(entry, state) != RecognitionGroup::SafeMatch && !refiled {
        return None;
    }
    let RecognitionState::Recognised(CatalogueRecognition::Games { platform }) = *state else {
        return None;
    };
    let header = entry.health.current_header()?;
    Some(SafeMatch {
        source_id: entry.id.clone(),
        display_name: entry.display_name.clone(),
        platform,
        header_name: header.name.clone()?,
        observed: header.observed.clone(),
    })
}

/// Why nothing was applied.
#[derive(Debug)]
pub enum ApplyRefusal {
    /// The preview was empty.
    NothingToApply,
    /// The settings file could not be read, changed, or could not be saved.
    Settings(DatSourcesSaveError),
    /// A catalogue in the preview no longer matches it.
    Stale {
        display_name: String,
        reason: &'static str,
    },
}

impl std::fmt::Display for ApplyRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NothingToApply => f.write_str("There was nothing to apply."),
            Self::Settings(error) => write!(f, "Nothing was changed: {error}."),
            Self::Stale {
                display_name,
                reason,
            } => write!(
                f,
                "Nothing was changed: {display_name} {reason}. Check your catalogues again, \
                 then review the new list."
            ),
        }
    }
}

/// The result of an apply.
#[derive(Debug, Clone)]
pub struct AppliedMatches {
    pub registry: DatSourceRegistry,
    pub revision: DatSourcesRevision,
    pub applied: Vec<SafeMatch>,
    /// The Undo receipt batch every applied catalogue now carries.
    pub batch: String,
}

/// Sets the system of every catalogue in `preview`, all or nothing.
///
/// `checked` is the registry the preview was made from. Its validation
/// records may be newer than the saved ones (a check the person has not
/// saved yet). Apply never saves those records: it writes only each
/// system, the header name it was recognised from, and the Undo receipt.
/// Saving a newer check stays with Save setup, which also marks earlier
/// results for a changed catalogue stale.
///
/// Refuses, writing nothing, unless the settings file still has
/// `expected` (so the person saw the current setup) and each previewed
/// catalogue is, in the saved settings, still the same file, enabled and
/// with no system set; is still recognised from `checked` as the same
/// ordinary game list; and is on disk still exactly the file (size and
/// modification time) whose header was read.
pub fn apply_safe_matches(
    config_path: &Path,
    expected: &DatSourcesRevision,
    checked: &DatSourceRegistry,
    preview: &[SafeMatch],
) -> Result<AppliedMatches, ApplyRefusal> {
    if preview.is_empty() {
        return Err(ApplyRefusal::NothingToApply);
    }
    let (config, revision) = load_dat_sources_config_with_revision(config_path)
        .map_err(|error| ApplyRefusal::Settings(DatSourcesSaveError::Failed(error)))?;
    if &revision != expected {
        return Err(ApplyRefusal::Settings(
            DatSourcesSaveError::ChangedElsewhere,
        ));
    }
    let (mut registry, _) = DatSourceRegistry::from_config(&config);
    for item in preview {
        let stale = |reason| ApplyRefusal::Stale {
            display_name: item.display_name.clone(),
            reason,
        };
        let saved = registry
            .get(&item.source_id)
            .ok_or_else(|| stale("is no longer in your setup"))?;
        let checked_entry = checked
            .get(&item.source_id)
            .ok_or_else(|| stale("is no longer in your setup"))?;
        if saved.path != checked_entry.path || saved.kind != checked_entry.kind {
            return Err(stale("now points at a different file"));
        }
        if (saved.platform.is_some() && !refilable(saved))
            || (checked_entry.platform.is_some() && !refilable(checked_entry))
        {
            return Err(stale("now has a system set"));
        }
        if !saved.enabled || !checked_entry.enabled {
            return Err(stale("has been turned off"));
        }
        // Recomputed from the checked record, including a fresh look at the
        // file's size and modification time.
        let state = recognition_state(checked_entry);
        if safe_match(checked_entry, &state).as_ref() != Some(item) {
            return Err(stale("changed after it was checked"));
        }
    }
    // The Undo receipt goes into the same atomic write as the systems, so
    // there is no moment at which a system is saved without its receipt.
    let batch = format!("{}-{}", now_unix_nanos(), expected.label());
    for item in preview {
        if let Some(entry) = registry.get_mut(&item.source_id) {
            entry.platform = Some(item.platform.to_string());
            entry.platform_recognised_from = Some(item.header_name.clone());
            entry.platform_chosen_by_person = false;
            entry.platform_from_suggestion = false;
            entry.automatic_system_declined = false;
            entry.recognition_receipt = Some(RecognitionReceipt {
                batch: batch.clone(),
                platform: item.platform.to_string(),
            });
        }
    }
    let revision =
        save_dat_sources_config_if_unchanged(config_path, expected, &registry.to_config())
            .map_err(ApplyRefusal::Settings)?;
    Ok(AppliedMatches {
        registry,
        revision,
        applied: preview.to_vec(),
        batch,
    })
}

fn now_unix_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default()
}

/// Whether Undo may clear this catalogue's system: it still carries the
/// receipt and the exact system that apply wrote, and nobody chose a system
/// for it since (choosing one by hand drops the receipt).
fn still_as_applied(entry: &DatSourceEntry, receipt: &RecognitionReceipt) -> bool {
    entry.platform.as_deref() == Some(receipt.platform.as_str())
        && entry.platform_recognised_from.is_some()
}

/// The most recent apply that Undo can still reverse, read from the saved
/// receipts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoableApply {
    pub batch: String,
    /// Catalogues whose system Undo would clear, by display name.
    pub catalogues: Vec<String>,
}

/// Orders batches by when they were applied; an unreadable time sorts first.
fn batch_order(batch: &str) -> (u128, &str) {
    let nanos = batch
        .split_once('-')
        .and_then(|(nanos, _)| nanos.parse().ok())
        .unwrap_or_default();
    (nanos, batch)
}

/// The latest apply with at least one catalogue still exactly as it set it.
pub fn last_undoable_apply(registry: &DatSourceRegistry) -> Option<UndoableApply> {
    let batch = registry
        .entries()
        .iter()
        .filter_map(|entry| {
            let receipt = entry.recognition_receipt.as_ref()?;
            still_as_applied(entry, receipt).then_some(receipt.batch.as_str())
        })
        .max_by(|a, b| batch_order(a).cmp(&batch_order(b)))?
        .to_string();
    let catalogues = registry
        .entries()
        .iter()
        .filter(|entry| {
            entry
                .recognition_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.batch == batch && still_as_applied(entry, receipt))
        })
        .map(|entry| entry.display_name.clone())
        .collect();
    Some(UndoableApply { batch, catalogues })
}

/// The result of an Undo.
#[derive(Debug, Clone)]
pub struct UndoneApply {
    pub registry: DatSourceRegistry,
    pub revision: DatSourcesRevision,
    /// Source ids whose system was cleared.
    pub cleared: Vec<String>,
    /// Display names of catalogues from that apply that were changed later
    /// and so were left exactly as they are.
    pub left_alone: Vec<String>,
}

/// Undoes the apply `batch` from its saved receipts. Works after a restart
/// or reload because nothing is kept in memory.
///
/// Clears the system of each catalogue that still holds exactly what the
/// apply wrote, and leaves every other setting and every later change alone.
/// The receipts of that apply are removed in the same atomic, conditional
/// write, so repeating Undo finds nothing to do and changes nothing.
pub fn undo_apply(
    config_path: &Path,
    expected: &DatSourcesRevision,
    batch: &str,
) -> Result<UndoneApply, ApplyRefusal> {
    let (config, revision) = load_dat_sources_config_with_revision(config_path)
        .map_err(|error| ApplyRefusal::Settings(DatSourcesSaveError::Failed(error)))?;
    if &revision != expected {
        return Err(ApplyRefusal::Settings(
            DatSourcesSaveError::ChangedElsewhere,
        ));
    }
    let (mut registry, _) = DatSourceRegistry::from_config(&config);
    let ids: Vec<String> = registry
        .entries()
        .iter()
        .filter(|entry| {
            entry
                .recognition_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.batch == batch)
        })
        .map(|entry| entry.id.clone())
        .collect();
    let mut cleared = Vec::new();
    let mut left_alone = Vec::new();
    for id in &ids {
        let Some(entry) = registry.get_mut(id) else {
            continue;
        };
        let Some(receipt) = entry.recognition_receipt.take() else {
            continue;
        };
        if still_as_applied(entry, &receipt) {
            entry.platform = None;
            entry.platform_recognised_from = None;
            entry.automatic_system_declined = true;
            cleared.push(id.clone());
        } else {
            // Changed afterwards by something that does not record who set
            // it: the system stays, and it no longer claims to be the
            // recognised one, so it reads as unrecorded, not as applied.
            entry.platform_recognised_from = None;
            left_alone.push(entry.display_name.clone());
        }
    }
    if cleared.is_empty() {
        return Err(ApplyRefusal::NothingToApply);
    }
    let revision =
        save_dat_sources_config_if_unchanged(config_path, expected, &registry.to_config())
            .map_err(ApplyRefusal::Settings)?;
    Ok(UndoneApply {
        registry,
        revision,
        cleared,
        left_alone,
    })
}

#[cfg(test)]
#[path = "recognition/tests.rs"]
mod tests;
