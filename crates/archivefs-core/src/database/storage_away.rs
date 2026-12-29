//! Storage that is only away must never look like games that were deleted.
//!
//! The catalogue already binds each library folder, and each disk mounted
//! inside one, to the storage a scan saw ([`SourceRootBinding`]). Two ways
//! remain in which a disk that is not connected reads as absent files:
//!
//! * a followed folder link that leads to the place where a disk is mounted.
//!   Without the disk that place is an ordinary empty folder. The storage each
//!   followed folder link led to is therefore remembered when it is scanned,
//!   and games under a link that leads to other storage, or to a place that
//!   cannot be told to be on the same, are not marked missing. Other storage
//!   is only accepted in its place when the person says so;
//! * a folder that loses most of its games at once although its own storage is
//!   there (a pooled folder without one of its disks, a share that lists
//!   nothing). Those games are marked missing, which a later scan takes back,
//!   but no cleanup is offered for them until the person says they are gone.
//!
//! Both are kept in one small file beside the library database. Without it
//! nothing is confirmed, so more is held back, never less.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{ArchiveFsError, Database, Result, db_error};
use crate::bounded_paths::PathGate;
use crate::catalogue_health::{FolderState, SourceRootBinding, look_at_source};
use crate::scan_links::{BrokenLinkCause, LinkResolver, is_link};

const FILE_NAME: &str = "storage-seen.json";
/// Fewer games than this vanishing together is ordinary tidying.
const MANY: usize = 5;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Remembered {
    /// Followed folder links and the storage each led to when scanned.
    #[serde(default)]
    linked: Vec<LinkedStorage>,
    /// Losses a person said are real.
    #[serde(default)]
    gone: Vec<ConfirmedGone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LinkedStorage {
    link: PathBuf,
    storage: SourceRootBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ConfirmedGone {
    folder: PathBuf,
    missing_since: String,
}

impl Remembered {
    fn load(database: &Path) -> Self {
        std::fs::read_to_string(database.with_file_name(FILE_NAME))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, database: &Path) -> Result<()> {
        let text = serde_json::to_string(self)
            .map_err(|error| ArchiveFsError::Database(error.to_string()))?;
        crate::atomic_write_text(&database.with_file_name(FILE_NAME), &text)
            .map_err(|error| ArchiveFsError::Database(error.to_string()))
    }

    fn storage_of(&self, link: &Path) -> Option<&SourceRootBinding> {
        self.linked
            .iter()
            .find(|seen| seen.link == link)
            .map(|seen| &seen.storage)
    }

    fn set(&mut self, link: PathBuf, storage: SourceRootBinding) {
        self.linked.retain(|seen| seen.link != link);
        self.linked.push(LinkedStorage { link, storage });
        self.linked.sort_by(|a, b| a.link.cmp(&b.link));
    }
}

/// What is wrong with the storage a followed folder link leads to, if
/// anything. A link seen for the first time has nothing to compare with.
fn look_at_link(link: &Path, seen: Option<&SourceRootBinding>) -> Option<FolderState> {
    let target = std::fs::canonicalize(link).or_else(|_| {
        let stored = std::fs::read_link(link)?;
        std::io::Result::Ok(link.parent().unwrap_or(Path::new("/")).join(stored))
    });
    let Ok(target) = target else {
        return Some(FolderState::Uncertain);
    };
    match look_at_source(&target, seen).1 {
        Some(FolderState::NotConfirmed) if seen.is_none() => None,
        state => state,
    }
}

/// Not finding a game there says nothing about the game. The recorded storage
/// with an empty folder, or without the folder, does say something.
fn withholds(state: Option<FolderState>) -> bool {
    !matches!(
        state,
        None | Some(FolderState::FolderEmpty | FolderState::FolderGone)
    )
}

/// A folder link, and where to ask about what it leads to.
type Link = (PathBuf, PathBuf);

/// The folder links between `root` and `path`, outermost first. `None` when
/// storage on the way did not answer. Below a link into a network or FUSE
/// mount every look is one at that mount, which `gate` does not wait for.
fn links_above(gate: &PathGate, root: &Path, path: &Path) -> Option<Vec<Link>> {
    let mut above: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take_while(|folder| *folder != root && folder.starts_with(root))
        .collect();
    above.reverse();
    let mut links = Vec::new();
    let mut mount: Option<PathBuf> = None;
    for folder in above {
        let at = mount.clone().unwrap_or_else(|| folder.to_path_buf());
        let looked = folder.to_path_buf();
        if !gate.ask(&at, move || is_link(&looked))? {
            continue;
        }
        if mount.is_none()
            && let Err(BrokenLinkCause::NotChecked { mount: remote }) =
                LinkResolver::live(None).resolve(folder)
        {
            mount = Some(remote);
        }
        let at = mount.clone().unwrap_or(at);
        links.push((folder.to_path_buf(), at));
    }
    Some(links)
}

/// Where to ask about `link` itself; `Some(None)` when it is no link now.
fn link_at(gate: &PathGate, root: &Path, link: &Path) -> Option<Option<PathBuf>> {
    let links = links_above(gate, root, &link.join("game"))?;
    Some(
        links
            .into_iter()
            .find(|(at, _)| at == link)
            .map(|(_, at)| at),
    )
}

fn storage_behind(gate: &PathGate, link: &Path, at: &Path) -> Option<SourceRootBinding> {
    let link = link.to_path_buf();
    gate.ask(at, move || {
        SourceRootBinding::inspect(&std::fs::canonicalize(link).ok()?)
    })
    .flatten()
}

/// Answers, for one scan or preview, whether a game that was not found lies
/// behind a folder link whose storage is away. Each link is looked at once,
/// and storage that does not answer is not waited for.
pub(super) struct LinkedFolders {
    remembered: Remembered,
    gate: PathGate,
    /// By folder: the links above its games, or none when that is not known.
    links: HashMap<PathBuf, Option<Vec<Link>>>,
    states: BTreeMap<PathBuf, Option<FolderState>>,
}

impl LinkedFolders {
    pub(super) fn new(database: &Path) -> Self {
        Self {
            remembered: Remembered::load(database),
            gate: PathGate::new(),
            links: HashMap::new(),
            states: BTreeMap::new(),
        }
    }

    pub(super) fn storage_is_away(&mut self, root: &Path, game: &Path) -> bool {
        let Some(folder) = game.parent() else {
            return false;
        };
        let links = self
            .links
            .entry(folder.to_path_buf())
            .or_insert_with(|| links_above(&self.gate, root, game));
        let Some(links) = links else {
            return true;
        };
        links.iter().any(|(link, at)| {
            let state = self.states.entry(link.clone()).or_insert_with(|| {
                let (looked, seen) = (link.clone(), self.remembered.storage_of(link).cloned());
                self.gate
                    .ask(at, move || look_at_link(&looked, seen.as_ref()))
                    .unwrap_or(Some(FolderState::NotResponding))
            });
            withholds(*state)
        })
    }

    /// The links met that lead to other storage than was scanned.
    pub(super) fn on_other_storage(self) -> Vec<PathBuf> {
        self.states
            .into_iter()
            .filter(|(_, state)| *state == Some(FolderState::NotConfirmed))
            .map(|(link, _)| link)
            .collect()
    }
}

/// Games of one folder that went missing in one scan and were most of what it
/// held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuddenLoss {
    pub folder: PathBuf,
    pub missing: usize,
    /// How many games the folder held before.
    pub before: usize,
    /// The catalogue time all of them were marked with.
    pub missing_since: String,
    /// What is at the folder now ([`Database::sudden_losses`] looks).
    pub place: LossPlace,
}

/// What is at a folder that lost most of its games at once. Only the drive
/// itself being away or unproven reads as "not connected": a folder gone from
/// a connected, readable drive was renamed, moved or removed (renamed
/// folders on a mounted drive were shown as storage that is not connected).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LossPlace {
    /// The drive is away, does not answer, or is not shown to be the one
    /// scanned.
    MaybeNotConnected,
    /// The drive did not answer in time, twice: busy or away. Nothing is
    /// known about the folder, so nothing is said or offered about its games.
    NotAnswered,
    /// The library folder's drive is connected and readable; this folder is
    /// not on it any more.
    FolderGone,
    /// The folder is there and empty. A drive normally mounted there would be
    /// away; otherwise its games were moved or removed.
    FolderEmpty,
    /// A folder inside a library folder is there with files in it, on the
    /// drive scanned: these games were renamed, moved or removed.
    GamesGone,
}

