//! Blue Duplicates: review byte-identical files, choose the copy to keep, and
//! hand the choice to the existing quarantine preview. Nothing here moves or
//! deletes anything; the space figures never call quarantined bytes "free".
use super::{
    App, DUPLICATE_SCAN_TITLE, Route, Section,
    activity::Phase,
    backend::DuplicateRepairRecord,
    equivalent_duplicates::bytes,
    imagery::{EmptyArt, empty_state},
    job_card::count,
    library::{DuplicateGroup, DuplicateMember, DuplicateReport, Game, ReportOrigin},
    pages::{duplicate_readiness_label, primary},
};
use crate::ui::theme;
use archivefs_core::dat::rename_apply::model::{EntryState, TransactionOperation};
use archivefs_core::repair::front_end_lists::FrontEndLists;
use archivefs_core::repair::{
    CanonicalRecommendation, ExactDuplicateGroup, ExactDuplicateScanReport,
    GroupQuarantineReadiness, QUARANTINE_DIRECTORY_NAME, apply_user_choice, members_share_one_name,
    protect_group, recommend_named_keeper,
};
use eframe::egui::{self, RichText};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) const PAGE_SIZE: usize = 25;
const IGNORE_FILE: &str = "duplicate-review.json";
const IGNORE_VERSION: u32 = 1;
/// Systems whose file names are part of a set's identity.
pub(super) use archivefs_core::library_cleanup::duplicates::SET_NAMED_SYSTEMS;

// --- building the report (worker thread) -------------------------------------

/// The files published libraries use, or why that is not known.
pub(super) type Published = Result<BTreeSet<PathBuf>, String>;

/// Game files that a published playing library or a Library View points at,
/// from EmuWiz's own records. Protective only, so an unsealed record counts,
/// and a record that cannot be read or trusted is an error, never "unused".
pub(super) fn published_game_files() -> Published {
    let text = |error: archivefs_core::ArchiveFsError| error.to_string();
    published_game_files_in(
        &archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
            .map_err(text)?,
        &archivefs_core::dat::rename_apply::seal::recognised_legacy_dirs(),
        &archivefs_core::default_library_views_data_dir().map_err(text)?,
    )
}

fn published_game_files_in(journals: &Path, legacy: &[PathBuf], views: &Path) -> Published {
    use archivefs_core::dat::rename_apply::seal::{EvidenceStatus, history_evidence};
    for folder in std::iter::once(journals).chain(legacy.iter().map(PathBuf::as_path)) {
        let listed = std::fs::read_dir(folder)
            .and_then(|entries| entries.collect::<Result<Vec<_>, _>>().map(drop));
        match listed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{} could not be listed: {error}", folder.display()));
            }
            _ => {}
        }
    }
    let mut used =
        archivefs_core::library_view_link_targets_at(views).map_err(|error| error.to_string())?;
    for item in history_evidence(journals, legacy) {
        let problem = match &item.status {
            EvidenceStatus::Corrupt(detail)
            | EvidenceStatus::IntegrityMismatch(detail)
            | EvidenceStatus::Unavailable(detail) => Some(detail.clone()),
            _ => None,
        };
        let (Some(transaction), None) = (item.transaction, problem) else {
            return Err(format!(
                "the record {} cannot be trusted",
                item.file.display()
            ));
        };
        for entry in transaction.entries {
            let started = !matches!(
                entry.state,
                EntryState::Planned
                    | EntryState::PreflightPassed
                    | EntryState::Skipped
                    | EntryState::RolledBack
            );
            match entry.operation {
                TransactionOperation::CreateSymlink {
                    expected_target: file,
                    ..
                }
                | TransactionOperation::CreateHardlink {
                    expected_source: file,
                    ..
                } if started => {
                    used.insert(file);
                }
                _ => {}
            }
        }
    }
    Ok(used)
}

/// Whether the names state more than one Switch title ID: a base game, its
/// update and its DLC are never each other's spare copy.
fn different_switch_titles(known: &[&Game]) -> bool {
    use archivefs_core::dat::rom_organisation::switch_kind::title_id_of;
    known
        .iter()
        .filter_map(|game| title_id_of(&game.archive.absolute_path, Some(&game.platform)))
        .collect::<BTreeSet<u64>>()
        .len()
        > 1
}

/// Whether the file goes by the name the catalogue verified for it.
fn has_its_catalogue_name(game: &Game) -> bool {
    let stem = game.archive.absolute_path.file_stem();
    game.verified_content.as_ref().is_some_and(|content| {
        content
            .names
            .iter()
            .any(|name| stem == Some(std::ffi::OsStr::new(name)))
    })
}

/// What the library knows that bytes do not: groups that are never changed,
/// and which copy the evidence points to.
fn judge(mut group: ExactDuplicateGroup, known: &[&Game]) -> ExactDuplicateGroup {
    if known
        .iter()
        .any(|game| SET_NAMED_SYSTEMS.contains(&game.platform.as_str()))
    {
        protect_group(
            &mut group,
            archivefs_core::library_cleanup::duplicates::ARCADE_KEPT,
        );
    } else if group.members.iter().any(|member| is_bios(&member.path)) {
        protect_group(
            &mut group,
            "emulators look for a BIOS or firmware file by its own name and place, so every copy is kept",
        );
    } else if known.iter().any(|game| game.is_preservation_only()) {
        protect_group(&mut group, "preservation recordings are always kept");
    } else if different_switch_titles(known) {
        protect_group(
            &mut group,
            "their names carry different Switch title IDs, so one may be an update or DLC and all are kept",
        );
    }
    let same_system = known
        .windows(2)
        .all(|pair| pair[0].platform == pair[1].platform);
    let verified: BTreeSet<PathBuf> = known
        .iter()
        .filter(|game| game.dat_exact.is_some())
        .map(|game| game.archive.absolute_path.clone())
        .collect();
    let named: BTreeSet<PathBuf> = known
        .iter()
        .filter(|game| has_its_catalogue_name(game))
        .map(|game| game.archive.absolute_path.clone())
        .collect();
    recommend_named_keeper(&group, &verified, &named, same_system)
}

/// What the save check before a move covers, for the page and the question.
pub(super) const SAVES_CHECKED: &str = "Before copies move, EmuWiz looks for your saves in RetroArch's folders, beside the game, and by the game's name in the save folders it knows. RetroArch settings kept for one game file are not checked.";

#[cfg(test)]
thread_local! {
    /// What the save check finds in a test, which never reads this machine's.
    pub(super) static TEST_SAVE_PLACES: std::cell::RefCell<Arc<archivefs_core::repair::duplicate_saves::SavePlaces>> =
        std::cell::RefCell::default();
}

