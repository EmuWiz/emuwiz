//! The whole request behind one press of Rename: every game the person
//! approved, with its old and new name, written down before the first file
//! moves. A rename runs in parts (one journal each); a run that stops leaves
//! the later parts without any journal, so only this record knows them.
//!
//! With it an interrupted rename can be finished instead of undone:
//!
//! 1. each stopped part is settled from its journal and the disk. A game
//!    caught in the middle (moved, its save not yet) is put back whole by the
//!    ordinary Undo of just that game; every finished game keeps its new name;
//! 2. every game still to do is checked again from the beginning, exactly as
//!    a new rename checks it, and must still be the file, and get the name,
//!    that was approved;
//! 3. those games are renamed as further parts of the same bulk rename, so
//!    one Undo in History still puts everything back.
//!
//! Nothing here renames by itself. The record is a list of wishes, never
//! evidence: what happened is read from the sealed journals and the disk.
use super::game_rename::{
    GameRenamePreview, RENAME_GROUP_KEY, RenameGroup, RetroArchSaveLocations, game_key_of,
    moved_nothing,
};
use super::playlist_follow;
use crate::dat::rename_apply::model::{
    EntryState, ObjectIdentity, RECREATE_SOURCE_DIR_KEY, TransactionEntry, TransactionState,
};
use crate::dat::rename_apply::{RenameTransaction, journal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const VERSION: u32 = 1;
/// The plan generation of every rename from the Rename Games page.
const GENERATION: u64 = 1;

/// How a game was to be renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    File,
    /// The game's own folder is renamed with it.
    Folder,
    /// A multi-disc set, named by its top sheet.
    DiscSet,
}

/// What was decided about a game that is not simply waiting for its rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settled {
    /// The person chose to go on without it; why it could not be renamed.
    LeftOut(String),
    /// It already has its new name, though not by this rename.
    AlreadyNamed,
}

/// One approved game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedGame {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub kind: RequestKind,
    #[serde(default)]
    pub keep_title: bool,
    /// The file that was approved, to know it again.
    #[serde(default)]
    pub identity: Option<ObjectIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<Settled>,
}

/// The whole request. `id` is the group id its parts carry in their journals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkRequest {
    pub version: u32,
    pub id: String,
    pub created_at_unix: u64,
    pub games: Vec<RequestedGame>,
    /// Undone, or left as it is by choice: never offered again.
    #[serde(default)]
    pub closed: bool,
    /// Rebuilt from the journals of an EmuWiz that did not keep requests yet:
    /// how many more games that rename had, which nothing names any more.
    #[serde(default)]
    pub unknown_games: usize,
}

/// Where the requests for `journal_dir` live: a folder beside it, so journal
/// readers never see them.
pub fn request_folder(journal_dir: &Path) -> PathBuf {
    let name = journal_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".into());
    journal_dir.with_file_name(format!("{name}-bulk-requests"))
}

fn request_path(journal_dir: &Path, id: &str) -> Option<PathBuf> {
    let safe = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    safe.then(|| request_folder(journal_dir).join(format!("{id}.json")))
}

