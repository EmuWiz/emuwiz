//! Copies EmuWiz already knows of, without looking through the whole library:
//! those whose checksums an earlier check saved, and the extra copies Rename
//! Games found. Saved checksums only list: the groups a person chooses are
//! compared again, and only then can the confirmation open.
use super::activity::{self, Settled};
use super::backend::{Event, Payload};
use super::duplicates_page::{build_report, published_game_files};
use super::library::{DuplicateReport, Game, ReportOrigin};
use super::{App, Route, Section, backend::Command, job_card::count};
use archivefs_core::dat::gaming_guard::gaming_activity;
use archivefs_core::dat::rom_organisation::name_sources::RuleRow;
use archivefs_core::job_progress::JobProgress;
use archivefs_core::repair::{
    ExactDuplicateGroup, ExactDuplicateScanReport, GroupQuarantineReadiness, MultiFileProtection,
    SavedCopies, apply_user_choice, list_saved_duplicates, scan_exact_duplicates_among,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

/// Which files a check for duplicates is about.
#[derive(Clone, Debug)]
pub(super) enum Scope {
    WholeLibrary,
    /// What saved checksums tell; reads no file.
    Saved,
    /// Rename Games' extra copies, each beside the file that has its name.
    ExtraCopies(Vec<RuleRow>),
    /// The copies of the chosen groups.
    Chosen(Vec<PathBuf>),
}

// --- the worker --------------------------------------------------------------

/// Holds a comparison while somebody plays. What was compared stays in memory,
/// so it goes on with the next file. A game that was running when the person
/// started the comparison does not hold it: they chose to start it beside it.
pub(super) struct PlayGate<L> {
    look: L,
    every: std::time::Duration,
    beside: Option<String>,
    looked: std::time::Instant,
}

impl PlayGate<fn() -> Option<String>> {
    pub(super) fn now() -> Self {
        Self::new(gaming_activity, super::auto_identify::GAMING_LOOK)
    }
}

impl<L: FnMut() -> Option<String>> PlayGate<L> {
    fn new(mut look: L, every: std::time::Duration) -> Self {
        let beside = look();
        Self {
            look,
            every,
            beside,
            looked: std::time::Instant::now(),
        }
    }

    /// Passes `progress` on; returns once nobody plays, or it was stopped.
    pub(super) fn pass(
        &mut self,
        progress: JobProgress,
        cancel: &AtomicBool,
        mut send: impl FnMut(JobProgress),
    ) {
        send(progress.clone());
        if self.looked.elapsed() < self.every {
            return;
        }
        let mut held = false;
        while !cancel.load(Ordering::Relaxed) {
            let game = (self.look)();
            self.looked = std::time::Instant::now();
            if game != self.beside {
                self.beside = None;
            }
            let Some(game) = game.filter(|_| self.beside.is_none()) else {
                break;
            };
            if !held {
                send(progress.clone().with_message(format!(
                    "Paused while {game} is running. It carries on by itself when it stops."
                )));
                held = true;
            }
            // In short steps, so that Stop is answered at once.
            while self.looked.elapsed() < self.every && !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(self.every.min(std::time::Duration::from_millis(200)));
            }
        }
        if held {
            send(progress);
        }
    }
}

pub(super) fn look(
    id: u64,
    games: Vec<Game>,
    scope: Scope,
    cancel: &AtomicBool,
    answers: &Sender<Event>,
) -> Result<Payload, String> {
    let mut gate = (!matches!(scope, Scope::Saved)).then(PlayGate::now);
    let mut send = |progress| {
        let pass_on = |progress| {
            let _ = answers.send(Event::Progress { id, progress });
        };
        match &mut gate {
            Some(gate) => gate.pass(progress, cancel, pass_on),
            None => pass_on(progress),
        }
    };
    let mut reporter = archivefs_core::job_progress::ProgressReporter::new(&mut send);
    let library: Vec<PathBuf> = games
        .iter()
        .map(|game| game.archive.absolute_path.clone())
        .collect();
    let stopped = |_| activity::CANCELLED.to_string();
    let origin = match &scope {
        Scope::Saved => ReportOrigin::SavedChecksums,
        Scope::ExtraCopies(_) => ReportOrigin::ExtraCopies,
        Scope::WholeLibrary | Scope::Chosen(_) => ReportOrigin::WholeLibrary,
    };
    let chosen = matches!(scope, Scope::Chosen(_));
    let found: ExactDuplicateScanReport = match scope {
        Scope::Saved => {
            let path =
                archivefs_core::default_database_path().map_err(|error| error.to_string())?;
            let db = archivefs_core::Database::open_read_only(path)
                .map_err(|error| error.to_string())?;
            let saved = saved_copies(&db)?;
            list_saved_duplicates(&saved, &library, Some(cancel), &mut reporter).map_err(stopped)?
        }
        Scope::ExtraCopies(rows) => {
            let total = rows.len() as u64;
            reporter.phase("Comparing the extra copies", "files", Some(total));
            let mut files: Vec<PathBuf> = Vec::new();
            for (at, row) in rows.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(activity::CANCELLED.into());
                }
                reporter.tick(at as u64);
                files.extend(
                    row.extra_copy()
                        .into_iter()
                        .flat_map(|one| [one.kept, one.copy]),
                );
            }
            files.sort();
            files.dedup();
            compare(&files, &library, cancel, &mut reporter)?
        }
        Scope::Chosen(files) => compare(&files, &library, cancel, &mut reporter)?,
        Scope::WholeLibrary => return Err("nothing was chosen to compare".into()),
    };
    let report = DuplicateReport {
        origin,
        ..build_report(found, &games, &published_game_files())
    };
    Ok(if chosen {
        Payload::DuplicatesCompared(report)
    } else {
        Payload::Duplicates(report)
    })
}

