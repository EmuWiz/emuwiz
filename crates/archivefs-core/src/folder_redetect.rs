//! Looking again at games that have no system, when the platform list's
//! folder names change.
//!
//! A game with no system (or only a guess from its path) is looked at again
//! from its folder NAME when the platform list's folder names or the games
//! present have changed since the last look (one small query when neither
//! did), so a folder added to the list (`dragon-32-slash-64`) or to the
//! library is recognised without a rescan. It reads no game file and touches nothing the person
//! chose, identified by content or confirmed: only games with no system, or
//! with a guess from the path, can change. One Undo puts back everything set
//! since the last Undo.
//!
//! The folder name is a hint for the system, never a verified game.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::confirmed_folders as folders;
use crate::database::Database;
use crate::database::confirmed_folders::{BATCH_PAUSE, WRITE_BATCH};

const FILE_NAME: &str = "folder-name-systems.json";

/// What one look changed, kept so it can be undone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub items: Vec<Item>,
    /// Folders confirmed by themselves because their own name is the system's.
    #[serde(default)]
    pub folders: Vec<(PathBuf, String)>,
    /// Games those folder confirmations set.
    #[serde(default)]
    pub folder_games: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub archive_id: i64,
    pub platform: String,
    /// The system and source the game had before, if any.
    pub before: Option<(String, String)>,
}

/// Set when the window closes: the automatic passes stop between two write
/// steps, never inside one.
pub static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// The folder-name table the last look used.
    table: String,
    last: Batch,
    /// Folders confirmed by themselves once already. Each is done at most
    /// once, so a folder the person takes back is never confirmed again.
    #[serde(default)]
    auto_seen: Vec<PathBuf>,
    /// The list version and number of games the folder confirmations last ran
    /// for: when both are as now, opening the app costs one small query.
    #[serde(default)]
    confirmed_for: String,
    /// The last automatic confirmation was stopped between two steps: the
    /// next one finishes the folders it had begun.
    #[serde(default)]
    unfinished: bool,
    /// Folders the last automatic confirmation skipped because their drive
    /// was away, and the version it saw: while the version is the same and
    /// they are still away, opening the app costs one small query.
    #[serde(default)]
    away: Vec<PathBuf>,
    #[serde(default)]
    away_for: String,
}

fn record_path(database_path: &Path) -> PathBuf {
    database_path.with_file_name(FILE_NAME)
}

/// A fingerprint of every platform's folder names: it changes exactly when
/// the list a folder is recognised from changes, with nothing to bump by hand.
pub fn table_version() -> String {
    // FNV-1a over each platform id and its folder aliases, in list order.
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut feed = |text: &str| {
        for byte in text.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    for platform in crate::platform::PLATFORMS {
        feed(platform.id);
        for alias in platform.folder_aliases {
            feed(alias);
        }
    }
    format!("{hash:016x}")
}

/// The steps a look wrote since the record was last saved: one line per step
/// (a list of items), appended, so a look of many games does not rewrite the
/// whole record 600 times. Undo and the next load read them all.
fn steps_path(path: &Path) -> PathBuf {
    path.with_extension("steps")
}

fn database_error(error: impl std::fmt::Display) -> crate::ArchiveFsError {
    crate::ArchiveFsError::Database(error.to_string())
}

fn append_step(path: &Path, items: &[Item]) -> crate::Result<()> {
    use std::io::Write;
    let line = serde_json::to_string(items).map_err(database_error)?;
    let steps = steps_path(path);
    let created = !steps.exists();
    if !created {
        // A last line cut off by a crash was only planned (the library never
        // followed): it is cut away before the next step is appended, so two
        // steps never run together into one unreadable line. Only the file's
        // last byte is looked at; the whole file is read only when that is
        // not a line break (after a crash).
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&steps)
            .map_err(database_error)?;
        let length = file.metadata().map_err(database_error)?.len();
        let mut last = *b"\n";
        if length > 0 {
            file.seek(SeekFrom::Start(length - 1))
                .map_err(database_error)?;
            file.read_exact(&mut last).map_err(database_error)?;
        }
        if last[0] != b'\n' {
            file.seek(SeekFrom::Start(0)).map_err(database_error)?;
            let mut text = Vec::new();
            file.read_to_end(&mut text).map_err(database_error)?;
            let keep = text
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |index| index + 1);
            file.set_len(keep as u64).map_err(database_error)?;
            file.sync_data().map_err(database_error)?;
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&steps)
        .map_err(database_error)?;
    writeln!(file, "{line}").map_err(database_error)?;
    file.sync_data().map_err(database_error)?;
    if created && let Some(folder) = steps.parent() {
        // The new file's name is kept too, not only its content.
        std::fs::File::open(folder)
            .and_then(|folder| folder.sync_all())
            .map_err(database_error)?;
    }
    Ok(())
}

