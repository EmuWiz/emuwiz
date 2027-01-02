//! Library titles for games whose files cannot be renamed because they are
//! read in place from a collection archive. Only the title EmuWiz shows
//! changes; the archive, the file name inside it, saves, artwork and launch
//! paths stay. History keeps each change and can undo it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::dat::archive_mounts::ArchiveMounts;
use archivefs_core::dat::rom_organisation::name_sources::{
    CandidateName, CandidateStatus, IN_COLLECTION_ARCHIVE, NAME_OPEN, RuleGame, RuleRow,
    waits_for_a_check,
};
use archivefs_core::library_titles::{
    TitleApplied, TitleOrigin, TitleReceipt, TitleRequest, TitleState, clean_new_title,
    damaged_title_records, default_title_receipt_dir, set_damaged_title_records_aside,
    title_receipts,
};
use eframe::egui;

use super::{RuleKind, RuleState};
use crate::ui::neon;
use crate::ui::page_kit;
use crate::ui::theme::blue;

/// Whether `path` is inside an archive mount. The mount list is re-read at
/// most every 30 seconds, not for every row of every frame.
pub(super) fn inside_collection_archive(path: &Path) -> bool {
    #[cfg(test)]
    if path.to_string_lossy().contains("/ratarmount/") {
        return true;
    }
    static MOUNTS: Mutex<Option<(Instant, ArchiveMounts)>> = Mutex::new(None);
    let mut guard = MOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(30))
    {
        *guard = Some((Instant::now(), ArchiveMounts::load()));
    }
    guard.as_ref().is_some_and(|(_, m)| m.covers(path))
}

/// Whether the file is a 7z or RAR archive on disk: it keeps its file name
/// and only its library title can change. By name alone: no file is opened.
/// One whole archive is not held by its name: its row says whether it may be
/// renamed ([`row_title_only`]).
pub(super) fn keeps_its_file_name(path: &Path) -> bool {
    archivefs_core::dat::rename_policy::name_policy_by_name(path)
        == archivefs_core::dat::rename_policy::NamePolicy::KeepsItsName
        && !archivefs_core::dat::single_archive_rename::may_ask(path)
}

/// [`title_only`] for a row, which also knows of its 7z or RAR: one that gets
/// no new file name is offered a new title.
pub(super) fn row_title_only(row: &RuleRow) -> bool {
    title_only(&row.source)
        || (row.preview.is_err()
            && archivefs_core::dat::single_archive_rename::may_ask(&row.source))
        // An arcade set and a file holding several versions keep their file
        // names too: the same one route changes their titles.
        || super::arcade_set(row)
        || super::several_entries(row)
}

/// Whether a catalogue name not proved against the file may be used as the
/// title once the person accepts it: a game read in place from a collection
/// archive, and an arcade set named by its set.
fn may_suggest(row: &RuleRow) -> bool {
    inside_collection_archive(&row.source) || super::arcade_set(row)
}

/// Whether the row is offered a new title and never a new file name: a game
/// read in place from a collection archive, or a 7z or RAR file.
pub(super) fn title_only(path: &Path) -> bool {
    scummvm_reason(path).is_some()
        || inside_collection_archive(path)
        || keeps_its_file_name(path)
        || known_read_only(path)
}

/// Games whose file or folder was found read-only (a read-only drive or
/// folder, or no write permission). Filled on the preview worker only; a game
/// the check could not settle in time is NOT in it: "cannot tell now" is
/// never read-only and never missing.
static READ_ONLY: std::sync::RwLock<Option<HashSet<PathBuf>>> = std::sync::RwLock::new(None);

fn known_read_only(path: &Path) -> bool {
    READ_ONLY
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(path))
}

/// What the check found for one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writable {
    Yes,
    No,
    /// Not settled (missing path, odd error): treated as no information.
    Unknown,
}

/// Whether `dir_or_file` can be written, by the system's own access check
/// (it sees read-only mounts and permissions). Opens and changes nothing.
fn writable(path: &Path) -> Writable {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Writable::Unknown;
    };
    // SAFETY: `c` is a valid NUL-terminated path; access() only reads it.
    if unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0 {
        return Writable::Yes;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EROFS | libc::EACCES | libc::EPERM) => Writable::No,
        _ => Writable::Unknown,
    }
}

/// How long one batch may spend looking at storage.
const WRITABLE_CHECK_BUDGET: Duration = Duration::from_secs(4);

/// Finds which of `rows` sit on read-only storage, within a time budget. On
/// the worker only, never on the GUI thread. A path the check did not reach
/// in time, or could not settle, is left out and keeps its normal route.
pub(super) fn probe_read_only(rows: &[RuleRow]) {
    let todo: Vec<PathBuf> = rows
        .iter()
        .map(|row| row.source.clone())
        .filter(|path| !title_only(path))
        .collect();
    if todo.is_empty() {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let wanted = todo.len();
    std::thread::spawn(move || {
        // Each folder is asked once. A batch is mostly one folder's games, and
        // looking at every file is a seek each on a spinning disk.
        let mut folders: HashMap<PathBuf, Writable> = HashMap::new();
        for path in todo {
            let read_only = path.parent().and_then(|parent| {
                let folder = match folders.get(parent) {
                    Some(known) => *known,
                    None => {
                        let now = writable(parent);
                        folders.insert(parent.to_path_buf(), now);
                        now
                    }
                };
                // A folder is read-only when it says so; a file that cannot
                // be written to is only a reason when the folder gives no
                // answer, so only then is the file looked at.
                match folder {
                    Writable::No => Some(true),
                    Writable::Yes => None,
                    Writable::Unknown => (writable(&path) == Writable::No).then_some(true),
                }
            });
            if sender.send((path, read_only)).is_err() {
                return;
            }
        }
    });
    let deadline = Instant::now() + WRITABLE_CHECK_BUDGET;
    let mut found = Vec::new();
    for _ in 0..wanted {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left) {
            Ok((path, Some(true))) => found.push(path),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    if !found.is_empty() {
        READ_ONLY
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .extend(found);
    }
}

/// Where in the game's own file its title was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetectedFrom {
    /// A disc header's title.
    Header,
    /// A raw header name (upper case, cut short): offered only where the game
    /// still has just its file name for a title.
    RawHeader,
    /// The install inside an Amiga image or archive names its game. Offered
    /// only where the title is still the file name, and for any such game,
    /// also one whose file may be renamed: no catalogue lists these files, so
    /// most never get a catalogue name.
    Inside,
}

/// Title text each game's own file gave. Set when a preview starts, from what
/// the library has saved. Never a catalogue name, never a file name.
#[cfg(not(test))]
static DETECTED: std::sync::RwLock<Option<HashMap<PathBuf, (String, DetectedFrom)>>> =
    std::sync::RwLock::new(None);

// Each test has its own: every preview a test starts replaces the whole map,
// so one shared by the process let one test empty another's titles.
#[cfg(test)]
thread_local! {
    static DETECTED: std::cell::RefCell<Option<HashMap<PathBuf, (String, DetectedFrom)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(not(test))]
pub(super) fn set_detected(titles: HashMap<PathBuf, (String, DetectedFrom)>) {
    *DETECTED.write().unwrap_or_else(|e| e.into_inner()) = Some(titles);
}

#[cfg(test)]
pub(super) fn set_detected(titles: HashMap<PathBuf, (String, DetectedFrom)>) {
    DETECTED.with(|detected| *detected.borrow_mut() = Some(titles));
}

#[cfg(not(test))]
fn detected_for(path: &Path) -> Option<(String, DetectedFrom)> {
    DETECTED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|titles| titles.get(path).cloned())
}