/// Where saves are looked for. Reading it takes seconds, so moving several
/// groups in a row uses one reading for a minute; the folders themselves are
/// listed anew for each. `Err` when a drive with saves does not answer.
pub(super) fn save_places(
    fresh: bool,
) -> Result<Arc<archivefs_core::repair::duplicate_saves::SavePlaces>, String> {
    use archivefs_core::bounded_paths::{Looked, PathGate, bounded_job, current_gate, with_gate};
    use archivefs_core::repair::duplicate_saves::SavePlaces;
    use std::time::{Duration, Instant};
    type Read = Option<(Instant, Arc<SavePlaces>)>;
    static LAST: std::sync::Mutex<Read> = std::sync::Mutex::new(None);
    #[cfg(test)]
    if cfg!(test) {
        return Ok(TEST_SAVE_PLACES.with(|places| places.borrow().clone()));
    }
    let last = || LAST.lock().unwrap_or_else(|e| e.into_inner());
    if !fresh
        && let Some((read, places)) = &*last()
        && read.elapsed() < Duration::from_secs(60)
    {
        return Ok(places.clone());
    }
    // Read without holding the lock: a silent drive keeps nobody else waiting.
    let gate = current_gate().unwrap_or_else(|| Arc::new(PathGate::new()));
    let started = Instant::now();
    match with_gate(&gate, || bounded_job("save folders", SavePlaces::discover)) {
        Looked::Answered(places) => {
            let places = Arc::new(places);
            *last() = Some((started, places.clone()));
            Ok(places)
        }
        _ => Err("a drive that holds saves does not answer".into()),
    }
}

fn paths_of(group: &ExactDuplicateGroup) -> Vec<PathBuf> {
    group.members.iter().map(|m| m.path.clone()).collect()
}

/// For the question before a group moves alone: whose saves nobody checked.
pub(super) fn saves_doubt(group: &ExactDuplicateGroup) -> Option<String> {
    let emulators = group
        .members
        .iter()
        .find_map(|member| member.saves_unchecked.as_ref())?;
    Some(format!(
        "Your saves in {emulators} could not be checked. The copies have different names, and a save may be kept under one of them. {SAVES_CHECKED}"
    ))
}

/// Why this group may not move now because of the player's saves: a game may
/// have been played, or an emulator added, since the check. Without an answer
/// for every copy nothing moves.
pub(super) fn saves_refusal(group: &ExactDuplicateGroup) -> Option<String> {
    use archivefs_core::repair::duplicate_saves::{saves_only_one_copy_finds, unchecked_for};
    let paths = paths_of(group);
    let places = match save_places(false) {
        Ok(places) => places,
        Err(why) => return Some(format!("EmuWiz could not check its saves: {why}")),
    };
    // A doubt the group already showed was there to read when it was approved.
    let unchecked = unchecked_for(&paths, &places);
    if let Some(emulators) = &unchecked
        && group.members.iter().any(|m| m.saves_unchecked != unchecked)
    {
        return Some(format!(
            "EmuWiz could not check its saves: {emulators}. Check for duplicates again"
        ));
    }
    let saves = match saves_only_one_copy_finds(std::slice::from_ref(&paths), &places).pop() {
        Some(Ok(saves)) if saves.len() == paths.len() => saves,
        Some(Err(why)) => return Some(why),
        _ => return Some("EmuWiz could not check its saves".into()),
    };
    paths
        .iter()
        .zip(saves)
        .find(|(path, saves)| *saves > 0 && group.redundant_paths.contains(path))
        .map(|(path, _)| {
            format!(
                "your saves are found by the name and place of '{}', so it is not moved",
                path.display()
            )
        })
}

/// The front ends' lists that name some of `games`.
pub(super) fn front_end_lists(games: &BTreeSet<PathBuf>) -> FrontEndLists {
    // A test never reads the front ends of the machine it runs on.
    let home = (!cfg!(test))
        .then(archivefs_core::dat::rom_organisation::playlist_follow::home_folder)
        .flatten();
    FrontEndLists::read(home.as_deref(), games)
}

/// A system's own start-up file, as the catalogues mark it in its name, or
/// anything kept in a folder for them.
fn is_bios(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.to_ascii_lowercase().contains("[bios]")
        || path.parent().is_some_and(|folder| {
            folder.components().any(|part| {
                part.as_os_str().eq_ignore_ascii_case("bios")
                    || part.as_os_str().eq_ignore_ascii_case("firmware")
            })
        })
}

/// For the question before a move: the lists that still name files that go.
pub(super) fn lists_left_behind(groups: &[ExactDuplicateGroup]) -> Vec<String> {
    const SHOWN: usize = 3;
    let mut lists: BTreeMap<&Path, usize> = BTreeMap::new();
    for group in groups {
        for member in &group.members {
            if group.redundant_paths.contains(&member.path) {
                for list in &member.named_in {
                    *lists.entry(list).or_default() += 1;
                }
            }
        }
    }
    if lists.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = lists
        .iter()
        .take(SHOWN)
        .map(|(list, files)| {
            format!(
                "{} of these files are still named in the game list {}.",
                count(*files as u64),
                list.display()
            )
        })
        .collect();
    if lists.len() > SHOWN {
        lines.push(format!(
            "{} other game lists name some of them too.",
            count((lists.len() - SHOWN) as u64)
        ));
    }
    lines.push(LISTS_LEFT_ALONE.into());
    lines
}

const LISTS_LEFT_ALONE: &str = "Another program wrote that list, and EmuWiz does not change it. The moved copies will show as missing there until that program refreshes its list, or until you put the files back.";

/// Why this group may not move now because of a front end's list.
pub(super) fn list_refusal(group: &ExactDuplicateGroup, lists: &FrontEndLists) -> Option<String> {
    let needed = match lists.needed(&paths_of(group)) {
        Ok(needed) => needed,
        Err(why) => return Some(why),
    };
    group.redundant_paths.iter().find_map(|path| {
        let why = needed.get(path)?;
        Some(format!(
            "'{}' is in the game list {}, which {}, so it is not moved",
            path.display(),
            why.list.display(),
            if why.own_data {
                "holds something of yours for it"
            } else {
                "does not name the other copy"
            }
        ))
    })
}

