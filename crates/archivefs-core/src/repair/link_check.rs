//! What the last look at the library's links found, kept in a small file
//! beside the library database so Doctor can say it without looking again.
//!
//! Two things write it, both off the interface thread: the link check
//! ("Where missing entries went"), for every library folder, and a finished
//! library scan, for the folders it scanned completely (the scan meets every
//! broken link anyway). Nothing here changes a link, a game file or the
//! library database, and a file that is absent or cannot be read only means
//! "nothing known yet".
//!
//! [`findings`] never repeats an old number blindly: each saved moved link is
//! read again (its text only, never its target), so links repaired, removed
//! or re-pointed since are no longer counted, and links put back by an Undo
//! since are counted again.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::collection_intelligence::{
    LinkCause, LinkFinding, LinkGrade, ReconciliationReport, audit_broken_links,
};
use crate::scan_links::{BrokenLinkCause, LinkDiagnostic, LinkOutcome, LinkResolver};

/// The file's name, beside the library database.
pub const FILE_NAME: &str = "link-check.json";

/// What a broken link means for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokenLinkKind {
    /// Its file was moved and found for certain: the link can be repaired.
    Moved,
    /// A real file with the link's name is already in the link's own folder
    /// tree, so nothing is missing and the link is not needed.
    AlreadyHere(PathBuf),
    /// The storage it leads to is not there now (a drive or remote folder
    /// that is not connected). Not broken as far as anyone can tell.
    Unavailable(PathBuf),
    /// The storage is there and the file is not.
    NotFound,
}

/// What `finding` means, or `None` for a link that works.
pub fn kind_of(finding: &LinkFinding) -> Option<BrokenLinkKind> {
    if finding.grade == LinkGrade::Resolves {
        return None;
    }
    if finding.grade == LinkGrade::TargetIdentified && finding.found.is_some() {
        return Some(BrokenLinkKind::Moved);
    }
    if let Some(here) = already_in_folder(finding) {
        return Some(BrokenLinkKind::AlreadyHere(here.to_path_buf()));
    }
    if let Some(location) = unavailable_location(finding) {
        return Some(BrokenLinkKind::Unavailable(location));
    }
    Some(BrokenLinkKind::NotFound)
}

/// The real file in the link's own folder tree, when there is one at the
/// same place (its folder and its name) as the link's target had. A file
/// that shares only the name is not enough.
fn already_in_folder(finding: &LinkFinding) -> Option<&Path> {
    let found = finding.found.as_deref()?;
    let tail = |path: &Path| {
        let mut parts = path.components().rev();
        match (parts.next()?, parts.next()?) {
            (Component::Normal(name), Component::Normal(folder)) => {
                Some((name.to_os_string(), folder.to_os_string()))
            }
            _ => None,
        }
    };
    let same_place = tail(found).is_some() && tail(found) == tail(&finding.resolved_target);
    (same_place && found.starts_with(finding.link.parent()?)).then_some(found)
}

/// The location a link with unavailable storage leads to: the empty folder,
/// or the first missing one.
fn unavailable_location(finding: &LinkFinding) -> Option<PathBuf> {
    let cause = finding.cause.filter(|cause| cause.storage_unavailable())?;
    let there = finding.deepest_existing_ancestor.as_deref()?;
    if cause == LinkCause::StorageEmpty {
        return Some(there.to_path_buf());
    }
    let missing = finding.resolved_target.strip_prefix(there).ok()?;
    Some(there.join(missing.components().next()?))
}

/// One moved link as the look saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MovedLink {
    link: PathBuf,
    /// The link's text then: a link that says something else now was
    /// repaired or changed since.
    says: PathBuf,
}

/// What was found in one library folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FolderLinks {
    folder: PathBuf,
    checked_at_unix: u64,
    #[serde(default)]
    moved: Vec<MovedLink>,
    #[serde(default)]
    already_here: u64,
    /// Links by the location that is not there now.
    #[serde(default)]
    unavailable: BTreeMap<String, u64>,
    #[serde(default)]
    not_found: u64,
}

