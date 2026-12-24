//! Verify the library games a person selected, in one call.
//!
//! This is the one entry point for a page that holds a selection (Rename
//! Games, say) and needs every selected game to end in a plain, honest state.
//! It adds no new matching: it plans and runs the engine Identify Games uses
//! ([`super::reaudit`]) for exactly the chosen games and then reads back what
//! was saved.
//!
//! * **All installed catalogues.** Each game is read against every usable
//!   installed catalogue for its system together (a catalogue set), not one
//!   catalogue after another, so the game's content is hashed once and the
//!   catalogues that match are all recorded. Only a single identity they
//!   agree on is ever saved. The caller never picks or ranks a catalogue.
//! * **Nothing is rescanned that is current.** A game that already has current
//!   evidence from a catalogue is not read again; a game already read against
//!   the current catalogue set and listed in none, unchanged since, is not
//!   read again; a saved result that is out of date is re-checked, which is
//!   the only case that reads a game with an earlier result.
//! * **Nothing is guessed.** A game is [`GameVerdict::Verified`] only when
//!   current saved evidence says an exact hash match. Hints never count.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::catalogue_selection::CatalogueInventoryInputs;
use super::configured_catalogues::{
    ConfiguredCatalogue, configured_catalogues, resolve_configured_catalogue_in,
};
use super::reaudit::{
    FirstMatchScope, FirstMatchWait, ReauditBlock, ReauditLimits, ReauditProgress, ReauditReport,
    plan_first_matching_in, plan_reaudit_for_games, run_reaudit,
};
use crate::Database;
use crate::database::SavedDatEvidenceStatus;
use crate::safe_read::TrustedRoots;

/// Where one selected game stands after the check. Exactly one per game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GameVerdict {
    /// Current evidence: an exact content match in this installed catalogue.
    Verified { catalogue: String },
    /// Read against every usable installed catalogue for its system and
    /// listed in none. Says nothing against the file; the catalogues may not
    /// list this release.
    NoMatchInInstalled,
    /// No installed catalogue can check this game's system, or the one that
    /// could cannot be used now. The reason is plain words for the person.
    NeedsCatalogue { reason: String },
    /// An earlier result exists but is no longer current (the file or the
    /// catalogue changed) and could not be refreshed in this run.
    Outdated { reason: String },
    /// More than one catalogue entry fits; the person chooses.
    NeedsChoice,
    /// Could not be checked now (file not reachable, system unknown, the run
    /// was stopped, an error). The reason is plain words.
    NotChecked { reason: String },
}

/// What a bulk check did, per selected game.
#[derive(Clone, Debug, Default)]
pub struct BulkVerification {
    /// One entry for every game that was asked about.
    pub games: BTreeMap<i64, GameVerdict>,
    /// Games that already had current verified evidence and were not read.
    pub already_current: usize,
    /// The run was stopped on request; unreached games say so in `games`.
    pub stopped: bool,
    /// Things that went wrong beside the checks themselves. Never a result.
    pub warnings: Vec<String>,
}

impl BulkVerification {
    /// How many selected games are verified now.
    pub fn verified(&self) -> usize {
        self.games
            .values()
            .filter(|verdict| matches!(verdict, GameVerdict::Verified { .. }))
            .count()
    }
}