/// Joins the core scan with what the library knows, protects groups whose
/// bytes cannot tell the whole story, and asks core for a keeper suggestion.
pub(super) fn build_report(
    report: ExactDuplicateScanReport,
    games: &[Game],
    published: &Published,
) -> DuplicateReport {
    let by_path: HashMap<&Path, &Game> = games
        .iter()
        .map(|game| (game.archive.absolute_path.as_path(), game))
        .collect();
    let mut groups = Vec::new();
    let mut exact_groups = Vec::new();
    let places = save_places(true);
    let saves = match &places {
        Ok(places) => archivefs_core::repair::duplicate_saves::saves_only_one_copy_finds(
            &report.groups.iter().map(paths_of).collect::<Vec<_>>(),
            places,
        ),
        Err(why) => vec![Err(why.clone()); report.groups.len()],
    };
    let lists = front_end_lists(&report.groups.iter().flat_map(paths_of).collect());
    for (mut group, saves) in report.groups.into_iter().zip(saves) {
        for member in &mut group.members {
            member.named_in = lists.naming(&member.path);
        }
        match lists.needed(&paths_of(&group)) {
            Ok(mut needed) => {
                for member in &mut group.members {
                    member.listed_in = needed.remove(&member.path);
                }
            }
            Err(why) => protect_group(&mut group, &why),
        }
        let known: Vec<&Game> = group
            .members
            .iter()
            .filter_map(|member| by_path.get(member.path.as_path()).copied())
            .collect();
        if known.len() < 2 {
            continue;
        }
        match published {
            Ok(published) => {
                for member in &mut group.members {
                    member.elected_in_library = published.contains(&member.path);
                }
            }
            Err(why) => protect_group(
                &mut group,
                &format!("EmuWiz cannot tell which files your published libraries use: {why}"),
            ),
        }
        match saves {
            Ok(saves) => {
                let unchecked = places.as_ref().ok().and_then(|places| {
                    archivefs_core::repair::duplicate_saves::unchecked_for(
                        &paths_of(&group),
                        places,
                    )
                });
                for (member, own) in group.members.iter_mut().zip(saves) {
                    member.own_saves = own;
                    member.saves_unchecked = unchecked.clone();
                }
            }
            Err(why) => protect_group(
                &mut group,
                &format!("EmuWiz cannot tell which copy your saves belong to: {why}"),
            ),
        }
        let group = judge(group, &known);
        groups.push(DuplicateGroup {
            exact_index: exact_groups.len(),
            kind: "Exact duplicates".into(),
            sha256: group.sha256.clone(),
            size_bytes: group.size_bytes,
            members: known
                .iter()
                .map(|game| DuplicateMember {
                    path: game.archive.absolute_path.clone(),
                    title: game.title.clone(),
                    platform: game.platform.clone(),
                    size_bytes: group.size_bytes,
                    evidence: game
                        .dat_exact_label()
                        .unwrap_or_else(|| "Not verified in a catalogue".into()),
                })
                .collect(),
        });
        exact_groups.push(group);
    }
    DuplicateReport {
        groups,
        files_examined: report.files_examined,
        exact_groups,
        storage: report.storage,
        from_previous_check: false,
        matched: Arc::new(report.matched),
        origin: ReportOrigin::WholeLibrary,
    }
}

/// Why the library, as it is now, does not let this group be moved. Every copy
/// must still be listed, and a suggestion must still be the one it would make.
pub(super) fn library_refusal(
    group: &ExactDuplicateGroup,
    library: &super::library::Library,
) -> Option<String> {
    library_refusal_by(group, |path| {
        library
            .games
            .iter()
            .find(|game| game.archive.absolute_path == path)
    })
}

/// [`library_refusal`] with the library's games found by `find`.
pub(super) fn library_refusal_by<'a>(
    group: &ExactDuplicateGroup,
    find: impl Fn(&Path) -> Option<&'a Game>,
) -> Option<String> {
    let known: Vec<&Game> = group
        .members
        .iter()
        .filter_map(|member| find(&member.path))
        .collect();
    if known.len() != group.members.len() {
        return Some("the library no longer lists every copy".into());
    }
    let mut undecided = group.clone();
    if !matches!(undecided.readiness, GroupQuarantineReadiness::Blocked(_)) {
        undecided.recommendation = CanonicalRecommendation::RequiresUserChoice;
        undecided.readiness = GroupQuarantineReadiness::NeedsReview(String::new());
        undecided.redundant_paths.clear();
    }
    let now = judge(undecided, &known);
    if let GroupQuarantineReadiness::Blocked(why) = &now.readiness {
        // A choice the person made may stand where no suggestion is possible.
        let refused_outright = matches!(
            now.multi_file,
            archivefs_core::repair::MultiFileProtection::Blocked(_)
        );
        if refused_outright
            || !matches!(group.recommendation, CanonicalRecommendation::UserChosen(_))
        {
            return Some(why.clone());
        }
    }
    if matches!(
        group.recommendation,
        CanonicalRecommendation::Evidence { .. }
    ) && now.recommendation.retained_path() != group.recommendation.retained_path()
    {
        return Some("what the library knows about these copies has changed".into());
    }
    None
}

// --- ignored groups ----------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct IgnoredGroup {
    sha256: String,
    size_bytes: u64,
    /// The copies the person looked at. A copy that appears later brings the
    /// group back.
    paths: BTreeSet<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct IgnoreFile {
    version: u32,
    ignored: Vec<IgnoredGroup>,
}

#[derive(Debug, Default)]
struct Ignores {
    groups: BTreeMap<String, IgnoredGroup>,
    /// Why saved choices could not be read. While set nothing is written, so a
    /// file this build does not understand is never replaced.
    unreadable: Option<String>,
}

impl Ignores {
    fn load(path: &Path) -> Self {
        let text = match std::fs::read(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                return Self {
                    unreadable: Some(error.to_string()),
                    ..Self::default()
                };
            }
        };
        match serde_json::from_slice::<IgnoreFile>(&text) {
            Ok(file) if file.version == IGNORE_VERSION => Self {
                groups: file
                    .ignored
                    .into_iter()
                    .map(|group| (group.sha256.clone(), group))
                    .collect(),
                unreadable: None,
            },
            Ok(file) => Self {
                unreadable: Some(format!(
                    "it was written by another version ({})",
                    file.version
                )),
                ..Self::default()
            },
            Err(error) => Self {
                unreadable: Some(error.to_string()),
                ..Self::default()
            },
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(why) = &self.unreadable {
            return Err(format!(
                "The saved list could not be read ({why}), so it was not replaced."
            ));
        }
        let file = IgnoreFile {
            version: IGNORE_VERSION,
            ignored: self.groups.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
        super::backend::replace_settings_file(path, &bytes)
    }

    fn covers(&self, group: &ExactDuplicateGroup) -> bool {
        self.groups.get(&group.sha256).is_some_and(|ignored| {
            ignored.size_bytes == group.size_bytes
                && group
                    .members
                    .iter()
                    .all(|member| ignored.paths.contains(&member.path))
        })
    }
}

// --- page state --------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Sort {
    #[default]
    Space,
    Copies,
    Name,
    System,
}

