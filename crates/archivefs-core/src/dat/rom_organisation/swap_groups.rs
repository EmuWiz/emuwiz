//! Games that must trade names: a catalogue gives each of several files the
//! name another one wears now (an [a] and an [a2] numbered the other way
//! round, and longer rings of the same kind). A one-file rename refuses each
//! of them, because its new name is taken, although the file that holds it
//! moves too.
//!
//! A ring of `k` files is renamed in `k + 1` ordinary one-file renames that
//! pass through one free temporary name in the same folder:
//!
//! 1. the first file goes to the temporary name;
//! 2. each other file, last first, takes the name just freed;
//! 3. the first file leaves the temporary name for the name freed last.
//!
//! Every step is the ordinary rename (its own journal, its saves and sidecars
//! following, a playlist that names the file refusing it) and every step
//! carries the same [`RenameGroup`], so History shows the ring as one rename
//! and one Undo puts every name back, last step first. Nothing is renamed
//! unless every file of the ring could be renamed to a free name first (a
//! dry run), and a step that fails puts back the steps before it.
//!
//! A note beside the journal folder is written before the first step and
//! removed after the last one. After a crash it names a ring left part-way:
//! [`settle_unfinished`] puts those names back through the group's Undo (or,
//! when every step was done, only removes the note). An older EmuWiz that
//! knows nothing of the note reads the journals as the ordinary group they
//! are, so its Undo of the group works the same.

use super::game_rename::{
    ApprovalSurface, GameRenamePreview, RenameGroup, RetroArchSaveLocations,
    apply_game_rename_batch_in_group, approve_preview, preview_game_rename, rename_group_of,
    undo_rename_group,
};
use crate::Database;
use crate::dat::rename_apply::model::TransactionState;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// A file as the preview saw it; a ring is renamed only while it is so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified: i64,
}

impl FileStamp {
    /// The file at `path`, never following a link; `None` when it cannot be seen.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_file().then(|| Self {
            device: meta.dev(),
            inode: meta.ino(),
            size: meta.size(),
            modified: meta.mtime(),
        })
    }
}

/// What a preview says of a game that belongs to a ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapRole {
    /// Names the ring; equal for every file of it.
    pub ring: String,
    /// Place in the ring: file `i` takes the name file `i + 1` wears.
    pub index: usize,
    /// Files in the ring.
    pub size: usize,
    /// The file when it was previewed.
    pub seen: FileStamp,
}

/// The rings among `wishes` (`(file, the path it is to have)`): the lists of
/// indexes where each file's new path is the next file's path, the last one
/// leading back to the first. Each ring starts at its smallest path.
#[must_use]
pub fn rings(wishes: &[(PathBuf, PathBuf)]) -> Vec<Vec<usize>> {
    let place: HashMap<&Path, usize> = wishes
        .iter()
        .enumerate()
        .map(|(index, (from, _))| (from.as_path(), index))
        .collect();
    let next: Vec<Option<usize>> = wishes
        .iter()
        .map(|(from, to)| place.get(to.as_path()).copied().filter(|_| from != to))
        .collect();
    // 0 = not looked at, 1 = on the path being followed, 2 = settled.
    let mut mark = vec![0_u8; wishes.len()];
    let mut found = Vec::new();
    for start in 0..wishes.len() {
        if mark[start] != 0 {
            continue;
        }
        let mut path = Vec::new();
        let mut at = Some(start);
        while let Some(index) = at {
            match mark[index] {
                0 => {
                    mark[index] = 1;
                    path.push(index);
                    at = next[index];
                }
                1 => {
                    let from = path.iter().position(|&seen| seen == index).unwrap_or(0);
                    let mut ring = path[from..].to_vec();
                    if ring.len() > 1 {
                        let first = (0..ring.len())
                            .min_by_key(|&i| &wishes[ring[i]].0)
                            .unwrap_or(0);
                        ring.rotate_left(first);
                        found.push(ring);
                    }
                    break;
                }
                _ => break,
            }
        }
        for index in path {
            mark[index] = 2;
        }
    }
    found
}

/// A game's stem in its folder.
type StemKey = (Option<PathBuf>, String);