/// The record with the steps appended since it was saved. A missing steps file
/// is none, and so is a last line cut off by a crash (no line break at its
/// end); anything else unreadable is an error: nothing is done and nothing is
/// removed, as for an unreadable record.
fn load(path: &Path) -> crate::Result<Record> {
    let mut record = load_file(path)?;
    let steps = steps_path(path);
    let bytes = match std::fs::read(&steps) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(record),
        Err(error) => {
            return Err(database_error(format!(
                "the folder-name steps ({}) cannot be read: {error}",
                steps.display()
            )));
        }
    };
    // Judged line by line as bytes: a line cut in the middle of a character
    // is only a cut line, never a reason to call the whole file unreadable.
    let ends_cleanly = bytes.ends_with(b"\n");
    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    if ends_cleanly {
        lines.pop();
    }
    for (index, line) in lines.iter().enumerate() {
        match serde_json::from_slice::<Vec<Item>>(line) {
            Ok(items) => record.last.items.extend(items),
            Err(_) if index + 1 == lines.len() && !ends_cleanly => {}
            Err(error) => {
                return Err(database_error(format!(
                    "the folder-name steps ({}) have an unreadable line: {error}",
                    steps.display()
                )));
            }
        }
    }
    Ok(record)
}

/// The record, or nothing yet. A record that exists but cannot be read is an
/// error: nothing is done then, never started again from empty.
fn load_file(path: &Path) -> crate::Result<Record> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            crate::ArchiveFsError::Database(format!(
                "the folder-name record ({}) cannot be read: {error}",
                path.display()
            ))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Record::default()),
        Err(error) => Err(crate::ArchiveFsError::Database(format!(
            "the folder-name record ({}) cannot be read: {error}",
            path.display()
        ))),
    }
}

/// The list version with a fingerprint of the present games: a look runs again
/// when either changed (a new list, or a scan that added, removed, renamed or
/// moved games, even if their number is the same), and costs one query when
/// neither did.
fn fingerprint(database: &Database) -> crate::Result<String> {
    Ok(format!(
        "{}:{}",
        table_version(),
        database.present_archives_fingerprint()?
    ))
}

/// Whether a folder above `folder` is named for another system than
/// `platform`: the two disagree, so a person is asked.
fn above_names_another(folder: &Path, platform: &str) -> bool {
    folder.ancestors().skip(1).any(|above| {
        above
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .and_then(|name| crate::platform::detect::platform_for_folder_name(&name))
            .is_some_and(|other| other.id != platform)
    })
}

fn save(path: &Path, record: &Record) -> crate::Result<()> {
    let text = serde_json::to_string(record)
        .map_err(|error| crate::ArchiveFsError::Database(error.to_string()))?;
    crate::atomic_write_text(path, &text)?;
    // The steps are in the record now.
    match std::fs::remove_file(steps_path(path)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(crate::ArchiveFsError::Database(error.to_string()))
        }
        _ => Ok(()),
    }
}

/// What a look found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Looked {
    /// Games that now have the system their folder names.
    pub set: usize,
    /// Of those, how many only had a guess from their path before.
    pub replaced_guess: usize,
}