#[cfg(test)]
fn detected_for(path: &Path) -> Option<(String, DetectedFrom)> {
    DETECTED.with(|detected| {
        detected
            .borrow()
            .as_ref()
            .and_then(|titles| titles.get(path).cloned())
    })
}

/// Whether this game may be given the title its file gave: one whose title is
/// all that can change, and one named from inside that has no verified name
/// and is not about to be renamed.
fn may_use_detected(row: &RuleRow) -> bool {
    if detected_for(&row.source).is_some_and(|(_, from)| from == DetectedFrom::Inside) {
        row.preview.is_err() && verified_name(row).is_none()
    } else {
        row_title_only(row)
    }
}

/// The title read from inside the file that the row offers now: nothing while
/// another new title stands.
pub(super) fn inside_to_offer(row: &RuleRow, kind: RuleKind, titles: &Titles) -> Option<String> {
    let (_, from) = detected_for(&row.source)?;
    (from == DetectedFrom::Inside
        && may_use_detected(row)
        && new_title(row, kind, titles).is_none())
    .then(|| detected_title(row))?
    .filter(|title| *title != row.title)
}

/// The line that offers it. True when the person chooses it.
pub(super) fn offer_inside(ui: &mut egui::Ui, title: &str) -> bool {
    ui.label(
        egui::RichText::new(format!(
            "Suggested title: {title} (read from the file, not verified)"
        ))
        .size(page_kit::SMALL),
    );
    ui.small_button("Use this title")
        .on_hover_text(OWN_TITLE_HOVER)
        .clicked()
}

/// The detected title to offer for this game: a raw header name only while
/// the library title is still the bare file name (or empty), never against a
/// catalogue name or a title the person typed.
pub(super) fn detected_title(row: &RuleRow) -> Option<String> {
    let (title, from) = detected_for(&row.source)?;
    if from == DetectedFrom::Header {
        return Some(title);
    }
    let stem = row
        .source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bare = row.title.trim().is_empty() || row.title == stem || row.title == row.current;
    bare.then_some(title)
}

/// The title a game's saved identity report read from the file itself.
pub(super) fn detected_from_report(
    report: &archivefs_core::game_identity::GameIdentityReport,
) -> Option<(String, DetectedFrom)> {
    use archivefs_core::game_identity::IdentityKind;
    report
        .evidence
        .iter()
        .filter(|item| {
            matches!(
                item.kind,
                IdentityKind::DolphinDiscTitle | IdentityKind::N64ImageName
            )
        })
        .find_map(|item| {
            let title = clean_new_title(item.value.as_deref()?).ok()?;
            let from = if item.kind == IdentityKind::N64ImageName {
                DetectedFrom::RawHeader
            } else {
                DetectedFrom::Header
            };
            Some((title, from))
        })
}

/// The title a game's own file gave, from what the library has saved.
pub(super) fn detected_of(game: &crate::gui_v2::library::Game) -> Option<(String, DetectedFrom)> {
    let report = game.archive.identity_report.as_ref();
    report.and_then(detected_from_report).or_else(|| {
        let title = clean_new_title(game.title_from_inside()?).ok()?;
        Some((title, DetectedFrom::Inside))
    })
}

/// Which games the person chose to give their detected title. The one place
/// to change when the choice is kept in the library's naming-approvals table
/// instead of memory (until then it is lost on leaving the page).
#[derive(Default)]
pub(in crate::gui_v2) struct DetectedApprovals {
    accepted: HashSet<PathBuf>,
}

impl DetectedApprovals {
    pub fn accept(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.accepted.extend(paths);
    }
    pub fn is_accepted(&self, path: &Path) -> bool {
        self.accepted.contains(path)
    }
    pub fn forget(&mut self, path: &Path) {
        self.accepted.remove(path);
    }
    pub fn len(&self) -> usize {
        self.accepted.len()
    }
}

/// The ScummVM games of the page, with why each is title only. Set when a
/// preview starts (from the library: system and how it was identified).
static SCUMMVM: std::sync::RwLock<
    Option<std::collections::HashMap<std::path::PathBuf, &'static str>>,
> = std::sync::RwLock::new(None);

pub(super) fn set_scummvm(games: std::collections::HashMap<std::path::PathBuf, &'static str>) {
    *SCUMMVM.write().unwrap_or_else(|e| e.into_inner()) = Some(games);
}

/// Why this ScummVM game is title only, `None` for any other game.
pub(super) fn scummvm_reason(path: &Path) -> Option<&'static str> {
    SCUMMVM
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|games| games.get(path).copied())
}

/// What each package on the page says it is, read by the worker that made its
/// row: the page itself never opens a file.
static PACKAGES: std::sync::RwLock<
    std::collections::BTreeMap<PathBuf, archivefs_core::package_kind::PackageKind>,
> = std::sync::RwLock::new(std::collections::BTreeMap::new());

/// Reads the kind of every package among `rows`. On the worker only.
pub(super) fn read_package_kinds(rows: &[RuleRow]) {
    let mut storage = None;
    for row in rows {
        if !row
            .source
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
        {
            continue;
        }
        let storage =
            storage.get_or_insert_with(|| archivefs_core::scan_links::LinkResolver::live(None));
        if let Some(kind) = archivefs_core::package_kind::kind_of_row(&row.source, storage) {
            PACKAGES
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(row.source.clone(), kind);
        }
    }
}

/// The words for a package already read, `None` for any other file.
pub(super) fn package_kind_words(path: &Path) -> Option<&'static str> {
    let packages = PACKAGES.read().unwrap_or_else(|e| e.into_inner());
    packages.get(path).map(|kind| kind.words())
}

/// What the rename plan says of a folder: only files are renamed.
const FOLDER_REFUSAL: &str = "the source is not a supported file object";