/// Whether `path` is a save, a picture, a state or another file kept beside a
/// game, and so not another game of its name.
#[must_use]
pub fn is_sidecar(path: &Path) -> bool {
    let kind = path
        .extension()
        .map(|kind| kind.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    matches!(
        kind.as_str(),
        "srm"
            | "sav"
            | "png"
            | "jpg"
            | "jpeg"
            | "pdf"
            | "xml"
            | "txt"
            | "cfg"
            | "bak"
            | "auto"
            | "mp4"
            | "webp"
            | "gif"
            | "json"
    ) || kind.starts_with("state")
        || kind.starts_with("ss")
}

/// The pictures and manuals of rings that hold two formats of one title (the
/// same name as .tzx and as .z80): one picture is shared by both files, which
/// go to different names, so it can follow neither. Such a ring's pictures
/// are left exactly where they are, with no temporary name, and are listed
/// for the person to choose (the one point where that policy is decided; the
/// choice to copy or keep is made here, later).
#[derive(Debug, Default, Clone)]
pub struct PictureHold {
    stems: std::collections::BTreeSet<String>,
}

impl PictureHold {
    /// The rings of `previews` that touch a stem carried by another game
    /// file: in another ring, in an ordinary rename of the same Apply
    /// (`others`), or not renamed at all but lying in the same folder.
    #[must_use]
    pub fn of(previews: &[GameRenamePreview], others: &[GameRenamePreview]) -> Self {
        let lower = |path: &Path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_lowercase)
        };
        // Everything this Apply moves, with its saves: not "another file".
        let mut ours: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
        for preview in previews.iter().chain(others) {
            ours.insert(preview.source.clone());
            ours.extend(preview.saves.iter().map(|save| save.source.clone()));
        }
        // The same stem in the same folder.
        let key =
            |path: &Path| lower(path).map(|stem| (path.parent().map(Path::to_path_buf), stem));
        let mut formats: BTreeMap<StemKey, std::collections::BTreeSet<PathBuf>> = BTreeMap::new();
        let mut members: BTreeMap<&str, Vec<(StemKey, String)>> = BTreeMap::new();
        let mut folders = std::collections::BTreeSet::new();
        for preview in previews.iter().chain(others) {
            if let Some(stem) = key(&preview.source) {
                formats
                    .entry(stem)
                    .or_default()
                    .insert(preview.source.clone());
            }
        }
        for preview in previews {
            let (Some(role), Some(stem), Some(name)) =
                (&preview.swap, key(&preview.source), lower(&preview.source))
            else {
                continue;
            };
            members
                .entry(role.ring.as_str())
                .or_default()
                .push((stem, name));
            folders.extend(preview.source.parent().map(Path::to_path_buf));
        }
        // Games in those folders that this Apply does not touch.
        for folder in folders {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let sidecar = is_sidecar(&path);
                if sidecar || ours.contains(&path) || !entry.file_type().is_ok_and(|t| t.is_file())
                {
                    continue;
                }
                if let Some(stem) = key(&path)
                    && formats.contains_key(&stem)
                {
                    formats.entry(stem).or_default().insert(path);
                }
            }
        }
        let mut stems = std::collections::BTreeSet::new();
        for ring in members.values() {
            if ring.iter().any(|(stem, _)| formats[stem].len() > 1) {
                stems.extend(ring.iter().map(|(_, name)| name.clone()));
            }
        }
        Self { stems }
    }

    /// Whether the picture of a move between these paths is left alone.
    #[must_use]
    pub fn holds(&self, from: &Path, to: &Path) -> bool {
        let held = |path: &Path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_lowercase)
                .is_some_and(|stem| {
                    self.stems.contains(&stem)
                        || stem
                            .find(" (swapping")
                            .is_some_and(|at| self.stems.contains(&stem[..at]))
                })
        };
        held(from) || held(to)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stems.is_empty()
    }

    /// The titles (lower case) whose pictures are left, for the page to name.
    #[must_use]
    pub fn titles(&self) -> Vec<&str> {
        self.stems.iter().map(String::as_str).collect()
    }
}

/// The renames of a ring through `temporary`: `(path now, path after)` in the
/// order they are made. `ring` holds `(file, the path it is to have)` with
/// each new path the next file's path.
#[must_use]
pub fn steps(ring: &[(PathBuf, PathBuf)], temporary: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = vec![(ring[0].0.clone(), temporary.to_path_buf())];
    for (from, to) in ring.iter().skip(1).rev() {
        out.push((from.clone(), to.clone()));
    }
    out.push((temporary.to_path_buf(), ring[0].1.clone()));
    out
}