impl Sort {
    const ALL: [Sort; 4] = [Sort::Space, Sort::Copies, Sort::Name, Sort::System];
    fn label(self) -> &'static str {
        match self {
            Self::Space => "Most space first",
            Self::Copies => "Most copies first",
            Self::Name => "Name",
            Self::System => "System",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Show {
    #[default]
    All,
    Ready,
    NeedsChoice,
    Protected,
    Ignored,
}

impl Show {
    const ALL: [Show; 5] = [
        Show::All,
        Show::Ready,
        Show::NeedsChoice,
        Show::Protected,
        Show::Ignored,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::All => "All groups",
            Self::Ready => "Ready to preview",
            Self::NeedsChoice => "Choose a copy",
            Self::Protected => "Protected",
            Self::Ignored => "Ignored",
        }
    }
    fn of(readiness: &GroupQuarantineReadiness) -> Self {
        match readiness {
            GroupQuarantineReadiness::Safe => Self::Ready,
            GroupQuarantineReadiness::NeedsReview(_) => Self::NeedsChoice,
            GroupQuarantineReadiness::Blocked(_) => Self::Protected,
        }
    }
}

/// The four kinds of space, kept apart on purpose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Space {
    /// Stored more than once, whatever copy is kept.
    pub redundant: u64,
    /// Disk blocks the ready groups' extra copies occupy.
    pub recoverable: u64,
    /// Moved to quarantine and not put back: still on the disk.
    pub quarantined: u64,
    pub quarantined_files: usize,
    /// Given back by files the player had removed for good.
    pub recovered: u64,
}

/// What is on screen, rebuilt only when something it depends on changes.
#[derive(Debug, Default)]
pub(super) struct View {
    /// Identity of the report it was built from.
    report: (usize, usize),
    /// Indices into the report's `groups`, filtered and sorted.
    shown: Vec<usize>,
    counts: [usize; 5],
    /// While searching: how many matches fall under each tab.
    matched_tabs: [usize; 5],
    space: Space,
    systems: Vec<String>,
}

#[derive(Debug, Default)]
pub(super) struct State {
    keepers: HashMap<String, PathBuf>,
    ignores: Option<Ignores>,
    notice: Option<String>,
    sort: Sort,
    show: Show,
    system: Option<String>,
    query: String,
    page: usize,
    pub(super) view: Option<View>,
    reveal_preview: bool,
    /// The kind of copies whose files are listed at the top.
    pub(super) kind: Option<archivefs_core::library_cleanup::duplicates::CopyKind>,
    /// Several groups at once.
    pub(super) bulk: super::duplicates_bulk::State,
    pub(super) quarantine: super::quarantine_page::State,
    /// What saved checksums tell was asked for since the page was opened.
    pub(super) asked_known: bool,
    /// The ticked groups being compared now: each copy, and the one to keep.
    pub(super) comparing: HashMap<PathBuf, PathBuf>,
    /// Tests: where ignored groups are saved instead of the settings folder.
    pub(super) ignore_path: Option<PathBuf>,
}

enum Action {
    Keep(String, PathBuf),
    Reset(String),
    Ignore(usize),
    Restore(String),
    Preview(usize),
    CheckAgain,
    Tick(String, bool),
    TickShown,
    ClearTicks,
    PreviewTicked,
}

impl State {
    /// A ready group of single files that is not ignored: the only kind that
    /// can go with others. A disc set keeps its own review, and so do copies
    /// whose saves could not all be checked.
    fn tickable(&self, group: &ExactDuplicateGroup) -> bool {
        group.multi_file == archivefs_core::repair::MultiFileProtection::NotMultiFile
            && !self.is_ignored(group)
            && self.effective(group).readiness == GroupQuarantineReadiness::Safe
            && group.members.iter().all(|m| m.saves_unchecked.is_none())
    }

    /// Every ready group in the list as it is filtered now, on all its pages.
    fn tickable_shown(&self, report: &DuplicateReport) -> Vec<String> {
        let shown = self.view.iter().flat_map(|view| &view.shown);
        shown
            .filter_map(|index| {
                report
                    .exact_groups
                    .get(report.groups.get(*index)?.exact_index)
            })
            .filter(|group| self.tickable(group))
            .map(|group| group.sha256.clone())
            .collect()
    }

    /// The ticked groups that may still go, with the copy to keep as chosen.
    fn ticked_groups(&self, report: &DuplicateReport) -> Vec<ExactDuplicateGroup> {
        report
            .exact_groups
            .iter()
            .filter(|group| self.bulk.has(&group.sha256) && self.tickable(group))
            .map(|group| self.effective(group))
            .collect()
    }

    /// `group` with the person's own choice of copy applied, when there is one
    /// and it still fits.
    pub(super) fn effective(&self, group: &ExactDuplicateGroup) -> ExactDuplicateGroup {
        self.keepers
            .get(&group.sha256)
            .and_then(|chosen| apply_user_choice(group, chosen).ok())
            .unwrap_or_else(|| group.clone())
    }

    fn ignore_path(&self) -> Result<PathBuf, String> {
        match &self.ignore_path {
            Some(path) => Ok(path.clone()),
            None => archivefs_core::app_dirs::config_path(IGNORE_FILE)
                .map_err(|error| error.to_string()),
        }
    }

    fn load_ignores(&mut self) {
        if self.ignores.is_none() {
            let loaded = match self.ignore_path() {
                Ok(path) => Ignores::load(&path),
                Err(error) => Ignores {
                    unreadable: Some(error),
                    ..Ignores::default()
                },
            };
            if let Some(why) = &loaded.unreadable {
                self.notice = Some(format!(
                    "Your saved list of ignored groups could not be read, so every group is shown. {why}"
                ));
            }
            self.ignores = Some(loaded);
        }
    }

    fn change_ignores(&mut self, change: impl FnOnce(&mut BTreeMap<String, IgnoredGroup>)) {
        self.load_ignores();
        let path = self.ignore_path();
        let Some(ignores) = self.ignores.as_mut() else {
            return;
        };
        let before = ignores.groups.clone();
        change(&mut ignores.groups);
        let saved = path.and_then(|path| ignores.save(&path));
        self.notice = saved.err().map(|error| {
            // What is on screen must match what was saved.
            ignores.groups = before;
            format!("The choice could not be saved. {error}")
        });
        self.view = None;
    }

