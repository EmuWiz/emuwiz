//! Everyday library actions behind the Home and Library quick buttons:
//! Rescan Library, Add New Folder, Add Individual Game Files and Manage
//! Folders. Everything here wraps what already exists (the source list, the
//! scan engine, the stored scan history and the bounded availability probe);
//! there is no new scanner. Nothing here moves, copies or changes a game file.
//!
//! Slow or remote storage is only ever asked through the bounded probe, so a
//! stuck mount answers "did not answer in time" and never hangs a worker.

use crate::catalogue_health::RebindReason;
use crate::database::{Database, ScanPersistSummary};
use crate::source_availability::{Bounded, SourceProber};
use crate::{Result, SourceFolderConfig};
use std::path::{Path, PathBuf};

/// What a rescan found, in the words a person uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RescanReport {
    /// Games seen in the folders this scan read.
    pub found: i64,
    /// Games new to the library.
    pub new: i64,
    /// Games whose file changed since the last scan.
    pub changed: i64,
    /// Games that were missing and are back.
    pub restored: i64,
    /// Games no longer there.
    pub missing: i64,
    /// Files left out (not games, or no clear system).
    pub skipped: i64,
    /// Games in the library with no verified identity yet; `None` when it was
    /// not counted.
    pub unidentified: Option<i64>,
    /// Folders that could not be read this time, with why. Games in them are
    /// left exactly as they were.
    pub folders_not_read: Vec<(PathBuf, String)>,
    /// What was found instead of games, where the scan knows it.
    pub palm_data: Option<String>,
    /// How many Amiga system ROMs were found: firmware, not games.
    pub amiga_system_roms: usize,
    /// The files left out, each with one plain reason, as far as the scan
    /// kept them (at most `MAX_RETAINED_SKIPPED_FILES`). Only in memory, for
    /// this scan: a stored count has no list behind it.
    pub left_out: Vec<LeftOutFile>,
}

/// One file the scan left out, with why, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOutFile {
    pub path: PathBuf,
    pub reason: &'static str,
}

impl LeftOutFile {
    pub fn of(skipped: &crate::SkippedFile) -> Self {
        use crate::SkipReason;
        let reason = if skipped.is_palm_data() {
            "a Palm OS data file, not a game"
        } else {
            match skipped.reason {
                SkipReason::UnsupportedExtension => "not a game file EmuWiz knows",
                SkipReason::InvalidContent => {
                    "the file looks damaged or incomplete (for a disc image, not all of it is there)"
                }
                SkipReason::UnsupportedVariant => {
                    "a version of this format EmuWiz does not read yet"
                }
                SkipReason::AmbiguousPlatform => "EmuWiz can't tell which system this file is for",
                SkipReason::IdenticalCopy => {
                    "an identical copy of a game that is already in the library"
                }
            }
        };
        Self {
            path: skipped.path.clone(),
            reason,
        }
    }
}

/// Says what a folder of Palm data files without any program is, instead of
/// leaving a person to wonder where its games are.
pub fn palm_data_line(summary: &ScanPersistSummary) -> Option<String> {
    let count = summary
        .skipped_files
        .iter()
        .filter(|file| file.is_palm_data())
        .count();
    if count == 0 {
        return None;
    }
    // The retained list is bounded, so a huge folder is a minimum.
    let least = if summary.skipped_files_truncated() {
        "at least "
    } else {
        ""
    };
    let (files, them) = if count == 1 {
        ("file", "it")
    } else {
        ("files", "them")
    };
    Some(format!(
        "Palm OS: {least}{count} data {files}, no game found in {them} (a Palm game is a .prc program)."
    ))
}

impl RescanReport {
    pub fn from_summary(summary: &ScanPersistSummary, unidentified: Option<i64>) -> Self {
        let counts = &summary.counts;
        Self {
            found: counts.archives_seen,
            new: counts.archives_added,
            // `archives_updated` already includes the restored games; adding it
            // would count a changed file twice and a restored one as changed.
            changed: counts.archives_changed,
            restored: counts.archives_restored,
            missing: counts.archives_missing,
            skipped: counts.skipped_unsupported_extension + counts.skipped_ambiguous_platform,
            unidentified,
            folders_not_read: summary.folder_errors.clone(),
            palm_data: palm_data_line(summary),
            amiga_system_roms: summary.amiga_system_roms,
            left_out: summary.skipped_files.iter().map(LeftOutFile::of).collect(),
        }
    }