/// A name no file has in `source`'s folder, for the step in the middle: the
/// file's own name with a word added, and its own extension.
fn free_name(source: &Path, word: &str) -> Option<PathBuf> {
    let stem = source.file_stem()?.to_str()?;
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    (0..20).find_map(|attempt| {
        let tag = if attempt == 0 {
            String::new()
        } else {
            format!(" {attempt}")
        };
        let path = source.with_file_name(format!("{stem} ({word}{tag}){extension}"));
        matches!(
            std::fs::symlink_metadata(&path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
        .then_some(path)
    })
}

/// The name a dry run gives a file to see whether it could be renamed at all.
fn dry_run_name(source: &Path) -> Option<PathBuf> {
    free_name(source, "swap check")
}

/// A preview of the file as part of a ring, or why it cannot be one. The
/// preview is for the game's final name; applying it is only through the
/// ring ([`apply_ring`]).
///
/// # Errors
/// Why the file could not be renamed even to a free name.
pub fn preview_in_ring(
    database: &Database,
    source: &Path,
    destination: &Path,
    role: SwapRole,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
) -> Result<GameRenamePreview, String> {
    // Its evidence is of the file under the name it was checked under, and a
    // ring renames each file twice.
    if crate::dat::single_archive_rename::may_ask(source) {
        return Err("A 7z or RAR file cannot swap names with others.".into());
    }
    let check = dry_run_name(source).ok_or("No free name was found to check the swap.")?;
    let name = check
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("The name is not text.")?;
    let mut preview = preview_game_rename(database, source, name, generation, save_locations)?;
    let new_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("The new name is not text.")?
        .to_string();
    preview.destination = destination.to_path_buf();
    preview.new_file_name = new_name;
    preview.notes.insert(
        0,
        format!(
            "Swaps names with {} other game{} in this folder: each takes the name another has now. \
             They are renamed together, and Undo puts every name back.",
            role.size - 1,
            if role.size == 2 { "" } else { "s" }
        ),
    );
    preview.swap = Some(role);
    Ok(preview)
}

/// What is written before a ring's first step.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    version: u32,
    group: String,
    steps: usize,
}

/// Where the notes of rings under way for `journal_dir` live: beside it, so
/// journal readers never see them.
fn note_folder(journal_dir: &Path) -> PathBuf {
    let name = journal_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".into());
    journal_dir.with_file_name(format!("{name}-swap-rings"))
}

fn note_path(journal_dir: &Path, group: &str) -> PathBuf {
    note_folder(journal_dir).join(format!("{group}.json"))
}

#[cfg(test)]
thread_local! {
    /// A test stops the ring as a crash would after this many steps: nothing
    /// is put back and the note stays.
    static CRASH_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn new_group_id() -> String {
    format!(
        "swap-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    )
}

/// What [`apply_rings`] did.
#[derive(Debug, Default)]
pub struct Applied {
    /// Each game's result: the id of the journal of its last step, or why its
    /// ring was not renamed.
    pub results: Vec<(PathBuf, Result<String, String>)>,
    /// The ids of every journal written, in the order of the steps.
    pub ids: Vec<String>,
    /// Where each game ended up from where it began: what a list that names
    /// the games is to be changed by (never the steps through the free name).
    pub net_moves: BTreeMap<PathBuf, PathBuf>,
    /// Rings left out alone because a game outside them holds a name that
    /// differs from a new one only by case, on a drive that ignores case.
    pub conflicts: Vec<crate::dat::rename_apply::preflight::NameConflict>,
}

/// A game outside the ring whose name differs from one of the ring's new names
/// only by case, where the drive ignores case (nowhere else is it a clash).
/// The folder is listed once for the whole run.
fn ring_case_conflict(
    wishes: &[(PathBuf, PathBuf)],
    listings: &mut HashMap<PathBuf, Vec<String>>,
) -> Option<crate::dat::rename_apply::preflight::NameConflict> {
    use crate::dat::rename_apply::preflight::{
        ConflictKind, ContentKnowledge, NameConflict, folder_ignores_case,
    };
    let in_ring: BTreeSet<&PathBuf> = wishes.iter().map(|(from, _)| from).collect();
    for (_, to) in wishes {
        let (Some(folder), Some(name)) = (to.parent(), to.file_name()) else {
            continue;
        };
        if !folder_ignores_case(folder) {
            continue;
        }
        let names = listings.entry(folder.to_path_buf()).or_insert_with(|| {
            std::fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        });
        let wanted = name.to_string_lossy().to_lowercase();
        if let Some(other) = names.iter().find(|other| {
            other.to_lowercase() == wanted
                && other.as_str() != name.to_string_lossy()
                && !in_ring.contains(&folder.join(other))
        }) {
            return Some(NameConflict {
                wanted: to.clone(),
                existing: folder.join(other),
                kind: ConflictKind::DifferentFileCaseInsensitiveDrive,
                known: ContentKnowledge::NotCompared,
            });
        }
    }
    None
}

/// What a run of rings is doing, for the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Reading what each move needs (library, folders, saves) and checking it.
    Preparing,
    /// Moving files to free temporary names.
    Parking,
    /// Giving files the names they are to have.
    Renaming,
    /// Writing the library, the lists and the artwork that follow the games.
    Updating,
}

/// Where a run of rings is, told before each stage of each step.
#[derive(Debug, Clone, Copy)]
pub struct Progress<'a> {
    pub stage: Stage,
    /// The step under way (1-based) and the steps in all.
    pub step: usize,
    pub of: usize,
    /// The step (1-based) that ends the block this step belongs to: a Stop
    /// asked now takes effect after it, never before, so no ring is half done.
    pub block_end: usize,
    /// Games that already have their final names.
    pub games_done: usize,
    pub games_total: usize,
    /// The games this step works on, by the names they had before the run.
    pub games: &'a [PathBuf],
    /// Files this step renames, and how many of them were checked so far
    /// (while [`Stage::Preparing`]).
    pub moves: usize,
    pub checked: usize,
    /// Files this step has renamed, counted on while it goes.
    pub moved: &'a std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// What a run tells its caller as it goes.
pub struct Hooks<'a> {
    /// The Apply this run is part of: every group of the run names it, so
    /// History shows one operation and one Undo covers it.
    pub parent: &'a str,
    /// Told each journal's id as soon as its batch is made.
    pub after_batch: &'a mut dyn FnMut(&str),
    /// Told the stage of each step (see [`Progress`]).
    pub progress: &'a mut dyn FnMut(&Progress<'_>),
}

/// One rename of a run: which ring it is a step of.
struct Hop {
    ring: usize,
    from: PathBuf,
    to: PathBuf,
}

/// Renames rings (every file of each, in any order) as ordinary one-file
/// renames of one group, all rings together: the first hop of every ring is
/// made, then the second of every ring, and so on, each round in batches of
/// at most `chunk` games of one library folder, so a long list takes as many
/// batches as its longest ring needs, not one for each ring. A ring that is
/// incomplete, or one of whose files changed since the preview, is left out
/// and says why; a step that fails puts back every step made.
///
/// `after_batch` is told each journal's id as soon as its batch is made.
pub fn apply_rings(
    members: &[&GameRenamePreview],
    database: &Database,
    journal_dir: &Path,
    save_locations: &RetroArchSaveLocations,
    chunk: usize,
    cancel: &AtomicBool,
    hooks: Hooks<'_>,
) -> Applied {
    // One file-name index for the whole Apply, kept in step batch by batch.
    super::run_cache::with_operation_names(|| {
        apply_rings_in_operation(
            members,
            database,
            journal_dir,
            save_locations,
            chunk,
            cancel,
            hooks,
        )
    })
}

