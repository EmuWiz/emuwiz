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
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use super::catalogue_selection::CatalogueInventoryInputs;
use super::configured_catalogues::{configured_catalogues, resolve_configured_catalogue};
use super::reaudit::{FirstMatchScope, FirstMatchWait, old_location_rows, plan_first_matching_in};
use crate::Database;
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
    /// On network or archive-mounted storage; read only when asked.
    NetworkStorage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CollectionCounts {
    pub archive_records: usize,
    pub historical_records: usize,
    pub current_games: usize,
    /// Current exact match in at least one installed catalogue.
    pub verified: usize,
    /// Checked against the installed catalogues and listed in none.
    pub checked_no_match: usize,
    /// More than one catalogue entry fits; waits for a choice.
    pub needs_choice: usize,
    /// An earlier result is no longer current (file or catalogue changed).
    pub needs_checking_again: usize,
    /// No result yet; accessible, with a catalogue that can check it now.
    pub ready_to_check: usize,
    /// No result yet and not checkable now, with the reason.
    pub waiting: BTreeMap<WaitingFor, usize>,
    /// Games none of the above could place. Always 0 unless a new state
    /// appeared; shown so a gap is visible instead of hidden.
    pub unplaced: usize,
}

impl CollectionCounts {
    pub fn waiting_total(&self) -> usize {
        self.waiting.values().sum()
    }

    /// Games that still need a result: nothing saved yet, or no longer current.
    pub fn unchecked(&self) -> usize {
        self.ready_to_check + self.waiting_total() + self.needs_checking_again
    }

    /// Whether the parts add up to the current games.
    pub fn is_consistent(&self) -> bool {
        self.verified
            + self.checked_no_match
            + self.needs_choice
            + self.needs_checking_again
            + self.ready_to_check
            + self.waiting_total()
            + self.unplaced
            == self.current_games
            && self.archive_records == self.current_games + self.historical_records
    }
}

/// Counts the collection from the library database and the installed
/// catalogues. Opens the library read-only and reads no game content; it does
/// look at whether each unchecked game's file is reachable (metadata only).
pub fn collection_counts(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<CollectionCounts, String> {
    let configured = configured_catalogues(inputs);
    let for_platform = |platform: &str| {
        super::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
    };
    let resolve = |source: &str| resolve_configured_catalogue(source, inputs);

    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let archives = db.load_archives().map_err(|e| e.to_string())?;
    let historical: HashSet<i64> = old_location_rows(&db, database_path, &archives)?;
    let mut rows_by_game: HashMap<i64, Vec<SavedDatEvidenceRow>> = HashMap::new();
    for row in db
        .saved_dat_evidence_status(&configured)
        .map_err(|e| e.to_string())?
    {
        rows_by_game.entry(row.archive_id).or_default().push(row);
    }
    let plan = plan_first_matching_in(
        database_path,
        &configured,
        &for_platform,
        &resolve,
        FirstMatchScope::default(),
    )?;
    let ready: HashSet<i64> = plan
        .plan
        .groups
        .iter()
        .flat_map(|group| group.items.iter().map(|item| item.archive_id))
        .collect();

    let mut counts = CollectionCounts {
        archive_records: archives.len(),
        ..Default::default()
    };
    for archive in &archives {
        if historical.contains(&archive.id) {
            counts.historical_records += 1;
            continue;
        }
        counts.current_games += 1;
        let rows = rows_by_game
            .get(&archive.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        place(&mut counts, archive.id, rows, &ready, &plan);
    }
    Ok(counts)
}

fn place(
    counts: &mut CollectionCounts,
    id: i64,
    rows: &[SavedDatEvidenceRow],
    ready: &HashSet<i64>,
    plan: &super::reaudit::FirstMatchPlan,
) {
    use SavedDatEvidenceStatus as S;
    let current = |verdict: &dyn Fn(&str) -> bool| {
        rows.iter()
            .any(|row| row.status == S::Current && verdict(&row.saved_verdict))
    };
    if current(&|v| v == "verified_single_match") {
        counts.verified += 1;
    } else if current(&|v| matches!(v, "conflicting" | "ambiguous_multiple_candidates")) {
        counts.needs_choice += 1;
    } else if current(&|v| v == "no_match") || plan.not_listed_games.contains(&id) {
        counts.checked_no_match += 1;
    } else if rows.iter().any(|row| {
        matches!(
            row.status,
            S::MissingProof | S::FileChanged | S::ContentUnconfirmed | S::CatalogueChanged
        )
    }) {
        counts.needs_checking_again += 1;
    } else if rows.iter().any(|row| row.status == S::FileUnavailable) {
        *counts.waiting.entry(WaitingFor::FileAccess).or_insert(0) += 1;
    } else if rows.iter().any(|row| row.status == S::CatalogueUnavailable) {
        *counts.waiting.entry(WaitingFor::Catalogue).or_insert(0) += 1;
    } else if ready.contains(&id) {
        counts.ready_to_check += 1;
    } else if let Some((_, wait)) = plan.waiting_games.get(&id) {
        let key = match wait {
            FirstMatchWait::SystemUnknown => WaitingFor::SystemKnown,
            FirstMatchWait::NoCatalogue
            | FirstMatchWait::CatalogueUnusable(_)
            | FirstMatchWait::NeedsChoice { .. } => WaitingFor::Catalogue,
            FirstMatchWait::FileUnavailable => WaitingFor::FileAccess,
            FirstMatchWait::RemoteStorage => WaitingFor::NetworkStorage,
        };
        *counts.waiting.entry(key).or_insert(0) += 1;
    } else if !rows.is_empty() {
        // Only results that do not apply to this game: it needs its own.
        counts.needs_checking_again += 1;
    } else {
        counts.unplaced += 1;
    }
}