    fn ignore(&mut self, group: &ExactDuplicateGroup) {
        let entry = IgnoredGroup {
            sha256: group.sha256.clone(),
            size_bytes: group.size_bytes,
            paths: group.members.iter().map(|m| m.path.clone()).collect(),
        };
        self.change_ignores(|groups| {
            groups.insert(entry.sha256.clone(), entry);
        });
    }

    fn is_ignored(&self, group: &ExactDuplicateGroup) -> bool {
        self.ignores
            .as_ref()
            .is_some_and(|ignores| ignores.covers(group))
    }

    fn refresh(&mut self, report: &DuplicateReport) {
        let identity = (report.groups.as_ptr() as usize, report.groups.len());
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.report == identity)
        {
            return;
        }
        let mut view = View {
            report: identity,
            ..View::default()
        };
        let terms: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let mut matched_tabs = [0usize; 5];
        let mut systems = BTreeSet::new();
        let mut rows = Vec::new();
        for (index, group) in report.groups.iter().enumerate() {
            let Some(exact) = report.exact_groups.get(group.exact_index) else {
                continue;
            };
            let effective = self.effective(exact);
            let ignored = self.is_ignored(exact);
            let show = if ignored {
                Show::Ignored
            } else {
                Show::of(&effective.readiness)
            };
            view.counts[show as usize] += 1;
            if !ignored {
                view.counts[Show::All as usize] += 1;
                view.space.redundant += exact.redundant_bytes();
                if show == Show::Ready {
                    view.space.recoverable += effective.recoverable_bytes;
                }
            }
            systems.extend(group.members.iter().map(|m| m.platform.clone()));
            // A search looks through every group, whatever tab is open and
            // including ignored ones: one box that finds a game anywhere.
            let wanted = !terms.is_empty()
                || match self.show {
                    Show::All => !ignored,
                    other => other == show,
                };
            if wanted
                && self
                    .system
                    .as_ref()
                    .is_none_or(|system| group.members.iter().any(|m| &m.platform == system))
                && matches_search(&terms, group)
            {
                matched_tabs[show as usize] += 1;
                rows.push((index, exact.redundant_bytes(), group));
            }
        }
        let name = |group: &DuplicateGroup| {
            group
                .members
                .first()
                .map(|m| (m.title.to_lowercase(), m.platform.clone()))
                .unwrap_or_default()
        };
        rows.sort_by(|(_, left_space, left), (_, right_space, right)| {
            let by_name = || {
                name(left)
                    .cmp(&name(right))
                    .then_with(|| left.sha256.cmp(&right.sha256))
            };
            match self.sort {
                Sort::Space => right_space.cmp(left_space).then_with(by_name),
                Sort::Copies => right
                    .members
                    .len()
                    .cmp(&left.members.len())
                    .then_with(by_name),
                Sort::Name => by_name(),
                Sort::System => name(left).1.cmp(&name(right).1).then_with(by_name),
            }
        });
        view.shown = rows.into_iter().map(|(index, ..)| index).collect();
        view.matched_tabs = matched_tabs;
        view.systems = systems.into_iter().collect();
        self.page = self
            .page
            .min(view.shown.len().div_ceil(PAGE_SIZE).saturating_sub(1));
        self.view = Some(view);
    }
}

/// Every word of the search must appear in some copy's title, folder, file
/// name or system, or start the group's content hash.
fn matches_search(terms: &[String], group: &DuplicateGroup) -> bool {
    terms.iter().all(|term| {
        group.sha256.to_lowercase().starts_with(term)
            || group.members.iter().any(|m| {
                m.title.to_lowercase().contains(term)
                    || m.platform.to_lowercase().contains(term)
                    || m.path.to_string_lossy().to_lowercase().contains(term)
            })
    })
}

/// Bytes and files EmuWiz's own receipts say are in quarantine now.
pub(super) fn quarantined(history: &[DuplicateRepairRecord]) -> (u64, usize) {
    history
        .iter()
        .flat_map(|record| &record.transaction.entries)
        .filter(|entry| {
            super::duplicate_undo::needs_restore(entry)
                && entry
                    .destination_path
                    .components()
                    .any(|part| part.as_os_str() == QUARANTINE_DIRECTORY_NAME)
        })
        .fold((0, 0), |(bytes, files), entry| {
            (bytes + entry.identity.size_bytes, files + 1)
        })
}

// --- page --------------------------------------------------------------------

impl App {
    fn copies_section(&mut self, ui: &mut egui::Ui) {
        crate::ui::page_kit::section_title(ui, "What EmuWiz knows about copies");
        super::cleanup_duplicates_ui::figures(ui, self.duplicate_review.kind);
        ui.add_space(theme::SPACE_SM);
    }

    pub(super) fn duplicates_page(&mut self, ui: &mut egui::Ui) {
        // The page header already names the page; the notes sit under Advanced.
        if self.quarantine_view(ui) {
            return;
        }
        // Before anything was compared, comparing comes first.
        let first = self.duplicate_report.is_some() || self.duplicate_review.kind.is_some();
        if first {
            self.copies_section(ui);
        }
        // Another search comes after what was found already.
        let found = self
            .duplicate_report
            .as_ref()
            .is_some_and(|report| !report.groups.is_empty());
        if !found {
            self.equivalent_duplicates_section(ui);
        }
        crate::ui::page_kit::advanced_section(ui, "duplicates-explained", |ui| {
            ui.label("Only byte-identical files are called exact duplicates. Different regions, revisions and titles remain separate unless their contents are proven identical.");
            ui.label(SAVES_CHECKED);
        });
        self.duplicate_repair_status(ui);
        self.duplicates_bulk_parts(ui);
        self.look_up_known_copies();
        let Some(report) = self.duplicate_report.take() else {
            self.duplicates_not_checked(ui);
            if !first {
                self.copies_section(ui);
            }
            return;
        };
        // Taken out for the frame rather than copied: it can be large.
        let action = self.duplicate_results(ui, &report);
        if found {
            self.equivalent_duplicates_section(ui);
        }
        let mut again = false;
        let grouped = action.and_then(|action| match action {
            Action::Keep(sha, path) => {
                self.duplicate_review.keepers.insert(sha, path);
                self.duplicate_review.view = None;
                None
            }
            Action::Reset(sha) => {
                self.duplicate_review.keepers.remove(&sha);
                self.duplicate_review.view = None;
                None
            }
            Action::Ignore(index) => {
                if let Some(group) = report.exact_groups.get(index) {
                    self.duplicate_review.ignore(group);
                }
                None
            }
            Action::Restore(sha) => {
                self.duplicate_review.change_ignores(|groups| {
                    groups.remove(&sha);
                });
                None
            }
            Action::Preview(index) if report.origin == ReportOrigin::SavedChecksums => {
                if let Some(group) = report.exact_groups.get(index) {
                    let group = self.duplicate_review.effective(group);
                    self.compare_chosen_copies(&[group]);
                }
                None
            }
            Action::Preview(index) => Some(index),
            Action::Tick(sha, on) => {
                self.duplicate_review.bulk.tick(sha, on);
                None
            }
            Action::TickShown => {
                let ready = self.duplicate_review.tickable_shown(&report);
                self.duplicate_review.bulk.tick_all(ready);
                None
            }
            Action::ClearTicks => {
                self.duplicate_review.bulk.clear();
                None
            }
            Action::PreviewTicked => {
                let groups = self.duplicate_review.ticked_groups(&report);
                if report.origin == ReportOrigin::SavedChecksums {
                    self.compare_chosen_copies(&groups);
                } else {
                    self.duplicate_review
                        .bulk
                        .open(groups, report.matched.clone());
                }
                None
            }
            Action::CheckAgain => {
                again = true;
                None
            }
        });
        if again {
            super::free_later::free(report);
            self.start_duplicate_scan();
        } else {
            self.duplicate_report = Some(report);
        }
        if let Some(index) = grouped {
            self.duplicate_review.reveal_preview = true;
            self.start_duplicate_preview(index);
        }
    }