fn names_folder_row() -> &'static str {
    archivefs_core::dat::rom_organisation::name_sources::FOLDER_GAME_ROW
}

/// Why a ScummVM game is title only, from how the library identified it.
pub(super) fn scummvm_reason_for(platform_source: Option<&str>) -> &'static str {
    use archivefs_core::dat::rom_organisation::name_sources as names;
    match platform_source {
        Some("header_identity") => names::SCUMMVM_ITSELF_ROW,
        Some(source) if source.starts_with("heuristic") => names::SCUMMVM_NAME_MATCH_ROW,
        _ => names::SCUMMVM_FILES_ROW,
    }
}

/// Why a game on read-only storage keeps its file name.
pub(super) const READ_ONLY_SOURCE: &str =
    "Read-only here, so the file keeps its name. Its library title can change.";

/// Why this row's file keeps its name, in words.
pub(super) fn title_only_reason(path: &Path) -> &'static str {
    if let Some(why) = scummvm_reason(path) {
        why
    } else if inside_collection_archive(path) {
        IN_COLLECTION_ARCHIVE
    } else if known_read_only(path) && !keeps_its_file_name(path) {
        READ_ONLY_SOURCE
    } else {
        archivefs_core::dat::rom_organisation::name_sources::kept_name_row(path)
    }
}

/// The same for a row: one whole 7z or RAR says what its own check found, not
/// what holds for an archive in several files.
pub(super) fn row_title_only_reason(row: &RuleRow) -> &str {
    match &row.preview {
        Err(why) if !title_only(&row.source) && waits_for_a_check(why) => CHECK_IT_FIRST,
        Err(why) if !title_only(&row.source) => why,
        // Read-only storage is the reason only for a game it holds back.
        Err(why) if only_read_only(&row.source) => why,
        _ => title_only_reason(&row.source),
    }
}

/// A 7z or RAR that no current check matched to one game.
const CHECK_IT_FIRST: &str = "Not matched to one game yet, so the file keeps its name. Check this game first; its library title can change now.";

/// A game in a collection archive, or a 7z or RAR file, is never offered a
/// file rename. A game still waiting for a catalogue check keeps saying so,
/// so it can be checked; one with several names keeps asking which it is.
pub(super) fn hold_back_file_rename(row: &mut RuleRow) {
    // A ScummVM game is never waiting for a catalogue: none names its folders.
    if let Some(why) = scummvm_reason(&row.source) {
        row.preview = Err(why.into());
        return;
    }
    // A game kept as a folder (the preview found no file to rename): its
    // title can change, as for ScummVM, and it is never a game to review.
    if row
        .preview
        .as_ref()
        .err()
        .is_some_and(|why| why.contains(FOLDER_REFUSAL))
    {
        let mut games = SCUMMVM.write().unwrap_or_else(|e| e.into_inner());
        games
            .get_or_insert_with(Default::default)
            .insert(row.source.clone(), names_folder_row());
        row.preview = Err(names_folder_row().into());
        return;
    }
    let asks = |why: &String| waits_for_a_check(why) || why.starts_with(NAME_OPEN);
    // Read-only storage holds back only a game that WOULD be renamed. One
    // with nothing to rename (already named correctly, an extra copy,
    // checked without a match, a conflict) keeps its own reason, whatever
    // the storage (owner 2027-01-01).
    if row.preview.is_err() && only_read_only(&row.source) {
        return;
    }
    if title_only(&row.source) && !row.preview.as_ref().err().is_some_and(asks) {
        row.preview = Err(title_only_reason(&row.source).into());
    }
}

/// Marks a path as found read-only, as the preview worker's probe does.
#[cfg(test)]
pub(super) fn mark_read_only_for_tests(path: &Path) {
    READ_ONLY
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(path.to_path_buf());
}

/// What is said once above a list in which no game gets a new file name and
/// one reason holds for all of them. `None` when the reasons differ or have
/// words of their own (arcade sets, files holding several versions).
pub(super) fn all_keep_their_names(rows: &[RuleRow]) -> Option<&'static str> {
    if rows.is_empty() {
        return None;
    }
    if rows.iter().all(|row| {
        row_title_only(row)
            && !super::arcade_set(row)
            && !super::several_entries(row)
            && !only_read_only(&row.source)
    }) {
        return Some(
            "These games keep their file names (games in collection archives, and 7z or RAR files that EmuWiz has not matched to one game). Change their library titles instead.",
        );
    }
    rows.iter()
        .all(|row| only_read_only(&row.source) && !super::arcade_set(row))
        .then_some(
            "These files are read-only here, so they keep their names. Their library titles can change.",
        )
}

/// Title only for no other reason than read-only storage.
fn only_read_only(path: &Path) -> bool {
    known_read_only(path)
        && scummvm_reason(path).is_none()
        && !inside_collection_archive(path)
        && !keeps_its_file_name(path)
}

/// The one catalogue name proved against the game's own file, if exactly one.
pub(super) fn verified_name(row: &RuleRow) -> Option<&CandidateName> {
    // The row's own recheck reads the file and hands back a proved candidate.
    if let Some(rechecked) = row
        .proposed
        .as_ref()
        .filter(|c| c.status == CandidateStatus::Applicable && c.audited.is_some())
    {
        return Some(rechecked);
    }
    let agreed = row.agreed.as_ref();
    agreed.filter(|c| c.status == CandidateStatus::Applicable)
}

#[derive(Clone, Debug)]
pub(super) enum NewTitle {
    /// Typed by the person for this game.
    Typed(String),
    /// Made by the person's rule (find and replace, template, tidy).
    Rule(String),
    /// An exact catalogue name proved against the file.
    Verified(CandidateName),
    /// A catalogue name not proved against the file, accepted by the person.
    Suggested(CandidateName),
    /// Read from the game's own file (a disc header), not checked against any
    /// catalogue. Used only after the person chose it.
    Detected(String),
}

impl NewTitle {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Typed(title) | Self::Rule(title) | Self::Detected(title) => title,
            Self::Verified(candidate) | Self::Suggested(candidate) => &candidate.stem,
        }
    }

    pub(super) fn source_words(&self) -> &'static str {
        match self {
            Self::Typed(_) => "typed by you",
            Self::Rule(_) => "made by your rule",
            Self::Verified(_) => "verified catalogue name",
            Self::Suggested(_) => "suggested catalogue name, not verified",
            Self::Detected(_) => "read from the file itself, not checked against a catalogue",
        }
    }
}

/// The one catalogue name for a game that is not proved against its file.
pub(super) fn suggestion(row: &RuleRow) -> Option<&CandidateName> {
    if verified_name(row).is_some() {
        return None;
    }
    row.agreed.as_ref().filter(|c| c.stem != row.title)
}