/// A new id for one press of Rename.
pub fn new_request_id() -> String {
    format!(
        "bulk-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    )
}

impl BulkRequest {
    /// The request for exactly the previews the person approved.
    pub fn new(id: String, previews: &[GameRenamePreview]) -> Self {
        let games = previews
            .iter()
            .map(|preview| {
                let own = preview
                    .plan
                    .entries
                    .iter()
                    .find(|entry| entry.source_path == preview.source);
                RequestedGame {
                    source: preview.source.clone(),
                    destination: preview.destination.clone(),
                    kind: match (&preview.folder, &preview.disc_set) {
                        (Some(_), _) => RequestKind::Folder,
                        (None, Some(_)) => RequestKind::DiscSet,
                        (None, None) => RequestKind::File,
                    },
                    keep_title: own
                        .and_then(|entry| entry.catalogue_binding.as_ref())
                        .is_some_and(keeps_title),
                    identity: own.and_then(|entry| entry.source_identity.clone()),
                    settled: None,
                }
            })
            .collect();
        Self {
            version: VERSION,
            id,
            created_at_unix: crate::dat::sources::now_unix(),
            games,
            closed: false,
            unknown_games: 0,
        }
    }

    /// Writes the request durably, replacing the earlier one whole.
    pub fn save(&self, journal_dir: &Path) -> Result<(), String> {
        let path =
            request_path(journal_dir, &self.id).ok_or("the rename's id cannot name a file")?;
        std::fs::create_dir_all(request_folder(journal_dir)).map_err(|error| error.to_string())?;
        let text = serde_json::to_string(self).map_err(|error| error.to_string())?;
        crate::atomic_write_text(&path, &text).map_err(|error| error.to_string())
    }

    fn load(path: &Path) -> Option<Self> {
        let request: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (request.version == VERSION
            && path.file_stem().and_then(|stem| stem.to_str()) == Some(request.id.as_str()))
        .then_some(request)
    }

    /// Goes on without these games; each keeps its old name and its reason.
    pub fn leave_out(&mut self, problems: &[Problem]) {
        let why: HashMap<&Path, &str> = problems
            .iter()
            .map(|problem| (problem.game.as_path(), problem.why.as_str()))
            .collect();
        for game in &mut self.games {
            if let Some(why) = why.get(game.source.as_path()) {
                game.settled = Some(Settled::LeftOut((*why).to_string()));
            }
        }
    }
}

fn keeps_title(binding: &serde_json::Value) -> bool {
    binding.get("keep_title").and_then(|value| value.as_bool()) == Some(true)
}

/// The id of the request a journal belongs to. Unlike
/// [`super::game_rename::rename_group_of`] it also answers for a rename that
/// had only one part.
pub fn request_id_of(transaction: &RenameTransaction) -> Option<String> {
    transaction
        .entries
        .first()?
        .unknown
        .get(RENAME_GROUP_KEY)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

fn group_in(transaction: &RenameTransaction) -> Option<RenameGroup> {
    serde_json::from_value(
        transaction
            .entries
            .first()?
            .unknown
            .get(RENAME_GROUP_KEY)?
            .clone(),
    )
    .ok()
}

fn parts_of<'a>(id: &str, journals: &'a [RenameTransaction]) -> Vec<&'a RenameTransaction> {
    journals
        .iter()
        .filter(|journal| request_id_of(journal).as_deref() == Some(id))
        .collect()
}

/// A rename that is not finished, as the journals tell it (the disk is asked
/// only when the person chooses what to do).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    pub id: String,
    pub created_at_unix: u64,
    /// Games in the whole request.
    pub total: usize,
    /// Games recorded with their new names.
    pub renamed: usize,
    /// Games still to rename (one caught in the middle counts here).
    pub left: usize,
    /// Games the person went on without, with why.
    pub left_out: Vec<(PathBuf, String)>,
    pub unknown_games: usize,
    /// A part's record was not ended: its games are held until it is, also
    /// when each of them already has its new name.
    pub unsettled: bool,
    /// The journals of its parts.
    pub parts: Vec<String>,
}

/// Games recorded as renamed in these parts, by old path.
fn renamed_games(parts: &[&RenameTransaction]) -> BTreeSet<PathBuf> {
    parts
        .iter()
        .flat_map(|part| part.entries.iter())
        .filter(|entry| entry.state == EntryState::Applied && !is_save(entry))
        .map(|entry| entry.source_path.clone())
        .collect()
}

impl OpenRequest {
    /// Whether anything is left to do or to decide.
    fn is_open(&self) -> bool {
        self.left > 0 || self.unsettled || !self.left_out.is_empty()
    }

    /// Whether Resume has something to finish.
    pub fn can_resume(&self) -> bool {
        self.left > 0 || self.unsettled
    }
}

fn describe(request: &BulkRequest, parts: &[&RenameTransaction]) -> OpenRequest {
    let done = renamed_games(parts);
    let mut open = OpenRequest {
        id: request.id.clone(),
        created_at_unix: request.created_at_unix,
        total: request.games.len() + request.unknown_games,
        renamed: 0,
        left: 0,
        left_out: Vec::new(),
        unknown_games: request.unknown_games,
        unsettled: parts.iter().any(|part| needs_settling(part)),
        parts: parts
            .iter()
            .map(|part| part.transaction_id.clone())
            .collect(),
    };
    for game in &request.games {
        match &game.settled {
            _ if done.contains(&game.source) => open.renamed += 1,
            Some(Settled::AlreadyNamed) => open.renamed += 1,
            Some(Settled::LeftOut(why)) => open.left_out.push((game.source.clone(), why.clone())),
            None => open.left += 1,
        }
    }
    open
}