impl SuddenLoss {
    pub fn describe(&self) -> String {
        let head = format!(
            "{} of {} games in {} disappeared at once.",
            self.missing,
            self.before,
            self.folder.display()
        );
        match self.place {
            LossPlace::MaybeNotConnected => {
                format!("{head} That is what storage that is not connected looks like")
            }
            LossPlace::NotAnswered => {
                format!(
                    "{head} The drive is busy and did not answer in time, so this is not known yet"
                )
            }
            LossPlace::FolderGone => format!(
                "{head} The drive is connected and readable, but this folder is not on it any more: it was renamed, moved or removed"
            ),
            LossPlace::FolderEmpty => format!(
                "{head} The folder is there and empty: if a drive is normally connected there, it is not connected now; otherwise its games were moved or removed"
            ),
            LossPlace::GamesGone => format!(
                "{head} The folder is there on the same drive, but these games are not in it: they were renamed, moved or removed"
            ),
        }
    }

    /// Whether the storage itself may be what is missing.
    pub fn maybe_not_connected(&self) -> bool {
        matches!(
            self.place,
            LossPlace::MaybeNotConnected | LossPlace::NotAnswered | LossPlace::FolderEmpty
        )
    }

    /// [`Self::describe`] with what the person can do, for a loss that keeps
    /// its games from being cleaned up.
    pub fn describe_held(&self) -> String {
        let next = match self.place {
            LossPlace::NotAnswered => "Nothing is offered for removal; look again in a moment",
            _ => "Connect it and scan again, or confirm that these games are gone",
        };
        format!("{}. {next}", self.describe())
    }
}

/// What is at `folder` now, given its library folder's state (`None`: the
/// recorded drive is there and the folder holds files).
/// `drive_places`: places a drive is connected at with nothing connected now
/// (`crate::repair::empty_folders::drive_places_not_connected`).
fn loss_place(
    gate: &PathGate,
    roots: &[LookedAtRoot],
    drive_places: &std::collections::BTreeSet<PathBuf>,
    folder: &Path,
) -> LossPlace {
    let Some(looked) = roots
        .iter()
        .filter(|looked| folder.starts_with(&looked.root))
        .max_by_key(|looked| looked.root.components().count())
    else {
        return LossPlace::MaybeNotConnected;
    };
    let root = &looked.root;
    let device = match (&looked.state, looked.device) {
        (None, Some(device)) => device,
        (Some(FolderState::FolderEmpty), _) if folder == root => return LossPlace::FolderEmpty,
        (Some(state), _) if silent(*state) => return LossPlace::NotAnswered,
        _ => return LossPlace::MaybeNotConnected,
    };
    // Most of a whole library folder gone: a drive mounted somewhere inside
    // it may be what is away, so it is asked about as before.
    if folder == root {
        return LossPlace::MaybeNotConnected;
    }
    // A drive mounted inside the library folder, on the way to this folder,
    // must be the remembered one and be there now; its empty mount point, or
    // other storage in its place, proves nothing about these games.
    let mut expected = (0, device);
    // A loss is counted per folder directly in the library folder, so a
    // drive remembered deeper inside it may have held these games too.
    for (mount, state) in &looked.nested {
        let on_the_way = folder.starts_with(mount);
        if !on_the_way && !mount.starts_with(folder) {
            continue;
        }
        match state {
            Ok(device) if on_the_way => {
                expected = expected.max((mount.components().count(), *device))
            }
            Ok(_) => {}
            Err(state) if silent(*state) => return LossPlace::NotAnswered,
            Err(_) => return LossPlace::MaybeNotConnected,
        }
    }
    let device = expected.1;
    let (looked, root) = (folder.to_path_buf(), root.clone());
    // A place a drive is connected at (fstab, systemd, autofs) with nothing
    // connected now, on the way to this folder: its stub is on the library
    // folder's own disk, so the folder only seems gone from it.
    if looked
        .ancestors()
        .take_while(|place| place.starts_with(&root))
        .any(|place| drive_places.contains(place))
    {
        return LossPlace::MaybeNotConnected;
    }
    let found = gate.ask(folder, move || {
        // The nearest folder that is there must be on that very storage:
        // anything else (a drive that was never remembered, the disk under
        // an unplugged one) is not proof.
        for (depth, place) in looked.ancestors().enumerate() {
            if !place.starts_with(&root) {
                return None;
            }
            match std::fs::symlink_metadata(place) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(meta) if meta.is_dir() && meta.dev() == device => {
                    if depth > 0 {
                        return Some(LossPlace::FolderGone);
                    }
                    return Some(match std::fs::read_dir(place) {
                        Ok(mut names) => match names.next() {
                            None => LossPlace::FolderEmpty,
                            Some(_) => LossPlace::GamesGone,
                        },
                        Err(_) => LossPlace::MaybeNotConnected,
                    });
                }
                // A link, other storage, or an answer that is not "missing".
                _ => return None,
            }
        }
        None
    });
    match found {
        None => LossPlace::NotAnswered,
        Some(place) => place.unwrap_or(LossPlace::MaybeNotConnected),
    }
}