/// The games whose title is one EmuWiz set by itself and nobody changed
/// since. Reads the title records: call it on a worker.
pub(super) fn set_by_itself(games: &[RuleGame]) -> HashSet<PathBuf> {
    // Not under test: these would be the person's own.
    if cfg!(test) {
        return HashSet::new();
    }
    archivefs_core::library_titles::default_title_receipt_dir()
        .map(|dir| still_set(&title_receipts(&dir), games))
        .unwrap_or_default()
}

fn still_set(receipts: &[TitleReceipt], games: &[RuleGame]) -> HashSet<PathBuf> {
    let set: HashSet<(&Path, &str)> = receipts
        .iter()
        .filter(|receipt| receipt.automatic.is_some() && receipt.state == TitleState::Applied)
        .flat_map(|receipt| &receipt.changes)
        .map(|change| (change.path.as_path(), change.new_title.as_str()))
        .collect();
    games
        .iter()
        .filter(|game| set.contains(&(game.path.as_path(), game.title.as_str())))
        .map(|game| game.path.clone())
        .collect()
}

/// What the page says of the titles EmuWiz set by itself.
pub(super) fn set_by_itself_words(count: usize) -> Option<String> {
    let number = crate::gui_v2::collection_reconcile::thousands(count as u64);
    match count {
        0 => None,
        1 => Some("1 title was set by EmuWiz itself. Undo is in History.".to_owned()),
        _ => Some(format!(
            "{number} titles were set by EmuWiz itself. Undo is in History."
        )),
    }
}

/// Whether the page has a better title for this game, on offer or ready.
pub(super) fn better_title(state: &RuleState, row: &RuleRow) -> bool {
    !state.excluded.contains(&row.source)
        && (new_title(row, state.effective_kind(), &state.titles).is_some()
            || (may_suggest(row) && suggestion(row).is_some())
            || (may_use_detected(row)
                && detected_title(row).is_some_and(|title| title != row.title)))
}

/// What would change for one row, if anything. A typed title wins, then the
/// person's rule, then a verified name, then a suggestion they accepted.
pub(super) fn new_title(row: &RuleRow, kind: RuleKind, titles: &Titles) -> Option<NewTitle> {
    // A title the person typed is theirs for any game: it changes only what
    // EmuWiz shows, never a file.
    if let Some(title) = titles.typed.get(&row.source) {
        let new = NewTitle::Typed(title.clone());
        return (new.text() != row.title).then_some(new);
    }
    if !row_title_only(row) {
        // Its file may get a name; its title can be the one from inside.
        return (titles.detected.is_accepted(&row.source) && may_use_detected(row))
            .then(|| detected_title(row))?
            .filter(|title| *title != row.title)
            .map(NewTitle::Detected);
    }
    // A catalogue candidate carries its audit; a rule's result does not.
    let rule = row
        .proposed
        .as_ref()
        .filter(|c| kind != RuleKind::Catalogue && c.audited.is_none());
    let new = if let Some(title) = titles.typed.get(&row.source) {
        NewTitle::Typed(title.clone())
    } else if let Some(candidate) = rule {
        NewTitle::Rule(candidate.stem.clone())
    } else if let Some(candidate) = verified_name(row) {
        NewTitle::Verified(candidate.clone())
    } else if titles.accepted.contains(&row.source) && may_suggest(row) {
        // Never a title from a guess for a 7z or RAR file: only a verified
        // name, or one the person typed or made with their own rule.
        NewTitle::Suggested(suggestion(row)?.clone())
    } else if titles.detected.is_accepted(&row.source) {
        NewTitle::Detected(detected_title(row)?)
    } else {
        return None;
    };
    (new.text() != row.title).then_some(new)
}

/// What a title change reports: the counts, and each game's new title.
type Outcome = Result<(TitleApplied, Vec<(PathBuf, String)>), String>;

#[derive(Default)]
pub(in crate::gui_v2) struct Titles {
    pub typed: HashMap<PathBuf, String>,
    /// Rows whose unverified catalogue suggestion the person chose to use.
    pub accepted: HashSet<PathBuf>,
    /// Rows whose detected title the person chose to use.
    pub detected: DetectedApprovals,
    /// The row whose title is being typed, and the text so far.
    pub editing: Option<(PathBuf, String)>,
    pub confirming: bool,
    /// The preview began before the library had read all its titles.
    pub detected_unread: bool,
    /// Games whose title EmuWiz set by itself, so nothing is on offer.
    pub set_by_itself: HashSet<PathBuf>,
    /// Such titles were saved after this list was made.
    pub behind: bool,
    running: Option<Receiver<Outcome>>,
    /// What the page said of the last title change: with it stands the way to
    /// its Undo.
    pub said: Option<String>,
}

impl Titles {
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }
}

/// A title that is on offer for a row and waits for the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenOffer {
    /// A catalogue's, not proved against the file.
    Catalogue,
    /// Read from the game's own file.
    OwnFile,
}

pub(super) fn open_offer(state: &RuleState, row: &RuleRow) -> Option<OpenOffer> {
    if state.excluded.contains(&row.source)
        || new_title(row, state.effective_kind(), &state.titles).is_some()
    {
        return None;
    }
    if may_suggest(row) && !state.titles.accepted.contains(&row.source) && suggestion(row).is_some()
    {
        return Some(OpenOffer::Catalogue);
    }
    (may_use_detected(row)
        && !state.titles.detected.is_accepted(&row.source)
        && detected_title(row).is_some_and(|title| title != row.title))
    .then_some(OpenOffer::OwnFile)
}

/// Why titles are not used by themselves, by file; and what was undone.
type Doubts = (
    HashMap<PathBuf, &'static str>,
    std::sync::Arc<archivefs_core::automatic_titles::TitleFacts>,
);
static DOUBTS: std::sync::RwLock<Option<Doubts>> = std::sync::RwLock::new(None);

pub(super) fn set_doubts(doubts: Doubts) {
    *DOUBTS.write().unwrap_or_else(|e| e.into_inner()) = Some(doubts);
}

/// Why the title on offer waits for the person, in words.
pub(super) fn why_it_waits(row: &RuleRow, offer: OpenOffer) -> &'static str {
    use archivefs_core::automatic_titles::TitleDoubt;
    let doubts = DOUBTS.read().unwrap_or_else(|e| e.into_inner());
    let Some((doubts, facts)) = doubts.as_ref() else {
        return "";
    };
    if let Some(why) = doubts.get(&row.source) {
        return why;
    }
    if offer == OpenOffer::Catalogue && facts.was_undone(-1, &row.source) {
        return TitleDoubt::Undone.words();
    }
    ""
}