/// Whether a run of this request, or of one of its parts, goes on now, here
/// or in another window.
fn running(journal_dir: &Path, id: &str, parts: &[&RenameTransaction]) -> bool {
    std::iter::once(id)
        .chain(parts.iter().map(|part| part.transaction_id.as_str()))
        .any(|id| {
            journal::is_transaction_live(journal_dir, id)
                || journal::running_elsewhere(journal_dir, id)
        })
}

/// Every unfinished request, newest first, against the journals just read.
/// None that runs now, was undone, or was left as it is by choice. A rename
/// an earlier EmuWiz left part-way, which kept no request, is included as far
/// as its journals name its games.
pub fn open_requests(journal_dir: &Path, journals: &[RenameTransaction]) -> Vec<OpenRequest> {
    let mut found = Vec::new();
    let mut known = BTreeSet::new();
    for entry in std::fs::read_dir(request_folder(journal_dir))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        if let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) {
            known.insert(id.to_string());
        }
        let Some(request) = BulkRequest::load(&path).filter(|request| !request.closed) else {
            continue;
        };
        let parts = parts_of(&request.id, journals);
        if running(journal_dir, &request.id, &parts) {
            continue;
        }
        let open = describe(&request, &parts);
        if open.is_open() {
            found.push(open);
        }
    }
    let mut told = BTreeSet::new();
    for transaction in journals {
        let Some(request) = rebuilt(transaction, journals) else {
            continue;
        };
        if known.contains(&request.id) || !told.insert(request.id.clone()) {
            continue;
        }
        let mut parts = parts_of(&request.id, journals);
        if parts.is_empty() {
            parts.push(transaction);
        }
        if !running(journal_dir, &request.id, &parts) {
            found.push(describe(&request, &parts));
        }
    }
    found.sort_by(|a, b| (b.created_at_unix, &b.id).cmp(&(a.created_at_unix, &a.id)));
    found
}

/// The request of a rename that an EmuWiz without requests left part-way, as
/// its journals name it: only the parts that had started.
fn rebuilt(transaction: &RenameTransaction, journals: &[RenameTransaction]) -> Option<BulkRequest> {
    // An Undo that was cut short is finished as an Undo, never resumed.
    let stopped = |part: &RenameTransaction| {
        matches!(
            part.state,
            TransactionState::Applying | TransactionState::ApplyFailed
        ) && part.recovery_resolution.is_none()
            && !moved_nothing(part)
            && super::game_rename::is_rename_in_place(part)
    };
    if !stopped(transaction) {
        return None;
    }
    let group = group_in(transaction);
    let id = match &group {
        Some(group) => group.id.clone(),
        // A rename of one part had no group: named after its journal.
        None => format!("bulk-of-{}", transaction.transaction_id),
    };
    let mut parts = parts_of(&id, journals);
    if parts.is_empty() {
        parts.push(transaction);
    }
    if parts.iter().any(|part| {
        matches!(
            part.state,
            TransactionState::RollingBack
                | TransactionState::RolledBack
                | TransactionState::RollbackFailed
        )
    }) {
        return None;
    }
    let games: Vec<RequestedGame> = parts
        .iter()
        .flat_map(|part| part.entries.iter())
        .filter(|entry| !is_save(entry) && game_key_of(entry) == entry.source_path)
        .map(|entry| RequestedGame {
            source: entry.source_path.clone(),
            destination: entry.destination_path.clone(),
            kind: if entry.unknown.contains_key(RECREATE_SOURCE_DIR_KEY) {
                RequestKind::Folder
            } else if super::disc_sets::sheet_kind(&entry.source_path).is_some() {
                RequestKind::DiscSet
            } else {
                RequestKind::File
            },
            keep_title: entry
                .unknown
                .get("organisation_catalogue_v1")
                .is_some_and(keeps_title),
            identity: Some(entry.identity.clone()),
            settled: None,
        })
        .collect();
    let unknown_games = group.map_or(0, |group| group.games.saturating_sub(games.len()));
    Some(BulkRequest {
        version: VERSION,
        id,
        created_at_unix: parts.iter().map(|part| part.created_at_unix).min()?,
        games,
        closed: false,
        unknown_games,
    })
}