fn compare(
    files: &[PathBuf],
    library: &[PathBuf],
    cancel: &AtomicBool,
    reporter: &mut archivefs_core::job_progress::ProgressReporter<'_>,
) -> Result<ExactDuplicateScanReport, String> {
    let sources = archivefs_core::Config::load_default()
        .map_err(|error| error.to_string())?
        .source_folders;
    let trusted = archivefs_core::safe_read::TrustedRoots::from_paths(sources);
    scan_exact_duplicates_among(files, library, &trusted, Some(cancel), reporter)
        .map_err(|_| activity::CANCELLED.to_string())
}

/// The groups the shared figures count as identical by their saved checksums.
fn saved_copies(db: &archivefs_core::Database) -> Result<Vec<SavedCopies>, String> {
    use archivefs_core::library_cleanup::duplicates::{
        CopyEvidence, CopyKind, find_duplicate_files,
    };
    let text = |error: archivefs_core::ArchiveFsError| error.to_string();
    let checksums: HashMap<PathBuf, String> = db
        .present_files_for_duplicates()
        .map_err(text)?
        .into_iter()
        .filter_map(|file| Some((file.path, file.checked_sha1?)))
        .collect();
    let found = find_duplicate_files(db, &CopyEvidence::default()).map_err(text)?;
    let checked: Vec<SavedCopies> = found
        .of(CopyKind::Identical)
        .filter(|group| group.by_checksum)
        .filter_map(|group| {
            let paths: Vec<PathBuf> = group.files.iter().map(|(path, _)| path.clone()).collect();
            let checksum = checksums.get(paths.first()?)?.clone();
            Some(SavedCopies { checksum, paths })
        })
        .collect();
    Ok(joined(checked, db.compared_copies().map_err(text)?))
}

/// What the catalogue checks tell and what comparisons found, as one list: a
/// file is in one group only.
fn joined(checked: Vec<SavedCopies>, compared: Vec<SavedCopies>) -> Vec<SavedCopies> {
    let mut all = checked;
    for group in compared {
        let paths: HashSet<PathBuf> = group.paths.iter().cloned().collect();
        let (mut alike, rest): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|one| one.paths.iter().any(|path| paths.contains(path)));
        all = rest;
        let mut paths: Vec<PathBuf> = alike
            .iter_mut()
            .flat_map(|one| std::mem::take(&mut one.paths))
            .chain(paths)
            .collect();
        paths.sort();
        paths.dedup();
        all.push(SavedCopies {
            checksum: group.checksum,
            paths,
        });
    }
    all
}

// --- the page ----------------------------------------------------------------

/// The compared groups that may go, each keeping the copy it was chosen to
/// keep. A group that is not the one that was ticked is left out.
fn still_chosen(
    compared: &[ExactDuplicateGroup],
    chosen: &HashMap<PathBuf, PathBuf>,
) -> Vec<ExactDuplicateGroup> {
    compared
        .iter()
        .filter_map(|group| {
            let keep: &Path = chosen.get(&group.members.first()?.path)?;
            let same = group
                .members
                .iter()
                .all(|member| chosen.get(&member.path).is_some_and(|other| other == keep));
            if !same {
                return None;
            }
            let group = if group.recommendation.retained_path() == Some(keep) {
                group.clone()
            } else {
                apply_user_choice(group, keep).ok()?
            };
            (group.readiness == GroupQuarantineReadiness::Safe
                && group.multi_file == MultiFileProtection::NotMultiFile
                && group
                    .members
                    .iter()
                    .all(|one| one.saves_unchecked.is_none()))
            .then_some(group)
        })
        .collect()
}