    /// The preview, its result and its Undo, on the page that started it.
    pub(super) fn duplicate_repair_status(&mut self, ui: &mut egui::Ui) {
        if let Some(message) = self.repair_result.clone() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Last quarantine or Undo");
                ui.label(message);
                let (_, aside) = quarantined(&self.repair_history);
                ui.horizontal_wrapped(|ui| {
                    if aside > 0
                        && !self.duplicate_review.quarantine.open
                        && ui.button("See what is in quarantine").clicked()
                    {
                        self.duplicate_review.quarantine.open = true;
                    }
                    if ui.button("Open History & Undo").clicked() {
                        self.go(Route::Section(Section::History));
                    }
                });
            });
        }
        if let Some(preview) = self.repair_preview.clone() {
            let top = ui.cursor().min;
            self.duplicate_preview(ui, &preview);
            // Asked for from a card further down: bring it into view once.
            if std::mem::take(&mut self.duplicate_review.reveal_preview) {
                let area = egui::Rect::from_min_max(top, ui.min_rect().right_bottom());
                ui.scroll_to_rect(area, Some(egui::Align::Min));
            }
        }
    }

    fn duplicates_not_checked(&mut self, ui: &mut egui::Ui) {
        if let Some(job) = self
            .duplicate_job
            .and_then(|id| self.activity.jobs.get(&id))
        {
            // The Activity model owns this job, so leaving and returning
            // shows the same one instead of starting another.
            if super::job_card::show(ui, job, false).cancel {
                job.request_cancel();
            }
            return;
        }
        if let Some(last) = self
            .activity
            .jobs
            .values()
            .rev()
            .find(|job| job.title == DUPLICATE_SCAN_TITLE)
            .filter(|job| matches!(job.phase, Phase::Failed | Phase::Cancelled))
        {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                super::job_card::show(ui, last, true);
                if last.phase == Phase::Failed {
                    ui.label("You can try again; nothing was changed.");
                    ui.collapsing("Details", |ui| {
                        ui.label(&last.technical);
                    });
                }
            });
        }
        let clicked = if ui.available_width() < 560.0 {
            self.duplicate_narrow_empty_state(ui)
        } else {
            empty_state(
                ui,
                &mut self.imagery,
                // The hero above already shows Mr Wiz: once per screen.
                EmptyArt::Glyph("console"),
                "Nothing has been compared yet",
                "Mr Wizzy compares file evidence and verified hashes, not filenames alone. Only files of the same size are read, and files in remote folders or mounted archives are left alone. Finding duplicates never deletes anything; results are reviewed before any recoverable quarantine.",
                Some("Find duplicates"),
            )
        };
        if self.library.results_failed() {
            ui.label(super::library::DUPLICATES_AFTER_FAILED_CHECKS);
        } else if self.duplicates_after_checks {
            ui.label(super::library::DUPLICATES_AFTER_CHECKS);
        }
        if clicked {
            self.start_duplicate_scan();
        }
    }

    fn duplicate_results(&mut self, ui: &mut egui::Ui, report: &DuplicateReport) -> Option<Action> {
        self.duplicate_review.load_ignores();
        self.duplicate_review.refresh(report);
        let storage = &report.storage;
        ui.label(match report.origin {
            ReportOrigin::WholeLibrary => format!(
                "{} files examined · {} exact groups · {} files shared a size, {} were read completely",
                count(report.files_examined as u64),
                count(report.groups.len() as u64),
                count(storage.same_size_files as u64),
                count(storage.hashed_files as u64),
            ),
            ReportOrigin::SavedChecksums => format!(
                "{} groups of identical files, by the checksums earlier checks saved. The ones you choose are compared again before anything moves.",
                count(report.groups.len() as u64),
            ),
            ReportOrigin::ExtraCopies => format!(
                "{} games with extra copies, from Rename Games. They were compared just now.",
                count(report.groups.len() as u64),
            ),
        });
        if let Some(job) = self
            .duplicate_job
            .and_then(|id| self.activity.jobs.get(&id))
            && super::job_card::show(ui, job, false).cancel
        {
            job.request_cancel();
        }
        if report.from_previous_check {
            ui.colored_label(
                theme::warning(ui),
                "These are the results of the previous check, from before your last quarantine. EmuWiz reads a group again before it moves anything in it.",
            );
        }
        let busy = self.repair_job.is_some()
            || self.repair_preview.is_some()
            || self.duplicate_job.is_some();
        let mut action = None;
        let again = match report.origin {
            ReportOrigin::WholeLibrary => "Check again",
            _ => "Look through the whole library",
        };
        if ui.add_enabled(!busy, egui::Button::new(again)).clicked() {
            action = Some(Action::CheckAgain);
        }
        if storage.skipped_remote + storage.symlinks + storage.hard_links > 0 {
            ui.label(format!(
                "Left alone: {} in remote folders or mounted archives · {} links · {} extra names of one file (hard links)",
                count(storage.skipped_remote as u64),
                count(storage.symlinks as u64),
                count(storage.hard_links as u64),
            ));
        }
        self.duplicate_space(ui);
        if let Some(notice) = self.duplicate_review.notice.clone() {
            ui.colored_label(theme::warning(ui), notice);
        }
        let focus = self
            .problem_nav
            .duplicate_focus
            .clone()
            .filter(|sha| report.groups.iter().any(|group| &group.sha256 == sha));
        if focus.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Showing the group from Problems & Repair.");
                if ui.button("Show all groups").clicked() {
                    self.problem_nav.duplicate_focus = None;
                }
            });
        } else {
            self.duplicate_filters(ui);
        }
        let state = &self.duplicate_review;
        let shown: Vec<usize> = match (&focus, &state.view) {
            (Some(sha), _) => report
                .groups
                .iter()
                .position(|group| &group.sha256 == sha)
                .into_iter()
                .collect(),
            (None, Some(view)) => view
                .shown
                .iter()
                .copied()
                .skip(state.page * PAGE_SIZE)
                .take(PAGE_SIZE)
                .collect(),
            (None, None) => Vec::new(),
        };
        let total = if focus.is_some() {
            shown.len()
        } else {
            state.view.as_ref().map_or(0, |view| view.shown.len())
        };
        if total == 0 {
            ui.label(if report.groups.is_empty() {
                "No byte-identical files were found."
            } else {
                "No groups match these filters."
            });
        }
        if let (true, Some(view)) = (!state.query.trim().is_empty(), &state.view) {
            ui.label(format!(
                "{} found across all groups ({} ready, {} need a choice, {} protected, {} ignored). The tabs are not applied while you search.",
                count(total as u64),
                count(view.matched_tabs[Show::Ready as usize] as u64),
                count(view.matched_tabs[Show::NeedsChoice as usize] as u64),
                count(view.matched_tabs[Show::Protected as usize] as u64),
                count(view.matched_tabs[Show::Ignored as usize] as u64),
            ));
        }
        if focus.is_none()
            && let Some(chosen) = bulk_bar(ui, state, report, busy)
        {
            action = Some(chosen);
        }
        let page = state.page;
        let picked = pager(ui, page, total, "groups");
        for index in shown {
            let group = &report.groups[index];
            let Some(exact) = report.exact_groups.get(group.exact_index) else {
                continue;
            };
            ui.push_id(("duplicate-group", &group.sha256), |ui| {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(chosen) = group_card(ui, state, group, exact, busy) {
                        action = Some(chosen);
                    }
                });
            });
        }
        if let Some(page) = pager(ui, page, total, "groups").or(picked) {
            self.duplicate_review.page = page;
        }
        action
    }

    fn duplicate_space(&self, ui: &mut egui::Ui) {
        let Some(view) = &self.duplicate_review.view else {
            return;
        };
        let mut space = view.space;
        (space.quarantined, space.quarantined_files) = quarantined(&self.repair_history);
        let (freed, removed) = super::quarantine_page::removed_so_far(&self.repair_history);
        space.recovered = freed;
        ui.add_space(theme::SPACE_SM);
        for (title, amount, meaning) in [
            (
                "Found: stored more than once",
                bytes(space.redundant),
                "Stored more than once in the groups below, whichever copy you keep.".to_string(),
            ),
            (
                "Could be freed one day",
                bytes(space.recoverable),
                format!(
                    "Held by the extra copies in {} ready group(s). Moving them to quarantine frees nothing yet.",
                    count(view.counts[Show::Ready as usize] as u64)
                ),
            ),
            (
                "In quarantine",
                bytes(space.quarantined),
                format!(
                    "{} file(s) moved aside and still on the same disk; they can be put back under In quarantine above.",
                    count(space.quarantined_files as u64)
                ),
            ),
            (
                "Storage actually reclaimed",
                bytes(space.recovered),
                match removed {
                    0 => "EmuWiz has not permanently removed anything.".to_string(),
                    _ => format!(
                        "{} file(s) removed for good, as you confirmed.",
                        count(removed as u64)
                    ),
                },
            ),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("{title}: {amount}"));
                ui.label(RichText::new(meaning).color(theme::muted(ui)));
            });
        }
        ui.add_space(theme::SPACE_SM);
    }

    fn duplicate_filters(&mut self, ui: &mut egui::Ui) {
        let state = &mut self.duplicate_review;
        let (counts, systems) = state
            .view
            .as_ref()
            .map(|view| (view.counts, view.systems.clone()))
            .unwrap_or_default();
        let before = (
            state.show,
            state.sort,
            state.system.clone(),
            state.query.clone(),
        );
        ui.horizontal_wrapped(|ui| {
            for show in Show::ALL {
                let text = format!("{} ({})", show.label(), count(counts[show as usize] as u64));
                ui.selectable_value(&mut state.show, show, text);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.query)
                    .hint_text("Search all duplicates: title, folder, system or file type")
                    .desired_width(220.0),
            );
            egui::ComboBox::from_id_salt("v2_duplicates_system")
                .selected_text(state.system.as_deref().unwrap_or("All systems"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.system, None, "All systems");
                    for system in &systems {
                        ui.selectable_value(&mut state.system, Some(system.clone()), system);
                    }
                });
            egui::ComboBox::from_id_salt("v2_duplicates_sort")
                .selected_text(state.sort.label())
                .show_ui(ui, |ui| {
                    for sort in Sort::ALL {
                        ui.selectable_value(&mut state.sort, sort, sort.label());
                    }
                });
        });
        if before
            != (
                state.show,
                state.sort,
                state.system.clone(),
                state.query.clone(),
            )
        {
            state.page = 0;
            state.view = None;
            ui.ctx().request_repaint();
        }
    }
}