/// Checks `games` (library row ids) against all installed catalogues for
/// their systems, saves what it finds, and reports each game's state.
///
/// Reads only the chosen games' content, and only those that need it. Saving
/// goes through the ordinary journaled verification engine; game files are
/// only ever read. `cancel` stops it between sets (what was saved stays
/// saved); `progress` receives the engine's progress events.
///
/// Returns `Err` only when nothing could be started.
pub fn verify_games(
    database_path: &Path,
    games: &BTreeSet<i64>,
    inputs: CatalogueInventoryInputs<'_>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
) -> Result<BulkVerification, String> {
    let mut result = BulkVerification::default();
    if games.is_empty() {
        return Ok(result);
    }
    let configured = configured_catalogues(inputs);
    let for_platform = |platform: &str| {
        super::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
    };
    let resolve = |source: &str| resolve_configured_catalogue_in(&configured, source, inputs);

    let before = saved_rows(database_path, &configured, games)?;
    result.already_current = games
        .iter()
        .filter(|id| {
            before
                .get(id)
                .is_some_and(|rows| verified_in(rows).is_some())
        })
        .count();

    let first = plan_first_matching_in(
        database_path,
        &configured,
        &for_platform,
        &resolve,
        FirstMatchScope {
            games: Some(games),
            include_remote: true,
            ..Default::default()
        },
    )?;
    let again = plan_reaudit_for_games(database_path, &configured, games)?;

    let mut reports: Vec<ReauditReport> = Vec::new();
    // The re-check of out-of-date results first, then games with no result.
    for plan in [&again, &first.plan] {
        if plan.games() == 0 || cancel.load(Ordering::Relaxed) {
            continue;
        }
        reports.push(run_reaudit(
            database_path,
            plan,
            &resolve,
            trusted,
            cancel,
            ReauditLimits::default(),
            progress,
        )?);
    }
    result.stopped = cancel.load(Ordering::Relaxed)
        || reports
            .iter()
            .any(|report| report.stopped.is_some() && report.not_reached > 0);
    for report in &reports {
        result.warnings.extend(report.warnings.iter().cloned());
    }
    let noted: HashMap<i64, &str> = reports
        .iter()
        .flat_map(|report| report.not_checked.iter())
        .map(|note| (note.archive_id, note.reason.as_str()))
        .collect();
    let blocked: HashMap<i64, ReauditBlock> = again
        .blocked
        .iter()
        .filter(|blocked| blocked.block != ReauditBlock::DoesNotApply)
        .map(|blocked| (blocked.archive_id, blocked.block))
        .collect();
    let planned: BTreeSet<i64> = first
        .plan
        .groups
        .iter()
        .chain(again.groups.iter())
        .flat_map(|group| group.items.iter().map(|item| item.archive_id))
        .collect();

    let after = saved_rows(database_path, &configured, games)?;
    let known = known_games(database_path, games)?;
    for id in games {
        let rows = after.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let verdict = if !known.contains(id) {
            GameVerdict::NotChecked {
                reason: "it is not in the library".into(),
            }
        } else if let Some(name) = verified_in(rows) {
            GameVerdict::Verified {
                catalogue: catalogue_name(&configured, name),
            }
        } else if rows.iter().any(|row| {
            row.status == SavedDatEvidenceStatus::Current
                && matches!(
                    row.saved_verdict.as_str(),
                    "conflicting" | "ambiguous_multiple_candidates"
                )
        }) {
            GameVerdict::NeedsChoice
        } else if let Some((_, wait)) = first.waiting_games.get(id) {
            waiting_verdict(wait)
        } else if let Some(block) = blocked.get(id) {
            blocked_verdict(*block)
        } else if let Some(reason) = noted.get(id) {
            GameVerdict::NotChecked {
                reason: (*reason).to_string(),
            }
        } else if let Some(reason) = outdated_reason(rows) {
            GameVerdict::Outdated { reason }
        } else if rows.iter().any(|row| {
            row.status == SavedDatEvidenceStatus::Current && row.saved_verdict == "no_match"
        }) || first.not_listed_games.contains(id)
            || (planned.contains(id) && !result.stopped)
        {
            GameVerdict::NoMatchInInstalled
        } else if result.stopped {
            GameVerdict::NotChecked {
                reason: "the check was stopped before this game".into(),
            }
        } else {
            GameVerdict::NotChecked {
                reason: "no catalogue result was produced for it".into(),
            }
        };
        result.games.insert(*id, verdict);
    }
    Ok(result)
}

fn saved_rows(
    database_path: &Path,
    configured: &HashMap<String, ConfiguredCatalogue>,
    games: &BTreeSet<i64>,
) -> Result<BTreeMap<i64, Vec<crate::database::SavedDatEvidenceRow>>, String> {
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let mut by_game = BTreeMap::new();
    for id in games {
        let rows = db
            .saved_dat_evidence_status_for(configured, *id)
            .map_err(|e| e.to_string())?;
        by_game.insert(*id, rows);
    }
    Ok(by_game)
}

fn known_games(database_path: &Path, games: &BTreeSet<i64>) -> Result<BTreeSet<i64>, String> {
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let all: BTreeSet<i64> = db
        .load_archives()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|archive| archive.id)
        .collect();
    Ok(games.intersection(&all).copied().collect())
}