fn is_save(entry: &TransactionEntry) -> bool {
    entry
        .unknown
        .contains_key(super::game_rename::SAVE_ENTRY_KEY)
}

/// An Undo of `transaction` begins: its request is not offered for finishing
/// any more. Written first, so an Undo that is itself cut short is never
/// mistaken for a rename to finish. Returns the request, still open, when it
/// was; `None` while its own run goes on (that run is putting a part back).
pub(super) fn close_for_undo(
    journal_dir: &Path,
    transaction: &RenameTransaction,
) -> Option<BulkRequest> {
    let id = request_id_of(transaction)?;
    if journal::is_transaction_live(journal_dir, &id) {
        return None;
    }
    let mut request = BulkRequest::load(&request_path(journal_dir, &id)?)?;
    if request.closed {
        return None;
    }
    request.closed = true;
    request.save(journal_dir).ok()?;
    request.closed = false;
    Some(request)
}

/// The games of a request recorded with their new names now.
fn recorded_as_renamed(journal_dir: &Path, id: &str) -> BTreeSet<PathBuf> {
    let (journals, _) = journal::list_journals(journal_dir);
    renamed_games(&parts_of(id, &journals))
}

/// The run of a request ended. `kept` are games whose files keep their names
/// by rule (a 7z or RAR): nothing is owed to them. The request is taken away
/// once nothing is left to do, and for a single game that was simply refused
/// (nothing began, so there is nothing to finish); otherwise it stays, so its
/// games can be taken up again.
pub fn run_ended(journal_dir: &Path, id: &str, kept: &[PathBuf]) {
    let Some(path) = request_path(journal_dir, id) else {
        return;
    };
    let Some(mut request) = BulkRequest::load(&path) else {
        return;
    };
    let before = request.games.len();
    request.games.retain(|game| !kept.contains(&game.source));
    let (journals, _) = journal::list_journals(journal_dir);
    let parts = parts_of(id, &journals);
    let open = describe(&request, &parts);
    let refused_alone = request.games.len() == 1
        && open.renamed == 0
        && parts.iter().all(|part| moved_nothing(part));
    if !open.is_open() || refused_alone {
        let _ = std::fs::remove_file(path);
    } else if request.games.len() != before {
        let _ = request.save(journal_dir);
    }
}

/// A game that cannot be renamed now, and why, in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub game: PathBuf,
    pub why: String,
}

/// An unfinished rename, settled and checked, ready to go on.
#[derive(Debug)]
pub struct Ready {
    pub request: BulkRequest,
    /// The games to rename now, each checked again from the beginning.
    pub previews: Vec<GameRenamePreview>,
    /// The games that cannot be renamed now.
    pub problems: Vec<Problem>,
    /// Games that already have their new names.
    pub renamed: usize,
    /// The number of the last part so far; new parts go on from it.
    pub last_part: usize,
    /// What the lists and artwork of the stopped parts did, if anything.
    pub followed: Option<String>,
}

/// Which games of an unfinished rename to take up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeUp {
    /// Every game still waiting.
    Waiting,
    /// Those, and the games left out earlier.
    LeftOutToo,
    /// None: only settle what stopped, so the names stay as they are now.
    Nothing,
}

