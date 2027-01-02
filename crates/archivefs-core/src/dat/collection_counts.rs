//! How much of the collection is identified, counted once.
//!
//! Three different things used to be mixed in the figures people saw: the
//! library's *archive records* (which keep old locations a rename or a move
//! left behind), the *current games* the Library actually lists, and the
//! *per-catalogue results* saved for them (a game can have several). This
//! module defines each count in one place:
//!
//! * `archive_records`: every row in the library database.
//! * `historical_records`: rows that are not current games (superseded old
//!   locations, retired rows of sources no longer configured), by the same
//!   rule the Library and automatic identification use. Never counted below.
//! * `current_games`: `archive_records - historical_records`.
//!
//! Every current game is then counted in exactly one of: verified, checked
//! without a match, needs a choice, needs checking again, ready to check, or
//! waiting (with the reason). So the six parts always add up to
//! `current_games`, whatever number of catalogue results a game has.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::auto_identify::PlannedGames;
use super::catalogue_selection::{CatalogueInventoryInputs, ListsInUse};
use super::configured_catalogues::{
    ConfiguredCatalogue, configured_catalogues, resolve_configured_catalogue_in, same_catalogues,
};
use super::game_check::CheckWhy;
use super::open_decisions::{
    NamedEntries, OpenDecisions, named_entries, names_entries, unknown_folders,
};
use super::reaudit::{
    FirstMatchScope, FirstMatchWait, old_location_rows, plan_first_matching_in, unless_stopped,
};
use crate::Database;
use crate::catalogue_health::{
    FolderFinding, finding_at, missing_is_known, storage_findings_or_unconfirmed,
};
use crate::database::{SavedDatEvidenceRow, SavedDatEvidenceStatus};

/// Why a current game that has no result cannot be checked right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WaitingFor {
    /// Its system is not known yet.
    SystemKnown,
    /// No usable catalogue is installed for its system.
    Catalogue,
    /// The file is missing or its storage is not connected.
    FileAccess,
    /// On network storage, an archive mount that is not ready, or other
    /// storage that is read only when asked.
    NetworkStorage,
    /// Lists are installed for its system, but none of them covers this kind
    /// of file: checking it could not end in an answer, so it is not read.
    KindNotListed,
}

/// Every current game in exactly one part. Used for the whole collection and
/// for each system.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Buckets {
    pub current_games: usize,
    /// Current exact match in at least one installed catalogue, or matched
    /// before on storage that cannot show whether the file changed since
    /// (counted in `verified_unconfirmed` too).
    pub verified: usize,
    /// Of `verified`: matched earlier, on storage (an archive mount) that
    /// cannot confirm the file is unchanged. Never shown as fully verified.
    pub verified_unconfirmed: usize,
    /// Of `verified`: by an older revision of their list only. They are checked
    /// again with the one in use now, and count until that has its answer.
    pub verified_by_older: usize,
    /// Folders ScummVM's own detector recognised from their files. Identified,
    /// but not an exact catalogue match, so never part of `verified`.
    pub identified_by_scummvm: usize,
    /// Checked as whole sets against an arcade list. A game a catalogue also
    /// lists exactly is `verified`, as on every other page.
    pub arcade_sets_checked: usize,
    /// Of `arcade_sets_checked`: complete, with all the sets they need.
    pub arcade_sets_complete: usize,
    /// Checked against the installed catalogues and listed in none.
    pub checked_no_match: usize,
    /// Read, but the catalogues could not settle it (the entries only resemble
    /// it or disagree, the archive's contents cannot be matched).
    /// Not tried again until the file or a catalogue changes.
    pub checked_unsettled: usize,
    /// Why, in plain words, and how many.
    pub unsettled_reasons: BTreeMap<String, usize>,
    /// The file's exact contents are listed under more than one title; waits
    /// for a person's choice. Only games where choosing settles it: entries
    /// that merely resemble the file, or disagree, are `checked_unsettled`.
    pub needs_choice: usize,
    /// The catalogues give it different names and the person decided (use
    /// one, keep the current name, or later): not asked about again while the
    /// file and the names stay as they were. Never verified by that.
    pub name_decided: usize,
    /// A scan found the file gone from this place (`last_verified_missing_at`)
    /// while the folder's own storage is there: an old location the file left,
    /// often with the same game now verified at its new place. Decided before
    /// anything else, whatever result was once saved for it, so it is never
    /// queued or counted as a game. Nothing is deleted or merged; Clean Up
    /// Library can tidy such records.
    pub file_moved: usize,
    /// An earlier result is no longer current (file or catalogue changed).
    pub needs_checking_again: usize,
    /// Of `needs_checking_again`: the last try did not finish, and the next
    /// one waits as in `tried_again_later`.
    pub checked_again_later: usize,
    /// Of `needs_checking_again`: the game's file changed since it was
    /// checked, so its content has to be verified again.
    pub file_changed: usize,
    /// Of `needs_checking_again`: the file is as it was and only a catalogue
    /// changed since; it waits to be compared with the new one.
    pub catalogues_changed: usize,
    /// No result yet; accessible, with a catalogue that can check it now.
    pub ready_to_check: usize,
    /// No result yet: the last try could not read the file. Tried again by
    /// itself after a day, or a week when it keeps taking too long.
    pub tried_again_later: usize,
    /// No result yet and not checkable now, with the reason.
    pub waiting: BTreeMap<WaitingFor, usize>,
    /// Games none of the above could place. Always 0 unless a new state
    /// appeared; shown so a gap is visible instead of hidden.
    pub unplaced: usize,
}

impl Buckets {
    pub fn waiting_total(&self) -> usize {
        self.waiting.values().sum()
    }

    /// Games that still need a result: nothing saved yet, or no longer current.
    pub fn unchecked(&self) -> usize {
        self.ready_to_check
            + self.tried_again_later
            + self.waiting_total()
            + self.needs_checking_again
    }