/// What a game's folder names say about its system: the one answer Detect
/// Systems and Identify Games both use. It reads no file. A name is a hint,
/// never a verified identity.
///
/// [`system_from_folder_name`] knows nothing of a folder the person confirmed
/// or of a stronger source (their choice, a header, a catalogue match): every
/// caller must check those first, and never let a folder name win over them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderNameSays {
    /// The nearest folder named for a system gives it (exact alias only).
    System(String),
    /// The names do not settle it; `reason` is one plain sentence.
    Ask { reason: String },
}

/// Names that are a place, a format or a collection, not a system.
const NOT_A_SYSTEM: &[&str] = &[
    "roms",
    "rom",
    "games",
    "game",
    "hacks",
    "hack",
    "ipf",
    "downloads",
    "misc",
    "other",
    "new",
    "backup",
    "tosec",
    "no-intro",
    "nointro",
];

/// Folder name -> system, or ask with the reason. The single rule for the
/// folder-name tier: exact alias in the platform list, nearest folder wins,
/// never a file ending alone.
#[must_use]
pub fn system_from_folder_name(path: &Path, source_root: &Path) -> FolderNameSays {
    if let Some((platform, _)) =
        crate::detect_platform_from_folder_alias_with_match(path, source_root)
    {
        return FolderNameSays::System(platform.to_string());
    }
    let nearest = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let reason = if NOT_A_SYSTEM.contains(&nearest.as_str()) || nearest.is_empty() {
        "This name does not say a system."
    } else {
        "No system in the list goes by this folder's name."
    };
    FolderNameSays::Ask {
        reason: reason.into(),
    }
}

/// The games with no system, or a guess from the path, and the system their
/// folder name gives. Read-only; reads no game file.
pub fn from_folder_names(
    database: &Database,
    beside: &Path,
    rules: &[folders::Rule],
) -> crate::Result<Vec<(i64, String)>> {
    let mut found = Vec::new();
    let all = database.all_folder_games()?;
    // Old records of a removed folder are not games: the shared rule leaves
    // them out here as it does everywhere else.
    let old =
        crate::unsystemed_folders::old_records(database, beside, &all.iter().collect::<Vec<_>>())?;
    for game in all {
        if old.contains(&game.archive_id) {
            continue;
        }
        // A folder the person confirmed is theirs, whatever its name says.
        if folders::nearest(rules, &game.path).is_some() {
            continue;
        }
        let FolderNameSays::System(platform) =
            system_from_folder_name(&game.path, &game.source_root)
        else {
            continue;
        };
        let open = match &game.current {
            None => true,
            Some((current, source)) => {
                source == crate::unsystemed_folders::GUESS_SOURCE
                    || (source == "folder_alias" && *current != platform)
                    // An earlier extension or header guess (a Mega Drive label
                    // from a `SEGA` header, N64 for an Aleck 64 `.z64`) under a
                    // folder that names a system the registry holds by name
                    // alone. Verified, confirmed and chosen systems never
                    // match: only this detector source.
                    || (source == "registry_detector"
                        && *current != platform
                        && crate::package_listing::is_name_only(&platform))
            }
        };
        if open {
            found.push((game.archive_id, platform.to_string()));
        }
    }
    Ok(found)
}

/// Looks again, but only when the folder-name table differs from the one the
/// last look used. `None` means nothing was due.
pub fn look_again_if_due(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
) -> crate::Result<Option<Looked>> {
    look_again_stoppable(database, database_path, store, &|| false)
}