/// Settles the stopped parts of request `id` from their journals and the
/// disk, and checks every game that is still to do. Renames nothing forward;
/// a game caught in the middle is put back whole. Safe to run again at any
/// point, after a crash inside it too: every step looks at what is there.
///
/// The caller holds [`journal::mark_transaction_live`] for the request.
pub fn settle_and_check(
    database: &crate::Database,
    journal_dir: &Path,
    id: &str,
    save_locations: &RetroArchSaveLocations,
    home: Option<&Path>,
    take_up: TakeUp,
) -> Result<Ready, String> {
    let (journals, problems) = journal::list_journals(journal_dir);
    if let Some(problem) = problems.first() {
        return Err(format!(
            "History could not be read completely ({problem}), so this rename was not taken up. Nothing was changed."
        ));
    }
    let path = request_path(journal_dir, id)
        .ok_or("This rename's record has no usable name. Nothing was changed.")?;
    let mut request = match BulkRequest::load(&path) {
        Some(request) if request.closed => {
            return Err("This rename was undone or closed meanwhile. Nothing was changed.".into());
        }
        Some(request) => request,
        None => journals
            .iter()
            .filter_map(|transaction| rebuilt(transaction, &journals))
            .find(|request| request.id == id)
            .ok_or("This rename's record is no longer there. Nothing was changed.")?,
    };
    // On record before anything is settled, so the next look finds the same.
    request
        .save(journal_dir)
        .map_err(|why| format!("EmuWiz could not write down this rename ({why}), so it was not taken up. Nothing was changed."))?;

    // The parts, numbered as they ran.
    let mut parts: Vec<(String, usize)> = parts_of(id, &journals)
        .iter()
        .map(|part| {
            (
                part.transaction_id.clone(),
                group_in(part).map_or(1, |group| group.step),
            )
        })
        .collect();
    if parts.is_empty()
        && let Some(own) = id.strip_prefix("bulk-of-")
        && journals.iter().any(|j| j.transaction_id == own)
    {
        parts.push((own.to_string(), 1));
    }
    let last_part = parts.iter().map(|(_, step)| *step).max().unwrap_or(0);
    let total = request.games.len() + request.unknown_games;
    let mut settled = Vec::new();
    for (part, step) in &parts {
        let group = RenameGroup {
            id: id.to_string(),
            step: *step,
            // One Undo covers every part, also of a rename that had only one
            // until now.
            of: last_part + 1,
            games: total,
        };
        if settle_part(database, journal_dir, part, &group, home)? {
            settled.push(part.clone());
        }
    }
    let followed = (!settled.is_empty())
        .then(|| playlist_follow::finish_follows(home, journal_dir, Some(&settled)))
        .flatten();

    let done = recorded_as_renamed(journal_dir, id);
    if take_up == TakeUp::LeftOutToo {
        for game in &mut request.games {
            if matches!(game.settled, Some(Settled::LeftOut(_))) {
                game.settled = None;
            }
        }
    }
    let mut ready = Ready {
        renamed: 0,
        previews: Vec::new(),
        problems: Vec::new(),
        last_part,
        followed,
        request,
    };
    if take_up != TakeUp::Nothing {
        let mut check = || {
            let mut taken = BTreeSet::new();
            let mut previews = Vec::new();
            let mut problems = Vec::new();
            let mut already = Vec::new();
            for game in &ready.request.games {
                if game.settled.is_some() || done.contains(&game.source) {
                    continue;
                }
                match check_game(database, journal_dir, game, save_locations) {
                    Ok(Some(preview)) if taken.insert(preview.destination.clone()) => {
                        previews.push(preview)
                    }
                    Ok(Some(_)) => problems.push(Problem {
                        game: game.source.clone(),
                        why: "another game of this rename would get the same name".into(),
                    }),
                    Ok(None) => already.push(game.source.clone()),
                    Err(why) => problems.push(Problem {
                        game: game.source.clone(),
                        why,
                    }),
                }
            }
            (previews, problems, already)
        };
        let (previews, problems, already) =
            match database.with_path_lookup(|| super::run_cache::scoped(&mut check)) {
                Ok(checked) => checked,
                Err(_) => super::run_cache::scoped(&mut check),
            };
        for game in &mut ready.request.games {
            if already.contains(&game.source) {
                game.settled = Some(Settled::AlreadyNamed);
            }
        }
        ready.previews = previews;
        ready.problems = problems;
    }
    ready.renamed = describe(&ready.request, &[]).renamed
        + ready
            .request
            .games
            .iter()
            .filter(|game| done.contains(&game.source))
            .count();
    ready.request.save(journal_dir).map_err(|why| {
        format!("EmuWiz could not write down this rename ({why}), so no further game was renamed.")
    })?;
    Ok(ready)
}