/// The rows a title change would touch now.
pub(super) fn pending(
    rows: &[RuleRow],
    excluded: &HashSet<PathBuf>,
    kind: RuleKind,
    titles: &Titles,
) -> Vec<(PathBuf, String, NewTitle)> {
    rows.iter()
        .filter(|row| !excluded.contains(&row.source))
        .filter_map(|row| {
            Some((
                row.source.clone(),
                row.title.clone(),
                new_title(row, kind, titles)?,
            ))
        })
        .collect()
}

fn receipt_dir(journals: &Path) -> PathBuf {
    // Beside the rename journals, in the same data folder.
    journals.parent().map_or_else(
        || journals.join("title-changes"),
        |p| p.join("title-changes"),
    )
}

/// Applies on a worker. No game file is opened: a title needs none.
fn apply(
    database: &Path,
    receipts: &Path,
    changes: Vec<(PathBuf, String, NewTitle)>,
) -> Result<(TitleApplied, Vec<(PathBuf, String)>), String> {
    let requests: Vec<TitleRequest> = changes
        .into_iter()
        .map(|(path, seen_title, new)| {
            let new_title = new.text().to_owned();
            let origin = match new {
                NewTitle::Typed(_) | NewTitle::Rule(_) => TitleOrigin::Manual,
                NewTitle::Verified(c) => TitleOrigin::VerifiedCatalogue(c.label),
                NewTitle::Suggested(c) => TitleOrigin::SuggestedCatalogue(c.label),
                NewTitle::Detected(_) => {
                    TitleOrigin::DetectedFromFile("the game's own file".into())
                }
            };
            TitleRequest {
                path,
                seen_title,
                new_title,
                origin,
            }
        })
        .collect();
    let mut db = archivefs_core::Database::open_or_create(database).map_err(|e| e.to_string())?;
    let done = db.apply_title_changes(receipts, &requests)?;
    let applied = requests
        .into_iter()
        .filter(|r| !done.skipped.iter().any(|(path, _)| *path == r.path))
        .map(|r| (r.path, r.new_title))
        .collect();
    Ok((done, applied))
}

impl RuleState {
    /// This read-only game has a new library title ready (verified, made by
    /// the rule, typed, or a suggestion the person accepted).
    pub(super) fn title_ready(&self, row: &RuleRow) -> bool {
        row_title_only(row)
            && !self.excluded.contains(&row.source)
            && new_title(row, self.effective_kind(), &self.titles).is_some()
    }

    /// Titles EmuWiz set by itself are in the library now: the list shows
    /// them, and offers them no longer.
    pub(super) fn titles_set_by_itself(&mut self, library: &[RuleGame]) {
        let titles: HashMap<&Path, &str> = library
            .iter()
            .map(|game| (game.path.as_path(), game.title.as_str()))
            .collect();
        for row in &mut self.rows {
            if let Some(title) = titles.get(row.source.as_path())
                && row.title != *title
            {
                row.title = (*title).to_owned();
                self.titles.set_by_itself.insert(row.source.clone());
            }
        }
        for game in &mut self.last_games {
            if let Some(title) = titles.get(game.path.as_path()) {
                game.title = (*title).to_owned();
            }
        }
        self.rows_made_again();
    }

    pub(super) fn start_title_changes(&mut self) {
        let changes = pending(
            &self.rows,
            &self.excluded,
            self.effective_kind(),
            &self.titles,
        );
        if changes.is_empty() || self.busy() {
            return;
        }
        let (database, journals, _) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let receipts = receipt_dir(&journals);
        let (sender, receiver) = std::sync::mpsc::channel();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(apply(&database, &receipts, changes));
        });
        self.titles.running = Some(receiver);
    }

    /// Collects a finished title change; returns the games whose titles
    /// changed (the caller reloads the library).
    pub(super) fn poll_title_changes(&mut self) -> Option<Vec<PathBuf>> {
        let result = match self.titles.running.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("The title change stopped unexpectedly.".into()),
        };
        self.titles.running = None;
        match result {
            Ok((done, applied)) => {
                let mut line = format!(
                    "Changed {} library title{}. Files were not touched. You can undo this in History.",
                    done.changed,
                    if done.changed == 1 { "" } else { "s" }
                );
                if let Some((_, why)) = done.skipped.first() {
                    line += &format!(" {} left as they were: {why}", done.skipped.len());
                }
                for (path, _) in &applied {
                    self.titles.typed.remove(path);
                    self.titles.accepted.remove(path);
                    self.titles.detected.forget(path);
                }
                // One pass: a search of the library per title held the window.
                let titles: HashMap<&PathBuf, &String> =
                    applied.iter().map(|(path, title)| (path, title)).collect();
                for game in &mut self.last_games {
                    if let Some(title) = titles.get(&game.path) {
                        game.title = (*title).clone();
                    }
                }
                let games = self.last_games.clone();
                self.start_preview(games);
                self.titles.said = Some(line.clone());
                self.message = Some(line);
                Some(applied.into_iter().map(|(path, _)| path).collect())
            }
            Err(reason) => {
                self.message = Some(reason);
                None
            }
        }
    }
}

/// The "New name" cell of a game in a collection archive. Returns true when
/// the person asked to type a title.
pub(super) fn cell(
    ui: &mut egui::Ui,
    row: &RuleRow,
    new: Option<&NewTitle>,
    checked: Option<&str>,
) -> bool {
    ui.vertical(|ui| {
        match new {
            Some(new) => {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("Title: {}", new.text()))
                            .size(page_kit::BODY)
                            .strong()
                            .color(blue::PRIMARY_TEXT),
                    )
                    .wrap(),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "Title only, the file keeps its name ({})",
                        new.source_words()
                    ))
                    .size(page_kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
                );
            }
            None => {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!(
                            "Title: {}. {}",
                            row.title,
                            row_title_only_reason(row)
                        ))
                        .size(page_kit::SMALL)
                        .color(blue::DIM_TEXT),
                    )
                    .wrap(),
                );
                if let Some(candidate) = suggestion(row) {
                    ui.label(
                        egui::RichText::new(format!("Suggested, not verified: {}", candidate.stem))
                            .size(page_kit::SMALL),
                    );
                }
                if let Some(checked) = checked {
                    ui.label(egui::RichText::new(checked).size(page_kit::SMALL));
                }
            }
        }
        ui.small_button("Edit title").clicked()
    })
    .inner
}

