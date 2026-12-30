//! Trying installed catalogues against one system's games that have no
//! catalogue match yet, from what EmuWiz already knows about them.
//!
//! One engine for the catalogue selector on Activity, Identify Games and
//! Rename Games (owner, r11): per system, which installed catalogues fit
//! it, which of them were already tried on each game and with what result,
//! and trying chosen ones against only the unmatched or unchecked games.
//!
//! Rules this module keeps:
//! * no library rescan: a game is compared from the hashes an earlier check
//!   stored; only a game with none is read, through the existing bounded
//!   check, and is counted as [`TrialCounts::needs_reading`] until then;
//! * nothing here writes a name, and nothing here makes a game verified
//!   other than an exact catalogue match by the existing check; a
//!   [`LikelyMatch`] is a suggestion and says why it is not verification;
//! * a trial asked for while a rename is running waits behind it
//!   ([`TrialState::Queued`]) instead of starting;
//! * pages show these answers as they are and interpret nothing themselves.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::dat::library_verification::{NOT_IN_CATALOGUE_FORMATS, UNSUPPORTED_FORMAT};
use crate::database::{DatRecheckAttempt, SavedDatEvidenceRow, SavedDatEvidenceStatus};

/// One installed catalogue the selector can offer for a system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueChoice {
    /// The catalogue's stable source ID, as stored with its results.
    pub source_id: String,
    /// The name shown to the person.
    pub label: String,
    /// Every catalogue that fits the system is chosen unless the person
    /// unticks it (owner: "Default to all compatible catalogues").
    pub selected_by_default: bool,
    pub state: TrialState,
    pub counts: TrialCounts,
    /// When this catalogue was last tried on any of the system's games,
    /// RFC 3339; `None` when never.
    pub last_tried: Option<String>,
}

/// Where trying one catalogue on a system stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrialState {
    NotTried,
    Tried,
    /// Asked for, waiting; nothing has been read yet.
    Queued(QueueReason),
    Running {
        done: usize,
        total: usize,
    },
}

/// Why an asked-for trial has not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueReason {
    /// A rename is running; trials start when it has finished.
    RenameRunning,
    /// Another check is reading these games.
    CheckRunning,
}

/// What one catalogue said about a system's games, counted per game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialCounts {
    /// Games this catalogue lists exactly.
    pub matched: usize,
    /// Games for which it has likely, not exact, entries.
    pub alternative_matches: usize,
    /// Games compared with it and found in none of its entries.
    pub unmatched: usize,
    /// Games stored in a form this catalogue's entries cannot be compared
    /// with (for example a compressed disc image against a list of raw
    /// tracks).
    pub unsupported_format: usize,
    /// Games whose saved result no longer holds (the file or the catalogue
    /// changed since): tried again from what is stored where it still
    /// applies, otherwise read again.
    pub stale: usize,
    /// Games with no stored hash yet: trying them reads those files only.
    pub needs_reading: usize,
    /// Why `unsupported_format` games cannot be compared, in plain English.
    pub unsupported_reason: Option<String>,
}

/// Which of a system's games to try.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrialScope {
    /// Games checked before and listed in no catalogue tried.
    Unmatched,
    /// Games never checked against a catalogue.
    Unchecked,
    #[default]
    Both,
}

/// A request from the selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialRequest {
    pub platform: String,
    pub source_ids: Vec<String>,
    pub scope: TrialScope,
}

/// How strongly the evidence points at one catalogue entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Strength {
    Possible,
    Strong,
}

/// One piece of evidence behind a likely match, in the person's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchEvidence {
    /// The game's own internal identifier (header serial, product code).
    InternalId {
        value: String,
    },
    /// The title, compared after the usual tidying.
    Title {
        ours: String,
        theirs: String,
    },
    Region {
        value: String,
    },
    Revision {
        value: String,
    },
    /// A file inside the archive matches an entry's file.
    ArchiveMember {
        name: String,
    },
    /// What the library already held about the game.
    ExistingMetadata {
        field: String,
        value: String,
    },
}

/// A catalogue entry that is likely, not proven, to be this game. Never
/// stored as verification; the naming decision belongs to Rename Games.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LikelyMatch {
    pub source_id: String,
    /// The catalogue entry's own name.
    pub entry_name: String,
    /// The file name the entry suggests, the game's own extension kept.
    pub proposed_name: String,
    pub evidence: Vec<MatchEvidence>,
    pub strength: Strength,
    /// Why the catalogue could not verify the contents, in plain English.
    pub why_not_verified: String,
}

/// One catalogue that fits the system, as the selector names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compatible {
    pub source_id: String,
    pub label: String,
}