/// The same file as was approved: a drive may have got another number since
/// (a restart), so that alone is no difference.
fn same_file(approved: &ObjectIdentity, now: &ObjectIdentity) -> bool {
    #[cfg(unix)]
    let same_object = approved.ino == now.ino;
    #[cfg(not(unix))]
    let same_object = true;
    same_object
        && approved.size_bytes == now.size_bytes
        && approved.modified_unix == now.modified_unix
}

/// Checks one waiting game from the beginning. `None`: it already has its new
/// name.
fn check_game(
    database: &crate::Database,
    journal_dir: &Path,
    game: &RequestedGame,
    save_locations: &RetroArchSaveLocations,
) -> Result<Option<GameRenamePreview>, String> {
    let identity = |path: &Path| crate::dat::rename_apply::capture_identity(path);
    let approved = game.identity.as_ref();
    match identity(&game.source) {
        Ok(now) => {
            // A set's sheet that was put back is written anew: its text is
            // read again below, with every file it names.
            let same = |approved: &ObjectIdentity| match game.kind {
                RequestKind::DiscSet => approved.size_bytes == now.size_bytes,
                _ => same_file(approved, &now),
            };
            if approved.is_some_and(|approved| !same(approved)) {
                return Err(
                    "the file changed since you approved its new name; preview it again".into(),
                );
            }
        }
        Err(error) => {
            if approved.is_some_and(|approved| {
                identity(&game.destination).is_ok_and(|now| same_file(approved, &now))
            }) {
                return Ok(None);
            }
            return Err(if error.kind() == std::io::ErrorKind::NotFound {
                "the file is no longer there under its old name".into()
            } else {
                "the file could not be read now; check that its drive is connected".into()
            });
        }
    }
    let name = game
        .destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or("the approved name cannot be used")?;
    let build = match game.kind {
        RequestKind::File => super::game_rename::preview_game_rename,
        RequestKind::Folder => super::game_rename::preview_game_folder_rename,
        RequestKind::DiscSet => super::game_rename::preview_disc_set_rename,
    };
    let mut preview = build(database, &game.source, &name, GENERATION, save_locations)?;
    if preview.destination != game.destination {
        return Err(
            "it would now get another name than the one you approved; preview it again".into(),
        );
    }
    if game.keep_title {
        preview.keep_library_title();
    }
    super::game_rename::recheck_preview(&preview, database, journal_dir, save_locations)?;
    Ok(Some(preview))
}

fn at_new_name(state: EntryState) -> bool {
    matches!(state, EntryState::Applied | EntryState::RollbackFailed)
}

/// Whether a part needs settling: it did not end, or ended with a game caught
/// in the middle put back.
fn needs_settling(transaction: &RenameTransaction) -> bool {
    match transaction.state {
        // Put back whole, or never moved anything: nothing of it holds a game.
        TransactionState::RolledBack => false,
        TransactionState::Applied => transaction
            .entries
            .iter()
            .any(|entry| !matches!(entry.state, EntryState::Applied | EntryState::Skipped)),
        _ => true,
    }
}