    fn parts(&self) -> usize {
        self.verified
            + self.identified_by_scummvm
            + self.arcade_sets_checked
            + self.checked_no_match
            + self.checked_unsettled
            + self.needs_choice
            + self.name_decided
            + self.file_moved
            + self.needs_checking_again
            + self.ready_to_check
            + self.tried_again_later
            + self.waiting_total()
            + self.unplaced
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CollectionCounts {
    pub archive_records: usize,
    pub historical_records: usize,
    /// Games an emulator installed itself. They are the person's games, but no
    /// catalogue lists them, so they are in none of the parts below.
    pub installed_games: usize,
    /// Switch updates and DLC (by the title ID in their names): in the list
    /// and in their own state, but in no part of the counts and not in the
    /// total, so the parts still add up to the games.
    pub updates_and_dlc: usize,
    /// Of those: known to be missing from their storage (not counted as here).
    pub updates_and_dlc_missing: usize,
    /// The whole collection, without those.
    pub all: Buckets,
    /// The same, for each system (`"(no system)"` for games without one).
    pub by_system: BTreeMap<String, Buckets>,
    /// The systems with a catalogue in use, and what kind. Without a normal
    /// game list most of their games stay unverified, however many are checked.
    pub lists: BTreeMap<String, ListsInUse>,
    /// Installed extras lists that name games the person has but are not
    /// used for their system yet; a proposal only.
    pub extras: Vec<super::extras_lists::ExtrasProposal>,
    /// What the last change of the catalogues did, once compared.
    pub change: Option<super::catalogue_change::ChangeTally>,
    /// For each current game that is not verified: why, in the same terms the
    /// parts above use (see [game_check](super::game_check)). Verified games,
    /// arcade sets and old locations are not listed.
    pub by_game: HashMap<i64, super::game_check::GameCheck>,
    /// Every current game's whole state (where it stands and the separate
    /// facts), the one decision the parts above are counted from.
    pub states: HashMap<i64, super::game_check::GameState>,
    /// What only a person can decide: the titles behind `needs_choice`, and
    /// the folders behind the games that wait for a system.
    pub decisions: super::open_decisions::OpenDecisions,
    /// For each system, the catalogue families any saved result of its games
    /// came from: what has been tried when a game is in no catalogue.
    pub families_used: BTreeMap<String, BTreeSet<super::model::DatEcosystem>>,
    /// The catalogues kept changing while the games were counted, so these
    /// numbers are out of date already: the caller counts again by itself.
    pub catalogues_changed: bool,
}

impl std::ops::Deref for CollectionCounts {
    type Target = Buckets;
    fn deref(&self) -> &Buckets {
        &self.all
    }
}

impl CollectionCounts {
    /// The lists in use for `system`. `None`: there is none.
    pub fn lists_for(&self, system: &str) -> Option<ListsInUse> {
        let known = crate::canonical_platform_for_alias(system).unwrap_or(system);
        let of_it = self
            .lists
            .iter()
            .filter(|(one, _)| super::catalogue_recognition::same_platform(one, known))
            .map(|(_, lists)| *lists);
        of_it.reduce(|a, b| ListsInUse {
            normal: a.normal || b.normal,
            managed: a.managed || b.managed,
        })
    }

    /// Only special lists are in use for `system`: what they do not name says
    /// nothing about a game, so it waits for a normal list.
    pub fn special_lists_only(&self, system: &str) -> bool {
        self.lists_for(system).is_some_and(|lists| !lists.normal)
    }

    /// Games compared with special lists only: how many of
    /// `checked_no_match`, and how many of `checked_unsettled`.
    pub fn compared_with_special_lists(&self) -> (usize, usize) {
        let systems = self.by_system.iter();
        systems
            .filter(|(system, _)| self.special_lists_only(system))
            .fold((0, 0), |(no_match, unsettled), (_, part)| {
                (
                    no_match + part.checked_no_match,
                    unsettled + part.checked_unsettled,
                )
            })
    }

    /// Whether the parts add up to the current games, for the collection and
    /// for every system.
    pub fn is_consistent(&self) -> bool {
        self.all.parts() == self.all.current_games
            && self.archive_records
                == self.all.current_games + self.historical_records + self.updates_and_dlc
            && self
                .by_system
                .values()
                .all(|system| system.parts() == system.current_games)
            && self
                .by_system
                .values()
                .map(|system| system.current_games)
                .sum::<usize>()
                == self.all.current_games
    }
}

/// Counts the collection from the library database and the installed
/// catalogues. Opens the library read-only and reads no game content; it does
/// look at whether each unchecked game's file is reachable (metadata only).
pub fn collection_counts(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<CollectionCounts, String> {
    counts_by_game(
        database_path,
        inputs,
        &Default::default(),
        &mut |_, _, _| {},
    )
}

/// [`collection_counts`] that gives up (with
/// [`PLANNING_STOPPED`](super::reaudit::PLANNING_STOPPED)) once `stop` is raised.
pub fn collection_counts_unless_stopped(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<CollectionCounts, String> {
    counts_by_game(database_path, inputs, stop, &mut |_, _, _| {})
}

/// [`collection_counts`], telling `each` where every record went: its record,
/// its system, and the parts with only that game in them (`None` for a record
/// that is history, not a current game).
pub fn collection_counts_by_game(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    each: &mut dyn FnMut(&crate::PersistedArchive, &str, Option<&Buckets>),
) -> Result<CollectionCounts, String> {
    counts_by_game(database_path, inputs, &Default::default(), each)
}

/// [`collection_counts_unless_stopped`], also compared game by game with what
/// was verified before the last change of the catalogues. `note` and
/// `outdated` as in [`catalogue_change`](super::catalogue_change). Also hands
/// over the games it planned for, so that the background pass that follows need
/// not look at every game again; `None` when the catalogues changed meanwhile.
pub fn collection_counts_since_change(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    stop: &std::sync::atomic::AtomicBool,
    note: &Path,
    outdated: &Path,
) -> Result<(CollectionCounts, Option<PlannedGames>), String> {
    let failed = |error: crate::ArchiveFsError| error.to_string();
    let mut compare =
        super::catalogue_change::Compare::start(database_path, note).map_err(failed)?;
    let mut each = |record: &crate::PersistedArchive, _: &str, one: Option<&Buckets>| {
        if let Some(one) = one {
            compare.game(record.id, one);
        }
    };
    let (mut counts, planned) =
        counts_and_plan_from(database_path, inputs, stop, &mut each, &mut || {})?;
    counts.change = compare.finish(outdated).map_err(failed)?;
    Ok((counts, planned))
}

fn counts_by_game(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    stop: &std::sync::atomic::AtomicBool,
    each: &mut dyn FnMut(&crate::PersistedArchive, &str, Option<&Buckets>),
) -> Result<CollectionCounts, String> {
    counts_and_plan_from(database_path, inputs, stop, each, &mut || {}).map(|(counts, _)| counts)
}

/// A count during which `listed` runs each time the catalogues were listed.
#[cfg(test)]
pub(crate) fn collection_counts_while(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    listed: &mut dyn FnMut(),
) -> Result<CollectionCounts, String> {
    let stop = Default::default();
    counts_and_plan_from(database_path, inputs, &stop, &mut |_, _, _| {}, listed)
        .map(|(counts, _)| counts)
}

/// How often one count looks at the games again because an update of the
/// catalogues arrived meanwhile.
const LOOKS_AGAIN: usize = 2;

fn counts_and_plan_from(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    stop: &std::sync::atomic::AtomicBool,
    each: &mut dyn FnMut(&crate::PersistedArchive, &str, Option<&Buckets>),
    listed: &mut dyn FnMut(),
) -> Result<(CollectionCounts, Option<PlannedGames>), String> {
    unless_stopped(Some(stop))?;
    super::rom_organisation::switch_contents::use_kept_switch_contents(database_path);
    let mut configured = configured_catalogues(inputs);
    crate::phase_log::mark("count: catalogue lists read and hashed");
    let mut looks_again = LOOKS_AGAIN;
    let (gathered, catalogues_changed) = loop {
        listed();
        let gathered = gather(database_path, inputs, stop, &configured)?;
        let now = configured_catalogues(inputs);
        let changed = !same_catalogues(&configured, &now);
        if !changed || looks_again == 0 {
            break (gathered, changed);
        }
        looks_again -= 1;
        configured = now;
    };
    crate::phase_log::mark("count: catalogues looked at again");
    let mut counts = count_gathered(database_path, inputs, &configured, &gathered, each)?;
    crate::phase_log::mark("count: games placed in the counts");
    counts.catalogues_changed = catalogues_changed;
    let planned = (!catalogues_changed).then(|| PlannedGames::new(gathered.plan, configured));
    Ok((counts, planned))
}

/// What a count knows about the games, read with one list of the catalogues.
struct Gathered {
    archives: Vec<crate::PersistedArchive>,
    /// Storage that is away or cannot be relied on now.
    storage: Vec<FolderFinding>,
    historical: HashSet<i64>,
    rows_by_game: HashMap<i64, Vec<SavedDatEvidenceRow>>,
    reasons: HashMap<i64, String>,
    /// Games with an earlier result whose next try waits.
    later: HashSet<i64>,
    installed_games: usize,
    arcade_sets: HashMap<i64, bool>,
    named: NamedEntries,
    /// Games whose differing names the person has decided about, while that
    /// decision stands (same file, same names).
    name_decided: HashSet<i64>,
    confirmed_folders: Vec<crate::confirmed_folders::Rule>,
    plan: super::reaudit::FirstMatchPlan,
}

fn gather(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    stop: &std::sync::atomic::AtomicBool,
    configured: &HashMap<String, ConfiguredCatalogue>,
) -> Result<Gathered, String> {
    let for_platform = |platform: &str| {
        super::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
    };
    let resolve = |source: &str| resolve_configured_catalogue_in(configured, source, inputs);

    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let archives = db.load_archives().map_err(|e| e.to_string())?;
    crate::phase_log::mark("count: every game loaded with its saved reports");
    let marked = |one: &crate::PersistedArchive| one.last_verified_missing_at.is_some();
    let storage = if archives.iter().any(marked) {
        storage_findings_or_unconfirmed(&db, &crate::bounded_paths::PathGate::new())
    } else {
        Vec::new()
    };
    let historical: HashSet<i64> = old_location_rows(&db, database_path, &archives)?;
    let mut rows_by_game: HashMap<i64, Vec<SavedDatEvidenceRow>> = HashMap::new();
    for row in db
        .saved_dat_evidence_status_unless_stopped(configured, Some(stop))
        .map_err(|e| e.to_string())?
    {
        rows_by_game.entry(row.archive_id).or_default().push(row);
    }
    crate::phase_log::mark("count: saved results read and compared with the lists");
    let attempts = db.dat_recheck_attempts().map_err(|e| e.to_string())?;
    let later = super::reaudit::next_try_waits(&attempts, &rows_by_game, configured);
    let installed_games = db.shown_installed_games().map_err(|e| e.to_string())?;
    let reasons: HashMap<i64, String> = attempts
        .into_iter()
        .map(|attempt| (attempt.archive_id, attempt.reason))
        .collect();
    crate::phase_log::mark("count: re-check notes and installed games");
    let arcade_sets = audited_sets(database_path)?;
    crate::phase_log::mark("count: arcade sets");
    let named =
        named_entries(&db, &archives, &historical, &rows_by_game).map_err(|e| e.to_string())?;
    crate::phase_log::mark("count: names of the games");
    // A decision stands for the file and the names it was made on. Nothing
    // ever saved is no decisions; decisions that cannot be read now are not:
    // the count fails like for any other read, and no game is asked about
    // again because of it.
    let name_decided: HashSet<i64> = db
        .all_name_candidates()
        .map_err(|e| e.to_string())?
        .into_iter()
        // (Whether a row is about the very file the library has now is the
        // reader's to say: it follows a rename and drops another game's.)
        .filter(|one| one.standing_decision().is_some())
        .map(|one| one.archive_id)
        .collect();
    // Unreadable confirmations change only what is said about a folder.
    let confirmed_folders =
        crate::confirmed_folders::load(&crate::confirmed_folders::store_path(database_path))
            .map(|rules| rules.rules)
            .unwrap_or_default();
    // The same view the background pass has, so what is counted ready is
    // what the pass will read.
    let plan = plan_first_matching_in(
        database_path,
        configured,
        &for_platform,
        &resolve,
        FirstMatchScope {
            archive_mounts: true,
            stop: Some(stop),
            ..Default::default()
        },
    )?;
    crate::phase_log::mark("count: games without a result planned");
    Ok(Gathered {
        archives,
        storage,
        historical,
        rows_by_game,
        reasons,
        later,
        installed_games,
        arcade_sets,
        named,
        name_decided,
        confirmed_folders,
        plan,
    })
}

fn count_gathered(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
    configured: &HashMap<String, ConfiguredCatalogue>,
    gathered: &Gathered,
    each: &mut dyn FnMut(&crate::PersistedArchive, &str, Option<&Buckets>),
) -> Result<CollectionCounts, String> {
    let Gathered {
        archives,
        storage,
        historical,
        rows_by_game,
        reasons,
        later,
        installed_games,
        arcade_sets,
        named,
        name_decided,
        confirmed_folders,
        plan,
    } = gathered;
    let ready: HashSet<i64> = plan
        .plan
        .groups
        .iter()
        .flat_map(|group| group.items.iter().map(|item| item.archive_id))
        .collect();
    let platforms = current_platforms(database_path)?;

    let mut counts = CollectionCounts {
        archive_records: archives.len(),
        installed_games: *installed_games,
        lists: super::catalogue_selection::systems_with_lists(inputs),
        ..Default::default()
    };
    for archive in archives {
        super::reaudit::note_progress();
        if historical.contains(&archive.id) {
            counts.historical_records += 1;
            let system = platforms.get(&archive.id).map(String::as_str);
            each(archive, system.unwrap_or("(no system)"), None);
            continue;
        }
        let system = platforms
            .get(&archive.id)
            .cloned()
            .unwrap_or_else(|| "(no system)".to_string());
        let rows = rows_by_game
            .get(&archive.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let marked_gone = archive.last_verified_missing_at.is_some();
        let facts = Facts {
            id: archive.id,
            rows,
            ready: &ready,
            plan,
            arcade: arcade_sets.get(&archive.id).copied(),
            identified_by_scummvm: scummvm_identified(
                &archive.archive_kind,
                archive.platform_source.as_deref(),
            ),
            missing: marked_gone && {
                let found = finding_at(&archive.absolute_path, storage);
                missing_is_known(found.map(|(_, state)| state))
            },
            marked_gone,
            no_system: !platforms.contains_key(&archive.id),
            can_choose: named.titles.contains_key(&archive.id),
            name_decided: name_decided.contains(&archive.id),
            reason: reasons.get(&archive.id).map(String::as_str),
            later: later.contains(&archive.id),
            ext: archive
                .absolute_path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default(),
            chd_cause: None,
        };
        let facts = Facts {
            chd_cause: (facts.ext == "chd" && facts.reason.is_some_and(is_nothing_to_compare))
                .then(|| super::chd_track_audit::comparison_cause(&archive.absolute_path))
                .flatten(),
            ..facts
        };
        counts.states.insert(archive.id, game_state(&facts));
        if !super::rom_organisation::switch_kind::counts_as_a_game(
            &archive.absolute_path,
            platforms.get(&archive.id).map(String::as_str),
        ) {
            counts.updates_and_dlc += 1;
            counts.updates_and_dlc_missing += usize::from(facts.missing);
            each(archive, &system, None);
            continue;
        }
        place(&mut counts.all, &facts);
        let mut one = Buckets::default();
        place(&mut one, &facts);
        each(archive, &system, Some(&one));
        if let Some(check) = super::game_check::check_of(&one) {
            counts.by_game.insert(archive.id, check);
        }
        place(counts.by_system.entry(system).or_default(), &facts);
    }
    let mut decisions = OpenDecisions::default();
    let mut no_system = Vec::new();
    for archive in archives {
        match counts.by_game.get(&archive.id).map(|check| &check.why) {
            Some(CheckWhy::NeedsChoice) => {
                decisions
                    .titles
                    .extend(named.titles.get(&archive.id).cloned());
            }
            Some(CheckWhy::Unsettled(reason)) if reason == REASON_NO_EXACT_ENTRY => {
                decisions
                    .nothing_to_choose
                    .extend(named.nothing_to_choose.get(&archive.id).cloned());
            }
            Some(CheckWhy::Waiting(WaitingFor::SystemKnown)) => no_system.push(archive),
            _ => {}
        }
    }
    decisions.folders = unknown_folders(no_system.into_iter(), confirmed_folders);
    counts.decisions = decisions;
    counts.families_used = families_used(database_path)?;
    counts.extras = super::extras_lists::extras_proposals_in(configured, database_path, inputs)
        .unwrap_or_default();
    Ok(counts)
}

struct Facts<'a> {
    id: i64,
    rows: &'a [SavedDatEvidenceRow],
    ready: &'a HashSet<i64>,
    plan: &'a super::reaudit::FirstMatchPlan,
    /// Checked as an arcade set, and whether that set is complete.
    arcade: Option<bool>,
    /// A ScummVM game folder its own detector recognised by its files (not by
    /// a guess from file names): ScummVM is the authority, no list applies.
    identified_by_scummvm: bool,
    /// A scan found the file gone from this place, and its storage is there.
    missing: bool,
    /// A scan marked it as gone, whether or not its storage is there now.
    marked_gone: bool,
    /// Nothing says which system it is for.
    no_system: bool,
    /// Several titles fit its exact contents: a person can settle it.
    can_choose: bool,
    /// The person decided about the different names its catalogues give it.
    name_decided: bool,
    reason: Option<&'a str>,
    /// The next try to check it again waits.
    later: bool,
    /// The game file's extension, lower case.
    ext: String,
    /// For a CHD no list could compare: why, from what was read of it.
    chd_cause: Option<String>,
}

/// A ScummVM game folder recognised by ScummVM's own file detection. A game it
/// matched only by file names (heuristic provenance) is not counted: its
/// version is unconfirmed.
fn scummvm_identified(kind: &str, platform_source: Option<&str>) -> bool {
    kind == "scummvm_directory" && platform_source == Some("header_identity")
}

fn current_platforms(database_path: &Path) -> Result<HashMap<i64, String>, String> {
    let conn = crate::database::open_read_only_connection(database_path).map_err(open_error)?;
    let mut statement = conn
        .prepare("SELECT archive_id, platform FROM platform_assignments WHERE is_current = 1")
        .map_err(read_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(read_error)?
        .collect::<Result<HashMap<_, _>, _>>()
        .map_err(read_error)?;
    Ok(rows)
}

/// What a count says when the library could not be read completely (a save is
/// in progress): never a short or empty number, always this.
pub const STILL_BEING_UPDATED: &str = "the library is still being updated";

fn open_error(error: impl std::fmt::Display) -> String {
    let text = error.to_string();
    let lower = text.to_lowercase();
    if lower.contains("database is locked") || lower.contains("busy") {
        STILL_BEING_UPDATED.to_string()
    } else {
        text
    }
}

fn read_error(error: rusqlite::Error) -> String {
    open_error(error)
}

fn families_used(
    database_path: &Path,
) -> Result<BTreeMap<String, BTreeSet<super::model::DatEcosystem>>, String> {
    let conn = crate::database::open_read_only_connection(database_path).map_err(open_error)?;
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT p.platform, d.dat_ecosystem FROM library_dat_identities d \
             JOIN platform_assignments p ON p.archive_id = d.archive_id AND p.is_current = 1 \
             WHERE d.dat_ecosystem IS NOT NULL",
        )
        .map_err(read_error)?;
    let mut used: BTreeMap<String, BTreeSet<_>> = BTreeMap::new();
    for row in statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(read_error)?
    {
        let (system, family) = row.map_err(read_error)?;
        if let Ok(family) = serde_json::from_value(serde_json::Value::String(family)) {
            used.entry(system).or_default().insert(family);
        }
    }
    Ok(used)
}

/// The files checked as whole sets against an arcade list, and whether the set
/// is complete. Ordinary lists were once audited by sets too: those say nothing
/// that the saved result of the file does not say.
fn audited_sets(database_path: &Path) -> Result<HashMap<i64, bool>, String> {
    use super::model::DatEcosystem as E;
    let conn = crate::database::open_read_only_connection(database_path).map_err(open_error)?;
    let mut statement = match conn.prepare(
        "SELECT archive_id, ecosystem, stale = 0 AND set_state_json = '\"complete\"' \
                AND dependency_state_json IN ('\"satisfied\"', '\"not_applicable\"') \
         FROM dat_set_audit_results WHERE archive_id IS NOT NULL",
    ) {
        Ok(statement) => statement,
        // A library from before set audits has none; any other failure (a save
        // holding the library) is not "none".
        Err(error) if error.to_string().contains("no such table") => return Ok(HashMap::new()),
        Err(error) => return Err(read_error(error)),
    };
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .map_err(read_error)?;
    let mut sets = HashMap::new();
    for row in rows {
        let (id, list, complete) = row.map_err(read_error)?;
        // An audit from before the kind of list was noted was an arcade one.
        let list = list.and_then(|list| serde_json::from_str::<E>(&list).ok());
        if list.is_none_or(|list| matches!(list, E::MAMEArcade | E::MAMESoftwareList | E::FBNeo)) {
            *sets.entry(id).or_insert(false) |= complete;
        }
    }
    Ok(sets)
}

/// What an undecided check said, in a few plain words per kind.
/// [`plain_unsettled_reason`], knowing the file type: a 3DS installer package
/// can never match a ROM list of another system, whatever platform it sits in.
pub fn unsettled_text(raw: &str, ext: &str) -> String {
    if ext == "cia" && raw.trim().starts_with("Format not represented") {
        return "a 3DS installer package, not a ROM for this system (open it in a 3DS list or move it)".into();
    }
    plain_unsettled_reason(raw)
}

/// A saved result that says a list gave a game nothing to compare with.
fn is_nothing_to_compare(raw: &str) -> bool {
    raw.starts_with("Not settled by ") && raw.ends_with(": it gave nothing to compare with")
}

/// A result that names entries, none of which the file's exact contents settle.
pub const REASON_NO_EXACT_ENTRY: &str = "the catalogue entries found for it do not confirm it";

/// The two unsettled reasons a person can settle by choosing between entries.
pub const REASON_DIFFERENT_NAMES: &str =
    "the catalogues give it different names and none ranks first";
pub const REASON_LISTED_TWICE: &str = "the catalogue lists it more than once";

/// Read, but no installed catalogue lists this kind of file in a way that
/// can be compared with it.
pub const REASON_NOT_MATCHABLE: &str =
    "no installed catalogue lists it in a way that can be matched";
/// The catalogue does not cover this kind of file at all.
pub const REASON_FORMAT_NOT_COVERED: &str = "its format is not covered by the catalogue";

pub fn plain_unsettled_reason(raw: &str) -> String {
    use super::library_verification::GAME_TOO_LARGE;
    let raw = raw.trim();
    if raw.ends_with(super::rvz_disc::NOT_READ) {
        super::rvz_disc::NOT_READ_CAUSE.into()
    } else if raw.ends_with(super::rvz_disc::NOT_SUPPORTED) {
        super::rvz_disc::NOT_SUPPORTED_CAUSE.into()
    } else if let Some(rest) = raw.strip_prefix(GAME_TOO_LARGE) {
        format!("the game inside its archive is larger than EmuWiz can check{rest}")
    } else if raw.starts_with("No catalogue of the system could give a definitive result") {
        REASON_NOT_MATCHABLE.into()
    } else if raw.starts_with("Archive member evidence") {
        "its archive's contents could not be matched to a catalogue entry".into()
    } else if raw.contains("catalogues disagree") || raw.contains("name it differently") {
        REASON_DIFFERENT_NAMES.into()
    } else if raw.contains("lists it more than once") {
        REASON_LISTED_TWICE.into()
    } else if raw.starts_with("Not settled by") {
        "the catalogue has no usable content evidence for it".into()
    } else if raw.starts_with("Format not represented") {
        REASON_FORMAT_NOT_COVERED.into()
    } else {
        "the catalogues could not settle it".into()
    }
}

/// Why an earlier result of a game no longer applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecheckCause {
    /// The file was rewritten or replaced since it was checked.
    FileChanged,
    /// The file is as it was; a catalogue of its system changed since.
    CatalogueChanged,
    /// Nothing shows a change, but the saved result cannot be confirmed
    /// (no proof kept with it, storage that cannot show a change, or only
    /// results that do not apply to this game).
    NotConfirmed,
}

/// Where one current game stands: the single decision behind every count and
/// every one-game answer. [place] adds it to the counts; [Placed::why] reads it
/// as the one game's check. Nothing else decides this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placed {
    /// Its file is gone from this place: an old location.
    FileMoved,
    /// One saved exact match that is still current.
    Verified,
    /// Recognised by ScummVM's own content-based detector; no catalogue
    /// applies, and no exact dump is claimed.
    IdentifiedByScummVm,
    /// A saved exact match whose content could not be confirmed by a look at
    /// the file now.
    VerifiedUnconfirmed,
    /// Checked as an arcade set; whether the set is complete.
    ArcadeSet { complete: bool },
    /// Several titles fit its exact contents: a person can choose.
    NeedsChoice,
    /// Its catalogues name it differently, and the person decided.
    NameDecided,
    /// Cannot be checked until something else is done.
    Waiting(WaitingFor),
    /// Several entries share its contents, so choosing would prove nothing.
    UnsettledNoExactEntry,
    /// Checked against the installed lists: none lists it.
    NoMatch,
    /// An earlier result no longer applies, and why; whether a retry is
    /// waiting.
    NeedsCheckingAgain { later: bool, cause: RecheckCause },
    /// Checked and not settled, with the saved reason text.
    Unsettled(String),
    /// The last try did not finish; the next try waits.
    TriedAgainLater,
    /// A catalogue is ready: it can be checked now.
    Ready,
    /// Nothing placed it.
    Unplaced,
}

impl Placed {
    /// Why the game needs checking again, when it does.
    pub fn recheck_cause(&self) -> Option<RecheckCause> {
        match self {
            Self::NeedsCheckingAgain { cause, .. } => Some(*cause),
            _ => None,
        }
    }

    /// The game's check as a window shows it; [None] for a verified game, an
    /// arcade set or a game nothing could place.
    pub fn why(&self) -> Option<CheckWhy> {
        Some(match self {
            Self::Verified
            | Self::IdentifiedByScummVm
            | Self::VerifiedUnconfirmed
            | Self::ArcadeSet { .. } => return None,
            // Decided by the person: nothing is asked or waited for.
            Self::Unplaced | Self::NameDecided => return None,
            Self::NoMatch => CheckWhy::NoMatch,
            Self::Unsettled(reason) => CheckWhy::Unsettled(reason.clone()),
            Self::UnsettledNoExactEntry => CheckWhy::Unsettled(REASON_NO_EXACT_ENTRY.to_string()),
            Self::NeedsChoice => CheckWhy::NeedsChoice,
            Self::FileMoved => CheckWhy::FileMoved,
            Self::NeedsCheckingAgain { later: true, .. } => CheckWhy::CheckedAgainLater,
            Self::NeedsCheckingAgain { later: false, .. } => CheckWhy::NeedsCheckingAgain,
            Self::TriedAgainLater => CheckWhy::TriedAgainLater,
            Self::Ready => CheckWhy::Ready,
            Self::Waiting(wait) => CheckWhy::Waiting(*wait),
        })
    }
}

fn placed(facts: &Facts<'_>) -> Placed {
    use SavedDatEvidenceStatus as S;
    let Facts {
        id,
        rows,
        ready,
        plan,
        arcade,
        identified_by_scummvm,
        missing,
        marked_gone,
        no_system,
        can_choose,
        name_decided,
        reason,
        later,
        ext,
        chd_cause,
    } = facts;
    let (id, rows, ready, plan, arcade, reason) = (*id, *rows, *ready, *plan, *arcade, *reason);
    // "Not in this list" is no answer from a list added since: such a game is
    // planned again, and the next pass reads it.
    let another_list_waits = ready.contains(&id)
        && !plan.settled_before.contains(&id)
        && !plan.retry_later.contains(&id);
    let current = |verdict: &dyn Fn(&str) -> bool| {
        rows.iter()
            .any(|row| row.status == S::Current && verdict(&row.saved_verdict))
    };
    if *missing {
        // Its file is gone from this place: an old location, not a game the
        // person has here, whatever was once saved for it.
        Placed::FileMoved
    } else if (rows.iter())
        .any(|row| row.status.counts() && row.saved_verdict == "verified_single_match")
    {
        Placed::Verified
    } else if rows
        .iter()
        .any(|row| row.status.counts_unconfirmed() && row.saved_verdict == "verified_single_match")
    {
        Placed::VerifiedUnconfirmed
    } else if *identified_by_scummvm {
        // ScummVM's own detector read the folder's files: no catalogue could
        // say more, and none is waited for.
        Placed::IdentifiedByScummVm
    } else if let Some(complete) = arcade {
        Placed::ArcadeSet { complete }
    } else if *can_choose {
        Placed::NeedsChoice
    } else if *marked_gone {
        // Its storage is away: nobody can know whether it is gone, and nobody
        // is asked for the system of a game that is not here.
        Placed::Waiting(WaitingFor::FileAccess)
    } else if *no_system {
        // An older "in no catalogue" says nothing while the system is unknown:
        // the right catalogue was never asked.
        Placed::Waiting(WaitingFor::SystemKnown)
    } else if current(&names_entries) {
        // Choosing would prove nothing, so nobody is asked to.
        Placed::UnsettledNoExactEntry
    } else if (current(&|v| v == "no_match") && !another_list_waits)
        || plan.not_listed_games.contains(&id)
    {
        Placed::NoMatch
    } else if rows.iter().any(|row| {
        matches!(
            row.status,
            S::MissingProof | S::FileChanged | S::ContentUnconfirmed | S::CatalogueChanged
        )
    }) {
        // A changed file says most: its content has to be read whatever the
        // catalogues did.
        let has = |status| rows.iter().any(|row| row.status == status);
        let cause = if has(S::FileChanged) {
            RecheckCause::FileChanged
        } else if has(S::CatalogueChanged) {
            RecheckCause::CatalogueChanged
        } else {
            RecheckCause::NotConfirmed
        };
        Placed::NeedsCheckingAgain {
            later: *later,
            cause,
        }
    } else if rows.iter().any(|row| row.status == S::FileUnavailable) {
        Placed::Waiting(WaitingFor::FileAccess)
    } else if rows.iter().any(|row| row.status == S::CatalogueUnavailable) && !ready.contains(&id) {
        // Only while no other list of its system can check it.
        Placed::Waiting(WaitingFor::Catalogue)
    } else if plan.settled_before.contains(&id)
        && *name_decided
        && plain_unsettled_reason(reason.unwrap_or("")) == REASON_DIFFERENT_NAMES
    {
        Placed::NameDecided
    } else if plan.settled_before.contains(&id) {
        Placed::Unsettled(match chd_cause {
            Some(cause) => cause.clone(),
            None => unsettled_text(reason.unwrap_or(""), ext),
        })
    } else if plan.checked_before_catalogues_changed.contains(&id)
        || (ready.contains(&id)
            && rows.iter().any(|row| {
                row.about_its_system
                    && (row.status == S::CatalogueUnavailable
                        || (row.status == S::Current && row.saved_verdict == "no_match"))
            }))
    {
        // Checked, and only the catalogues changed since (the list that
        // answered was replaced, or another one arrived): it is checked again,
        // but it is never "not checked yet".
        Placed::NeedsCheckingAgain {
            later: *later || plan.retry_later.contains(&id),
            cause: RecheckCause::CatalogueChanged,
        }
    } else if plan.retry_later.contains(&id) {
        Placed::TriedAgainLater
    } else if ready.contains(&id) {
        Placed::Ready
    } else if let Some((_, wait)) = plan.waiting_games.get(&id) {
        Placed::Waiting(match wait {
            FirstMatchWait::SystemUnknown => WaitingFor::SystemKnown,
            FirstMatchWait::KindNotListed => WaitingFor::KindNotListed,
            FirstMatchWait::NoCatalogue
            | FirstMatchWait::CatalogueUnusable(_)
            | FirstMatchWait::NeedsChoice { .. } => WaitingFor::Catalogue,
            FirstMatchWait::FileUnavailable | FirstMatchWait::StorageNotAnswering => {
                WaitingFor::FileAccess
            }
            FirstMatchWait::RemoteStorage => WaitingFor::NetworkStorage,
        })
    } else if !rows.is_empty() {
        // Only results that do not apply to this game: it needs its own.
        Placed::NeedsCheckingAgain {
            later: false,
            cause: RecheckCause::NotConfirmed,
        }
    } else {
        Placed::Unplaced
    }
}

/// One game's whole state from everything stored for it. The facts it
/// separates are filled where a source exists and left empty where none does.
fn game_state(facts: &Facts<'_>) -> super::game_check::GameState {
    use super::game_check::{GameFacts, GameState, StorageState};
    let placed = placed(facts);
    let storage = match placed {
        Placed::FileMoved => StorageState::FolderMoved,
        Placed::Waiting(WaitingFor::FileAccess) => StorageState::NotMounted,
        _ => StorageState::Unknown,
    };
    GameState {
        placed,
        facts: GameFacts {
            storage,
            ..GameFacts::default()
        },
    }
}

fn place(buckets: &mut Buckets, facts: &Facts<'_>) {
    buckets.current_games += 1;
    let placed = placed(facts);
    if matches!(placed, Placed::Verified | Placed::VerifiedUnconfirmed) {
        use SavedDatEvidenceStatus as S;
        let now = facts.rows.iter().any(|row| {
            matches!(row.status, S::Current | S::ContentUnconfirmed)
                && row.saved_verdict == "verified_single_match"
        });
        buckets.verified_by_older += usize::from(!now);
    }
    add_placed(buckets, placed);
}

/// Adds one placed game to the parts. The only place a count is raised.
pub(crate) fn add_placed(buckets: &mut Buckets, placed: Placed) {
    match placed {
        Placed::FileMoved => buckets.file_moved += 1,
        Placed::Verified => buckets.verified += 1,
        Placed::IdentifiedByScummVm => buckets.identified_by_scummvm += 1,
        Placed::VerifiedUnconfirmed => {
            buckets.verified += 1;
            buckets.verified_unconfirmed += 1;
        }
        Placed::ArcadeSet { complete } => {
            buckets.arcade_sets_checked += 1;
            buckets.arcade_sets_complete += usize::from(complete);
        }
        Placed::NeedsChoice => buckets.needs_choice += 1,
        Placed::NameDecided => buckets.name_decided += 1,
        Placed::Waiting(wait) => *buckets.waiting.entry(wait).or_insert(0) += 1,
        Placed::UnsettledNoExactEntry => {
            buckets.checked_unsettled += 1;
            *buckets
                .unsettled_reasons
                .entry(REASON_NO_EXACT_ENTRY.to_string())
                .or_insert(0) += 1;
        }
        Placed::NoMatch => buckets.checked_no_match += 1,
        Placed::NeedsCheckingAgain { later, cause } => {
            buckets.needs_checking_again += 1;
            buckets.checked_again_later += usize::from(later);
            buckets.file_changed += usize::from(cause == RecheckCause::FileChanged);
            buckets.catalogues_changed += usize::from(cause == RecheckCause::CatalogueChanged);
        }
        Placed::Unsettled(text) => {
            buckets.checked_unsettled += 1;
            *buckets.unsettled_reasons.entry(text).or_insert(0) += 1;
        }
        Placed::TriedAgainLater => buckets.tried_again_later += 1,
        Placed::Ready => buckets.ready_to_check += 1,
        Placed::Unplaced => buckets.unplaced += 1,
    }
}

#[cfg(test)]
mod placed_tests {
    use super::super::game_check::{GameCheck, check_of};
    use super::*;

    fn every_placement() -> Vec<Placed> {
        vec![
            Placed::FileMoved,
            Placed::Verified,
            Placed::IdentifiedByScummVm,
            Placed::VerifiedUnconfirmed,
            Placed::ArcadeSet { complete: true },
            Placed::ArcadeSet { complete: false },
            Placed::NeedsChoice,
            Placed::NameDecided,
            Placed::Waiting(WaitingFor::SystemKnown),
            Placed::Waiting(WaitingFor::Catalogue),
            Placed::Waiting(WaitingFor::FileAccess),
            Placed::Waiting(WaitingFor::NetworkStorage),
            Placed::Waiting(WaitingFor::KindNotListed),
            Placed::UnsettledNoExactEntry,
            Placed::NoMatch,
            Placed::NeedsCheckingAgain {
                later: false,
                cause: RecheckCause::FileChanged,
            },
            Placed::NeedsCheckingAgain {
                later: true,
                cause: RecheckCause::CatalogueChanged,
            },
            Placed::Unsettled("the catalogues could not settle it".into()),
            Placed::TriedAgainLater,
            Placed::Ready,
            Placed::Unplaced,
        ]
    }

    /// A changed file and a changed catalogue are counted apart, both inside
    /// "needs checking again": a page can say which a game waits for.
    #[test]
    fn a_changed_file_is_counted_apart_from_a_changed_catalogue() {
        let mut counts = Buckets::default();
        for (cause, later) in [
            (RecheckCause::FileChanged, false),
            (RecheckCause::CatalogueChanged, false),
            (RecheckCause::CatalogueChanged, true),
            (RecheckCause::NotConfirmed, false),
        ] {
            add_placed(&mut counts, Placed::NeedsCheckingAgain { later, cause });
        }
        assert_eq!(counts.needs_checking_again, 4);
        assert_eq!(counts.file_changed, 1);
        assert_eq!(counts.catalogues_changed, 2);
        assert_eq!(counts.checked_again_later, 1);
    }

    /// The one-game check read from the counts and the state read directly
    /// are the same answer for every placement, so a page that uses either
    /// can never differ from the other.
    #[test]
    fn the_state_and_the_one_game_counts_give_the_same_check() {
        for placed in every_placement() {
            let mut one = Buckets::default();
            add_placed(&mut one, placed.clone());
            let from_counts = check_of(&one);
            let from_state = placed.why().map(|why| GameCheck { why });
            assert_eq!(from_counts, from_state, "{placed:?}");
        }
    }

    #[test]
    fn a_scummvm_folder_its_detector_read_is_identified_and_a_name_guess_is_not() {
        assert!(scummvm_identified(
            "scummvm_directory",
            Some("header_identity")
        ));
        assert!(!scummvm_identified(
            "scummvm_directory",
            Some("heuristic-path-detector")
        ));
        assert!(!scummvm_identified(
            "game_directory",
            Some("header_identity")
        ));
    }

    /// Every placement raises exactly one part, so the parts still add up to
    /// the current games.
    #[test]
    fn a_scummvm_identified_game_is_never_counted_as_a_catalogue_match() {
        let mut one = Buckets {
            current_games: 1,
            ..Default::default()
        };
        add_placed(&mut one, Placed::IdentifiedByScummVm);
        assert_eq!((one.verified, one.identified_by_scummvm), (0, 1));
        assert_eq!(Placed::IdentifiedByScummVm.why(), None);
    }

    /// Owner, 2027-01-01: "Never count one game in multiple mutually
    /// exclusive identification categories." Whatever the mix of games, the
    /// parts add up to the games: no game is in two, none in none.
    #[test]
    fn the_parts_add_up_to_the_games_for_any_mix() {
        let every = every_placement();
        // Each game takes a placement by a different stride through the
        // list, so the mixes differ in what they hold and how often.
        for stride in 1..=every.len() {
            let mut mix = Buckets::default();
            for game in 0..(3 * every.len() + stride) {
                mix.current_games += 1;
                add_placed(&mut mix, every[(game * stride) % every.len()].clone());
            }
            assert_eq!(mix.parts(), mix.current_games, "stride {stride}: {mix:?}");
        }
        // A game whose names the person decided about is in that part only.
        let mut one = Buckets {
            current_games: 1,
            ..Default::default()
        };
        add_placed(&mut one, Placed::NameDecided);
        assert_eq!(
            (one.name_decided, one.needs_choice, one.checked_unsettled),
            (1, 0, 0)
        );
        assert_eq!(check_of(&one), None, "nothing is asked");
    }

    #[test]
    fn every_placement_is_counted_in_exactly_one_part() {
        for placed in every_placement() {
            let mut one = Buckets {
                current_games: 1,
                ..Default::default()
            };
            add_placed(&mut one, placed.clone());
            assert_eq!(one.parts(), one.current_games, "{placed:?}: {one:?}");
        }
    }

    /// A saved match whose content could not be confirmed is verified in the
    /// counts and carries its own placement, so a page can word it apart from
    /// a confirmed one instead of calling it "outdated".
    #[test]
    fn an_unconfirmed_match_and_an_arcade_set_keep_their_own_placement() {
        let mut one = Buckets::default();
        add_placed(&mut one, Placed::VerifiedUnconfirmed);
        assert_eq!((one.verified, one.verified_unconfirmed), (1, 1));
        let mut set = Buckets::default();
        add_placed(&mut set, Placed::ArcadeSet { complete: false });
        assert_eq!((set.arcade_sets_checked, set.arcade_sets_complete), (1, 0));
        assert_eq!(Placed::VerifiedUnconfirmed.why(), None);
        assert_ne!(
            Placed::VerifiedUnconfirmed,
            Placed::Verified,
            "none may be upgraded into the other"
        );
    }
}

#[cfg(test)]
mod locked_library_tests {
    use super::*;

    /// A count read while a save holds the library is an error that says the
    /// library is still being updated: never a short or empty table.
    #[test]
    fn a_count_read_against_a_locked_library_is_an_error_not_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        drop(Database::open_or_create(&path).unwrap());
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        for result in [
            current_platforms(&path).map(|rows| rows.len()),
            families_used(&path).map(|rows| rows.len()),
            audited_sets(&path).map(|rows| rows.len()),
        ] {
            let error = result.expect_err("a locked library is not an empty count");
            assert!(
                error.contains(STILL_BEING_UPDATED),
                "the error must say the library is still being updated: {error}"
            );
        }
        writer.execute_batch("ROLLBACK").unwrap();
        assert!(current_platforms(&path).unwrap().is_empty());
    }
}
