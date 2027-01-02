//! The one place where an improvement says which earlier answers it affects.
//!
//! Owner, 2027-01-02: "Establish a general mechanism that automatically
//! reconsiders affected records whenever identification rules, catalogue
//! coverage, archive support or platform mappings improve. Do not repeatedly
//! process unaffected records."
//!
//! A check that named nothing leaves an answer behind ("in none of the
//! lists", or a note why), and that answer stands until the file or the lists
//! change. When EmuWiz itself learns something (a rule, a format it can read
//! now, a kind of storage), the answers given before say nothing about today.
//! Whoever adds such an improvement adds one entry to [`CHANGES`], in the same
//! commit. The games it affects then come up again by themselves, once, in the
//! order of the games never checked; no other game is touched, and a verified
//! result never is.
//!
//! Two improvements need no entry:
//!
//! * lists added, replaced or removed: an answer carries the digest of the
//!   lists it was made with and lapses with them;
//! * a system mapped to other lists: the same, its set of lists is another.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::database::DatRecheckAttempt;

/// What an earlier check left behind.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Answer<'a> {
    /// It named nothing, for this reason.
    Note(&'a str),
    /// In none of the lists of the system.
    InNoList,
}

/// An earlier answer about one game. An entry about a format goes by the
/// system and the file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Earlier<'a> {
    pub(crate) platform: &'a str,
    pub(crate) path: &'a Path,
    pub(crate) answer: Answer<'a>,
}

/// How an answer from before the change is told from one made after it.
enum Since {
    /// The note itself shows it: the rule also changed what a note says.
    Words(fn(&DatRecheckAttempt) -> bool),
    /// From the first time this computer ran a version that has the change
    /// ([`RuleDates`]). For every new entry: a date written here would lie
    /// before the day a person installs the version, and the answers made in
    /// between would be missed.
    FirstRun(fn(&Earlier<'_>) -> bool),
}

struct RuleChange {
    /// Kept beside the library with its date: never changed, never reused.
    id: &'static str,
    since: Since,
}

/// Every improvement that can settle games checked before it. New ones at the
/// end, as [`Since::FirstRun`], naming as narrowly as possible what they affect.
/// (The CHD rules of 2026-12-27 go by their date, see
/// [`super::reaudit::note_predates_chd_file_rules`].)
const CHANGES: &[RuleChange] = &[
    RuleChange {
        id: "names-settled-by-full-checksum",
        since: Since::Words(super::reaudit::disagreement_in_earlier_words),
    },
    RuleChange {
        id: "x68000-disks-compared-as-dim",
        since: Since::Words(super::reaudit::disagreement_before_dim_naming),
    },
    RuleChange {
        id: "names-noted-for-the-person",
        since: Since::Words(super::reaudit::disagreement_before_names_were_noted),
    },
    RuleChange {
        id: "official-match-before-unofficial-doubts",
        since: Since::FirstRun(|earlier| match earlier.answer {
            Answer::Note(reason) => super::reaudit::an_unofficial_list_was_in_doubt(reason),
            Answer::InNoList => false,
        }),
    },
    RuleChange {
        id: "gamecube-rvz-read-as-disc",
        since: Since::FirstRun(|earlier| {
            super::rvz_disc::is_gamecube_rvz(earlier.path, Some(earlier.platform))
        }),
    },
    RuleChange {
        id: "game-list-match-before-part-list-doubts",
        since: Since::FirstRun(|earlier| match earlier.answer {
            Answer::Note(reason) => super::reaudit::a_part_list_was_in_doubt(reason),
            Answer::InNoList => false,
        }),
    },
];

/// Whether a later rule changed what `note` says, by its own words. Such a
/// game did not fail: it is asked again in the order of the games never
/// tried. What that check notes is in today's words, so it is asked once.
pub(crate) fn answered_under_an_earlier_rule(note: &DatRecheckAttempt) -> bool {
    CHANGES.iter().any(|change| match change.since {
        Since::Words(affects) => affects(note),
        Since::FirstRun(_) => false,
    })
}

/// When this computer first ran each change, kept beside the library. No part
/// of the library: removed, the affected games are only asked once more.
#[derive(Clone, Debug, Default)]
pub(crate) struct RuleDates(BTreeMap<String, String>);

impl RuleDates {
    fn file(database_path: &Path) -> PathBuf {
        database_path.with_extension("rule-dates.json")
    }

    /// The dates known so far. A change without one affects nothing yet, so
    /// that a folder that cannot be written never has games read for ever.
    pub(crate) fn read(database_path: &Path) -> Self {
        std::fs::read(Self::file(database_path))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .map(Self)
            .unwrap_or_default()
    }

    /// [`Self::read`], after giving every change met for the first time the
    /// present moment. Planning does this, before anything is checked.
    pub(crate) fn read_and_add(database_path: &Path) -> Self {
        let mut dates = Self::read(database_path);
        let now = crate::format_unix_timestamp_utc(crate::retroachievements::now_unix_seconds());
        let known = dates.0.len();
        for change in CHANGES {
            if matches!(change.since, Since::FirstRun(_)) {
                dates
                    .0
                    .entry(change.id.to_string())
                    .or_insert_with(|| now.clone());
            }
        }
        if dates.0.len() == known {
            return dates;
        }
        let file = Self::file(database_path);
        let written = serde_json::to_string_pretty(&dates.0)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                crate::atomic_write_text(&file, &text).map_err(|error| error.to_string())
            });
        if let Err(error) = written {
            log::warn!("the dates of changed rules could not be kept: {error}");
            return Self::read(database_path);
        }
        dates
    }