impl App {
    fn start_known_copies(&mut self, title: &str, scope: Scope) -> bool {
        if self.duplicate_job.is_some() || self.repair_job.is_some() {
            return false;
        }
        let id = self.activity.queue_with(
            title,
            Route::Section(Section::Duplicates),
            activity::CancelPolicy::SafeNow,
        );
        let cancel = self.job_cancel_flag(id);
        self.duplicate_job = Some(id);
        self.send(
            id,
            Command::ScanDuplicates {
                games: self.library.file_games(),
                scope,
                cancel,
            },
        );
        true
    }

    /// Once per visit to the program: what saved checksums tell, so the page
    /// opens with the copies EmuWiz knows of.
    pub(super) fn look_up_known_copies(&mut self) {
        // A test never reads the library of the machine it runs on.
        if cfg!(test)
            || self.duplicate_review.asked_known
            || self.duplicate_report.is_some()
            || self.duplicates_after_checks
            || !self.library.settled()
            || self.library.results_failed()
            || self.library.games.is_empty()
        {
            return;
        }
        self.duplicate_review.asked_known =
            self.start_known_copies("Looking up the copies EmuWiz knows of", Scope::Saved);
    }

    /// Opens Duplicates with the extra copies of a rename list: `rows` are the
    /// ones it left as they are because a file with the same bytes has the
    /// name already.
    pub(super) fn open_extra_copies(&mut self, rows: Vec<RuleRow>) {
        self.go(Route::Section(Section::Duplicates));
        if rows.is_empty() {
            return;
        }
        // One may be looking up what is known: what was asked for goes first.
        if let Some(job) = self.duplicate_job.take()
            && let Some(job) = self.activity.jobs.get(&job)
        {
            job.request_cancel();
        }
        let asked = count(rows.len() as u64);
        if self.start_known_copies(
            &format!("Comparing {asked} extra copies from Rename Games"),
            Scope::ExtraCopies(rows),
        ) {
            self.forget_duplicate_results();
            self.duplicate_review.asked_known = true;
            self.duplicate_review.bulk.clear();
        } else {
            self.repair_result =
                Some("Copies are being moved to quarantine now. Open the extra copies again when that has finished.".into());
        }
    }

    /// Reads the copies of the chosen groups again; the confirmation opens
    /// with those that are still the same.
    pub(super) fn compare_chosen_copies(&mut self, groups: &[ExactDuplicateGroup]) {
        let chosen: HashMap<PathBuf, PathBuf> = groups
            .iter()
            .filter_map(|group| Some((group, group.recommendation.retained_path()?)))
            .flat_map(|(group, keep)| {
                group
                    .members
                    .iter()
                    .map(|member| (member.path.clone(), keep.to_path_buf()))
            })
            .collect();
        if chosen.is_empty() {
            return;
        }
        let mut files: Vec<PathBuf> = chosen.keys().cloned().collect();
        files.sort();
        if self.start_known_copies(
            &format!("Comparing the {} chosen files", count(files.len() as u64)),
            Scope::Chosen(files),
        ) {
            self.repair_result = None;
            self.duplicate_review.comparing = chosen;
        }
    }

    pub(super) fn ticked_duplicates_compared(&mut self, id: u64, report: DuplicateReport) {
        self.duplicate_job = None;
        let chosen = std::mem::take(&mut self.duplicate_review.comparing);
        let asked = chosen.values().collect::<HashSet<_>>().len();
        let groups = still_chosen(&report.exact_groups, &chosen);
        let left = asked.saturating_sub(groups.len());
        let message = match left {
            0 => format!("{} groups are still the same", count(groups.len() as u64)),
            _ => format!(
                "{} of {} groups can be moved together; {} cannot and stay as they are",
                count(groups.len() as u64),
                count(asked as u64),
                count(left as u64)
            ),
        };
        if left > 0 {
            self.repair_result = Some(format!("{message}.{}", why_left(&report, &chosen)));
        }
        self.activity.settle(id, message, Settled::Done);
        if !groups.is_empty() {
            self.duplicate_review.bulk.open(groups, report.matched);
        }
    }
}