fn apply_rings_in_operation(
    members: &[&GameRenamePreview],
    database: &Database,
    journal_dir: &Path,
    save_locations: &RetroArchSaveLocations,
    chunk: usize,
    cancel: &AtomicBool,
    hooks: Hooks<'_>,
) -> Applied {
    let Hooks {
        parent,
        after_batch,
        progress,
    } = hooks;
    let mut out = Applied::default();
    let mut by_ring: BTreeMap<String, Vec<&GameRenamePreview>> = BTreeMap::new();
    for preview in members {
        match &preview.swap {
            Some(role) => by_ring.entry(role.ring.clone()).or_default().push(preview),
            None => out.results.push((
                preview.source.clone(),
                Err("This game does not swap names. Nothing was changed.".into()),
            )),
        }
    }
    let mut rings: Vec<Vec<(PathBuf, PathBuf)>> = Vec::new();
    let mut listings: HashMap<PathBuf, Vec<String>> = HashMap::new();
    for ring_members in by_ring.values() {
        let refused = |out: &mut Applied, why: &str| {
            for preview in ring_members {
                out.results
                    .push((preview.source.clone(), Err(why.to_string())));
            }
        };
        let ring = match ring_of(ring_members) {
            Ok(ring) => ring,
            Err(why) => {
                refused(&mut out, &why);
                continue;
            }
        };
        if let Some((preview, _)) = ring
            .iter()
            .find(|(preview, role)| FileStamp::of(&preview.source) != Some(role.seen))
        {
            refused(
                &mut out,
                &format!(
                    "{} changed after it was checked, so none of the games that swap names with it was renamed. Check the names again. Nothing was changed.",
                    preview.source.display()
                ),
            );
            continue;
        }
        let wishes: Vec<(PathBuf, PathBuf)> = ring
            .iter()
            .map(|(preview, _)| (preview.source.clone(), preview.destination.clone()))
            .collect();
        // On a drive that ignores capitals a game outside the ring whose name
        // differs from a new name only by case would stop the whole group
        // half way: the ring is left out alone, naming both files.
        if let Some(conflict) = ring_case_conflict(&wishes, &mut listings) {
            refused(
                &mut out,
                &format!(
                    "{} and {} differ only by capital letters, and this drive treats them as one name, so none of the games that swap names with it was renamed. Nothing was changed.",
                    conflict.wanted.display(),
                    conflict.existing.display()
                ),
            );
            out.conflicts.push(conflict);
            continue;
        }
        rings.push(wishes);
    }
    // The hops of the rings, through a free name each. The rings go in blocks
    // of `chunk`: a block's rounds are all made before the next block starts,
    // so at most `chunk` files wear a temporary name at any moment.
    let mut roots: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut batches: Vec<(usize, Vec<Hop>)> = Vec::new();
    let mut taken_names: Vec<PathBuf> = Vec::new();
    let mut ready: Vec<usize> = Vec::new();
    let numbers: Vec<usize> = (0..rings.len()).collect();
    for (block_number, block) in numbers.chunks(chunk.max(1)).enumerate() {
        let mut hops: Vec<Vec<Hop>> = Vec::new();
        for &number in block {
            let wishes = &rings[number];
            let Some(temporary) =
                free_name(&wishes[0].0, "swapping").filter(|name| !taken_names.contains(name))
            else {
                for (from, _) in wishes {
                    out.results.push((
                        from.clone(),
                        Err("No free name was found for the swap. Nothing was changed.".into()),
                    ));
                }
                continue;
            };
            taken_names.push(temporary.clone());
            for (round, (from, to)) in steps(wishes, &temporary).into_iter().enumerate() {
                if hops.len() <= round {
                    hops.push(Vec::new());
                }
                hops[round].push(Hop {
                    ring: number,
                    from,
                    to,
                });
            }
            ready.push(number);
        }
        // A round's hops, by library folder, `chunk` at a time.
        for round in hops {
            let mut by_root: BTreeMap<PathBuf, Vec<Hop>> = BTreeMap::new();
            for hop in round {
                let folder = hop.from.parent().map(Path::to_path_buf).unwrap_or_default();
                let root = roots
                    .entry(folder)
                    .or_insert_with_key(|folder| {
                        super::game_rename::owning_source_root(database, &folder.join("x"))
                            .unwrap_or_else(|_| folder.clone())
                    })
                    .clone();
                by_root.entry(root).or_default().push(hop);
            }
            for (_, list) in by_root {
                let mut list = list.into_iter().peekable();
                while list.peek().is_some() {
                    batches.push((block_number, list.by_ref().take(chunk.max(1)).collect()));
                }
            }
        }
    }
    if batches.is_empty() {
        return out;
    }
    let group_id = new_group_id();
    let _held = std::fs::create_dir_all(note_folder(journal_dir))
        .ok()
        .and_then(|()| take(journal_dir, &group_id));
    if let Err(why) = write_note(journal_dir, &group_id, batches.len()) {
        for number in &ready {
            for (from, _) in &rings[*number] {
                out.results.push((from.clone(), Err(why.clone())));
            }
        }
        return out;
    }
    let total = batches.len();
    let games_total: usize = ready.iter().map(|n| rings[*n].len()).sum();
    // Hops each ring still needs; a ring is finished when it has none left.
    let mut needs: HashMap<usize, usize> = HashMap::new();
    for (_, batch) in &batches {
        for hop in batch {
            *needs.entry(hop.ring).or_default() += 1;
        }
    }
    let mut games_done = 0_usize;
    let mut last_of_ring: HashMap<usize, String> = HashMap::new();
    for (number, (block, batch)) in batches.iter().enumerate() {
        // A Stop is honoured between blocks only: a block's rounds are all
        // made, so no ring is left half done by it.
        if cancel.load(std::sync::atomic::Ordering::Relaxed)
            && number > 0
            && batches[number - 1].0 != *block
        {
            break;
        }
        let parking = batch
            .first()
            .is_some_and(|hop| hop.to.to_string_lossy().contains("(swapping"));
        let block_end = batches[number..]
            .iter()
            .take_while(|(later, _)| later == block)
            .count()
            + number;
        let in_step: BTreeSet<usize> = batch.iter().map(|hop| hop.ring).collect();
        let games: Vec<PathBuf> = in_step
            .iter()
            .flat_map(|ring| rings[*ring].iter().map(|(from, _)| from.clone()))
            .collect();
        let moved = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut say = |stage, games_done, checked| {
            progress(&Progress {
                stage,
                step: number + 1,
                of: total,
                block_end,
                games_done,
                games_total,
                games: &games,
                moves: batch.len(),
                checked,
                moved: &moved,
            });
        };
        let before = games_done;
        say(Stage::Preparing, before, 0);
        let made = if cancel.load(std::sync::atomic::Ordering::Relaxed) && number == 0 {
            Err("It was stopped.".to_string())
        } else {
            one_batch(
                database,
                journal_dir,
                save_locations,
                batch,
                &RenameGroup {
                    id: group_id.clone(),
                    step: number + 1,
                    of: total,
                    games: games_total,
                    parent: Some(parent.to_string()),
                },
                &moved,
                &mut |checked| match checked {
                    Some(checked) => say(Stage::Preparing, before, checked),
                    None if parking => say(Stage::Parking, before, batch.len()),
                    None => say(Stage::Renaming, before, batch.len()),
                },
            )
        };
        match made {
            Ok(id) => {
                for hop in batch {
                    last_of_ring.insert(hop.ring, id.clone());
                    if let Some(left) = needs.get_mut(&hop.ring) {
                        *left -= 1;
                    }
                }
                // Every move but the one to a free name gives one game the name
                // it is to have: a pair is two games, not one at its very end.
                if !parking {
                    games_done += batch.len();
                }
                say(Stage::Updating, games_done, batch.len());
                after_batch(&id);
                out.ids.push(id);
            }
            Err(why) => {
                let said = put_back(journal_dir, &group_id, &out.ids, &why);
                out.ids.clear();
                for number in &ready {
                    for (from, _) in &rings[*number] {
                        out.results.push((from.clone(), Err(said.clone())));
                    }
                }
                return out;
            }
        }
        #[cfg(test)]
        if CRASH_AFTER.with(std::cell::Cell::get) == Some(number + 1) {
            for number in &ready {
                for (from, _) in &rings[*number] {
                    out.results
                        .push((from.clone(), Err("the program stopped".into())));
                }
            }
            return out;
        }
    }
    remove_note(journal_dir, &group_id);
    for number in &ready {
        let finished = needs.get(number).is_some_and(|left| *left == 0);
        if finished {
            let id = last_of_ring.get(number).cloned().unwrap_or_default();
            for (from, to) in &rings[*number] {
                out.results.push((from.clone(), Ok(id.clone())));
                out.net_moves.insert(from.clone(), to.clone());
            }
        } else {
            for (from, _) in &rings[*number] {
                out.results.push((
                    from.clone(),
                    Err(format!(
                        "Stopped before this game's turn: {games_done} of {games_total} games that trade names were renamed. Nothing of this game was changed."
                    )),
                ));
            }
        }
    }
    out
}