    /// Adds what another folder's scan found.
    pub fn add(&mut self, other: Self) {
        self.found += other.found;
        self.new += other.new;
        self.changed += other.changed;
        self.restored += other.restored;
        self.missing += other.missing;
        self.skipped += other.skipped;
        self.unidentified = self.unidentified.or(other.unidentified);
        self.folders_not_read.extend(other.folders_not_read);
        self.palm_data = self.palm_data.take().or(other.palm_data);
        self.amiga_system_roms += other.amiga_system_roms;
        self.left_out.extend(other.left_out);
        self.left_out.truncate(crate::MAX_RETAINED_SKIPPED_FILES);
    }

    /// One plain sentence for the result card, and what was found instead of
    /// games.
    pub fn headline(&self) -> String {
        let mut line = self.result();
        let roms = crate::amiga_system_rom::scan_line(self.amiga_system_roms);
        for more in self.palm_data.iter().chain(&roms) {
            line.push(' ');
            line.push_str(more);
        }
        line
    }

    fn result(&self) -> String {
        if !self.folders_not_read.is_empty() {
            let folders = self.folders_not_read.len();
            if let [(folder, why)] = self.folders_not_read.as_slice()
                && RebindReason::from_scan_stopped_text(why).is_some()
            {
                let name = folder.file_name().unwrap_or(folder.as_os_str());
                return format!("{}: {why} Its games are unchanged.", name.to_string_lossy());
            }
            return format!(
                "Rescan finished, but {folders} {} could not be read. Their games are unchanged.",
                if folders == 1 { "folder" } else { "folders" }
            );
        }
        match (self.new, self.changed, self.missing) {
            (0, 0, 0) => format!("Nothing changed. {} games checked.", self.found),
            (new, changed, missing) => {
                let mut parts = Vec::new();
                if new > 0 {
                    parts.push(format!("{new} new"));
                }
                if changed > 0 {
                    parts.push(format!("{changed} changed"));
                }
                if missing > 0 {
                    parts.push(format!("{missing} missing"));
                }
                format!("{} games checked: {}.", self.found, parts.join(", "))
            }
        }
    }

    /// The figures a person asked for, one per line.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Found: {}", self.found),
            format!("New: {}", self.new),
            format!("Changed: {}", self.changed),
            format!("Missing: {}", self.missing),
        ];
        if self.restored > 0 {
            lines.push(format!("Back again: {}", self.restored));
        }
        if let Some(unidentified) = self.unidentified {
            lines.push(format!("Not yet identified: {unidentified}"));
        }
        if self.skipped > 0 {
            lines.push(format!(
                "Left out (not a game or no clear system): {}",
                self.skipped
            ));
        }
        lines
    }
}

/// Whether a folder can be reached right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderReach {
    Available,
    /// Not there, or its drive is not connected.
    NotThere,
    /// The storage did not answer in time (a stuck or sleeping mount).
    NotAnswering,
    /// Not asked: earlier questions of this storage have not ended.
    NotChecked,
}

impl FolderReach {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::NotThere => "Not connected",
            Self::NotAnswering => "Not answering",
            Self::NotChecked => "Not checked",
        }
    }
}

/// One source folder as Manage Folders shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderOverview {
    pub path: PathBuf,
    pub enabled: bool,
    /// Games listed from this folder; `None` before its first scan.
    pub games: Option<i64>,
    /// Games from this folder with no clear system or identity yet.
    pub unidentified: i64,
    pub reach: FolderReach,
    /// When it was last scanned (as recorded), `None` if never.
    pub last_scan_at: Option<String>,
    /// The last scan could not read it, with why.
    pub last_scan_problem: Option<String>,
    /// The folder is there, but not on the drive EmuWiz knows it on: no scan
    /// reads it until the player has checked it.
    pub check_needed: Option<RebindReason>,
    /// What the player said the folder is for; `Games` until they say.
    pub role: crate::SourceRole,
}