/// Settles one part: what was in flight from the disk, a game caught in the
/// middle put back whole, sheets still to rewrite rewritten, and the record
/// ended as what it then is, a finished rename of the games that have their
/// new names. Returns whether anything of it changed.
fn settle_part(
    database: &crate::Database,
    journal_dir: &Path,
    id: &str,
    group: &RenameGroup,
    home: Option<&Path>,
) -> Result<bool, String> {
    let read = || -> Result<RenameTransaction, String> {
        let path = journal::journal_path(journal_dir, id).ok_or("a part has no usable name")?;
        let found = journal::read_journal(&path).map_err(|error| error.to_string())?;
        super::open_history_transaction_for_undo(journal_dir, &found)
    };
    let mut part = read()?;
    if !needs_settling(&part) {
        // A finished rename of one part joins its new parts under one Undo.
        let alone = group_in(&part).is_none_or(|old| old.of < 2);
        if part.state == TransactionState::Applied && alone {
            crate::dat::rename_apply::rollback::end_stopped_part(
                &mut part,
                journal_dir,
                &stamp(group)?,
            )?;
        }
        return Ok(false);
    }
    let in_flight = |part: &RenameTransaction| {
        part.entries
            .iter()
            .any(|entry| matches!(entry.state, EntryState::Applying | EntryState::RollingBack))
    };
    if in_flight(&part) {
        let issues = crate::dat::rename_apply::reconcile_recovery(&mut part, journal_dir)?;
        if in_flight(&part) {
            let detail = issues
                .iter()
                .filter(|issue| {
                    part.entries.get(issue.entry_index).is_some_and(|entry| {
                        matches!(entry.state, EntryState::Applying | EntryState::RollingBack)
                    })
                })
                .map(|issue| format!("{}: {}", issue.kind.label(), issue.detail))
                .next()
                .unwrap_or_default();
            return Err(format!(
                "EmuWiz cannot tell yet where one of the files it was renaming is, so the rename was not taken up and no file was moved. Check that its drive is connected, then try again. Technical details: {detail}"
            ));
        }
    }
    // Games not all in one place go back whole; whole games stay.
    let groups = crate::dat::rename_apply::rollback::undo_groups(&part);
    let key = |index: usize| {
        groups[index].clone().unwrap_or_else(|| {
            part.entries[index]
                .source_path
                .to_string_lossy()
                .into_owned()
        })
    };
    let mut members: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for index in 0..part.entries.len() {
        members.entry(key(index)).or_default().push(index);
    }
    let mut keep = BTreeSet::new();
    let mut split = false;
    for indices in members.values() {
        let new = indices
            .iter()
            .filter(|&&index| part.entries[index].state == EntryState::Applied)
            .count();
        if new == indices.len() {
            keep.extend(
                indices
                    .iter()
                    .map(|&index| part.entries[index].destination_path.clone()),
            );
        } else {
            split |= indices
                .iter()
                .any(|&index| at_new_name(part.entries[index].state));
        }
    }
    if split {
        playlist_follow::mark_follow_pending(journal_dir, id);
        let root = PathBuf::from(&part.source_scan_root);
        super::transaction::rollback_organisation_transaction_leaving(
            &mut part,
            journal_dir,
            &AtomicBool::new(false),
            &root,
            &keep,
        )?;
        if let Some(entry) = part
            .entries
            .iter()
            .find(|entry| at_new_name(entry.state) && !keep.contains(&entry.destination_path))
        {
            return Err(format!(
                "One game was caught in the middle ({}), and EmuWiz could not put it back yet, so the rename was not taken up. {}",
                entry.proposed_basename,
                super::game_rename::files_left_renamed_message(&part)
            ));
        }
        // Its artwork may have followed it already (a start of EmuWiz since):
        // that goes back too, while the record still says it is back.
        playlist_follow::finish_follows(home, journal_dir, Some(&[id.to_string()]));
        part = read()?;
        if part.state == TransactionState::RolledBack {
            return Ok(true);
        }
    }
    if part.entries.iter().any(|entry| {
        entry.state == EntryState::Applied
            && entry
                .unknown
                .contains_key(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)
    }) {
        super::game_rename::finish_sheet_rewrites(&mut part, journal_dir, database)?;
    }
    for entry in &part.entries {
        // The game's old folder, empty now: as at the end of every rename.
        if entry.state == EntryState::Applied
            && let Some(old) = entry
                .unknown
                .get(RECREATE_SOURCE_DIR_KEY)
                .and_then(|value| value.as_str())
        {
            let _ = std::fs::remove_dir(old);
        }
    }
    crate::dat::rename_apply::rollback::end_stopped_part(&mut part, journal_dir, &stamp(group)?)?;
    Ok(true)
}

fn stamp(group: &RenameGroup) -> Result<(&'static str, serde_json::Value), String> {
    serde_json::to_value(group)
        .map(|value| (RENAME_GROUP_KEY, value))
        .map_err(|error| error.to_string())
}

/// Leaves the names as they are now: what stopped is settled, so its games can
/// be renamed again or undone in History, and the rest is not offered again.
pub fn leave_as_it_is(
    database: &crate::Database,
    journal_dir: &Path,
    id: &str,
    save_locations: &RetroArchSaveLocations,
    home: Option<&Path>,
) -> Result<Ready, String> {
    let mut ready = settle_and_check(
        database,
        journal_dir,
        id,
        save_locations,
        home,
        TakeUp::Nothing,
    )?;
    ready.request.closed = true;
    ready.request.save(journal_dir)?;
    Ok(ready)
}