/// The members in ring order, each with its role.
fn ring_of<'a>(
    members: &[&'a GameRenamePreview],
) -> Result<Vec<(&'a GameRenamePreview, SwapRole)>, String> {
    let mut ring: Vec<(&GameRenamePreview, SwapRole)> = members
        .iter()
        .filter_map(|preview| preview.swap.clone().map(|role| (*preview, role)))
        .collect();
    ring.sort_by_key(|(_, role)| role.index);
    let size = ring.first().map_or(0, |(_, role)| role.size);
    let named_alike = ring
        .iter()
        .all(|(_, role)| role.ring == ring[0].1.ring && role.size == size);
    let in_order = ring
        .iter()
        .enumerate()
        .all(|(place, (_, role))| role.index == place);
    if ring.len() != members.len()
        || ring.len() < 2
        || ring.len() != size
        || !named_alike
        || !in_order
    {
        return Err("The games that swap names must all be renamed together, and one of them is missing from this rename. Nothing was changed.".into());
    }
    let joined = (0..ring.len()).all(|i| {
        let next = &ring[(i + 1) % ring.len()].0.source;
        ring[i].0.destination == *next && ring[i].0.source.parent() == next.parent()
    });
    if !joined {
        return Err(
            "The games that swap names no longer match each other. Check the names again. Nothing was changed."
                .into(),
        );
    }
    Ok(ring)
}