/// On a game no catalogue names, and on one whose typed title is waiting:
/// the way to a title of the person's own. True when "Give it a title
/// yourself" (or "Edit title") is pressed.
pub(super) fn offer_own_title(
    ui: &mut egui::Ui,
    row: &RuleRow,
    new: Option<&NewTitle>,
    not_in_any_list: bool,
) -> bool {
    if let Some(new) = new {
        ui.label(
            egui::RichText::new(format!("Title: {}. The file keeps its name.", new.text()))
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
        return ui.small_button("Edit title").clicked();
    }
    let _ = row;
    not_in_any_list
        && ui
            .small_button(OWN_TITLE_BUTTON)
            .on_hover_text(OWN_TITLE_HOVER)
            .clicked()
}

pub(super) const OWN_TITLE_BUTTON: &str = "Give it a title yourself";
pub(super) const OWN_TITLE_HOVER: &str =
    "Changes only the title EmuWiz shows. The file keeps its name.";

/// The toolbar button, the typing box and the confirmation.
pub(super) fn controls(ui: &mut egui::Ui, state: &mut RuleState, busy: bool) {
    // Two passes over every game, each frame: kept while nothing they read changed.
    let state_name = format!(
        "{}:{:?}:{}:{}",
        state.system,
        state.effective_kind(),
        state.titles.accepted.len() + state.titles.detected.len(),
        state.titles.typed.len()
    );
    let count_now = || {
        pending(
            &state.rows,
            &state.excluded,
            state.effective_kind(),
            &state.titles,
        )
        .len()
    };
    let name = format!("titles-pending:{state_name}");
    // The number in the question is the number that changes, never an old one.
    let count = if state.titles.confirming {
        state.memoised_exact(name, count_now)
    } else {
        state.memoised(name, count_now)
    };
    let suggested: Vec<PathBuf> = state.memoised(format!("titles-suggested:{state_name}"), || {
        state
            .rows
            .iter()
            .filter(|row| {
                state.in_chosen_system(row) && open_offer(state, row) == Some(OpenOffer::Catalogue)
            })
            .map(|row| row.source.clone())
            .collect()
    });
    if !suggested.is_empty()
        && ui
            .add_enabled(
                !busy,
                egui::Button::new(format!("Use {} suggested titles", suggested.len())),
            )
            .on_hover_text("Catalogue names not verified against the files. Shown as suggestions.")
            .clicked()
    {
        state.titles.accepted.extend(suggested);
    }
    let detected: Vec<PathBuf> = state.memoised(format!("titles-detected:{state_name}"), || {
        state
            .rows
            .iter()
            .filter(|row| {
                state.in_chosen_system(row) && open_offer(state, row) == Some(OpenOffer::OwnFile)
            })
            .map(|row| row.source.clone())
            .collect()
    });
    if !detected.is_empty()
        && ui
            .add_enabled(
                !busy,
                egui::Button::new(format!("Use {} detected titles", detected.len())),
            )
            .on_hover_text(
                "Titles read from the games' own files. Not checked against a catalogue, so never shown as verified. Nothing changes until you choose Change library titles.",
            )
            .clicked()
    {
        state.titles.detected.accept(detected);
    }
    let titles = format!("{count} library title{}", if count == 1 { "" } else { "s" });
    if count > 0
        && ui
            .add_enabled(!busy, egui::Button::new(format!("Change {titles}")))
            .on_hover_text("Changes only the title EmuWiz shows. No file is renamed.")
            .clicked()
    {
        state.titles.confirming = true;
    }
    if let Some((path, mut text)) = state.titles.editing.take() {
        let modal = egui::Modal::new(egui::Id::new("edit-library-title")).show(ui.ctx(), |ui| {
            ui.label(egui::RichText::new("Library title").size(page_kit::H3));
            ui.label("Only the title EmuWiz shows. The file keeps its name.");
            ui.add(egui::TextEdit::singleline(&mut text).desired_width(360.0));
            let problem = clean_new_title(&text).err();
            if let Some(problem) = &problem {
                ui.label(egui::RichText::new(problem).color(blue::WARN));
            }
            ui.horizontal(|ui| {
                let ok = ui
                    .add_enabled_ui(problem.is_none(), |ui| {
                        neon::primary_button(ui, None, "Use this title").clicked()
                    })
                    .inner;
                (ok, ui.button("Cancel").clicked())
            })
            .inner
        });
        let (ok, cancel) = modal.inner;
        if ok && let Ok(title) = clean_new_title(&text) {
            state.titles.typed.insert(path, title);
        } else if !cancel && !modal.should_close() {
            state.titles.editing = Some((path, text));
        }
    }
    if state.titles.confirming {
        let modal = egui::Modal::new(egui::Id::new("confirm-title-change")).show(ui.ctx(), |ui| {
            ui.label(egui::RichText::new(format!("Change {titles}?")).size(page_kit::H3));
            ui.label(
                "Only the titles EmuWiz shows change. No file is renamed, and saves, artwork \
                 and launching stay as they are. You can Undo in History.",
            );
            ui.horizontal(|ui| {
                (
                    neon::primary_button(ui, None, &format!("Yes, change {titles}")).clicked(),
                    ui.button("Cancel").clicked(),
                )
            })
            .inner
        });
        let (yes, no) = modal.inner;
        if yes {
            state.start_title_changes();
        }
        if yes || no || modal.should_close() {
            state.titles.confirming = false;
        }
    }
}

/// The receipts History lists: one still Applying is never shown as done.
fn listed_receipts(receipts: Vec<TitleReceipt>) -> Vec<TitleReceipt> {
    receipts
        .into_iter()
        .filter(|receipt| receipt.state != TitleState::Applying)
        .collect()
}

/// Said while a record is damaged, above the button that sets it aside.
const DAMAGED: &str = "A record of earlier title changes is damaged, so EmuWiz cannot tell which \
    titles you put back and gives games no titles by itself. If you set the record aside, it \
    goes on; your titles stay as they are now, but that change can no longer be undone and a \
    title you had put back may return.";

/// Which changes History lists: the newest of those the person asked for and
/// the newest of those EmuWiz made by itself, each counted apart, so that the
/// second never push the first, and their Undo, off the page.
fn rows_shown(receipts: &[TitleReceipt], all: bool) -> Vec<usize> {
    const OF_EACH: usize = 20;
    let mut seen = [0_usize; 2];
    (receipts.iter().enumerate())
        .filter(|(_, receipt)| {
            let seen = &mut seen[usize::from(receipt.automatic.is_some())];
            *seen += 1;
            all || *seen <= OF_EACH
        })
        .map(|(at, _)| at)
        .collect()
}

/// The receipt files by name, each with when it was changed.
type ReceiptFiles = Vec<(std::ffi::OsString, Option<std::time::SystemTime>)>;

/// What one reading of the receipts found.
struct ReceiptsRead {
    files: ReceiptFiles,
    receipts: Vec<TitleReceipt>,
    damaged: usize,
}

/// Reads the receipts in `dir`; `None` when they are as `known`.
fn read_receipts(dir: &Path, known: &ReceiptFiles) -> Option<ReceiptsRead> {
    let mut files: ReceiptFiles = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let changed = entry.metadata().and_then(|about| about.modified()).ok();
            (entry.file_name(), changed)
        })
        .collect();
    files.sort();
    // A receipt still Applying is never shown as done (its change may not
    // have reached the library; the next title change settles it on the
    // worker).
    (files != *known).then(|| ReceiptsRead {
        files,
        receipts: listed_receipts(title_receipts(dir)),
        damaged: damaged_title_records(dir).len(),
    })
}