/// What a saved verdict says, for counting.
fn verdict_kind(verdict: &str) -> Option<Kind> {
    Some(match verdict {
        "verified_single_match" => Kind::Matched,
        "probable"
        | "ambiguous_multiple_candidates"
        | "filename_only_not_verified"
        | "conflicting" => Kind::Alternative,
        "no_match" => Kind::Unmatched,
        "no_usable_evidence" => Kind::Unsupported,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    // Ordered so that, for one game and one catalogue, the most telling
    // answer wins: an exact match over anything else.
    Unsupported,
    Unmatched,
    Stale,
    Alternative,
    Matched,
}

fn says_unsupported(reason: &str) -> bool {
    reason.starts_with(NOT_IN_CATALOGUE_FORMATS) || reason.starts_with(UNSUPPORTED_FORMAT)
}

/// The selector's rows for one system, from what is already saved: every
/// catalogue in `compatible` (in that order), counted over `games` (the
/// system's games). Reads nothing; the saved rows and re-check notes of
/// other systems' games are ignored.
pub fn tally(
    compatible: &[Compatible],
    games: &BTreeSet<i64>,
    rows: &[SavedDatEvidenceRow],
    attempts: &[DatRecheckAttempt],
) -> Vec<CatalogueChoice> {
    let wanted: HashMap<&str, usize> = compatible
        .iter()
        .enumerate()
        .map(|(at, one)| (one.source_id.as_str(), at))
        .collect();
    // (catalogue, game) -> the answer counted.
    let mut answers: BTreeMap<(usize, i64), Kind> = BTreeMap::new();
    let mut last: Vec<Option<String>> = vec![None; compatible.len()];
    let mut reasons: Vec<Option<String>> = vec![None; compatible.len()];
    // Games some catalogue of this system holds a result for: their hashes
    // are stored, so trying another catalogue reads nothing.
    let mut hashed: BTreeSet<i64> = BTreeSet::new();
    let later = |slot: &mut Option<String>, at: &str| {
        if slot.as_deref().is_none_or(|seen| seen < at) {
            *slot = Some(at.to_string());
        }
    };
    for row in rows {
        if !games.contains(&row.archive_id) {
            continue;
        }
        let Some(&at) = wanted.get(row.dat_source_id.as_str()) else {
            continue;
        };
        let Some(kind) = verdict_kind(&row.saved_verdict) else {
            continue;
        };
        let kind = match row.status {
            SavedDatEvidenceStatus::Current | SavedDatEvidenceStatus::ContentUnconfirmed => kind,
            SavedDatEvidenceStatus::DoesNotApply => continue,
            _ => Kind::Stale,
        };
        if kind != Kind::Unsupported {
            hashed.insert(row.archive_id);
        }
        later(&mut last[at], &row.audited_at);
        let slot = answers.entry((at, row.archive_id)).or_insert(kind);
        *slot = (*slot).max(kind);
    }
    for attempt in attempts {
        if !games.contains(&attempt.archive_id) {
            continue;
        }
        let Some(&at) = wanted.get(attempt.dat_source_id.as_str()) else {
            continue;
        };
        later(&mut last[at], &attempt.attempted_at);
        if says_unsupported(&attempt.reason) {
            reasons[at].get_or_insert_with(|| attempt.reason.clone());
            answers
                .entry((at, attempt.archive_id))
                .or_insert(Kind::Unsupported);
        }
    }
    compatible
        .iter()
        .enumerate()
        .map(|(at, one)| {
            let mut counts = TrialCounts::default();
            let mut tried = 0;
            for game in games {
                match answers.get(&(at, *game)) {
                    Some(kind) => {
                        tried += 1;
                        match kind {
                            Kind::Matched => counts.matched += 1,
                            Kind::Alternative => counts.alternative_matches += 1,
                            Kind::Unmatched => counts.unmatched += 1,
                            Kind::Unsupported => counts.unsupported_format += 1,
                            Kind::Stale => counts.stale += 1,
                        }
                    }
                    None if !hashed.contains(game) => counts.needs_reading += 1,
                    None => {}
                }
            }
            if counts.unsupported_format > 0 {
                counts.unsupported_reason = reasons[at].clone().or_else(|| {
                    Some("Its entries cannot be compared with how these games are stored.".into())
                });
            }
            CatalogueChoice {
                source_id: one.source_id.clone(),
                label: one.label.clone(),
                selected_by_default: true,
                state: if tried == 0 {
                    TrialState::NotTried
                } else {
                    TrialState::Tried
                },
                counts,
                last_tried: last[at].clone(),
            }
        })
        .collect()
}

/// The installed catalogues that fit `platform`, in the order checks try
/// them, named by the source ID their results are stored under. The same
/// rule the check itself finds a system's lists by: enabled, and made for
/// that system.
pub fn compatible_catalogues(
    inputs: crate::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    platform: &str,
) -> Vec<Compatible> {
    use crate::dat::catalogue_selection::{
        CatalogueRef, list_installed_catalogues, managed_dat_audit_source_id, platform_matches,
        ranked_catalogues,
    };
    let rows: Vec<_> = list_installed_catalogues(inputs)
        .into_iter()
        .filter(|row| {
            row.enabled
                && row
                    .platform
                    .confirmed()
                    .is_some_and(|name| platform_matches(name, platform))
        })
        .collect();
    ranked_catalogues(platform, &rows)
        .into_iter()
        .map(|at| {
            let row = &rows[at];
            Compatible {
                source_id: match &row.reference {
                    CatalogueRef::Local { source_id, .. } => source_id.clone(),
                    CatalogueRef::ManagedCurrent { source_id, .. } => {
                        managed_dat_audit_source_id(source_id)
                    }
                },
                label: row.display_name.clone(),
            }
        })
        .collect()
}

/// The selector's rows for `platform` from the library database: one
/// read-only pass over the saved results and re-check notes. Reads no game.
pub fn catalogue_choices(
    db: &crate::Database,
    inputs: crate::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    platform: &str,
) -> crate::Result<Vec<CatalogueChoice>> {
    let compatible = compatible_catalogues(inputs, platform);
    if compatible.is_empty() {
        return Ok(Vec::new());
    }
    let games: BTreeSet<i64> = db
        .load_archives()?
        .into_iter()
        .filter(|game| {
            game.platform.as_deref().is_some_and(|name| {
                crate::dat::catalogue_selection::platform_matches(name, platform)
            })
        })
        .map(|game| game.id)
        .collect();
    let rows = db.saved_dat_evidence_status(configured)?;
    let attempts = db.dat_recheck_attempts()?;
    Ok(tally(&compatible, &games, &rows, &attempts))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    fn row(
        game: i64,
        source: &str,
        verdict: &str,
        status: SavedDatEvidenceStatus,
    ) -> SavedDatEvidenceRow {
        SavedDatEvidenceRow {
            archive_id: game,
            dat_source_id: source.into(),
            path: PathBuf::from(format!("/games/{game}.zip")),
            platform: Some("Sega Saturn".into()),
            size_bytes: Some(1),
            saved_verdict: verdict.into(),
            audited_at: format!("2026-12-30T00:00:0{game}Z"),
            status,
        }
    }

    fn attempt(game: i64, source: &str, reason: &str) -> DatRecheckAttempt {
        DatRecheckAttempt {
            archive_id: game,
            dat_source_id: source.into(),
            path: PathBuf::from(format!("/games/{game}.zip")),
            attempted_at: "2026-12-30T01:00:00Z".into(),
            reason: reason.into(),
            catalogue_sha256: None,
        }
    }

    fn lists() -> Vec<Compatible> {
        ["a", "b"]
            .into_iter()
            .map(|id| Compatible {
                source_id: id.into(),
                label: format!("List {id}"),
            })
            .collect()
    }

    #[test]
    fn each_catalogue_says_what_it_found_for_the_systems_games() {
        use SavedDatEvidenceStatus::*;
        let games: BTreeSet<i64> = (1..=6).collect();
        let rows = [
            row(1, "a", "verified_single_match", Current),
            row(2, "a", "no_match", Current),
            row(3, "a", "probable", Current),
            row(4, "a", "verified_single_match", CatalogueChanged),
            // Another system's game is not counted.
            row(9, "a", "verified_single_match", Current),
            row(2, "b", "no_match", Current),
        ];
        let attempts = [attempt(5, "a", UNSUPPORTED_FORMAT)];
        let choices = tally(&lists(), &games, &rows, &attempts);
        let a = &choices[0];
        assert_eq!(a.state, TrialState::Tried);
        assert!(a.selected_by_default);
        assert_eq!(
            (
                a.counts.matched,
                a.counts.unmatched,
                a.counts.alternative_matches,
                a.counts.stale
            ),
            (1, 1, 1, 1)
        );
        assert_eq!(a.counts.unsupported_format, 1);
        assert_eq!(
            a.counts.unsupported_reason.as_deref(),
            Some(UNSUPPORTED_FORMAT)
        );
        // Game 6 has nothing stored anywhere: it has to be read.
        assert_eq!(a.counts.needs_reading, 1);
        assert_eq!(a.last_tried.as_deref(), Some("2026-12-30T01:00:00Z"));
        let b = &choices[1];
        assert_eq!(b.counts.unmatched, 1);
        // Games 1, 3 and 4 have hashes stored by list a: trying b reads
        // nothing for them; 5 and 6 have none.
        assert_eq!(b.counts.needs_reading, 2);
    }

    #[test]
    fn a_catalogue_never_tried_on_the_system_says_so() {
        let games: BTreeSet<i64> = [1].into();
        let choices = tally(&lists(), &games, &[], &[]);
        assert!(choices.iter().all(|c| c.state == TrialState::NotTried));
        assert!(choices.iter().all(|c| c.last_tried.is_none()));
    }

    #[test]
    fn a_trial_tries_every_kind_of_game_unless_told_otherwise() {
        assert_eq!(TrialScope::default(), TrialScope::Both);
    }

    #[test]
    fn strong_suggestions_rank_before_possible_ones() {
        assert!(Strength::Strong > Strength::Possible);
    }
}