/// [`look_again_if_due`] in short steps of [`WRITE_BATCH`] games, each complete
/// in itself and kept in the record before the next. `stop` is asked between
/// two steps (the window closing): the rest follows at the next start, and a
/// game already set is not written again.
pub fn look_again_stoppable(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
    stop: &dyn Fn() -> bool,
) -> crate::Result<Option<Looked>> {
    // An archive mounted again since: the folder confirmed in it is in use
    // again without asking, once its files prove it is the same.
    match folders::renew_proven(store) {
        Ok(renewed) if !renewed.is_empty() => {
            folders::apply(database, store)?;
        }
        Ok(_) => {}
        Err(error) => log::warn!("confirmed folders were not looked at again: {error}"),
    }
    let path = record_path(database_path);
    let mut record = load(&path)?;
    let version = fingerprint(database)?;
    if record.table == version {
        return Ok(None);
    }
    let rules = folders::load(store)?.rules;
    let names = from_folder_names(database, database_path, &rules)?;
    let mut looked = Looked {
        set: 0,
        replaced_guess: 0,
    };
    let mut pending: Vec<Item> = Vec::new();
    for (index, step) in names.chunks(WRITE_BATCH).enumerate() {
        if stop() {
            // What was set is in the record; the table stays as it was, so
            // the next start looks again and only writes what is left.
            return Ok(Some(looked));
        }
        if index > 0 {
            std::thread::sleep(BATCH_PAUSE);
        }
        // The step is written to the record first, with what each game had,
        // then to the library: a crash between the two leaves a record that
        // names games not yet changed, and Undo only touches games that really
        // have the planned system from this source now. The one Undo takes
        // back everything set since the last Undo, so earlier runs are added
        // to, never replaced.
        let planned: Vec<Item> = database
            .plan_from_folder_names(step)?
            .into_iter()
            .map(|(archive_id, platform, before)| Item {
                archive_id,
                platform,
                before,
            })
            .collect();
        append_step(&path, &planned)?;
        pending.extend(planned);
        let done = database.set_from_folder_names(step)?;
        looked.set += done.len();
        looked.replaced_guess += done
            .iter()
            .filter(|(_, _, before)| before.is_some())
            .count();
    }
    record.last.items.extend(pending);
    record.table = version;
    save(&path, &record)?;
    Ok(Some(looked))
}

/// Systems whose discs share a format with another system (Xbox and Xbox 360
/// both use XDVDFS), where a confirmed folder would vouch for a disc's
/// identity. A folder name never does that on its own: these always ask.
const NEVER_BY_NAME: &[&str] = &["Xbox", "Xbox360", "PC"];

/// What confirming the folders whose own name is the system's did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoConfirmed {
    pub folders: usize,
    pub games: usize,
    /// Folders left out because EmuWiz cannot keep a rule for them (a name it
    /// cannot store); they stay as questions.
    pub left_out: Vec<PathBuf>,
}

/// Whether a rule for `folder` can be kept: its name must be text, because the
/// rule files store names as text. (A folder that cannot be reached is a
/// different case: it is looked at again later.)
fn can_keep_a_rule_for(folder: &Path) -> bool {
    folder.to_str().is_some()
}