/// The title changes listed on the History page.
#[derive(Default)]
pub(in crate::gui_v2) struct TitleHistory {
    receipts: Vec<TitleReceipt>,
    /// When the last reading was started.
    read_at: Option<Instant>,
    /// A reading at work. Ten megabytes of changes stood the window still.
    reading: Option<Receiver<Option<ReceiptsRead>>>,
    /// The first reading has answered.
    read: bool,
    /// The files last read: a change of many titles is large, and is read
    /// again only when one of them changed.
    files: ReceiptFiles,
    /// Records that are damaged. While there is one, no title is set by itself.
    damaged: usize,
    /// The person asked for the older ones too.
    show_all: bool,
    confirm: Option<String>,
    /// The Undo at work: which change, and how it ended.
    undoing: Option<Receiver<(String, Result<String, String>)>>,
    /// What the last Undo did, and of which change.
    notice: Option<(String, String)>,
    bring_up: bool,
}

impl TitleHistory {
    /// Has the receipts read again, on a worker, when they are older than five
    /// seconds. Not under test: the folder is the person's real data folder.
    fn refresh(&mut self, dir: &Path) {
        if cfg!(test) {
            return;
        }
        if let Some(reading) = &self.reading {
            match reading.try_recv() {
                Ok(found) => {
                    if let Some(found) = found {
                        self.receipts = found.receipts;
                        self.damaged = found.damaged;
                        self.files = found.files;
                    }
                    self.read = true;
                    self.reading = None;
                }
                Err(TryRecvError::Empty) => return,
                // It ended without an answer: what is shown stays.
                Err(TryRecvError::Disconnected) => {
                    self.read = true;
                    self.reading = None;
                }
            }
        }
        if self
            .read_at
            .is_none_or(|at| at.elapsed() > Duration::from_secs(5))
        {
            let (sender, receiver) = std::sync::mpsc::channel();
            let (dir, known) = (dir.to_path_buf(), self.files.clone());
            crate::gui_v2::backend::spawn_worker(move || {
                let _ = sender.send(read_receipts(&dir, &known));
            });
            self.reading = Some(receiver);
            self.read_at = Some(Instant::now());
        }
    }

    /// Whether the receipts were read, so that none shown means none there.
    pub(in crate::gui_v2) fn known(&self) -> bool {
        cfg!(test) || self.read
    }

    /// Whether the section has anything to list (History decides its
    /// "nothing yet" card from this before the section is drawn).
    pub(in crate::gui_v2) fn has_entries(&mut self) -> bool {
        if let Ok(dir) = default_title_receipt_dir() {
            self.refresh(&dir);
        }
        !self.receipts.is_empty() || self.damaged > 0
    }

    /// Draws the section; true once an Undo has changed the library.
    pub(in crate::gui_v2) fn show(&mut self, ui: &mut egui::Ui, database: Option<&Path>) -> bool {
        let Ok(dir) = default_title_receipt_dir() else {
            return false;
        };
        let mut changed = false;
        if let Some(receiver) = &self.undoing
            && let Ok(result) = receiver.try_recv()
        {
            let (id, result) = result;
            // Also when it stopped halfway: some titles are back.
            changed = result
                .as_ref()
                .err()
                .is_none_or(|why| why.contains("titles are put back"));
            self.notice = Some((id, result.unwrap_or_else(|why| why)));
            self.undoing = None;
            self.read_at = None;
        }
        self.refresh(&dir);
        if self.reading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if self.receipts.is_empty() && self.damaged == 0 {
            return changed;
        }
        ui.add_space(8.0);
        ui.heading("Library title changes");
        if self.damaged > 0 {
            ui.label(DAMAGED);
            if ui.button("Set it aside").clicked() {
                let words = match set_damaged_title_records_aside(&dir) {
                    Ok(_) => {
                        // The library is read again, and its titles with it.
                        changed = true;
                        "Set aside. The damaged record is kept beside the others.".to_string()
                    }
                    Err(why) => why,
                };
                self.notice = Some((String::new(), words));
                self.read_at = None;
            }
        }
        let rows = rows_shown(&self.receipts, self.show_all);
        let more = self.receipts.len() - rows.len();
        // An Undo says how it went below its own row: above the list it moved
        // every row down. Above only when it belongs to none of them.
        let of_a_row = |id: &str| rows.iter().any(|at| self.receipts[*at].id == id);
        if let Some((id, notice)) = &self.notice
            && !of_a_row(id)
        {
            ui.label(notice);
        }
        for at in rows {
            crate::gui_v2::history_still::mark(ui, ("title change", &self.receipts[at].id));
            self.row(ui, at, database);
            self.said_of(ui, at);
        }
        if more > 0
            && ui
                .button(format!("Show {more} older title changes"))
                .clicked()
        {
            self.show_all = true;
        }
        if self.undoing.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        changed
    }

    /// An Undo of titles is at work.
    pub(in crate::gui_v2) fn undoing(&self) -> bool {
        self.undoing.is_some()
    }

    /// The receipts last read, newest first.
    pub(in crate::gui_v2) fn receipts(&self) -> &[TitleReceipt] {
        &self.receipts
    }

    /// History is about to be opened for the change just made: read again and
    /// show the newest changes, wherever the page was left.
    pub(in crate::gui_v2) fn bring_up(&mut self) {
        self.read_at = None;
        self.bring_up = true;
    }

    pub(in crate::gui_v2) fn take_bring_up(&mut self) -> bool {
        std::mem::take(&mut self.bring_up)
    }

    /// One change among the newest, with what its Undo did.
    pub(in crate::gui_v2) fn show_one(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(at) = self.receipts.iter().position(|receipt| receipt.id == id) else {
            return;
        };
        self.row(ui, at, None);
        self.said_of(ui, at);
    }

    /// What the Undo of this change did, below its row.
    fn said_of(&self, ui: &mut egui::Ui, at: usize) {
        if let Some((undone, notice)) = &self.notice
            && self.receipts.get(at).is_some_and(|one| one.id == *undone)
        {
            ui.label(notice);
        }
    }