    /// Whether an answer given at `made_at` (`YYYY-MM-DDTHH:MM:SSZ`) is from
    /// before a change that affects it, and is to be asked again.
    pub(crate) fn outdated(&self, earlier: &Earlier<'_>, made_at: &str) -> bool {
        CHANGES.iter().any(|change| match change.since {
            Since::Words(_) => false,
            Since::FirstRun(affects) => {
                self.0
                    .get(change.id)
                    .is_some_and(|since| made_at < since.as_str())
                    && affects(earlier)
            }
        })
    }

    /// [`Self::outdated`] for a note of a check.
    pub(crate) fn outdated_note(&self, platform: &str, note: &DatRecheckAttempt) -> bool {
        let earlier = Earlier {
            platform,
            path: &note.path,
            answer: Answer::Note(&note.reason),
        };
        self.outdated(&earlier, &note.attempted_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOUBT: &str = "Synthetic System (Aftermarket) lists it more than once, or only in part";

    fn note(reason: &str, attempted_at: &str) -> DatRecheckAttempt {
        DatRecheckAttempt {
            archive_id: 1,
            dat_source_id: "catalogue-set:NES".into(),
            path: "/games/a.nes".into(),
            attempted_at: attempted_at.into(),
            reason: reason.into(),
            catalogue_sha256: Some("aa".into()),
        }
    }

    #[test]
    fn every_change_has_its_own_name() {
        let ids: std::collections::BTreeSet<&str> = CHANGES.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), CHANGES.len());
    }

    /// An answer from before the first run of the change is asked again, one
    /// made after it is not, and an answer the change does not affect never.
    #[test]
    fn an_affected_answer_is_outdated_once_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite3");
        let before = note(DOUBT, "2026-12-30T10:00:00Z");
        assert!(
            !RuleDates::read(&library).outdated_note("NES", &before),
            "no date yet: nothing is asked for ever"
        );
        let first = RuleDates::read_and_add(&library);
        assert!(first.outdated_note("NES", &before));
        let after = note(DOUBT, "2999-01-01T00:00:00Z");
        assert!(!first.outdated_note("NES", &after), "asked once");
        for unaffected in [
            "Synthetic System lists it more than once, or only in part",
            "Only a CRC match; not verified",
            "Catalogues of the system name it differently: Synthetic System says \
             Game (World) (Aftermarket); Other List says Homebrew Game (names noted)",
            "Could not read content: input/output error",
        ] {
            let other = note(unaffected, "2026-12-30T10:00:00Z");
            assert!(!first.outdated_note("NES", &other), "{unaffected}");
        }
        let between = "Catalogues of the system name it differently: Synthetic System says \
                       Game (World); Synthetic System (Aftermarket) says Other (names noted)";
        assert!(first.outdated_note("NES", &note(between, "2026-12-30T10:00:00Z")));
        // A later start keeps the first date.
        let again = RuleDates::read_and_add(&library);
        assert_eq!(again.0, first.0);
        assert_eq!(RuleDates::read(&library).0, first.0);
    }

    /// A GameCube disc kept as `.rvz` was noted as a format no list has. Now
    /// that the disc inside is read, it is asked again, once; a Wii disc and
    /// another GameCube file are not.
    #[test]
    fn a_gamecube_rvz_noted_before_it_could_be_read_is_asked_once_more() {
        let dir = tempfile::tempdir().unwrap();
        let dates = RuleDates::read_and_add(&dir.path().join("library.sqlite3"));
        let of = |path: &str, when: &str| DatRecheckAttempt {
            path: path.into(),
            ..note(
                "No catalogue of the system could give a definitive result for it",
                when,
            )
        };
        let before = "2026-12-30T10:00:00Z";
        assert!(dates.outdated_note("GameCube", &of("/games/a.rvz", before)));
        assert!(!dates.outdated_note("GameCube", &of("/games/a.rvz", "2999-01-01T00:00:00Z")));
        assert!(!dates.outdated_note("GameCube", &of("/games/a.iso", before)));
        assert!(!dates.outdated_note("Wii", &of("/games/a.rvz", before)));
    }

    /// The dates cannot be kept: nothing counts as outdated, or the same games
    /// would be read at every pass.
    #[test]
    fn without_a_place_for_the_dates_nothing_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the folder would be: nothing can be written there.
        let blocked = dir.path().join("a file");
        std::fs::write(&blocked, b"x").unwrap();
        let dates = RuleDates::read_and_add(&blocked.join("library.sqlite3"));
        assert!(dates.0.is_empty());
        assert!(!dates.outdated_note("NES", &note(DOUBT, "2026-12-30T10:00:00Z")));
    }
}