/// Every configured source folder with its game count, whether it can be
/// reached now, and when it was last scanned. The mount questions use the
/// bounded probe; the database is opened read-only.
pub fn manage_folders(
    sources: &[SourceFolderConfig],
    database_path: &Path,
    availability: &SourceProber,
) -> Result<Vec<FolderOverview>> {
    // Only a library that is not there yet has no figures. One that cannot be
    // read now (another task is saving to it) is an error, never "not scanned".
    let database = if database_path.exists() {
        Some(Database::open_read_only(database_path)?)
    } else {
        None
    };
    let records = match &database {
        Some(database) => database.list_source_folders()?,
        None => Vec::new(),
    };
    let mut folders = Vec::with_capacity(sources.len());
    for source in sources {
        let record = records.iter().find(|record| record.path == source.path);
        let games = match (&database, record) {
            (Some(database), Some(record)) => {
                Some(database.count_archives_for_source_folder(record.id)?)
            }
            _ => None,
        };
        let reach = match availability.stat_bounded(&source.path, true) {
            Bounded::Answered(facts) if facts.is_dir() => FolderReach::Available,
            Bounded::Answered(_) | Bounded::Absent | Bounded::Unreadable(_) => {
                FolderReach::NotThere
            }
            Bounded::Stalled => FolderReach::NotAnswering,
            Bounded::BudgetSpent | Bounded::NotStarted => FolderReach::NotChecked,
        };
        folders.push(FolderOverview {
            path: source.path.clone(),
            enabled: source.enabled,
            games,
            unidentified: record.map_or(0, |record| record.unknown_archive_count),
            reach,
            last_scan_at: record.and_then(|record| record.last_scan_at.clone()),
            last_scan_problem: record.and_then(|record| record.last_scan_error.clone()),
            check_needed: None,
            role: record.map_or(crate::SourceRole::Games, |record| record.role),
        });
    }
    // Asked only about folders that just answered, so a stuck drive is never
    // read here without a limit.
    let answering: Vec<_> = folders
        .iter()
        .filter(|folder| matches!(folder.reach, FolderReach::Available))
        .map(|folder| folder.path.clone())
        .collect();
    if let Some(database) = &database
        && let Ok(health) = database.source_health(&answering)
    {
        for folder in &mut folders {
            folder.check_needed = health
                .iter()
                .find(|entry| entry.path == folder.path)
                .and_then(|entry| entry.rebind);
        }
    }
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str) -> SourceFolderConfig {
        SourceFolderConfig {
            path: PathBuf::from(path),
            enabled: true,
            created_at: None,
        }
    }

    #[test]
    fn a_busy_library_is_said_and_only_a_missing_one_has_no_figures() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("library.db");
        let sources = [source("/nowhere/games")];
        let read = || manage_folders(&sources, &path, &SourceProber::live());
        assert_eq!(read().unwrap()[0].games, None);
        drop(Database::open_or_create(&path).unwrap());
        assert_eq!(read().unwrap().len(), 1);
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let error = read().unwrap_err().to_string();
        assert!(crate::says_library_is_busy(&error), "{error}");
    }

    #[test]
    fn changed_and_restored_games_are_each_counted_once() {
        let summary = ScanPersistSummary {
            counts: crate::database::ScanRunCounts {
                archives_changed: 1,
                archives_restored: 1,
                archives_updated: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        let report = RescanReport::from_summary(&summary, None);
        assert_eq!((report.changed, report.restored), (1, 1));
    }

    #[test]
    fn a_folder_of_palm_data_files_says_there_is_no_game_in_it() {
        let skipped = |name: &str, reason| crate::SkippedFile {
            path: PathBuf::from(name),
            reason,
        };
        let summary = ScanPersistSummary {
            skipped_files: vec![
                skipped("a.pdb", crate::SkipReason::UnsupportedVariant),
                skipped("b.pdb", crate::SkipReason::UnsupportedVariant),
                skipped("notes.txt", crate::SkipReason::UnsupportedExtension),
            ],
            ..Default::default()
        };
        assert_eq!(
            RescanReport::from_summary(&summary, None).headline(),
            "Nothing changed. 0 games checked. Palm OS: 2 data files, no game found in them (a Palm game is a .prc program)."
        );
    }

    #[test]
    fn a_rescan_is_reported_in_the_figures_the_owner_asked_for() {
        let report = RescanReport {
            found: 120,
            new: 3,
            changed: 2,
            missing: 1,
            unidentified: Some(40),
            skipped: 5,
            ..Default::default()
        };
        assert_eq!(
            report.headline(),
            "120 games checked: 3 new, 2 changed, 1 missing."
        );
        let lines = report.lines();
        assert!(lines.contains(&"Found: 120".to_string()));
        assert!(lines.contains(&"New: 3".to_string()));
        assert!(lines.contains(&"Changed: 2".to_string()));
        assert!(lines.contains(&"Missing: 1".to_string()));
        assert!(lines.contains(&"Not yet identified: 40".to_string()));
        assert_eq!(
            RescanReport {
                found: 7,
                ..Default::default()
            }
            .headline(),
            "Nothing changed. 7 games checked."
        );
    }

    #[test]
    fn a_folder_that_could_not_be_read_is_said_plainly_and_its_games_are_left_alone() {
        let report = RescanReport {
            found: 10,
            folders_not_read: vec![(PathBuf::from("/mnt/usbdrive/games"), "not mounted".into())],
            ..Default::default()
        };
        assert_eq!(
            report.headline(),
            "Rescan finished, but 1 folder could not be read. Their games are unchanged."
        );
    }

    #[test]
    fn manage_folders_shows_count_reach_and_scan_time_without_asking_a_missing_drive_twice() {
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().join("games");
        let gone = dir.path().join("usbdrive");
        std::fs::create_dir(&games).unwrap();
        let database_path = dir.path().join("library.sqlite3");
        {
            let mut database = Database::open_or_create(&database_path).unwrap();
            database
                .register_source_folders(&[games.clone(), gone.clone()])
                .unwrap();
        }
        let folders = manage_folders(
            &[
                source(games.to_str().unwrap()),
                source(gone.to_str().unwrap()),
            ],
            &database_path,
            &SourceProber::live(),
        )
        .unwrap();
        assert_eq!(folders[0].reach, FolderReach::Available);
        assert_eq!(folders[0].games, Some(0));
        assert_eq!(folders[1].reach, FolderReach::NotThere);
        assert_eq!(folders[1].reach.label(), "Not connected");
        assert_eq!(folders[1].last_scan_at, None);
    }
}

#[cfg(test)]
mod left_out_tests {
    use super::*;
    use crate::{SkipReason, SkippedFile};

    fn skipped(name: &str, reason: SkipReason) -> SkippedFile {
        SkippedFile {
            path: PathBuf::from(name),
            reason,
        }
    }

    #[test]
    fn each_reason_has_its_own_plain_sentence() {
        let incomplete =
            LeftOutFile::of(&skipped("/g/Saga (Disc 1).cue", SkipReason::InvalidContent));
        let unknown = LeftOutFile::of(&skipped("/g/a.bin", SkipReason::AmbiguousPlatform));
        let other = LeftOutFile::of(&skipped("/g/a.xyz", SkipReason::UnsupportedExtension));
        assert!(incomplete.reason.contains("incomplete"));
        assert!(unknown.reason.contains("which system"));
        assert!(other.reason.contains("not a game file"));
        assert_ne!(incomplete.reason, unknown.reason);
    }

    #[test]
    fn adding_scans_keeps_the_list_within_its_bound() {
        let mut all = RescanReport::default();
        for _ in 0..3 {
            all.add(RescanReport {
                left_out: (0..600)
                    .map(|n| {
                        LeftOutFile::of(&skipped(
                            &format!("/g/{n}.x"),
                            SkipReason::UnsupportedExtension,
                        ))
                    })
                    .collect(),
                ..Default::default()
            });
        }
        assert_eq!(all.left_out.len(), crate::MAX_RETAINED_SKIPPED_FILES);
    }
}