impl FolderLinks {
    fn new(folder: &Path, checked_at_unix: u64) -> Self {
        Self {
            folder: folder.to_path_buf(),
            checked_at_unix,
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.moved.is_empty()
            && self.already_here == 0
            && self.unavailable.is_empty()
            && self.not_found == 0
    }

    fn add_unavailable(&mut self, location: &Path) {
        *self
            .unavailable
            .entry(location.to_string_lossy().into_owned())
            .or_default() += 1;
    }

    fn add(&mut self, finding: &LinkFinding) {
        match kind_of(finding) {
            None => {}
            // A path that is not valid text cannot be kept (or repaired).
            Some(BrokenLinkKind::Moved)
                if finding.link.to_str().is_some() && finding.stored_target.to_str().is_some() =>
            {
                self.moved.push(MovedLink {
                    link: finding.link.clone(),
                    says: finding.stored_target.clone(),
                })
            }
            Some(BrokenLinkKind::Moved | BrokenLinkKind::NotFound) => self.not_found += 1,
            Some(BrokenLinkKind::AlreadyHere(_)) => self.already_here += 1,
            Some(BrokenLinkKind::Unavailable(location)) => self.add_unavailable(&location),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    folders: Vec<FolderLinks>,
}

/// Keeps the moved links of an earlier look that say something else now: they
/// were repaired, so the new look saw working links, and an Undo makes them
/// moved links again. Only links an earlier look graded so are kept; one that
/// was repaired from a file of the same name alone never counts as moved.
fn keep_repaired(before: &Saved, now: &mut FolderLinks) {
    let known: HashSet<PathBuf> = now.moved.iter().map(|moved| moved.link.clone()).collect();
    now.moved.extend(
        before
            .folders
            .iter()
            .flat_map(|folder| &folder.moved)
            .filter(|moved| moved.link.starts_with(&now.folder) && !known.contains(&moved.link))
            .filter(|moved| std::fs::read_link(&moved.link).is_ok_and(|says| says != moved.says))
            .cloned(),
    );
}

/// The file beside the library database.
pub fn store_path(database_path: &Path) -> PathBuf {
    database_path.with_file_name(FILE_NAME)
}

fn load(store: &Path) -> Saved {
    std::fs::read(store)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

fn save(store: &Path, saved: &Saved) -> Result<(), String> {
    let text = serde_json::to_string(saved).map_err(|error| error.to_string())?;
    crate::atomic_write_text(store, &text).map_err(|error| error.to_string())
}

/// Keeps what a finished link check found, replacing what was known before.
pub fn save_report(store: &Path, report: &ReconciliationReport) -> Result<(), String> {
    let mut folders: Vec<FolderLinks> = report
        .library_folders
        .iter()
        .map(|folder| FolderLinks::new(folder, report.generated_at_unix))
        .collect();
    for finding in &report.link_findings {
        if let Some(folder) = folders
            .iter_mut()
            .filter(|folder| finding.link.starts_with(&folder.folder))
            .max_by_key(|folder| folder.folder.components().count())
        {
            folder.add(finding);
        }
    }
    let before = load(store);
    for folder in &mut folders {
        keep_repaired(&before, folder);
    }
    folders.retain(|folder| !folder.is_empty());
    let saved = Saved { folders };
    if saved.folders.is_empty() && !store.exists() {
        return Ok(());
    }
    save(store, &saved)
}

/// Keeps what a library scan met, for each folder it scanned completely;
/// other folders keep what was known. Links into remote storage are never
/// probed here.
pub(crate) fn save_scan(
    store: &Path,
    scanned: &[(PathBuf, Vec<LinkDiagnostic>)],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let before = load(store);
    let mut saved = before.clone();
    let now = crate::dat::sources::now_unix();
    for (root, links) in scanned {
        let mut folder = FolderLinks::new(root, now);
        let mut missing = Vec::new();
        for link in links {
            let LinkOutcome::Broken { cause } = &link.outcome else {
                continue;
            };
            match cause {
                BrokenLinkCause::TargetMissing => missing.push(link.link.clone()),
                BrokenLinkCause::StorageUnavailable { mount: Some(mount) } => {
                    folder.add_unavailable(mount)
                }
                // A link into connected remote storage that the scan did not
                // ask: it may well work, so nothing is said about it.
                BrokenLinkCause::NotChecked { .. } => {}
                _ => folder.not_found += 1,
            }
        }
        for finding in audit_broken_links(&missing, cancel) {
            folder.add(&finding);
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(()); // a part answer would replace a whole one
        }
        keep_repaired(&before, &mut folder);
        saved.folders.retain(|known| {
            // The scan saw this folder and everything below it.
            !known.folder.starts_with(root)
        });
        if !folder.is_empty() {
            saved.folders.push(folder);
        }
    }
    if saved == before {
        return Ok(());
    }
    save(store, &saved)
}

/// What Doctor says about the library's links.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkFindings {
    /// Links whose file was moved and found, still as they were at the look.
    pub moved: u64,
    /// The same, by the folder the links are in, most first.
    pub moved_by_folder: Vec<(PathBuf, u64)>,
    /// Links into storage that was not there at the look and is not there
    /// now, by location.
    pub unavailable: Vec<(String, u64)>,
    /// When the oldest of these looks was.
    pub checked_at_unix: Option<u64>,
}

/// Whether `location` is still missing or empty. Remote storage mounted there
/// now counts as back, and is not touched.
fn still_away(location: &Path, mounts: &LinkResolver) -> bool {
    !mounts.is_remote(location)
        && std::fs::read_dir(location).map_or(true, |mut inside| inside.next().is_none())
}

/// Reads what is known for the library folders in `configured`. Reads link
/// text only; call it off the interface thread.
pub fn findings(store: &Path, configured: &[PathBuf]) -> LinkFindings {
    let mut saved = load(store);
    saved.folders.retain(|known| {
        configured
            .iter()
            .any(|folder| known.folder.starts_with(folder))
    });
    let moved: HashSet<PathBuf> = saved
        .folders
        .iter()
        .flat_map(|folder| &folder.moved)
        .filter(|moved| std::fs::read_link(&moved.link).is_ok_and(|now| now == moved.says))
        .map(|moved| moved.link.clone())
        .collect();
    let mut by_folder: BTreeMap<PathBuf, u64> = BTreeMap::new();
    for link in &moved {
        if let Some(folder) = link.parent() {
            *by_folder.entry(folder.to_path_buf()).or_default() += 1;
        }
    }
    let mut unavailable: BTreeMap<String, u64> = BTreeMap::new();
    for (location, links) in saved.folders.iter().flat_map(|folder| &folder.unavailable) {
        *unavailable.entry(location.clone()).or_default() += links;
    }
    let mut moved_by_folder: Vec<_> = by_folder.into_iter().collect();
    moved_by_folder.sort_by_key(|row| std::cmp::Reverse(row.1));
    let mounts = LinkResolver::live(None);
    let mut unavailable: Vec<_> = unavailable
        .into_iter()
        .filter(|(location, _)| still_away(Path::new(location), &mounts))
        .collect();
    unavailable.sort_by_key(|row| std::cmp::Reverse(row.1));
    LinkFindings {
        moved: moved.len() as u64,
        moved_by_folder,
        unavailable,
        checked_at_unix: saved
            .folders
            .iter()
            .map(|folder| folder.checked_at_unix)
            .min(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection_intelligence::{ReconcileRequest, reconcile};
    use crate::repair::link_repair::{
        LinkChange, latest_link_repair, plan_link_changes_in, repair_links, undo_link_repair,
    };
    use crate::{Config, Database, scan_and_persist};
    use std::os::unix::fs::symlink;

    struct Library {
        _dir: tempfile::TempDir,
        games: PathBuf,
        moved: PathBuf,
        database: PathBuf,
        records: PathBuf,
    }

    const AWAY: &str = "/emuwiz-test-storage-that-is-not-connected";

    /// Three links whose files moved, one into storage that is not there, one
    /// whose real file is already in its folder, one whose file is gone.
    fn library() -> Library {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        let old = root.join("downloads/incoming/staging/Collection");
        let moved = root.join("downloads/Collection");
        let data = root.join("data");
        for folder in [
            &old,
            &data,
            &games.join("atari-st"),
            &games.join("sharp-x68000/Disks"),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for name in ["A.st", "B.st", "C.st"] {
            std::fs::write(old.join(name), format!("disk {name}")).unwrap();
        }
        // The files must be older than their links, to the second.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        for name in ["A.st", "B.st", "C.st"] {
            symlink(old.join(name), games.join("atari-st").join(name)).unwrap();
        }
        std::fs::rename(&old, &moved).unwrap();
        symlink(
            Path::new(AWAY).join("more/E.st"),
            games.join("atari-st/E.st"),
        )
        .unwrap();
        symlink(moved.join("Gone.st"), games.join("atari-st/Gone.st")).unwrap();
        symlink(
            Path::new(AWAY).join("X68000/Disks/D.dim"),
            games.join("sharp-x68000/D.dim"),
        )
        .unwrap();
        std::fs::write(games.join("sharp-x68000/Disks/D.dim"), "disk D").unwrap();
        Library {
            games,
            moved,
            database: data.join("library.sqlite3"),
            records: data.join("link-repair"),
            _dir: dir,
        }
    }

    impl Library {
        fn scan(&self) {
            let config = Config {
                configured_source_roots: None,
                source_folders: vec![self.games.clone()],
                mount_root: self.games.with_file_name("mounts"),
                ratarmount_bin: String::new(),
                master_rom_root: None,
            };
            let mut database = Database::open_or_create(&self.database).unwrap();
            scan_and_persist(&mut database, &config, "test").unwrap();
        }

        fn findings(&self) -> LinkFindings {
            findings(
                &store_path(&self.database),
                std::slice::from_ref(&self.games),
            )
        }

        fn repair_all(&self) {
            let changes: Vec<LinkChange> = ["A.st", "B.st", "C.st"]
                .iter()
                .map(|name| LinkChange {
                    link: self.games.join("atari-st").join(name),
                    new_target: Some(self.moved.join(name)),
                    ..Default::default()
                })
                .collect();
            std::fs::create_dir_all(&self.records).unwrap();
            let plan = plan_link_changes_in(std::slice::from_ref(&self.games), &changes);
            let done = repair_links(
                &plan,
                &self.records,
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap();
            assert_eq!(done.repaired.len(), 3);
        }
    }

    fn assert_the_three_moved(found: &LinkFindings, library: &Library) {
        assert_eq!(found.moved, 3, "{found:?}");
        assert_eq!(found.moved_by_folder, [(library.games.join("atari-st"), 3)]);
        assert_eq!(
            found.unavailable,
            [(AWAY.to_string(), 1)],
            "named as not connected, never counted as moved"
        );
        assert!(found.checked_at_unix.is_some());
    }

    #[test]
    fn a_library_scan_and_the_link_check_tell_doctor_the_same() {
        let library = library();
        assert_eq!(library.findings(), LinkFindings::default());
        library.scan();
        assert_the_three_moved(&library.findings(), &library);

        let report = reconcile(
            &ReconcileRequest::new(&library.database),
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        let store = store_path(&library.database);
        std::fs::remove_file(&store).unwrap();
        save_report(&store, &report).unwrap();
        assert_the_three_moved(&library.findings(), &library);

        // The link beside its own real file is told apart from a missing one.
        let kind = |name: &str| {
            kind_of(
                report
                    .link_findings
                    .iter()
                    .find(|finding| finding.link.ends_with(name))
                    .unwrap(),
            )
        };
        assert_eq!(
            kind("sharp-x68000/D.dim"),
            Some(BrokenLinkKind::AlreadyHere(
                library.games.join("sharp-x68000/Disks/D.dim")
            ))
        );
        assert_eq!(kind("A.st"), Some(BrokenLinkKind::Moved));
        assert_eq!(kind("E.st"), Some(BrokenLinkKind::Unavailable(AWAY.into())));
        assert_eq!(kind("Gone.st"), Some(BrokenLinkKind::NotFound));

        // A folder that is no longer a library folder is not spoken about.
        assert_eq!(
            findings(&store, &[PathBuf::from("/somewhere/else")]),
            LinkFindings::default()
        );
    }

    #[test]
    fn the_number_follows_a_repair_and_its_undo_without_a_new_look() {
        let library = library();
        library.scan();
        library.repair_all();
        assert_eq!(
            library.findings().moved,
            0,
            "repaired links are not counted"
        );

        let undo = || {
            let (receipt, _) = latest_link_repair(&library.records).unwrap();
            undo_link_repair(&receipt, &mut |_, _| {}).unwrap();
        };
        undo();
        assert_the_three_moved(&library.findings(), &library);

        // Repaired, scanned (the scan sees working links), then undone.
        library.repair_all();
        library.scan();
        assert_eq!(library.findings().moved, 0);
        undo();
        assert_eq!(
            library.findings().moved,
            3,
            "broken again, so counted again"
        );

        // A link repaired from a file that only shares its name was never a
        // moved one, and an Undo does not make it one.
        let gone = library.games.join("atari-st/Gone.st");
        let other = library.games.with_file_name("same-name.st");
        std::fs::write(&other, "another disk").unwrap();
        let plan = plan_link_changes_in(
            std::slice::from_ref(&library.games),
            &[LinkChange {
                expected_stored: None,
                expected_target: None,
                link: gone,
                new_target: Some(other),
            }],
        );
        repair_links(
            &plan,
            &library.records,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        library.scan();
        undo();
        assert_eq!(library.findings().moved, 3, "still only the moved ones");
    }

    #[test]
    fn storage_not_connected_is_named_until_it_is_back_and_unasked_storage_never_is() {
        let library = library();
        let store = store_path(&library.database);
        let away = library.games.with_file_name("other-disk");
        std::fs::create_dir(&away).unwrap();
        let links = [
            BrokenLinkCause::StorageUnavailable {
                mount: Some(away.clone()),
            },
            BrokenLinkCause::NotChecked {
                mount: "/a-remote-mount-that-was-not-asked".into(),
            },
        ]
        .map(|cause| LinkDiagnostic {
            link: library.games.join("atari-st/E.st"),
            stored_target: away.join("E.st"),
            outcome: LinkOutcome::Broken { cause },
        });
        save_scan(
            &store,
            &[(library.games.clone(), links.into())],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            library.findings().unavailable,
            [(away.to_string_lossy().into_owned(), 1)]
        );
        std::fs::write(away.join("E.st"), "disk E").unwrap();
        assert!(library.findings().unavailable.is_empty(), "connected again");
    }

    #[test]
    fn an_unreadable_file_means_nothing_is_known_and_a_stopped_look_replaces_nothing() {
        let library = library();
        let store = store_path(&library.database);
        std::fs::write(&store, "not json").unwrap();
        assert_eq!(library.findings(), LinkFindings::default());
        library.scan();
        let before = std::fs::read(&store).unwrap();
        save_scan(
            &store,
            &[(library.games.clone(), Vec::new())],
            &AtomicBool::new(true),
        )
        .unwrap();
        assert_eq!(std::fs::read(&store).unwrap(), before);
    }
}
