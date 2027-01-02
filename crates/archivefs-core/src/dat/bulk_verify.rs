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
    plan_first_matching_in, plan_reaudit_for_games, run_reaudit, run_reaudit_reading_again,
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
    /// Like [`Self::NoMatchInInstalled`], but an installed catalogue that is
    /// not in use for this system (a list of cover discs, say, which only a
    /// person chooses) has an entry with this game's title. A hint to choose
    /// that list; nothing is named from the title, only a hash match names.
    InUnusedCatalogue { catalogues: Vec<String> },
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

/// [`GameVerdict::NeedsCatalogue`]: no catalogue for the system is installed.
pub const NO_CATALOGUE: &str = "no catalogue is installed for this game's system";
/// [`GameVerdict::NeedsCatalogue`]: the installed ones do not list the file's kind.
pub const KIND_NOT_LISTED: &str = "the catalogues installed for this game's system do not list this kind of file, so it was not read";

/// What a bulk check did, per selected game.
#[derive(Clone, Debug, Default)]
pub struct BulkVerification {
    /// One entry for every game that was asked about.
    pub games: BTreeMap<i64, GameVerdict>,
    /// Games that already had current verified evidence and were not read.
    pub already_current: usize,
    /// The run was stopped on request; unreached games say so in `games`.
    pub stopped: bool,
    /// Of the verified games, those whose disc content matches the catalogue
    /// exactly and whose only difference is the cue sheet.
    pub cue_sheet_differs: BTreeSet<i64>,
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
    verify(
        database_path,
        games,
        inputs,
        trusted,
        cancel,
        progress,
        false,
    )
}

/// [`verify_games`], but every one of these games is read, also those with a
/// current result, and no checksum saved earlier stands in for a read: what
/// is saved is a fresh result. A match the content no longer supports is
/// replaced.
pub fn read_games_again(
    database_path: &Path,
    games: &BTreeSet<i64>,
    inputs: CatalogueInventoryInputs<'_>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
) -> Result<BulkVerification, String> {
    verify(
        database_path,
        games,
        inputs,
        trusted,
        cancel,
        progress,
        true,
    )
}

fn verify(
    database_path: &Path,
    games: &BTreeSet<i64>,
    inputs: CatalogueInventoryInputs<'_>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
    read_again: bool,
) -> Result<BulkVerification, String> {
    let mut result = BulkVerification::default();
    if games.is_empty() {
        return Ok(result);
    }
    let clock = std::time::Instant::now();
    let configured = configured_catalogues(inputs);
    log::info!(
        "check names: {} catalogues listed in {:.1} s ({} games asked)",
        configured.len(),
        clock.elapsed().as_secs_f64(),
        games.len()
    );
    let for_platform = |platform: &str| {
        super::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
    };
    let resolve = |source: &str| resolve_configured_catalogue_in(&configured, source, inputs);

    let before = saved_rows(database_path, &configured, games)?;
    result.already_current = games
        .iter()
        .filter(|_| !read_again)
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
            read_again,
            include_remote: true,
            ..Default::default()
        },
    )?;
    let again = plan_reaudit_for_games(database_path, &configured, games, read_again)?;
    log::info!(
        "check names: planned {} new and {} saved games to read, {:.1} s since the start",
        first.plan.games(),
        again.games(),
        clock.elapsed().as_secs_f64()
    );

    let mut reports: Vec<ReauditReport> = Vec::new();
    // The re-check of out-of-date results first, then games with no result.
    for plan in [&again, &first.plan] {
        if plan.games() == 0 || cancel.load(Ordering::Relaxed) {
            continue;
        }
        let run = if read_again {
            run_reaudit_reading_again
        } else {
            run_reaudit
        };
        reports.push(run(
            database_path,
            plan,
            &resolve,
            trusted,
            cancel,
            ReauditLimits::default(),
            progress,
        )?);
    }
    log::info!(
        "check names: games read and saved, {:.1} s since the start",
        clock.elapsed().as_secs_f64()
    );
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
        .filter(|blocked| {
            !matches!(
                blocked.block,
                ReauditBlock::DoesNotApply | ReauditBlock::AsksAllLists
            )
        })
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
    // "Listed in none of the installed catalogues" is only ever said of a game
    // whose read left that record; a game that was merely planned has none.
    let set_no_match: BTreeSet<i64> = {
        let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
        let mut found = BTreeSet::new();
        for id in games {
            if db
                .catalogue_set_no_match_for(*id)
                .map_err(|e| e.to_string())?
                .is_some()
            {
                found.insert(*id);
            }
        }
        found
    };
    // What the last read of a game said when it saved no result: said as it was,
    // not as "no result was saved".
    let attempted: HashMap<i64, String> = {
        let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
        let mut latest: HashMap<i64, (String, String)> = HashMap::new();
        for note in db.dat_recheck_attempts().map_err(|e| e.to_string())? {
            if !games.contains(&note.archive_id) {
                continue;
            }
            let newer = latest
                .get(&note.archive_id)
                .is_none_or(|(at, _)| note.attempted_at > *at);
            if newer {
                latest.insert(note.archive_id, (note.attempted_at, note.reason));
            }
        }
        latest
            .into_iter()
            .map(|(id, (_, reason))| (id, reason))
            .collect()
    };
    let unused_lists = unused_lists_for(database_path, &configured, games, &resolve);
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
        } else if needs_choice(rows) {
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
            || set_no_match.contains(id)
        {
            unused_lists_naming(&unused_lists, id)
        } else if planned.contains(id) && !result.stopped {
            // Read in this run, yet no result of any kind was saved for it: that
            // is not "no match" (nothing was proved), it is not checked.
            GameVerdict::NotChecked {
                reason: attempted
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| "no result was saved for it yet; check again".into()),
            }
        } else if result.stopped {
            GameVerdict::NotChecked {
                reason: "the check was stopped before this game".into(),
            }
        } else {
            GameVerdict::NotChecked {
                reason: "no catalogue result was produced for it".into(),
            }
        };
        if matches!(verdict, GameVerdict::Verified { .. })
            && cue_sheet_differs_for(database_path, *id, rows)
        {
            result.cue_sheet_differs.insert(*id);
        }
        result.games.insert(*id, verdict);
    }
    Ok(result)
}