/// The page to go to, when one was picked.
pub(super) fn pager(ui: &mut egui::Ui, page: usize, total: usize, what: &str) -> Option<usize> {
    let pages = total.div_ceil(PAGE_SIZE);
    if pages < 2 {
        return None;
    }
    let mut go = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(page > 0, egui::Button::new("Previous"))
            .clicked()
        {
            go = Some(page - 1);
        }
        if ui
            .add_enabled(page + 1 < pages, egui::Button::new("Next"))
            .clicked()
        {
            go = Some(page + 1);
        }
        ui.label(format!(
            "{} {what} · Page {} of {pages}",
            count(total as u64),
            page + 1
        ));
    });
    go
}

/// Ticking several ready groups and reviewing them together.
fn bulk_bar(
    ui: &mut egui::Ui,
    state: &State,
    report: &DuplicateReport,
    busy: bool,
) -> Option<Action> {
    let ticked = state.ticked_groups(report);
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(!busy, egui::Button::new("Select all ready in this list"))
            .on_hover_text("Every group in the list below that is ready, on all its pages")
            .clicked()
        {
            action = Some(Action::TickShown);
        }
        if ticked.is_empty() {
            ui.label("Tick ready groups to move their extra copies together.");
            return;
        }
        if ui.button("Clear the selection").clicked() {
            action = Some(Action::ClearTicks);
        }
        let files: usize = ticked.iter().map(|group| group.redundant_paths.len()).sum();
        let label = format!(
            "Review {} group{} ({} file{})",
            count(ticked.len() as u64),
            if ticked.len() == 1 { "" } else { "s" },
            count(files as u64),
            if files == 1 { "" } else { "s" },
        );
        if ui.add_enabled_ui(!busy, |ui| primary(ui, &label)).inner {
            action = Some(Action::PreviewTicked);
        }
    });
    action
}