fn one_batch(
    database: &Database,
    journal_dir: &Path,
    save_locations: &RetroArchSaveLocations,
    hops: &[Hop],
    group: &RenameGroup,
    moved: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    // Told how many files are checked; `None` when the checks are over.
    stage: &mut dyn FnMut(Option<usize>),
) -> Result<String, String> {
    let began = std::time::Instant::now();
    let _ = (
        super::run_cache::take_reads(),
        super::game_rename::take_preview_times(),
    );
    // Each move's library row and the file names it is listed under now and
    // will be after the move, so the operation's file-name index follows it.
    let listed: Vec<(i64, Vec<Vec<u8>>)> = hops
        .iter()
        .filter_map(|hop| {
            let id = database
                .find_archive_id_by_absolute_path(&hop.from)
                .ok()??;
            let names = [&hop.from, &hop.to]
                .iter()
                .filter_map(|path| path.file_name())
                .map(|name| name.as_bytes().to_vec())
                .collect();
            Some((id, names))
        })
        .collect();
    // One scope for the whole batch's previews: the library folders, each
    // folder's listing and sidecar texts, the History journals and the save
    // folders are read once for the batch, not once per move. Nothing is
    // renamed inside it; the batch is applied after it ends.
    let mut make = || -> Result<Vec<GameRenamePreview>, String> {
        let mut previews = Vec::with_capacity(hops.len());
        for (checked, hop) in hops.iter().enumerate() {
            stage(Some(checked));
            let name = hop
                .to
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("A new name is not text.")?;
            previews.push(preview_game_rename(
                database,
                &hop.from,
                name,
                1,
                save_locations,
            )?);
        }
        Ok(previews)
    };
    let previews = super::run_cache::scoped_for(database, hops.len(), &mut make)?;
    let previewed = began.elapsed();
    let times = super::game_rename::take_preview_times();
    let reads = super::run_cache::take_reads();
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    stage(None);
    let read_before = process_bytes_read();
    let sources: std::collections::HashSet<PathBuf> =
        hops.iter().map(|hop| hop.from.clone()).collect();
    let counted = moved.clone();
    let watch: crate::dat::rename_apply::gate_pause::RecordTold =
        std::sync::Arc::new(move |record| {
            let now = (record.entries.iter())
                .filter(|entry| {
                    entry.state == crate::dat::rename_apply::EntryState::Applied
                        && sources.contains(&entry.source_path)
                })
                .count();
            counted.store(now, std::sync::atomic::Ordering::Relaxed);
        });
    let made = crate::dat::rename_apply::gate_pause::watching_records(watch, || {
        apply_game_rename_batch_in_group(
            &refs,
            &approval,
            database,
            journal_dir,
            &AtomicBool::new(false),
            save_locations,
            Some(group),
        )
    })
    .map(|outcome| outcome.transaction.transaction_id);
    // Made, failed or half made: the index follows what the library holds now.
    super::run_cache::names_changed(database, &listed);
    let (writes, write_seconds, write_bytes) =
        crate::dat::rename_apply::journal::take_checkpoint_stats();
    let say = |line: String| super::rename_timings::note(journal_dir, &line);
    say(format!(
        "swap rename step {} of {}: applying wrote the journal {} times in {:.1} s, {} entries rewritten in all, and this program read {} MB meanwhile (all its threads)",
        group.step,
        group.of,
        writes,
        write_seconds,
        write_bytes,
        process_bytes_read().saturating_sub(read_before) / 1_000_000
    ));
    say(format!(
        "swap rename step {} of {}: seconds by part of the apply ({})",
        group.step,
        group.of,
        crate::dat::rename_apply::journal::take_phase_report()
    ));
    say(format!(
        "swap rename step {} of {}: {} moves, {:.1} s making each move's preview, {:.1} s applying",
        group.step,
        group.of,
        hops.len(),
        previewed.as_secs_f64(),
        (began.elapsed() - previewed).as_secs_f64()
    ));
    say(format!(
        "swap rename step {} of {}: preview seconds by part (library lookups {:.1}, sidecars {:.1}, save search {:.1}, save owners {:.1}, plan {:.1}, catalogue {:.1})",
        group.step, group.of, times[0], times[1], times[2], times[3], times[4], times[5]
    ));
    say(format!(
        "swap rename step {} of {}: disk and library reads for {} moves' previews (library folder lists {}, folder listings {}, sidecar folders {}, journal folders {})",
        group.step,
        group.of,
        hops.len(),
        reads[0],
        reads[1],
        reads[2],
        reads[3]
    ));
    made
}

/// Bytes this program has asked to read so far (`rchar`), 0 where unknown.
fn process_bytes_read() -> u64 {
    std::fs::read_to_string("/proc/self/io")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("rchar:")?.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// Puts back the steps made, last first, and says how it went.
fn put_back(journal_dir: &Path, group: &str, done: &[String], why: &str) -> String {
    let never = AtomicBool::new(false);
    let failed = done
        .iter()
        .rev()
        .filter(|id| undo_rename_group_step(journal_dir, id, &never).is_err())
        .count();
    if failed == 0 {
        remove_note(journal_dir, group);
        format!("{why} The names it had changed were put back.")
    } else {
        format!(
            "{why} Some names could not be put back: Undo this rename in History to restore every name."
        )
    }
}

/// Undoes one finished step of a ring on its own.
fn undo_rename_group_step(
    journal_dir: &Path,
    id: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    super::game_rename::undo_rename_by_id(journal_dir, id, cancel)
}

fn write_note(journal_dir: &Path, group: &str, steps: usize) -> Result<(), String> {
    let note = Note {
        version: 1,
        group: group.to_string(),
        steps,
    };
    let text = serde_json::to_string(&note).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(note_folder(journal_dir))
        .map_err(|error| error.to_string())
        .and_then(|()| {
            crate::atomic_write_text(&note_path(journal_dir, group), &text)
                .map_err(|error| error.to_string())
        })
        .map_err(|error| {
            format!(
                "The swap was not started, because EmuWiz could not write down what it was going to do ({error}). Nothing was changed."
            )
        })
}

/// The lock a swap holds while it runs, and a settling takes to be sure no
/// program is still renaming (a lock on a file belongs to whoever holds it
/// open, so it is the same for a jail or another process namespace, and it is
/// let go by the system when the program stops, however it stops).
fn lock_path(journal_dir: &Path, group: &str) -> PathBuf {
    note_folder(journal_dir).join(format!("{group}.lock"))
}

/// Takes the lock of `group`; `None` when someone holds it, or it cannot be
/// taken (then nothing is concluded).
fn take(journal_dir: &Path, group: &str) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(journal_dir, group))
        .ok()?;
    // SAFETY: the descriptor is open and owned by `file` for the call.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(file)
}