/// A system folder that is a link to another place (a system moved to
/// another drive, with a link left in its place). A confirmed folder is tied
/// to the folder itself (its drive and identity), which a link is not, so
/// such a folder is left out of confirming by name and named, never a reason
/// for every other folder to fail. Its games keep the system the scan gave
/// them from the folder's name.
fn is_a_link(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Confirms, once each, the folders whose own name is the system's name
/// (`.../amiga` for Amiga) and where every game agrees, so they are not asked
/// about. Confirming never changes a game that stronger evidence or the
/// person put on another system, nor a file the system does not use, so those
/// do not make a folder ask. A different system in a subfolder, a folder that
/// cannot be reached now, and the systems in `NEVER_BY_NAME` still ask. The
/// one Undo is [`undo`]; a folder taken back is never confirmed again.
pub fn confirm_named_folders(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
) -> crate::Result<Option<AutoConfirmed>> {
    confirm_named_stoppable(
        database,
        database_path,
        store,
        &std::sync::atomic::AtomicBool::new(false),
    )
}

/// [`confirm_named_folders`] that stops between two write steps when `stop` is
/// set. What was written stays (and stays undoable); the next call finishes
/// the folders it had begun and writes nothing twice.
pub fn confirm_named_stoppable(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
    stop: &std::sync::atomic::AtomicBool,
) -> crate::Result<Option<AutoConfirmed>> {
    confirm_named_watched(database, database_path, store, stop, &mut |_| {})
}

/// [`confirm_named_stoppable`] that reports after every write step.
pub fn confirm_named_watched(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
    stop: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(folders::ConfirmProgress),
) -> crate::Result<Option<AutoConfirmed>> {
    let path = record_path(database_path);
    let mut record = load(&path)?;
    let version = fingerprint(database)?;
    if record.unfinished {
        // Finish what a stopped run had begun: rows already set are skipped.
        let rest = folders::apply_stoppable(database, store, stop)?;
        if rest.cancelled {
            return Ok(None);
        }
        // A folder that was away is not done: it comes again at the next start.
        record.unfinished = rest
            .inactive
            .iter()
            .any(|(away, _)| record.last.folders.iter().any(|(done, _)| done == away));
        save(&path, &record)?;
    }
    if record.confirmed_for == version {
        return Ok(None);
    }
    // Nothing changed but folders whose drive was away: one small look at
    // those drives instead of reading every folder again.
    if !record.away.is_empty()
        && record.away_for == version
        && record.away.iter().all(|folder| {
            !matches!(
                folders::reach(&crate::source_availability::SourceProber::live(), folder),
                folders::Reach::Reachable
            )
        })
    {
        return Ok(None);
    }
    let mut wanted: Vec<(PathBuf, String)> = Vec::new();
    let mut left_out: Vec<PathBuf> = Vec::new();
    // A folder that was only skipped because its drive is away is looked at
    // again; the record is not marked done then.
    let mut away = false;
    let mut skipped_away: Vec<PathBuf> = Vec::new();
    for candidate in folders::preview(database, store)? {
        let named_by_itself = candidate
            .folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .and_then(|name| crate::platform::detect::platform_for_folder_name(&name))
            .is_some_and(|platform| platform.id == candidate.platform);
        if !named_by_itself
            || candidate.games == 0
            || candidate.mixed > 0
            || candidate.own_folder > 0
            || candidate.replaced > 0
            || NEVER_BY_NAME.contains(&candidate.platform.as_str())
            || candidate.already_confirmed
            || record.auto_seen.contains(&candidate.folder)
            || above_names_another(&candidate.folder, &candidate.platform)
        {
            continue;
        }
        if !candidate.reachable() {
            away = true;
            skipped_away.push(candidate.folder);
            continue;
        }
        if !can_keep_a_rule_for(&candidate.folder) || is_a_link(&candidate.folder) {
            left_out.push(candidate.folder);
            continue;
        }
        wanted.push((candidate.folder, candidate.platform));
    }
    if !away {
        record.confirmed_for.clone_from(&version);
        record.away.clear();
    } else {
        record.away = skipped_away.clone();
        record.away_for.clone_from(&version);
    }
    // Folders EmuWiz cannot keep a rule for are named, even when they are the
    // only ones: never forgotten silently.
    let only_left_out = || {
        (!left_out.is_empty()).then(|| AutoConfirmed {
            folders: 0,
            games: 0,
            left_out: left_out.clone(),
        })
    };
    if wanted.is_empty() {
        save(&path, &record)?;
        return Ok(only_left_out());
    }
    // One write for all of them, in batches.
    let applied = folders::confirm_by_name_stoppable(database, store, &wanted, stop, progress)?;
    if applied.cancelled {
        // Stopped between two steps: the folders are kept as begun (Undo
        // covers them) and the next start finishes them.
        record
            .auto_seen
            .extend(wanted.iter().map(|(folder, _)| folder.clone()));
        record.last.folders.extend(wanted);
        record.last.folder_games += applied.confirmed;
        record.unfinished = true;
        save(&path, &record)?;
        return Ok(None);
    }
    // A folder that was away is not done: it is looked at again later.
    let done: Vec<(PathBuf, String)> = wanted
        .into_iter()
        .filter(|(folder, _)| !applied.inactive.iter().any(|(away, _)| away == folder))
        .collect();
    record
        .auto_seen
        .extend(done.iter().map(|(folder, _)| folder.clone()));
    if done.is_empty() {
        save(&path, &record)?;
        return Ok(only_left_out());
    }
    let result = AutoConfirmed {
        folders: done.len(),
        games: applied.confirmed,
        left_out,
    };
    record.last.folders.extend(done);
    record.last.folder_games += applied.confirmed;
    save(&path, &record)?;
    Ok(Some(result))
}

/// How many games the last look and the last folder confirmations set, which
/// [`undo`] can still take back.
pub fn undoable(database: &Database, database_path: &Path) -> usize {
    let Ok(record) = load(&record_path(database_path)) else {
        return 0;
    };
    changes_now(database, &record).unwrap_or(0)
}

/// How many distinct games Undo would change now (a game a look set and a
/// folder confirmation then confirmed is one game, not two).
fn changes_now(database: &Database, record: &Record) -> crate::Result<usize> {
    let items: Vec<(i64, String)> = record
        .last
        .items
        .iter()
        .map(|item| (item.archive_id, item.platform.clone()))
        .collect();
    database.count_folder_name_changes(&items)
}

/// Leaves `folder` as a question for the person: the automatic pass never
/// confirms it from its name (as for a folder taken back with Undo). For a
/// test or a person who wants to be asked about one folder.
pub fn keep_asking_about(database_path: &Path, folder: &Path) -> crate::Result<()> {
    let path = record_path(database_path);
    let mut record = load(&path)?;
    if !record.auto_seen.iter().any(|seen| seen == folder) {
        record.auto_seen.push(folder.to_path_buf());
    }
    save(&path, &record)
}

/// What an Undo did: how many games went back and how many it could not take
/// back (still as the look left them). A partly finished Undo is never
/// reported as complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Undone {
    pub back: usize,
    pub left: usize,
}