/// The storage gave no answer in time: it may be there and only busy.
fn silent(state: FolderState) -> bool {
    matches!(state, FolderState::NotResponding | FolderState::Busy)
}

/// A library folder looked at for its losses: what is wrong with it (`None`
/// when it is the recorded storage, there and holding files), the device it
/// has now, and the mounts remembered inside it.
pub(super) struct LookedAtRoot {
    root: PathBuf,
    state: Option<FolderState>,
    device: Option<u64>,
    nested: Vec<(PathBuf, std::result::Result<u64, FolderState>)>,
}

/// The losses of `source` nobody has confirmed, and the archive ids in them.
pub(super) struct Unconfirmed {
    pub(super) losses: Vec<SuddenLoss>,
    by_id: HashMap<i64, usize>,
}

impl Unconfirmed {
    pub(super) fn of(&self, archive: i64) -> Option<&SuddenLoss> {
        self.by_id.get(&archive).map(|index| &self.losses[*index])
    }
}

pub(super) fn unconfirmed_losses(
    connection: &Connection,
    database: &Path,
    source: Option<i64>,
) -> Result<Unconfirmed> {
    let mut statement = connection
        .prepare(
            "SELECT s.path, a.id, CAST(a.relative_path AS BLOB), a.last_verified_missing_at \
             FROM archives a JOIN source_folders s ON s.id=a.source_folder_id \
             WHERE s.removed_from_config_at IS NULL AND (?1 IS NULL OR s.id=?1) \
             AND a.archive_kind <> 'installed_game'",
        )
        .map_err(|e| db_error("prepare sudden loss check", e))?;
    let rows = statement
        .query_map([source], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(|e| db_error("read sudden loss check", e))?;

    #[derive(Default)]
    struct Folder {
        present: usize,
        missing: BTreeMap<String, Vec<i64>>,
    }
    impl Folder {
        /// Batches that were most of what was there when they went missing.
        fn losses(&self) -> impl Iterator<Item = (&String, &Vec<i64>, usize)> {
            self.missing.iter().filter_map(|(since, ids)| {
                // Marked later: still there at the time.
                let later: usize = self
                    .missing
                    .range::<str, _>((
                        std::ops::Bound::Excluded(since.as_str()),
                        std::ops::Bound::Unbounded,
                    ))
                    .map(|(_, ids)| ids.len())
                    .sum();
                let before = self.present + later + ids.len();
                (ids.len() >= MANY && ids.len() * 2 >= before).then_some((since, ids, before))
            })
        }
    }
    // The whole library folder, and each folder directly in it.
    let mut folders: BTreeMap<PathBuf, Folder> = BTreeMap::new();
    for (root, id, relative, missing) in rows {
        let root = PathBuf::from(std::ffi::OsString::from_vec(root));
        let relative = PathBuf::from(std::ffi::OsString::from_vec(relative));
        let mut parts = relative.components();
        let first = parts.next().filter(|_| parts.next().is_some());
        let inner = first.map(|first| root.join(first));
        for folder in std::iter::once(root).chain(inner) {
            let folder = folders.entry(folder).or_default();
            match &missing {
                None => folder.present += 1,
                Some(since) => folder.missing.entry(since.clone()).or_default().push(id),
            }
        }
    }
    let confirmed: HashSet<(PathBuf, String)> = Remembered::load(database)
        .gone
        .into_iter()
        .map(|gone| (gone.folder, gone.missing_since))
        .collect();
    let mut answer = Unconfirmed {
        losses: Vec::new(),
        by_id: HashMap::new(),
    };
    // A library folder comes before the folders in it, so a loss of the whole
    // is said once; what was confirmed for the whole holds for its parts.
    let mut settled: HashSet<i64> = HashSet::new();
    for (folder, games) in &folders {
        for (since, ids, before) in games.losses() {
            let new: Vec<i64> = ids
                .iter()
                .copied()
                .filter(|id| settled.insert(*id))
                .collect();
            if new.is_empty() || confirmed.contains(&(folder.clone(), since.clone())) {
                continue;
            }
            for id in new {
                answer.by_id.insert(id, answer.losses.len());
            }
            answer.losses.push(SuddenLoss {
                folder: folder.clone(),
                missing: ids.len(),
                before,
                missing_since: since.clone(),
                place: LossPlace::MaybeNotConnected,
            });
        }
    }
    Ok(answer)
}

impl Database {
    /// Folders that lost most of their games in one scan, for which nobody
    /// has said yet that the games are really gone. Read-only.
    pub fn sudden_losses(&self) -> Result<Vec<SuddenLoss>> {
        let mut losses = unconfirmed_losses(&self.connection, &self.path, None)?.losses;
        self.look_at_loss_places(&mut losses)?;
        Ok(losses)
    }

    /// [`Self::sudden_losses`] without looking at where they are: every place
    /// is `MaybeNotConnected`. For the Library load, which needs only which
    /// folders lost games; looking at places goes over every source again.
    pub fn sudden_losses_without_places(&self) -> Result<Vec<SuddenLoss>> {
        Ok(unconfirmed_losses(&self.connection, &self.path, None)?.losses)
    }

    /// Sets each loss's [`LossPlace`] from what is at its folder now.
    pub(super) fn look_at_loss_places(&self, losses: &mut [SuddenLoss]) -> Result<()> {
        self.look_at_loss_places_through(losses, PathGate::new)
    }

    /// A drive that did not answer is asked once more, afresh: a busy one
    /// mostly answers then.
    fn look_at_loss_places_through(
        &self,
        losses: &mut [SuddenLoss],
        mut gate: impl FnMut() -> PathGate,
    ) -> Result<()> {
        let first = gate();
        self.look_once_at_loss_places(losses.iter_mut().collect(), &first)?;
        let again: Vec<&mut SuddenLoss> = losses
            .iter_mut()
            .filter(|loss| loss.place == LossPlace::NotAnswered)
            .collect();
        if !again.is_empty() {
            // While the first look is still out, a second one is refused.
            first.local_disks_are_back(crate::bounded_paths::LOCAL_PATIENCE);
            self.look_once_at_loss_places(again, &gate())?;
        }
        Ok(())
    }

    fn look_once_at_loss_places(
        &self,
        losses: Vec<&mut SuddenLoss>,
        gate: &PathGate,
    ) -> Result<()> {
        if losses.is_empty() {
            return Ok(());
        }
        // Each library folder with the drive recorded at its scan, looked at
        // now, bounded (a drive that hangs answers "not responding").
        let mut roots: Vec<LookedAtRoot> = Vec::new();
        for source in self.initial_scan_coverage(&[])? {
            if source.state == crate::catalogue_health::ScanCoverageState::Removed {
                continue;
            }
            let bound = self
                .catalogue_source_binding(source.source_id)?
                .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
            let path = source.root.clone();
            let (bound_root, state) = gate
                .ask(&source.root, move || {
                    let (root, state) = look_at_source(&path, bound.as_ref());
                    (root.map(std::sync::Arc::new), state)
                })
                .unwrap_or((None, Some(FolderState::NotResponding)));
            let (device, nested) = match &bound_root {
                Some(bound_root) if state.is_none() => (
                    Some(bound_root.binding.device),
                    crate::catalogue_health::nested_mount_states(
                        self,
                        source.source_id,
                        bound_root,
                        gate,
                    )?,
                ),
                _ => (None, Vec::new()),
            };
            roots.push(LookedAtRoot {
                root: source.root,
                state,
                device,
                nested,
            });
        }
        let drive_places = if losses.is_empty() {
            Default::default()
        } else {
            crate::repair::empty_folders::drive_places_not_connected()
        };
        for loss in losses {
            loss.place = loss_place(gate, &roots, &drive_places, &loss.folder);
        }
        Ok(())
    }

    /// The person's word that the storage is connected and these games are
    /// gone. Changes no game entry: it only lets a cleanup be offered for
    /// them. A later loss in the same folder asks again.
    /// Refused while the drive gave no answer: nobody can know it then.
    pub fn confirm_games_gone(&self, loss: &SuddenLoss) -> Result<()> {
        if loss.place == LossPlace::NotAnswered {
            return Err(ArchiveFsError::Config(format!(
                "{}. Nothing was changed; look again in a moment",
                loss.describe()
            )));
        }
        let mut remembered = Remembered::load(&self.path);
        let gone = ConfirmedGone {
            folder: loss.folder.clone(),
            missing_since: loss.missing_since.clone(),
        };
        if !remembered.gone.contains(&gone) {
            remembered.gone.push(gone);
            remembered.save(&self.path)?;
        }
        Ok(())
    }

    /// Remembers which storage the folder links led to under which a scan
    /// found `games`. Other storage than the remembered one never takes its
    /// place here ([`Self::accept_linked_storage`] does that). Best effort:
    /// without it an empty place is still recognised, only another disk in
    /// its place is not.
    pub(super) fn remember_linked_storage<'a>(
        &self,
        root: &Path,
        games: impl Iterator<Item = &'a Path>,
    ) {
        let gate = PathGate::new();
        let mut folders = HashSet::new();
        let mut links: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        for game in games {
            if let Some(folder) = game.parent()
                && folders.insert(folder)
            {
                links.extend(links_above(&gate, root, game).unwrap_or_default());
            }
        }
        let mut remembered = Remembered::load(&self.path);
        let before = remembered.linked.clone();
        // A link that is gone, or is a folder now, has nothing to remember.
        remembered.linked.retain(|seen| {
            !seen.link.starts_with(root) || link_at(&gate, root, &seen.link) != Some(None)
        });
        for (link, at) in links {
            let Some(storage) = storage_behind(&gate, &link, &at) else {
                continue;
            };
            if remembered
                .storage_of(&link)
                .is_some_and(|seen| !storage.same_storage(seen))
            {
                continue;
            }
            remembered.set(link, storage);
        }
        if remembered.linked != before
            && let Err(error) = remembered.save(&self.path)
        {
            log::debug!("linked storage not remembered: {error}");
        }
    }

    /// The person's word that the storage `link` leads to now is the right
    /// one. Changes no game entry: the next scan compares with this storage.
    pub fn accept_linked_storage(&self, link: &Path) -> Result<()> {
        let gate = PathGate::new();
        let storage = link
            .parent()
            .and_then(|root| link_at(&gate, root, link)?)
            .and_then(|at| storage_behind(&gate, link, &at))
            .ok_or_else(|| {
                ArchiveFsError::Database(format!("{} cannot be reached now", link.display()))
            })?;
        let mut remembered = Remembered::load(&self.path);
        remembered.set(link.to_path_buf(), storage);
        remembered.save(&self.path)
    }

    /// The remembered folder links under `root` whose storage is not the one
    /// that was scanned, each looked at through `gate`.
    pub(crate) fn linked_folder_states(
        &self,
        root: &Path,
        gate: &PathGate,
    ) -> Vec<(PathBuf, FolderState)> {
        Remembered::load(&self.path)
            .linked
            .into_iter()
            .filter(|seen| seen.link.starts_with(root))
            .filter_map(|seen| {
                let state = match link_at(gate, root, &seen.link) {
                    None => Some(FolderState::NotResponding),
                    Some(None) => None,
                    Some(Some(at)) => {
                        let link = seen.link.clone();
                        gate.ask(&at, move || look_at_link(&link, Some(&seen.storage)))
                            .unwrap_or(Some(FolderState::NotResponding))
                    }
                };
                Some((seen.link, state?))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner's case: root/PS2 is where a drive is connected (fstab or
    /// systemd), the drive is away, and root/PS2/USA held the games. The
    /// stub PS2 is on the library folder's own disk, so USA only seems gone
    /// from a connected drive: it is a drive that may not be connected, and
    /// choosing it in the folder clean-up can never confirm it.
    #[test]
    fn a_folder_below_an_unconnected_drive_place_is_never_gone_from_a_connected_drive() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("games");
        let stub = root.join("PS2");
        fs::create_dir_all(&stub).unwrap();
        let device = fs::metadata(&root).unwrap().dev();
        let roots = [LookedAtRoot {
            root: root.clone(),
            state: None,
            device: Some(device),
            nested: Vec::new(),
        }];
        let gate = PathGate::new();
        let folder = stub.join("USA");
        let none = std::collections::BTreeSet::new();
        assert_eq!(
            loss_place(&gate, &roots, &none, &folder),
            LossPlace::FolderGone,
            "without a planned drive place it reads as a folder gone"
        );
        let planned = std::collections::BTreeSet::from([stub.clone()]);
        assert_eq!(
            loss_place(&gate, &roots, &planned, &folder),
            LossPlace::MaybeNotConnected
        );
        assert_eq!(
            loss_place(&gate, &roots, &planned, &stub),
            LossPlace::MaybeNotConnected,
            "nor the drive place itself"
        );
    }
    use crate::catalogue_health::{FolderState, MissingClassification, storage_findings};
    use crate::{Config, MissingCleanupTarget, scan_and_persist};
    use std::fs;
    use std::os::unix::fs::symlink;

    struct Library {
        dir: tempfile::TempDir,
        db: Database,
    }

    impl Library {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
            fs::create_dir(dir.path().join("games")).unwrap();
            Self { dir, db }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().canonicalize().unwrap().join(name)
        }
        fn games(&self) -> PathBuf {
            self.path("games")
        }
        /// `count` games in `folder`.
        fn fill(&self, folder: &Path, count: usize) {
            fs::create_dir_all(folder).unwrap();
            let system = folder.file_name().unwrap().to_string_lossy();
            for number in 0..count {
                fs::write(
                    folder.join(format!("{system} {number}.zip")),
                    format!("{system} game {number}"),
                )
                .unwrap();
            }
        }
        fn scan(&mut self) -> i64 {
            let config = Config {
                configured_source_roots: None,
                source_folders: vec![self.games()],
                mount_root: self.path("mounts"),
                ratarmount_bin: "ratarmount".into(),
                master_rom_root: None,
            };
            scan_and_persist(&mut self.db, &config, "test")
                .unwrap()
                .counts
                .archives_missing
        }
        fn removable(&self) -> usize {
            self.db
                .preview_forget_confirmed_missing(&[self.games()])
                .unwrap()
                .confirmed()
                .count()
        }
        fn remove(&mut self, game: &Path) -> Result<()> {
            self.db
                .remove_missing_archive_targets(&[MissingCleanupTarget::by_path(game)])
                .map(|_| ())
        }
    }

    #[test]
    fn a_folder_that_loses_most_games_at_once_offers_no_cleanup_until_confirmed() {
        let mut library = Library::new();
        let atari = library.games().join("atari2600");
        library.fill(&atari, 20);
        library.fill(&library.games().join("nes"), 60);
        library.scan();
        assert!(library.db.sudden_losses().unwrap().is_empty());

        // The disk behind the folder is gone; the place itself is there.
        let kept = library.path("disk");
        fs::rename(&atari, &kept).unwrap();
        fs::create_dir(&atari).unwrap();
        assert_eq!(library.scan(), 20);
        let losses = library.db.sudden_losses().unwrap();
        assert_eq!(losses.len(), 1);
        assert_eq!(
            (
                losses[0].folder.as_path(),
                losses[0].missing,
                losses[0].before
            ),
            (atari.as_path(), 20, 20)
        );
        let plan = library
            .db
            .preview_forget_confirmed_missing(&[library.games()])
            .unwrap();
        assert_eq!(plan.confirmed().count(), 0);
        assert_eq!(plan.counts.source_unavailable, 20);
        let entry = &plan.entries[0];
        assert_eq!(
            entry.classification,
            MissingClassification::SourceUnavailable
        );
        assert!(entry.reason.contains("20 of 20 games"), "{}", entry.reason);
        let refused = library.remove(&atari.join("atari2600 1.zip")).unwrap_err();
        assert!(
            refused.to_string().contains("disappeared at once"),
            "{refused}"
        );

        // The disk is back: nothing is missing and nothing was lost.
        fs::remove_dir(&atari).unwrap();
        fs::rename(&kept, &atari).unwrap();
        library.scan();
        assert!(library.db.sudden_losses().unwrap().is_empty());
        assert_eq!(library.db.load_archives().unwrap().len(), 80);

        // Really deleted: the person says so, and only then is it offered.
        fs::remove_dir_all(&atari).unwrap();
        fs::create_dir(&atari).unwrap();
        library.scan();
        assert_eq!(library.removable(), 0);
        let loss = library.db.sudden_losses().unwrap().remove(0);
        library.db.confirm_games_gone(&loss).unwrap();
        assert!(library.db.sudden_losses().unwrap().is_empty());
        assert_eq!(library.removable(), 20);
        library.remove(&atari.join("atari2600 1.zip")).unwrap();
    }

    /// Folders renamed on a mounted drive were listed as
    /// "what storage that is not connected looks like". The drive is
    /// connected and readable, so the folder was renamed, moved or removed;
    /// removal is still only offered after the person says so.
    /// The Library load asks for storage findings once. With a folder that
    /// lost its games, the findings must not go over the sources a second time
    /// to word the loss (that is the Missing page's question): one look at the
    /// one source. The Missing page still learns the place.
    #[test]
    fn storage_findings_look_at_each_source_once_even_with_a_sudden_loss() {
        let mut library = Library::new();
        let gameboy = library.games().join("gameboy");
        library.fill(&gameboy, 20);
        library.fill(&library.games().join("nes"), 60);
        library.scan();
        fs::rename(&gameboy, library.games().join("Nintendo Game Boy")).unwrap();
        library.scan();
        let looks = || {
            crate::catalogue_health::SOURCES_LOOKED_AT
                .lock()
                .unwrap()
                .iter()
                .filter(|root| **root == library.games())
                .count()
        };
        let before = looks();
        let findings =
            storage_findings(&library.db, &crate::bounded_paths::PathGate::new()).unwrap();
        assert_eq!(
            looks() - before,
            1,
            "one look at the one source: {findings:?}"
        );
        // The Missing page still has the place of the loss.
        let losses = library.db.sudden_losses().unwrap();
        assert!(
            losses
                .iter()
                .any(|loss| loss.folder == gameboy && loss.place == LossPlace::FolderGone)
        );
    }

    #[test]
    fn a_folder_renamed_on_a_connected_drive_is_not_called_unconnected_storage() {
        let mut library = Library::new();
        let gameboy = library.games().join("gameboy");
        library.fill(&gameboy, 20);
        library.fill(&library.games().join("nes"), 60);
        library.scan();
        fs::rename(&gameboy, library.games().join("Nintendo Game Boy")).unwrap();
        library.scan();
        let losses = library.db.sudden_losses().unwrap();
        let loss = losses
            .iter()
            .find(|loss| loss.folder == gameboy)
            .expect("the renamed folder's loss");
        assert_eq!(loss.place, LossPlace::FolderGone);
        assert!(!loss.maybe_not_connected());
        let said = loss.describe();
        assert!(!said.contains("not connected"), "{said}");
        assert!(said.contains("renamed, moved or removed"), "{said}");
        // The page reads the losses from the cleanup preview: same answer.
        let plan = library
            .db
            .preview_forget_confirmed_missing(&[library.games()])
            .unwrap();
        let listed = plan
            .unconfirmed_losses
            .iter()
            .find(|loss| loss.folder == gameboy)
            .unwrap();
        assert_eq!(listed.place, LossPlace::FolderGone);
        assert!(
            plan.entries
                .iter()
                .all(|entry| !entry.reason.contains("not connected looks like")),
            "{:?}",
            plan.entries.iter().map(|e| &e.reason).collect::<Vec<_>>()
        );
        // Nothing is offered for removal before the person's word.
        assert_eq!(library.removable(), 0);

        // An empty folder in its place: a drive may normally be there.
        fs::create_dir(&gameboy).unwrap();
        let loss = library
            .db
            .sudden_losses()
            .unwrap()
            .into_iter()
            .find(|loss| loss.folder == gameboy)
            .unwrap();
        assert_eq!(loss.place, LossPlace::FolderEmpty);
        assert!(loss.maybe_not_connected());
    }

    /// A renamed folder on a drive that is connected but busy: one look that
    /// took too long is made again, and if there is still no answer the drive
    /// is called busy, never "not connected", with nothing offered.
    #[test]
    fn a_busy_drive_is_asked_again_and_never_called_not_connected() {
        let mut library = Library::new();
        let gameboy = library.games().join("Game Boy");
        library.fill(&gameboy, 20);
        library.fill(&library.games().join("nes"), 60);
        library.scan();
        fs::rename(&gameboy, library.games().join("gb")).unwrap();
        library.scan();
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {} rw - nfs4 server:/x rw\n",
            library.games().display()
        );
        let gate = || {
            PathGate::with(
                crate::repair::duplicate_storage::StorageMap::from_mountinfo(&table),
                std::time::Duration::from_secs(1),
                std::time::Duration::from_secs(60),
            )
        };
        let hold = || {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let asked = library.games().join("a");
            assert_eq!(gate().ask(&asked, move || held.recv().is_ok()), None);
            release
        };
        let mut losses = library.db.sudden_losses_without_places().unwrap();
        losses.retain(|loss| loss.folder == gameboy);
        assert_eq!(losses.len(), 1);

        // Silent both times.
        let busy = hold();
        library
            .db
            .look_at_loss_places_through(&mut losses, gate)
            .unwrap();
        assert_eq!(losses[0].place, LossPlace::NotAnswered);
        assert!(losses[0].maybe_not_connected(), "nothing is concluded");
        assert!(library.db.confirm_games_gone(&losses[0]).is_err());
        let said = losses[0].describe_held();
        assert!(
            said.contains("busy") && !said.contains("not connected"),
            "{said}"
        );
        assert!(said.contains("Nothing is offered for removal"), "{said}");

        // Silent the first time only: the second look answers.
        let mut busy = Some(busy);
        let mut looks = 0;
        library
            .db
            .look_at_loss_places_through(&mut losses, || {
                looks += 1;
                if looks == 2 {
                    drop(busy.take());
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while gate().ask(&library.games().join("a"), || ()).is_none() {
                        assert!(std::time::Instant::now() < until, "answers again");
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                gate()
            })
            .unwrap();
        assert_eq!(looks, 2);
        assert_eq!(losses[0].place, LossPlace::FolderGone);
    }

    /// A drive mounted inside the library folder decides, by its recorded
    /// identity, whether games under it are gone: an unplugged drive leaves
    /// its empty mount point, or nothing, or the disk beneath it, and none
    /// of that may read as renamed, moved or removed, nor be offered.
    #[test]
    fn games_under_an_inner_drive_that_is_not_the_remembered_one_are_never_called_gone() {
        let mut library = Library::new();
        let psx = library.games().join("psx");
        let europe = psx.join("Europe");
        library.fill(&europe, 20);
        library.fill(&library.games().join("nes"), 60);
        library.scan();
        let source: i64 = library
            .db
            .connection
            .query_row("SELECT id FROM source_folders", [], |row| row.get(0))
            .unwrap();
        let other_disk = SourceRootBinding {
            device: 1,
            inode: 2,
            filesystem_type: 0xef53,
            filesystem_id: vec![9; 8],
        };
        let remember = |library: &Library, at: &str, identity: Option<&SourceRootBinding>| {
            let json = identity.map(|identity| serde_json::to_string(identity).unwrap());
            library
                .db
                .connection
                .execute(
                    "INSERT INTO source_nested_boundaries(source_folder_id,relative_path,binding_json) \
                     VALUES(?1,?2,?3) ON CONFLICT(source_folder_id,relative_path) \
                     DO UPDATE SET binding_json=excluded.binding_json",
                    rusqlite::params![source, at.as_bytes(), json],
                )
                .unwrap();
        };
        let place = |library: &Library| {
            let losses = library.db.sudden_losses().unwrap();
            let loss = losses
                .iter()
                .find(|loss| loss.folder == psx)
                .expect("the folder's loss");
            let listed = library
                .db
                .preview_forget_confirmed_missing(&[library.games()])
                .unwrap()
                .unconfirmed_losses
                .into_iter()
                .find(|loss| loss.folder == psx)
                .expect("asked about on the page");
            assert_eq!(listed.place, loss.place);
            assert_eq!(library.removable(), 0, "nothing offered for removal");
            loss.place
        };

        // The drive was unplugged: its empty mount point is left behind.
        fs::remove_dir_all(&europe).unwrap();
        library.scan();
        remember(&library, "psx", Some(&other_disk));
        assert_eq!(place(&library), LossPlace::MaybeNotConnected);

        // The mount point itself is gone, and no identity was recorded.
        fs::remove_dir(&psx).unwrap();
        remember(&library, "psx", None);
        assert_eq!(place(&library), LossPlace::MaybeNotConnected);

        // The same path now holds files of another filesystem (the disk
        // beneath), not the remembered drive.
        library.fill(&psx.join("Other"), 3);
        remember(&library, "psx", Some(&other_disk));
        assert_eq!(place(&library), LossPlace::MaybeNotConnected);

        // Without a drive remembered there, it is the library's own disk and
        // the games really went: said so, and still not offered.
        library
            .db
            .connection
            .execute("DELETE FROM source_nested_boundaries", [])
            .unwrap();
        assert_eq!(place(&library), LossPlace::GamesGone);

        // A drive remembered deeper inside the folder, now away, may have
        // held the games: asked about too.
        remember(&library, "psx/Europe", Some(&other_disk));
        assert_eq!(place(&library), LossPlace::MaybeNotConnected);
    }

    #[test]
    fn a_loss_on_the_recorded_disk_reads_as_missing_not_as_storage_that_is_not_confirmed() {
        let mut library = Library::new();
        let atari = library.games().join("atari2600");
        library.fill(&atari, 20);
        library.fill(&library.games().join("nes"), 60);
        library.scan();
        // The games were deleted or moved on the same disk; the folder is there.
        fs::remove_dir_all(&atari).unwrap();
        fs::create_dir(&atari).unwrap();
        fs::write(atari.join("other.txt"), b"x").unwrap();
        assert_eq!(library.scan(), 20);
        assert_eq!(library.db.sudden_losses().unwrap().len(), 1);
        // The library does not call that "not available now": no storage warning.
        assert_eq!(
            storage_findings(&library.db, &PathGate::new()).unwrap(),
            Vec::new()
        );
        // The gate that guards cleanup is untouched.
        assert_eq!(library.removable(), 0);
        let loss = library.db.sudden_losses().unwrap().remove(0);
        library.db.confirm_games_gone(&loss).unwrap();
        assert_eq!(library.removable(), 20);
    }

    /// The number of games on the page and in the status: both leave out a
    /// missing game only while its storage is there to tell.
    #[test]
    fn a_missing_game_on_storage_that_is_away_is_still_counted() {
        use crate::catalogue_health::{FolderFinding, FolderState, finding_at, missing_is_known};
        let folder = std::path::PathBuf::from("/games/disk");
        let game = folder.join("nes/a.zip");
        let known = |states: &[FolderState]| {
            let findings: Vec<_> = states
                .iter()
                .map(|state| FolderFinding {
                    folder: folder.clone(),
                    state: *state,
                })
                .collect();
            missing_is_known(finding_at(&game, &findings).map(|(_, state)| state))
        };
        use FolderState as F;
        assert!(known(&[]));
        assert!(known(&[F::FolderGone]) && known(&[F::FolderEmpty]));
        for state in [F::Away, F::NotResponding, F::NotConfirmed, F::Uncertain] {
            assert!(!known(&[state]), "{state:?}");
            assert!(known(&[state]) == known(&[state, state]));
        }
        assert!(!known(&[F::FolderGone, F::Away]), "away wins");
        assert!(finding_at(std::path::Path::new("/games/other/a.zip"), &[]).is_none());

        // The whole count, on a library whose disk is gone.
        let mut library = Library::new();
        library.fill(&library.games().join("nes"), 6);
        library.scan();
        std::fs::remove_file(library.games().join("nes/nes 0.zip")).unwrap();
        assert_eq!(library.scan(), 1);
        let games = |library: &Library| {
            let counts = crate::dat::collection_counts::collection_counts(
                &library.db.path,
                crate::dat::catalogue_selection::CatalogueInventoryInputs {
                    local_registry: &Default::default(),
                    managed_sources: &Default::default(),
                    managed_root: library.dir.path(),
                    limits: Default::default(),
                },
            )
            .unwrap();
            (counts.current_games, counts.file_moved)
        };
        assert_eq!(games(&library), (6, 1), "its disk is there: gone");
        std::fs::rename(library.games(), library.path("unplugged")).unwrap();
        std::fs::write(library.games(), b"not a folder").unwrap();
        assert_eq!(games(&library), (6, 0), "nobody can know now");
    }

    #[test]
    fn a_few_deleted_games_are_offered_for_cleanup_as_before() {
        let mut library = Library::new();
        let atari = library.games().join("atari2600");
        library.fill(&atari, 20);
        library.scan();
        for number in 0..6 {
            fs::remove_file(atari.join(format!("atari2600 {number}.zip"))).unwrap();
        }
        assert_eq!(library.scan(), 6);
        assert!(library.db.sudden_losses().unwrap().is_empty());
        assert_eq!(library.removable(), 6);
    }

    #[test]
    fn a_loss_of_the_whole_library_folder_is_said_once() {
        let mut library = Library::new();
        for system in ["atari2600", "nes", "snes"] {
            library.fill(&library.games().join(system), 10);
        }
        library.scan();
        for system in ["atari2600", "nes", "snes"] {
            fs::remove_dir_all(library.games().join(system)).unwrap();
        }
        assert_eq!(library.scan(), 30);
        let losses = library.db.sudden_losses().unwrap();
        assert_eq!(losses.len(), 1, "{losses:?}");
        assert_eq!(losses[0].folder, library.games());
        library.db.confirm_games_gone(&losses[0]).unwrap();
        assert!(library.db.sudden_losses().unwrap().is_empty());
    }

    #[test]
    fn a_linked_folder_keeps_the_storage_it_was_scanned_on_until_other_storage_is_accepted() {
        let mut library = Library::new();
        let disk = library.path("disk");
        library.fill(&disk.join("set"), 1);
        library.fill(&library.games().join("nes"), 1);
        library.scan();
        let (games, link) = (library.games(), library.games().join("atari2600"));
        symlink(&disk, &link).unwrap();
        let game = link.join("set/set 0.zip");
        assert_eq!(
            links_above(&PathGate::new(), &games, &game).unwrap(),
            [(link.clone(), link.clone())]
        );
        let away = || LinkedFolders::new(&library.db.path).storage_is_away(&games, &game);
        let remember = || {
            library
                .db
                .remember_linked_storage(&games, std::iter::once(game.as_path()))
        };
        let states = || {
            storage_findings(&library.db, &PathGate::new())
                .unwrap()
                .into_iter()
                .filter(|finding| finding.folder == link)
                .map(|finding| finding.state)
                .collect::<Vec<_>>()
        };
        assert!(!away(), "the first look has nothing to compare with");
        remember();
        assert!(!away());
        assert!(states().is_empty());

        // Deleted on the disk that was scanned: that is no disk that is away.
        let kept = library.path("kept");
        fs::rename(&disk, &kept).unwrap();
        assert_eq!((states(), away()), (vec![FolderState::FolderGone], false));
        fs::create_dir(&disk).unwrap();
        assert_eq!((states(), away()), (vec![FolderState::FolderEmpty], false));

        // Another disk with games of its own: scans do not make it the one.
        fs::create_dir(disk.join("set")).unwrap();
        fs::write(disk.join("set/other.zip"), "other").unwrap();
        for _ in 0..2 {
            assert_eq!((states(), away()), (vec![FolderState::NotConfirmed], true));
            remember();
        }
        let mut met = LinkedFolders::new(&library.db.path);
        met.storage_is_away(&games, &game);
        assert_eq!(met.on_other_storage(), std::slice::from_ref(&link));
        library.db.accept_linked_storage(&link).unwrap();
        assert_eq!((states(), away()), (Vec::new(), false));

        // The same empty or absent place, when the scanned disk was another.
        let mut remembered = Remembered::load(&library.db.path);
        remembered.linked[0].storage.filesystem_type ^= 0x55;
        remembered.save(&library.db.path).unwrap();
        fs::remove_dir_all(&disk).unwrap();
        assert_eq!((states(), away()), (vec![FolderState::Away], true));
        fs::create_dir(&disk).unwrap();
        assert_eq!((states(), away()), (vec![FolderState::Away], true));
    }

    #[test]
    fn a_linked_mount_that_does_not_answer_is_given_up_and_counts_as_away() {
        let library = Library::new();
        let disk = library.path("disk");
        library.fill(&disk, 1);
        let link = library.games().join("nes");
        symlink(&disk, &link).unwrap();
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {} rw - nfs4 server:/x rw\n",
            disk.display()
        );
        let gate = PathGate::with(
            crate::repair::duplicate_storage::StorageMap::from_mountinfo(&table),
            std::time::Duration::from_millis(50),
            std::time::Duration::from_secs(5),
        );
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(gate.ask(&disk, move || held.recv().is_ok()), None);
        let mut linked = LinkedFolders::new(&library.db.path);
        linked.gate = gate;
        linked
            .links
            .insert(link.clone(), Some(vec![(link.clone(), disk)]));
        assert!(linked.storage_is_away(&library.games(), &link.join("nes 0.zip")));
        assert_eq!(linked.states[&link], Some(FolderState::NotResponding));
        drop(release);
    }
}