fn remove_note(journal_dir: &Path, group: &str) {
    let _ = std::fs::remove_file(lock_path(journal_dir, group));
    let path = note_path(journal_dir, group);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("{}: {error}", path.display());
    }
}

/// What [`settle_unfinished`] did with one ring left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Every step had been made: only the note was removed.
    Finished(String),
    /// The names were put back through the group's Undo.
    PutBack(String),
    /// Not yet: a step is still being recovered the ordinary way, or the
    /// names could not all be put back (the words say which).
    Waiting(String, String),
}

/// Settles every ring a crash left part-way, from its note and the journals:
/// a ring whose steps were all made is finished; any other is put back by the
/// group's Undo. A step caught in the middle is the ordinary recovery's to
/// settle first, so the ring waits for it.
pub fn settle_unfinished(journal_dir: &Path) -> Vec<Settled> {
    // Called every 20 seconds: rings that could not be settled last time are
    // not worked out again (every journal read, each folder resolved) while
    // nothing they depend on changed: the journals, the notes and the
    // mounted drives. A slow backstop tries again anyway.
    let stamp = WaitStamp::now(journal_dir);
    {
        let waited = WAITED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((kept, at, outcome)) = waited.as_ref()
            && *kept == stamp
            && at.elapsed() < WAIT_BACKSTOP
        {
            return outcome.clone();
        }
    }
    let outcome = settle(journal_dir, true, true, None);
    let only_waiting = !outcome.is_empty()
        && outcome
            .iter()
            .all(|settled| matches!(settled, Settled::Waiting(..)));
    *WAITED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = only_waiting.then(|| {
        (
            WaitStamp::now(journal_dir),
            std::time::Instant::now(),
            outcome.clone(),
        )
    });
    outcome
}

/// Settles one ring after the person chose what happens to its rename (Leave
/// it as it is: a ring cannot stay half-made, so its names are put back or
/// its last steps are recognised as made). Not held back by the card.
pub fn settle_after_choice(journal_dir: &Path, group: &str) -> Vec<Settled> {
    // The choice changes what the waiting rings depend on: nothing kept from
    // an earlier try is used.
    *WAITED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    settle(journal_dir, true, false, Some(group))
}

/// How long rings left waiting go without a new try while nothing changed.
const WAIT_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(600);

/// What rings left waiting depend on: the journal and note folders (any
/// journal or note written, renamed or removed moves their time or count)
/// and the mount table (a drive that comes back).
#[derive(Clone, PartialEq, Eq)]
struct WaitStamp {
    journal_dir: PathBuf,
    journals: (Option<std::time::SystemTime>, usize),
    notes: (Option<std::time::SystemTime>, usize),
    mounts: Option<u64>,
}

impl WaitStamp {
    fn now(journal_dir: &Path) -> Self {
        let folder = |dir: &Path| {
            (
                std::fs::metadata(dir).and_then(|m| m.modified()).ok(),
                std::fs::read_dir(dir).map_or(0, Iterator::count),
            )
        };
        Self {
            journal_dir: journal_dir.to_path_buf(),
            journals: folder(journal_dir),
            notes: folder(&note_folder(journal_dir)),
            mounts: std::fs::read("/proc/self/mountinfo").ok().map(|table| {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                table.hash(&mut hasher);
                hasher.finish()
            }),
        }
    }
}

type Waited = Option<(WaitStamp, std::time::Instant, Vec<Settled>)>;
static WAITED: std::sync::Mutex<Waited> = std::sync::Mutex::new(None);