fn group_card(
    ui: &mut egui::Ui,
    state: &State,
    group: &DuplicateGroup,
    exact: &ExactDuplicateGroup,
    busy: bool,
) -> Option<Action> {
    let mut action = None;
    let effective = state.effective(exact);
    let ignored = state.is_ignored(exact);
    let title = effective
        .recommendation
        .retained_path()
        .and_then(|kept| group.members.iter().find(|m| m.path == kept))
        .or(group.members.first())
        .map_or("", |m| m.title.as_str());
    let system = group.members.first().map_or("", |m| m.platform.as_str());
    if state.tickable(exact) {
        let mut on = state.bulk.has(&group.sha256);
        if ui
            .add_enabled(!busy, egui::Checkbox::new(&mut on, "Move with the others"))
            .changed()
        {
            action = Some(Action::Tick(group.sha256.clone(), on));
        }
    }
    if let Some(emulators) = exact
        .members
        .iter()
        .find_map(|m| m.saves_unchecked.as_ref())
    {
        ui.label(format!(
            "EmuWiz could not check these copies' saves in {emulators}. They have different names, and a save there may be kept under one of them, so this group does not move together with others."
        ));
    }
    ui.heading(format!("{title} · {} copies", group.members.len()));
    ui.label(format!(
        "{system} · {} each · {} redundant",
        bytes(group.size_bytes),
        bytes(exact.redundant_bytes())
    ));
    let (text, colour) = if ignored {
        ("Ignored by you", theme::muted(ui))
    } else {
        let colour = match &effective.readiness {
            GroupQuarantineReadiness::Safe => theme::success(ui),
            GroupQuarantineReadiness::NeedsReview(_) => theme::accent(ui),
            GroupQuarantineReadiness::Blocked(_) => theme::warning(ui),
        };
        (duplicate_readiness_label(&effective.readiness), colour)
    };
    ui.label(RichText::new(text).strong().color(colour));
    match &effective.readiness {
        GroupQuarantineReadiness::Blocked(reason) => {
            ui.label(format!("Why: {reason}."));
        }
        GroupQuarantineReadiness::NeedsReview(_) if !ignored => {
            ui.label(if group.members.iter().any(|m| m.platform != group.members[0].platform) {
                "These identical files belong to different systems. Moving one removes it from that system, so EmuWiz makes no suggestion."
            } else if !members_share_one_name(exact) {
                "These identical files have different names, which can mean different regions, revisions or translations. EmuWiz makes no suggestion."
            } else {
                "Nothing recorded singles out one copy. Choose the one to keep."
            });
        }
        _ => {}
    }
    let kept = effective.recommendation.retained_path();
    let suggested = exact.recommendation.retained_path();
    // A protected group takes no choice, unless the protection only comes
    // from the choice itself.
    let choosable =
        !ignored && !matches!(exact.readiness, GroupQuarantineReadiness::Blocked(_)) && !busy;
    for member in &group.members {
        let found = exact.members.iter().find(|m| m.path == member.path);
        ui.horizontal_wrapped(|ui| {
            let picked = kept == Some(member.path.as_path());
            let radio = ui.add_enabled(choosable, egui::RadioButton::new(picked, "Keep"));
            if radio.clicked() && !picked {
                action = Some(Action::Keep(group.sha256.clone(), member.path.clone()));
            }
            ui.label(member.path.display().to_string());
            if suggested == Some(member.path.as_path()) {
                ui.label(
                    RichText::new("Suggested")
                        .strong()
                        .color(theme::success(ui)),
                );
            }
        });
        ui.indent(("member", &member.path), |ui| {
            let mut facts = vec![member.evidence.clone()];
            if let Some(found) = found {
                facts.push(found.storage.class.label().to_string());
                if found.storage.links > 1 {
                    facts.push(format!("hard-linked ({} names)", found.storage.links));
                }
                if let Some(why) = found.needed_here() {
                    facts.push(why.to_string());
                }
            }
            if member.platform != system {
                facts.insert(0, member.platform.clone());
            }
            ui.label(RichText::new(facts.join(" · ")).color(theme::muted(ui)));
        });
    }
    match &effective.recommendation {
        CanonicalRecommendation::Evidence { reason, .. } => {
            // Where one is needed, moving it instead is refused.
            let free = exact.members.iter().all(|one| one.needed_here().is_none());
            let other = if free {
                " You can choose another copy."
            } else {
                ""
            };
            ui.label(format!("Suggested because {reason}.{other}"));
        }
        CanonicalRecommendation::UserChosen(_) if !ignored => {
            ui.label("Your choice.");
        }
        _ => {}
    }
    ui.horizontal_wrapped(|ui| {
        if ignored {
            if ui.button("Stop ignoring").clicked() {
                action = Some(Action::Restore(group.sha256.clone()));
            }
            return;
        }
        if effective.readiness == GroupQuarantineReadiness::Safe {
            let moving = effective.redundant_paths.len();
            let label = format!(
                "Preview quarantine of {moving} cop{}",
                if moving == 1 { "y" } else { "ies" }
            );
            let clicked = ui.add_enabled_ui(!busy, |ui| primary(ui, &label)).inner;
            if clicked {
                action = Some(Action::Preview(group.exact_index));
            }
        }
        if state.keepers.contains_key(&group.sha256) && ui.button("Undo my choice").clicked() {
            action = Some(Action::Reset(group.sha256.clone()));
        }
        if ui.button("Keep all copies and ignore").clicked() {
            action = Some(Action::Ignore(group.exact_index));
        }
    });
    ui.collapsing("Details", |ui| {
        ui.label(format!("{} bytes", group.size_bytes));
        ui.monospace(format!("SHA-256 {}", group.sha256));
        ui.label("Every copy was read completely. Both the kept copy and the copy to move are read and compared again before anything moves.");
    });
    action
}

#[cfg(test)]
mod tests;