    /// The buttons come first, the words wrapped after them: a click on Undo
    /// and the one that confirms it are in the same place, however long the
    /// titles are.
    fn row(&mut self, ui: &mut egui::Ui, at: usize, database: Option<&Path>) {
        let Some(receipt) = self.receipts.get(at) else {
            return;
        };
        let id = receipt.id.clone();
        let count = receipt.changes.len();
        let undone = receipt.state == TitleState::Undone;
        let by_itself = receipt
            .automatic
            .as_ref()
            .map_or_else(String::new, |system| {
                format!(" by EmuWiz itself ({system})")
            });
        let first = receipt.changes.first().map_or_else(String::new, |c| {
            format!(": {} is now {}", c.old_title, c.new_title)
        });
        let words = format!(
            "{}: {count} library title{} changed{by_itself}{first}{}{}",
            crate::gui_v2::history_view::format_time(receipt.created_at_unix),
            if count == 1 { "" } else { "s" },
            if count > 1 { " and more" } else { "" },
            if undone { " (undone)" } else { "" }
        );
        let mut undo = false;
        ui.horizontal_top(|ui| {
            if undone {
                // Nothing left to undo.
            } else if self.confirm.as_ref() == Some(&id) {
                undo = ui.button("Yes, put the old titles back").clicked();
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            } else if ui
                .add_enabled(self.undoing.is_none(), egui::Button::new("Undo"))
                .clicked()
            {
                self.confirm = Some(id.clone());
            }
            ui.add(egui::Label::new(words).wrap());
        });
        if undo {
            self.start_undo(id, database);
        }
    }

    fn start_undo(&mut self, id: String, database: Option<&Path>) {
        let Ok(dir) = default_title_receipt_dir() else {
            return;
        };
        let database = database
            .map(Path::to_path_buf)
            .or_else(|| archivefs_core::default_database_path().ok());
        if let Some(database) = database {
            let (sender, receiver) = std::sync::mpsc::channel();
            crate::gui_v2::backend::spawn_worker(move || {
                let result = archivefs_core::Database::open_or_create(&database)
                    .map_err(|e| e.to_string())
                    .and_then(|mut db| db.undo_title_changes(&dir, &id))
                    .map(|done| {
                        let mut line = if done.restored == 1 {
                            "1 title put back.".to_string()
                        } else {
                            format!("{} titles put back.", done.restored)
                        };
                        if done.kept > 0 {
                            line += &if done.kept == 1 {
                                " 1 was changed again since and was left alone.".to_string()
                            } else {
                                format!(
                                    " {} were changed again since and were left alone.",
                                    done.kept
                                )
                            };
                        }
                        line
                    });
                let _ = sender.send((id, result));
            });
            self.undoing = Some(receiver);
            self.confirm = None;
        }
    }
}

#[cfg(test)]
mod own_title_tests {
    use super::*;

    #[test]
    fn titles_set_by_itself_are_told_and_offered_no_longer() {
        use archivefs_core::dat::rom_organisation::name_sources::ARCADE_SET_NAMED_ROW;
        let path = PathBuf::from("/g/arcade/madeup.zip");
        let game = |title: &str| RuleGame {
            path: path.clone(),
            title: title.into(),
            platform: "Arcade".into(),
        };
        let full = "Made Up Machine (World)";
        let receipt = |state, automatic: Option<&str>| TitleReceipt {
            id: "1".into(),
            created_at_unix: 1,
            state,
            automatic: automatic.map(str::to_owned),
            unfinished: false,
            changes: vec![archivefs_core::library_titles::TitleChange {
                archive_id: 1,
                path: path.clone(),
                old_title: "madeup".into(),
                old_search: "madeup".into(),
                new_title: full.into(),
                origin: TitleOrigin::SuggestedCatalogue("a list".into()),
            }],
        };
        let set = |receipt: TitleReceipt, title: &str| still_set(&[receipt], &[game(title)]).len();
        assert_eq!(set(receipt(TitleState::Applied, Some("Arcade")), full), 1);
        // Changed by the person since, put back, or asked for by the person.
        assert_eq!(set(receipt(TitleState::Applied, Some("Arcade")), "Mine"), 0);
        assert_eq!(set(receipt(TitleState::Undone, Some("Arcade")), full), 0);
        assert_eq!(set(receipt(TitleState::Applied, None), full), 0);

        // The list stood while the title was set: it offers it no longer.
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            ..Default::default()
        };
        state.rows = vec![RuleRow {
            source: path.clone(),
            title: "madeup".into(),
            current: "madeup.zip".into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: Some(CandidateName {
                stem: full.into(),
                label: "catalogue a list, by the set's name".into(),
                status: CandidateStatus::SuggestionOnly,
                audited: None,
                disc_tracks: Vec::new(),
            }),
            refusal: None,
            preview: Err(ARCADE_SET_NAMED_ROW.into()),
        }];
        assert!(better_title(&state, &state.rows[0]));
        state.titles_set_by_itself(&[game(full)]);
        assert_eq!(state.rows[0].title, full);
        assert!(!better_title(&state, &state.rows[0]));
        assert!(state.titles.set_by_itself.contains(&path));
        assert_eq!(set_by_itself_words(0), None);
        assert_eq!(
            set_by_itself_words(12_345).as_deref(),
            Some("12,345 titles were set by EmuWiz itself. Undo is in History.")
        );
    }

    #[test]
    fn a_receipt_still_applying_is_not_listed() {
        let receipt = |id: &str, state| TitleReceipt {
            id: id.to_owned(),
            created_at_unix: 1,
            state,
            automatic: None,
            unfinished: false,
            changes: Vec::new(),
        };
        let listed = listed_receipts(vec![
            receipt("a", TitleState::Applying),
            receipt("b", TitleState::Applied),
            receipt("c", TitleState::Undone),
        ]);
        let ids: Vec<&str> = listed.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["b", "c"]);
    }

    /// However many changes EmuWiz makes by itself, the person's own stay
    /// listed with their Undo; the older ones are one press away.
    #[test]
    fn changes_made_by_itself_never_push_the_person_s_own_off_the_page() {
        let receipt = |automatic: Option<&str>| TitleReceipt {
            id: String::new(),
            created_at_unix: 1,
            state: TitleState::Applied,
            automatic: automatic.map(str::to_owned),
            unfinished: false,
            changes: Vec::new(),
        };
        let mut all: Vec<TitleReceipt> = (0..50).map(|_| receipt(Some("Arcade"))).collect();
        all.extend((0..25).map(|_| receipt(None)));
        let shown = rows_shown(&all, false);
        assert_eq!(shown, (0..20).chain(50..70).collect::<Vec<_>>());
        assert_eq!(rows_shown(&all, true).len(), 75);
    }

    #[test]
    fn the_words_say_the_file_keeps_its_name() {
        assert!(OWN_TITLE_HOVER.contains("keeps its name"));
        assert_eq!(OWN_TITLE_BUTTON, "Give it a title yourself");
    }
}