/// The catalogue (source id) behind a current exact match, if any. When
/// several catalogues agree, the first by source id, so the answer is stable.
fn verified_in(rows: &[crate::database::SavedDatEvidenceRow]) -> Option<&str> {
    rows.iter()
        .filter(|row| {
            row.status == SavedDatEvidenceStatus::Current
                && row.saved_verdict == "verified_single_match"
        })
        .map(|row| row.dat_source_id.as_str())
        .min()
}

fn catalogue_name(configured: &HashMap<String, ConfiguredCatalogue>, source_id: &str) -> String {
    configured
        .get(source_id)
        .map(|catalogue| catalogue.display_name.clone())
        .unwrap_or_else(|| source_id.to_string())
}

fn outdated_reason(rows: &[crate::database::SavedDatEvidenceRow]) -> Option<String> {
    use SavedDatEvidenceStatus as S;
    rows.iter().find_map(|row| match row.status {
        S::MissingProof => {
            Some("its earlier check was saved before checks were recorded in full".to_string())
        }
        S::FileChanged => Some("the file has changed since it was checked".to_string()),
        S::ContentUnconfirmed => Some(
            "its storage cannot confirm the file is unchanged since it was checked".to_string(),
        ),
        S::CatalogueChanged => {
            Some("the catalogue has changed since the game was checked".to_string())
        }
        S::Current | S::FileUnavailable | S::CatalogueUnavailable | S::DoesNotApply => None,
    })
}

fn waiting_verdict(wait: &FirstMatchWait) -> GameVerdict {
    match wait {
        FirstMatchWait::SystemUnknown => GameVerdict::NotChecked {
            reason: "its system is not known yet, so no catalogue can be chosen".into(),
        },
        FirstMatchWait::NoCatalogue => GameVerdict::NeedsCatalogue {
            reason: "no catalogue is installed for this game's system".into(),
        },
        FirstMatchWait::KindNotListed => GameVerdict::NeedsCatalogue {
            reason: "the catalogues installed for this game's system do not list this kind of file, so it was not read".into(),
        },
        FirstMatchWait::CatalogueUnusable(why) => GameVerdict::NeedsCatalogue {
            reason: format!("a catalogue for this system cannot be used: {why}"),
        },
        FirstMatchWait::NeedsChoice { .. } => GameVerdict::NeedsChoice,
        FirstMatchWait::FileUnavailable => GameVerdict::NotChecked {
            reason: "its file is no longer at this place: it moved or its storage is not connected (an old location; Clean Up Library can tidy these)".into(),
        },
        FirstMatchWait::RemoteStorage => GameVerdict::NotChecked {
            reason: "the file is on network storage and was not read".into(),
        },
    }
}

fn blocked_verdict(block: ReauditBlock) -> GameVerdict {
    match block {
        ReauditBlock::CatalogueUnavailable => GameVerdict::NeedsCatalogue {
            reason: "the catalogue that checked this game is not in use now, or has no system".into(),
        },
        ReauditBlock::SystemUnknown => GameVerdict::NotChecked {
            reason: "its system is not known yet, so no catalogue can be chosen".into(),
        },
        ReauditBlock::FileUnavailable => GameVerdict::NotChecked {
            reason: "its file is no longer at this place: it moved or its storage is not connected (an old location; Clean Up Library can tidy these)".into(),
        },
        ReauditBlock::RemoteStorage => GameVerdict::NotChecked {
            reason: "the file is on network storage and was not read".into(),
        },
        ReauditBlock::LeftOutOfThisRun | ReauditBlock::DoesNotApply => GameVerdict::NotChecked {
            reason: "it was left out of this run".into(),
        },
    }
}

#[cfg(test)]
mod wording_tests {
    use super::*;

    /// A system whose installed lists name flux dumps only must not be told
    /// "no catalogue is installed": one is, it just does not list this kind
    /// of file. A system with no catalogue at all keeps its own wording.
    #[test]
    fn a_kind_no_installed_list_covers_is_not_called_a_missing_catalogue() {
        let reason = |wait| match waiting_verdict(&wait) {
            GameVerdict::NeedsCatalogue { reason } => reason,
            other => panic!("{other:?}"),
        };
        let kind = reason(FirstMatchWait::KindNotListed);
        assert!(kind.contains("do not list this kind of file"), "{kind}");
        assert!(!kind.contains("no catalogue is installed"), "{kind}");
        assert_eq!(
            reason(FirstMatchWait::NoCatalogue),
            "no catalogue is installed for this game's system"
        );
    }
}