/// What the installed lists that are not in use say about each game's title.
struct UnusedLists(BTreeMap<i64, Vec<String>>);

/// The title of a release: its name up to the first bracket, compared on
/// letters and digits only.
pub fn release_title_key(name: &str) -> String {
    let stem = name
        .rsplit_once('.')
        .filter(|(_, ext)| ext.len() <= 4 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .map_or(name, |(stem, _)| stem);
    let title = stem.split(['(', '[']).next().unwrap_or(stem);
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// For each game, the installed catalogues of its own system that no check
/// uses (they hold covers, magazines, multimedia and the like) and that have
/// an entry with the game's title. Best effort: nothing found on any error.
fn unused_lists_for(
    database_path: &Path,
    configured: &HashMap<String, ConfiguredCatalogue>,
    games: &BTreeSet<i64>,
    resolve: &dyn Fn(&str) -> Result<super::catalogue_selection::ResolvedCatalogue, String>,
) -> UnusedLists {
    use super::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
    let mut found: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    let Ok(db) = Database::open_read_only(database_path) else {
        return UnusedLists(found);
    };
    let Ok(archives) = db.load_archives() else {
        return UnusedLists(found);
    };
    let wanted: Vec<_> = archives.iter().filter(|a| games.contains(&a.id)).collect();
    let systems: std::collections::HashSet<&'static str> = wanted
        .iter()
        .filter_map(|a| a.platform.as_deref())
        .filter_map(crate::canonical_platform_for_alias)
        .collect();
    // system -> [(list name, titles)]. Only the lists of the systems asked
    // about are read, and only now: nothing about them is saved elsewhere.
    let mut by_system: HashMap<&'static str, Vec<(String, std::collections::HashSet<String>)>> =
        HashMap::new();
    for list in configured.values().filter(|list| list.needs_system) {
        let CatalogueRecognition::Extras { platform, .. } =
            recognise_catalogue(Some(&list.display_name), None)
        else {
            continue;
        };
        if !systems.contains(platform) {
            continue;
        }
        let Ok(resolved) = resolve(&list.source_id) else {
            continue;
        };
        let titles = resolved
            .parsed
            .games
            .iter()
            .map(|game| release_title_key(&game.name))
            .collect();
        by_system
            .entry(platform)
            .or_default()
            .push((list.display_name.clone(), titles));
    }
    for archive in wanted {
        let Some(platform) = archive
            .platform
            .as_deref()
            .and_then(crate::canonical_platform_for_alias)
        else {
            continue;
        };
        let Some(lists) = by_system.get(platform) else {
            continue;
        };
        let key = release_title_key(
            &archive
                .absolute_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        if key.is_empty() {
            continue;
        }
        let mut names: Vec<String> = lists
            .iter()
            .filter(|(_, titles)| titles.contains(&key))
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        if !names.is_empty() {
            found.insert(archive.id, names);
        }
    }
    UnusedLists(found)
}

/// Where the games of `games` stand that earlier checks already settled, from
/// what was saved: checking them again would say the same until the file or a
/// list of the system changes. No game is read. A game that is verified, never
/// checked, or whose saved check no longer holds has no entry.
pub fn settled_before(
    database_path: &Path,
    games: &BTreeSet<i64>,
    inputs: CatalogueInventoryInputs<'_>,
    cancel: &AtomicBool,
) -> Result<HashMap<i64, GameVerdict>, String> {
    let mut out = HashMap::new();
    if games.is_empty() {
        return Ok(out);
    }
    let configured = configured_catalogues(inputs);
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let lookup = super::reaudit::AnsweredLookup::new(&db, inputs).map_err(|e| e.to_string())?;
    let mut unlisted = BTreeSet::new();
    for id in games {
        if cancel.load(Ordering::Relaxed) {
            return Ok(HashMap::new());
        }
        let Some(game) = db.load_archive(*id).map_err(|e| e.to_string())? else {
            continue;
        };
        let rows = db
            .saved_dat_evidence_status_for(&configured, *id)
            .map_err(|e| e.to_string())?;
        if needs_choice(&rows) {
            out.insert(*id, GameVerdict::NeedsChoice);
            continue;
        }
        match lookup.get(&game).map_err(|e| e.to_string())? {
            None => {}
            Some(super::reaudit::AnsweredBefore {
                undecided: Some(reason),
                ..
            }) => {
                out.insert(*id, GameVerdict::NotChecked { reason });
            }
            Some(_) => {
                unlisted.insert(*id);
            }
        }
    }
    if !unlisted.is_empty() {
        let resolve = |source: &str| resolve_configured_catalogue_in(&configured, source, inputs);
        let lists = unused_lists_for(database_path, &configured, &unlisted, &resolve);
        for id in unlisted {
            out.insert(id, unused_lists_naming(&lists, &id));
        }
    }
    Ok(out)
}

/// A current saved result that fits more than one entry.
fn needs_choice(rows: &[crate::database::SavedDatEvidenceRow]) -> bool {
    verified_in(rows).is_none()
        && rows.iter().any(|row| {
            row.status == SavedDatEvidenceStatus::Current
                && matches!(
                    row.saved_verdict.as_str(),
                    "conflicting" | "ambiguous_multiple_candidates"
                )
        })
}

fn unused_lists_naming(lists: &UnusedLists, id: &i64) -> GameVerdict {
    match lists.0.get(id) {
        Some(catalogues) => GameVerdict::InUnusedCatalogue {
            catalogues: catalogues.clone(),
        },
        None => GameVerdict::NoMatchInInstalled,
    }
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

/// Whether the stored current exact match of this game says: every track is
/// the catalogue's, only the cue sheet differs.
fn cue_sheet_differs_for(
    database_path: &Path,
    archive_id: i64,
    rows: &[crate::database::SavedDatEvidenceRow],
) -> bool {
    let Some(source) = verified_in(rows) else {
        return false;
    };
    Database::open_read_only(database_path)
        .ok()
        .and_then(|db| {
            db.library_dat_identity_for_item(archive_id, source)
                .ok()
                .flatten()
        })
        .and_then(|row| row.archive_member)
        .is_some_and(|member| member.cue_sheet_differs)
}

fn known_games(database_path: &Path, games: &BTreeSet<i64>) -> Result<BTreeSet<i64>, String> {
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let all: BTreeSet<i64> = crate::record_standing::load_current_archives(&db, db.path())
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
        S::OlderRevision | S::OlderRevisionUnconfirmed => Some(
            "it is verified by an earlier revision of its catalogue, and is checked again with the one in use now"
                .to_string(),
        ),
        S::Current | S::FileUnavailable | S::CatalogueUnavailable | S::DoesNotApply => None,
    })
}

fn waiting_verdict(wait: &FirstMatchWait) -> GameVerdict {
    match wait {
        FirstMatchWait::SystemUnknown => GameVerdict::NotChecked {
            reason: "its system is not known yet, so no catalogue can be chosen".into(),
        },
        FirstMatchWait::NoCatalogue => GameVerdict::NeedsCatalogue {
            reason: NO_CATALOGUE.into(),
        },
        FirstMatchWait::KindNotListed => GameVerdict::NeedsCatalogue {
            reason: KIND_NOT_LISTED.into(),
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
        FirstMatchWait::StorageNotAnswering => GameVerdict::NotChecked {
            reason: "its storage did not answer in time (the drive may be busy); it is tried again next time and nothing about the file was changed".into(),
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
        ReauditBlock::AsksAllLists => GameVerdict::NotChecked {
            reason: "it is checked with all the catalogues of its system".into(),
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

#[cfg(test)]
mod title_tests {
    use super::release_title_key;

    #[test]
    fn a_release_title_ignores_tags_extension_and_case() {
        let a = release_title_key(
            "Amiga CD32 Gamer Vol. 02 (1994-06)(Paragon Publishing)[!][CDR00128].zip",
        );
        let b = release_title_key("Amiga CD32 Gamer Vol. 02 (1994-06)(Paragon Publishing)(GB)[!]");
        assert_eq!(a, b);
        assert_eq!(a, "amigacd32gamervol02");
        assert_ne!(
            a,
            release_title_key("Amiga CD32 Gamer Vol. 03 (1994-08)(Paragon Publishing)")
        );
    }
}