/// [`settle_unfinished`]; `respect_owner` leaves alone a swap whose program
/// is still running (it holds the lock of its group). `wait_for_choice`
/// leaves a ring alone while its rename is offered on the Rename Games card.
/// `only` limits it to one group.
fn settle(
    journal_dir: &Path,
    respect_owner: bool,
    wait_for_choice: bool,
    only: Option<&str>,
) -> Vec<Settled> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(note_folder(journal_dir)) else {
        return out;
    };
    let mut notes: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    notes.sort();
    // Read once for every note, again only after an Undo below wrote.
    let mut listed: Option<(Vec<_>, Vec<_>)> = None;
    for path in notes {
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Some(note) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Note>(&bytes).ok())
        else {
            continue;
        };
        if only.is_some_and(|group| group != note.group) {
            continue;
        }
        // Its program is still running: the swap is under way, not left.
        let _mine = if respect_owner {
            match take(journal_dir, &note.group) {
                Some(held) => Some(held),
                None => continue,
            }
        } else {
            None
        };
        let (journals, unreadable) = listed
            .get_or_insert_with(|| crate::dat::rename_apply::journal::list_journals(journal_dir));
        if !unreadable.is_empty() {
            // What the group did cannot be told: nothing is concluded.
            out.push(Settled::Waiting(
                note.group,
                "a rename record could not be read".into(),
            ));
            continue;
        }
        let parts: Vec<_> = journals
            .iter()
            .filter(|journal| rename_group_of(journal).is_some_and(|group| group.id == note.group))
            .collect();
        let in_flight = parts.iter().any(|part| {
            matches!(
                part.state,
                TransactionState::Applying | TransactionState::RollingBack
            )
        });
        if in_flight {
            out.push(Settled::Waiting(
                note.group,
                "a step is still being recovered".into(),
            ));
            continue;
        }
        // A rename the person has been offered a choice about (the card on
        // Rename Games: Undo it, Leave it, History) is not settled behind
        // their back: its games stay as they are until they choose. Undo it
        // from the card puts the names back; once the request is closed or
        // undone it is no longer open here and the ring is settled as before.
        if wait_for_choice
            && !parts.is_empty()
            && !(applied_all(&parts, note.steps))
            && super::bulk_request::open_requests(journal_dir, journals)
                .iter()
                .any(|request| request.id == note.group)
        {
            out.push(Settled::Waiting(
                note.group,
                "the rename waits for your choice on the Rename Games page".into(),
            ));
            continue;
        }
        let applied = parts
            .iter()
            .filter(|part| part.state == TransactionState::Applied)
            .count();
        if parts.is_empty() {
            remove_note(journal_dir, &note.group);
            out.push(Settled::PutBack(note.group));
        } else if applied == note.steps && parts.len() == note.steps {
            remove_note(journal_dir, &note.group);
            out.push(Settled::Finished(note.group));
        } else {
            let id = parts[0].transaction_id.clone();
            let undone = undo_rename_group(journal_dir, &id, &AtomicBool::new(false));
            listed = None;
            match undone {
                Ok(_) => {
                    remove_note(journal_dir, &note.group);
                    out.push(Settled::PutBack(note.group));
                }
                Err(why) => out.push(Settled::Waiting(note.group, why)),
            }
        }
    }
    out
}

/// Whether every one of the group's `steps` was made and recorded as applied.
fn applied_all(parts: &[&crate::dat::rename_apply::RenameTransaction], steps: usize) -> bool {
    parts.len() == steps
        && parts
            .iter()
            .all(|part| part.state == TransactionState::Applied)
}

/// What History and the Undo preview should show for a rename group: each
/// file that passed through a temporary name is ONE entry, from the name it
/// had to the name it ended with, so a ring of three games reads as three
/// games and not as four renames. For showing and counting only: Undo and
/// recovery always read the journal as written.
pub fn netted_for_display(
    transaction: &crate::dat::rename_apply::RenameTransaction,
) -> std::borrow::Cow<'_, crate::dat::rename_apply::RenameTransaction> {
    use crate::dat::rename_apply::model::TransactionOperation;
    use std::borrow::Cow;
    if rename_group_of(transaction).is_none() {
        return Cow::Borrowed(transaction);
    }
    let renames = |e: &crate::dat::rename_apply::model::TransactionEntry| {
        matches!(e.operation, TransactionOperation::RenameMove)
    };
    let temporary = |e: &crate::dat::rename_apply::model::TransactionEntry| {
        e.destination_path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains("(swapping"))
    };
    if !transaction
        .entries
        .iter()
        .any(|e| renames(e) && temporary(e))
    {
        return Cow::Borrowed(transaction);
    }
    // Where each name is renamed from. A merged entry keeps its own, so this
    // stays right; looking for it among all files each time froze History for
    // many seconds on a large rename with thousands of swapped names.
    let mut from: std::collections::HashMap<&Path, Vec<usize>> = std::collections::HashMap::new();
    for (at, entry) in transaction.entries.iter().enumerate() {
        if renames(entry) {
            from.entry(&entry.source_path).or_default().push(at);
        }
    }
    let mut entries: Vec<Option<_>> = transaction.entries.iter().cloned().map(Some).collect();
    let mut changed = false;
    // A chain is x -> t then t -> y with both in this group; follow it to its end.
    for i in 0..entries.len() {
        while let Some(first) = entries[i].as_ref() {
            if !renames(first) || !temporary(first) {
                break;
            }
            let next = from
                .get(first.destination_path.as_path())
                .into_iter()
                .flatten()
                .copied()
                .find(|j| {
                    entries[*j]
                        .as_ref()
                        .is_some_and(|next| next.destination_path != first.source_path)
                });
            let Some(next) = next.and_then(|j| entries[j].take()) else {
                break;
            };
            let Some(first) = entries[i].as_mut() else {
                break;
            };
            first.destination_path = next.destination_path;
            first.proposed_basename = next.proposed_basename;
            first.identity = next.identity;
            first.state = next.state;
            changed = true;
        }
    }
    if !changed {
        return Cow::Borrowed(transaction);
    }
    let mut netted = transaction.clone();
    netted.entries = entries.into_iter().flatten().collect();
    Cow::Owned(netted)
}

#[cfg(test)]
#[path = "swap_groups_tests.rs"]
mod tests;