/// The reasons the compared groups gave, each once with its count.
fn why_left(report: &DuplicateReport, chosen: &HashMap<PathBuf, PathBuf>) -> String {
    let mut reasons: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut compared = HashSet::new();
    for group in &report.exact_groups {
        let Some(keep) = group
            .members
            .first()
            .and_then(|member| chosen.get(&member.path))
        else {
            continue;
        };
        compared.insert(keep);
        if group.multi_file != MultiFileProtection::NotMultiFile {
            *reasons.entry("belong to a disc set").or_default() += 1;
        } else if group
            .members
            .iter()
            .any(|one| one.saves_unchecked.is_some())
        {
            *reasons
                .entry("have saves EmuWiz could not check")
                .or_default() += 1;
        } else if matches!(group.readiness, GroupQuarantineReadiness::Blocked(_)) {
            *reasons.entry("are needed where they are").or_default() += 1;
        }
    }
    let changed = chosen
        .values()
        .collect::<HashSet<_>>()
        .difference(&compared)
        .count();
    if changed > 0 {
        reasons.insert("are no longer the same, or could not be read", changed);
    }
    reasons
        .iter()
        .map(|(why, groups)| format!(" {} {why}.", count(*groups as u64)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::job_progress::ProgressReporter;
    use archivefs_core::safe_read::TrustedRoots;

    #[test]
    fn a_file_known_from_a_check_and_from_a_comparison_is_in_one_group() {
        let group = |checksum: &str, names: &[&str]| SavedCopies {
            checksum: checksum.into(),
            paths: names.iter().map(PathBuf::from).collect(),
        };
        let all = joined(
            vec![
                group("sha1:x", &["/a", "/b"]),
                group("sha1:y", &["/p", "/q"]),
            ],
            vec![group("sha256:x", &["/b", "/c"])],
        );
        let paths: Vec<_> = all.iter().map(|one| one.paths.len()).collect();
        assert_eq!(paths, [2, 3]);
        assert_eq!(all[1].paths, ["/a", "/b", "/c"].map(PathBuf::from));
    }

    fn compared(files: &[PathBuf], root: &Path) -> Vec<ExactDuplicateGroup> {
        let mut ignore = |_| {};
        scan_exact_duplicates_among(
            files,
            files,
            &TrustedRoots::from_paths([root]),
            None,
            &mut ProgressReporter::new(&mut ignore),
        )
        .unwrap()
        .groups
    }

    /// Plays `games` back, one per look; afterwards nobody plays.
    fn held(games: &[Option<&str>], stop_at: Option<usize>) -> (usize, Vec<Option<String>>) {
        let cancel = AtomicBool::new(false);
        let looks = std::cell::Cell::new(0);
        let mut gate = PlayGate::new(
            || {
                let at = looks.get();
                looks.set(at + 1);
                if stop_at == Some(at) {
                    cancel.store(true, Ordering::Relaxed);
                }
                games.get(at).copied().flatten().map(str::to_owned)
            },
            std::time::Duration::ZERO,
        );
        let mut said = Vec::new();
        let progress = JobProgress::new("Comparing", "files").with_total(9).at(4);
        gate.pass(progress, &cancel, |one| {
            assert_eq!(one.completed, 4);
            said.push(one.message);
        });
        drop(gate);
        (looks.get(), said)
    }

    #[test]
    fn a_comparison_waits_while_a_game_runs_and_goes_on_where_it_was() {
        // Nobody played at the start; a game then ran for three looks.
        let (looks, said) = held(&[None, Some("Ico"), Some("Ico"), Some("Ico")], None);
        assert_eq!(looks, 5);
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said[1].as_ref().unwrap().starts_with("Paused while Ico"));
        assert_eq!(said[2], None);
    }

    #[test]
    fn a_game_already_running_at_the_start_does_not_hold_it_and_stop_ends_the_wait() {
        assert_eq!(held(&[Some("Ico"), Some("Ico")], None), (2, vec![None]));
        // Another game than the one it was started beside does.
        assert_eq!(held(&[Some("Ico"), Some("Rez")], None).1.len(), 3);
        assert_eq!(held(&[None, Some("Ico"), Some("Ico")], Some(2)).0, 3);
    }

    #[test]
    fn a_ticked_group_keeps_the_chosen_copy_and_one_that_grew_is_left_out() {
        let temp = tempfile::tempdir().unwrap();
        let put = |name: &str, body: &[u8]| {
            let path = temp.path().join(name);
            std::fs::write(&path, body).unwrap();
            path
        };
        let (a, b) = (put("A (World).gb", b"one"), put("A.gb", b"one"));
        let (c, d) = (put("C (World).gb", b"three"), put("C.gb", b"three"));
        let chosen: HashMap<_, _> = [(&a, &a), (&b, &a), (&c, &c), (&d, &c)]
            .map(|(copy, keep)| (copy.clone(), keep.clone()))
            .into();
        let files = [a.clone(), b.clone(), c.clone(), d.clone()];
        let groups = still_chosen(&compared(&files, temp.path()), &chosen);
        assert_eq!(groups.len(), 2);
        for group in &groups {
            let keep = group.recommendation.retained_path().unwrap();
            assert!(keep == a || keep == c);
            assert!(!group.redundant_paths.contains(&keep.to_path_buf()));
        }

        // A third copy nobody ticked, and one that changed since.
        let e = put("C again.gb", b"three");
        std::fs::write(&b, b"two").unwrap();
        let files = [a, b, c, d, e];
        assert!(still_chosen(&compared(&files, temp.path()), &chosen).is_empty());
    }
}