/// [`undo_counted`], the number that went back.
pub fn undo(database: &mut Database, database_path: &Path, store: &Path) -> crate::Result<usize> {
    undo_counted(database, database_path, store).map(|done| done.back)
}

/// Takes the last look back, and the folders confirmed by themselves. A game
/// changed since (chosen, identified or confirmed) is left as it is. Counts
/// again after the write, so what went back is what was really taken back.
pub fn undo_counted(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
) -> crate::Result<Undone> {
    let path = record_path(database_path);
    let mut record = load(&path)?;
    // What the button promised, counted once before anything changes.
    let changing = changes_now(database, &record)?;
    let mut restored = 0;
    // Only folders still confirmed by name for the same system: one the
    // person has confirmed or taken back since is theirs, and stays.
    let rules = folders::load(store)?.rules;
    let names: Vec<PathBuf> = record
        .last
        .folders
        .iter()
        .filter(|(folder, platform)| {
            rules
                .iter()
                .any(|rule| &rule.folder == folder && rule.by_name && &rule.platform == platform)
        })
        .map(|(folder, _)| folder.clone())
        .collect();
    if !names.is_empty() {
        restored += folders::undo(database, store, &names)?;
    }
    let items: Vec<crate::database::confirmed_folders::FolderNameChange> = record
        .last
        .items
        .iter()
        .map(|item| (item.archive_id, item.platform.clone(), item.before.clone()))
        .collect();
    restored += database.restore_before_folder_names(&items)?;
    // Counted again with the same record: what is still as the look left it.
    let left = changes_now(database, &record)?;
    if left == 0 {
        record.last = Batch::default();
    }
    save(&path, &record)?;
    log::info!("folder-name Undo: {changing} games promised, {restored} writes, {left} left");
    Ok(Undone {
        back: changing.saturating_sub(left),
        left,
    })
}

#[cfg(test)]
#[path = "folder_redetect_tests.rs"]
mod tests;
