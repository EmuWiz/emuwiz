//! Persistent private copies of games whose emulator saves beside or inside
//! the game file.
//!
//! RetroArch's MSX core keeps a cartridge's battery save as `<rom>.sav` next
//! to the ROM, and VICE can write an EasyFlash cartridge's saves into the
//! `.crt`. A cartridge taken out of a ZIP runs from a temporary folder, where
//! those saves would be lost, so the emulator is handed a copy kept in
//! EmuWiz's data folder instead:
//!
//! `<data>/game-working/<sha256 prefix of the game>/<file name>`
//!
//! It is the route Amiga hard-disk games use ([`super::amiga_hdf_working_copy`]):
//! made after every launch check, created once, never overwritten, never
//! pruned, and reused so saves survive. The archive is never written.
//!
//! A loose C64 cartridge and a loose X68000 hard-disk image (`.hdf`; the
//! Library does not list those yet) are kept the same way. The loose C64 or
//! C128 disks of one game share one folder. Not covered: a loose MSX cartridge
//! is started from the original, which may already have its battery save
//! beside it. Tapes are not written to.
//!
//! A floppy game saves into its disks, so its whole set is kept the same way,
//! whether it came out of an archive or is a loose disk:
//!
//! `<data>/game-working/<sha256 prefix of the set>/{01,02,...}/<prefix>/<disk>`
//!
//! with the playlist that names them and a receipt ([`SetReceipt`]) other
//! parts of EmuWiz can find saves by: a disk whose digest differs from its
//! pristine one has been written to.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::amiga_hdf_working_copy::{
    ensure_private_dir, redirect_arguments, small_working_copy_as, small_working_copy_for,
};
use super::save_disk::{self, ADDED};
use super::{computer_play, loose_disk_set, msx_turbo_r};
use crate::emulator_environment::retroarch::ProfileRef;
use crate::floppy_set_stage;

/// Folder name under the EmuWiz data directory.
pub const WORKING_COPY_DIR: &str = "game-working";

fn has_extension(content: &Path, wanted: &str) -> bool {
    content
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(wanted))
}

const COMMODORE_64: &str = "Commodore 64";

/// Loose disk images the system's emulator writes a game's saves into, each
/// kept by itself. VICE writes to all of these. Caprice32 (cap32) writes a
/// CPC disk's changes beside it, in the copy's folder (see
/// [`computer_play::saves_kept_with_copy`]), and never into the disk. Its tape formats are not here:
/// VICE left a `.t64` and a `.tap` untouched even by a program saving to them,
/// for its RetroArch core has no RECORD button.
fn loose_disk_formats(platform_id: &str) -> &'static [&'static str] {
    match platform_id {
        COMMODORE_64 => &["d64", "g64", "d71", "d81", "d81ns"],
        "Commodore 128" => &["d64", "g64", "d71", "d81"],
        // blueMSX writes a game's saves into its disk.
        "Amstrad CPC" | msx_turbo_r::PLATFORM => &["dsk"],
        _ => &[],
    }
}

pub(super) fn is_loose_disk(platform_id: &str, content: &Path) -> bool {
    loose_disk_formats(platform_id)
        .iter()
        .any(|format| has_extension(content, format))
}

/// A loose file the emulator writes into that is kept by itself: VICE saves
/// an EasyFlash cartridge into its `.crt` and a game's saves into its disks,
/// PX68k writes to the hard-disk image. A file taken out of an archive for
/// this launch is not loose: its copy must name the archive it came from, or
/// the game's Saves page and its automatic backups cannot find it.
fn is_loose_single_file(platform_id: &str, content: &Path) -> bool {
    !crate::zip_cartridge_stage::is_staged_copy(content)
        && (is_loose_disk(platform_id, content)
            || (platform_id == COMMODORE_64 && has_extension(content, "crt"))
            || (platform_id == floppy_set_stage::X68000 && has_extension(content, "hdf")))
}

/// Whether this launch runs from a persistent copy: a cartridge taken out of
/// an archive (a loose MSX one may already have saves beside it), every floppy
/// and hard disk, and a loose C64 cartridge or disk, since the emulator writes
/// into the file itself.
pub fn applies(platform_id: &str, content: &Path) -> bool {
    if is_loose_single_file(platform_id, content) {
        return true;
    }
    let staged = crate::zip_cartridge_stage::is_staged_copy(content);
    if let Some(formats) = floppy_set_stage::formats(platform_id) {
        return staged
            || content
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| formats.iter().any(|f| f.eq_ignore_ascii_case(e)));
    }
    staged && crate::zip_cartridge_stage::computer_cartridge_formats(platform_id).is_some()
}

#[cfg(test)]
thread_local! {
    /// A made-up root for the test on this thread; see [`root`].
    pub(super) static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Where the copies are kept.
pub fn root() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(root) = TEST_ROOT.with(|slot| slot.borrow().clone()) {
        return Ok(root);
    }
    Ok(crate::app_dirs::data_dir()
        .map_err(|error| format!("EmuWiz data folder unavailable: {error}"))?
        .join(WORKING_COPY_DIR))
}

/// Makes the copy when there is none yet and points the command at it.
pub(crate) fn redirect_for_launch(
    platform_id: &str,
    content: &Path,
    profile: &ProfileRef,
    arguments: &mut [OsString],
) -> Result<(), String> {
    if !applies(platform_id, content) {
        // Anything else would start as an MSX2.
        if platform_id == msx_turbo_r::PLATFORM {
            return Err(
                "EmuWiz starts MSX turbo R games from their disk images (.dsk files) only".into(),
            );
        }
        return Ok(());
    }
    redirect_for_launch_at(&root()?, platform_id, content, profile, arguments)
}

fn redirect_for_launch_at(
    root: &Path,
    platform_id: &str,
    content: &Path,
    profile: &ProfileRef,
    arguments: &mut [OsString],
) -> Result<(), String> {
    let root = root.to_path_buf();
    if floppy_set_stage::formats(platform_id).is_some()
        && !is_loose_single_file(platform_id, content)
    {
        let started = redirect_set_as(&root, platform_id, content, arguments, &names_in_history)?;
        if platform_id == floppy_set_stage::PC_8801 {
            super::pc8801_disk_saves::keep_writes_to(&started, profile)?;
        }
        return Ok(());
    }
    if is_loose_single_file(platform_id, content) {
        return if is_loose_disk(platform_id, content) {
            let own_saves = computer_play::saves_kept_with_copy(platform_id);
            let (started, home) =
                redirect_loose_disks_home(&root, content, arguments, &names_in_history, own_saves)?;
            if platform_id == msx_turbo_r::PLATFORM {
                return msx_turbo_r::start_as_turbo_r(&started, profile, arguments);
            }
            let store = computer_play::Store::of(&root, content, &digest_of(content)?)?;
            let play = store.play()?;
            // Nothing chosen is the controller's left stick for the joystick,
            // and that is never a reason not to play: the D-pad works anyway.
            // Saves that cannot be kept with the copy are.
            let chosen = play != computer_play::Play::default() || own_saves;
            let settings = match super::copy_settings::Settings::of(profile) {
                Ok(settings) => settings,
                Err(_) if !chosen => return Ok(()),
                Err(error) => return Err(error),
            };
            match computer_play::prepare(
                &settings, arguments, &started, &home, own_saves, &store, &play,
            ) {
                Err(_) if !chosen => Ok(()),
                done => done,
            }
        } else {
            redirect_loose_into(&root, content, arguments, &names_in_history)
        };
    }
    redirect_into(&root, content, arguments)
}

/// The names EmuWiz's own Rename History proves a file had, newest first.
pub(crate) type History<'a> = &'a dyn Fn(&Path) -> Result<Vec<PathBuf>, String>;

pub fn names_in_history(path: &Path) -> Result<Vec<PathBuf>, String> {
    let journal = crate::dat::rename_apply::journal::default_rename_transaction_dir()
        .map_err(|e| e.to_string())?;
    names_in(&journal, path)
}

/// Its earlier paths, then the paths it had until a rename was undone.
fn names_in(journal: &Path, path: &Path) -> Result<Vec<PathBuf>, String> {
    use crate::dat::rename_apply::model::EntryState;
    let mut names =
        crate::dat::rom_organisation::game_rename::earlier_paths_from_history(journal, path)?;
    let (transactions, _) = crate::dat::rename_apply::journal::list_journals(journal);
    names.extend(
        transactions
            .iter()
            .filter(|t| crate::dat::rom_organisation::is_organisation_transaction(t))
            .flat_map(|t| &t.entries)
            .filter(|e| e.state == EntryState::RolledBack && e.source_path == path)
            .map(|e| e.destination_path.clone()),
    );
    Ok(names)
}

/// The name a loose file's copy goes by: its own, or one it had before EmuWiz
/// renamed it when only that one has a copy. A copy is for the same bytes
/// whatever it is called (`kept` looks for that), so no other game's is taken.
/// A rename made elsewhere is not known, and starts a copy of its own.
fn name_of_copy(
    content: &Path,
    kept: &dyn Fn(&str) -> bool,
    kept_by_any_name: &dyn Fn() -> bool,
    history: History,
) -> Result<String, String> {
    let current = content
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the game has no name")?;
    if kept(current) {
        return Ok(current.to_string());
    }
    match history(content) {
        Ok(paths) => Ok(paths
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
            .find(|name| kept(name))
            .unwrap_or(current)
            .to_string()),
        Err(why) if kept_by_any_name() => Err(format!(
            "this game may have been renamed since it was last played and already has a private \
             copy with saves, but EmuWiz cannot tell ({why}). Nothing was changed"
        )),
        Err(_) => Ok(current.to_string()),
    }
}

/// [`redirect_into`] for a game that is not from an archive, found again after
/// EmuWiz renamed it. The emulator is always given the game's present name,
/// which its save states go by.
pub(crate) fn redirect_loose_into(
    root: &Path,
    content: &Path,
    arguments: &mut [OsString],
    history: History,
) -> Result<(), String> {
    let started = keep_loose(root, content, history)?;
    redirect_arguments(arguments, content, &started)
}

/// Keeps every disk of the game `content` is a disk of. Several are started
/// from a private playlist, which RetroArch swaps disks by.
#[cfg(test)]
pub(crate) fn redirect_loose_disks(
    root: &Path,
    content: &Path,
    arguments: &mut [OsString],
    history: History,
) -> Result<PathBuf, String> {
    redirect_loose_disks_home(root, content, arguments, history, false).map(|(started, _)| started)
}

/// [`redirect_loose_disks`], and the game's own private folder, whose backups
/// take in what is saved there.
///
/// With `saves_by_name` the emulator keeps a disk's saves beside it by the
/// disk's file name (Caprice32): the disks are then started by their copies'
/// own names, which an EmuWiz rename does not change, never by a link with
/// the current name; and the folder is the same whichever disk is started,
/// with the saves the game's other kept folders hold copied into it.
fn redirect_loose_disks_home(
    root: &Path,
    content: &Path,
    arguments: &mut [OsString],
    history: History,
    saves_by_name: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let (kept, folders) = keep_loose_disks_home(root, content, history, saves_by_name)?;
    let home = if saves_by_name {
        saves_home(&folders)?
    } else {
        folders.first().cloned().ok_or("the game has no disk")?
    };
    let started = match kept.as_slice() {
        [only] => only.clone(),
        several => disk_list(root, content, several, "m3u", "")?,
    };
    redirect_arguments(arguments, content, &started)?;
    Ok((started, home))
}

/// What the game `content` is played with. Makes no copy.
pub(crate) fn play_of(root: &Path, content: &Path) -> Result<computer_play::Play, String> {
    computer_play::Store::of(root, content, &digest_of(content)?)?.play()
}

/// Keeps what the player chose for the game `content`. Makes no copy either.
pub(crate) fn choose_play(
    root: &Path,
    content: &Path,
    choice: computer_play::Choice,
) -> Result<(), String> {
    computer_play::Store::of(root, content, &digest_of(content)?)?.choose(choice)
}

/// A loose disk and where its copy may already be.
struct LooseDisk {
    source: PathBuf,
    digest: String,
    /// What the copy may be called: its name now, then earlier ones.
    names: Vec<String>,
    /// The kept folders that hold it, and under which name.
    held: Vec<(PathBuf, String)>,
}

impl LooseDisk {
    fn look(root: &Path, source: &Path, history: History) -> Result<Self, String> {
        let digest = digest_of(source)?;
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("the disk has no name")?;
        let mut names = vec![name.to_string()];
        let unknown = match history(source) {
            Ok(paths) => {
                let earlier = paths.iter().filter_map(|p| p.file_name()?.to_str());
                names.extend(earlier.map(str::to_string));
                None
            }
            Err(why) => Some(why),
        };
        let mut held = Vec::new();
        let mut folders: Vec<PathBuf> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        folders.sort();
        for folder in folders {
            // Only a folder made here: a set out of an archive is that
            // archive's own.
            if !is_game_folder(&folder) {
                continue;
            }
            let inside = folder.join(&digest[..24]);
            let is_file = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
            if let Some(name) = names.iter().find(|name| is_file(&inside.join(name))) {
                held.push((folder, name.clone()));
            } else if let Some(why) = &unknown
                && std::fs::read_dir(&inside)
                    .is_ok_and(|list| list.flatten().any(|e| is_file(&e.path())))
            {
                return Err(format!(
                    "this disk may have been renamed since it was last played and already has \
                     a private copy with saves, but EmuWiz cannot tell ({why}). Nothing was \
                     changed"
                ));
            }
        }
        Ok(Self {
            source: source.to_path_buf(),
            digest,
            names,
            held,
        })
    }
}

/// Written in a game's folder of loose disks when it is made.
const LOOSE_DISKS: &str = "emuwiz-loose-disks.json";

fn is_game_folder(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir())
        && std::fs::symlink_metadata(folder.join(LOOSE_DISKS)).is_ok_and(|m| m.is_file())
}

/// Keeps all disks of one game in one folder, the game's, so that they are
/// backed up and restored together: `<key>/<digest prefix>/<disk>`. The folder
/// is found again by any disk it holds, so one added, left out or renamed
/// later changes nothing for the others. Returns what the emulator is given
/// for each disk, `content`'s first.
///
/// The disks the player added to it come after its own.
fn keep_loose_disks(root: &Path, content: &Path, history: History) -> Result<Vec<PathBuf>, String> {
    keep_loose_disks_home(root, content, history, false).map(|(kept, _)| kept)
}

/// [`keep_loose_disks`], and the kept folders of the game's disks, the first
/// disk's first. `copy_names`: see [`keep_own_disks`].
fn keep_loose_disks_home(
    root: &Path,
    content: &Path,
    history: History,
    copy_names: bool,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let (mut kept, folders) = keep_own_disks(root, content, history, copy_names, &[])?;
    if folders.is_empty() {
        return Err("the game has no disk".into());
    }
    for folder in &folders {
        kept.extend(added_disks(folder)?);
    }
    Ok((kept, folders))
}

/// The most a save beside a disk may be to be copied between folders.
const MAX_SAVE_BYTES: u64 = 16 * 1024 * 1024;

/// The folder a game's saves are kept in, whichever disk is started: the
/// first, by path, of the kept folders holding its disks. A disk played by
/// itself before it was known to be this game's has its own folder, and its
/// saves there: each is copied into that folder, and checked, unless an equal
/// one is there already. Nothing is moved or deleted. Two different saves for
/// one disk refuse the launch, for only the player can say which to keep.
///
/// What was copied in is written down in the folder ([`TAKEN_IN`]), by the
/// folder it came from and its SHA-256: once the game has saved over it
/// there, the original left as it was is no conflict. An original that has
/// changed since it was copied in is.
fn saves_home(folders: &[PathBuf]) -> Result<PathBuf, String> {
    let home = folders
        .iter()
        .min()
        .cloned()
        .ok_or("the game has no disk")?;
    let noted = home.join(TAKEN_IN);
    let mut taken_in: std::collections::BTreeMap<String, String> = match std::fs::read(&noted) {
        Ok(text) => serde_json::from_slice(&text)
            .map_err(|e| format!("{} cannot be read: {e}", noted.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(format!("{} cannot be read: {e}", noted.display())),
    };
    let before = taken_in.clone();
    for other in folders.iter().filter(|folder| **folder != home) {
        let from = other.file_name().unwrap_or_default().to_string_lossy();
        for (relative, bytes) in saves_in(other)? {
            let target = home.join(&relative);
            let key = format!("{from}/{}", relative.display());
            let digest = hex(&Sha256::digest(&bytes));
            match std::fs::symlink_metadata(&target) {
                Ok(_) => {
                    let same = std::fs::read(&target).ok().as_deref() == Some(bytes.as_slice());
                    if same {
                        taken_in.insert(key, digest);
                    } else if taken_in.get(&key) != Some(&digest) {
                        return Err(format!(
                            "this game's disks were played separately before, and two different \
                             saves are kept for {}: in {} and in {}. EmuWiz will not choose \
                             between them. Back up both on the game's Saves page, then make them \
                             the same, with the one you want to keep, and play again",
                            relative.display(),
                            home.display(),
                            other.display(),
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    taken_in.insert(key, digest);
                    if let Some(parent) = target.parent() {
                        ensure_private_dir(parent)?;
                    }
                    create_whole(&target, &bytes)
                        .map_err(|e| format!("a save could not be copied: {e}"))?;
                    if std::fs::read(&target).ok().as_deref() != Some(bytes.as_slice()) {
                        return Err(format!(
                            "a save copied to {} does not read back the same",
                            target.display()
                        ));
                    }
                }
                Err(e) => return Err(format!("{} cannot be checked: {e}", target.display())),
            }
        }
    }
    if taken_in != before {
        let text = serde_json::to_vec_pretty(&taken_in).map_err(|e| e.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(&home).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut file, &text).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(&noted)
            .map_err(|e| format!("what was copied in could not be written down: {e}"))?;
    }
    Ok(home)
}

/// In a game's saves folder: the saves copied in from its other kept
/// folders, `<folder>/<save>` to the SHA-256 they were copied with.
const TAKEN_IN: &str = "emuwiz-saves-taken-in.json";

/// The saves the emulator keeps beside a kept folder's disks, by path inside
/// it: `*.sav` in the folder, or in a folder of the core's (RetroArch sorts
/// saves by core). Never a disk's own folder or an added disk's.
fn saves_in(folder: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
    let list = |dir: &Path| -> Result<Vec<std::fs::DirEntry>, String> {
        std::fs::read_dir(dir)
            .and_then(Iterator::collect)
            .map_err(|e| format!("cannot look for saves in {}: {e}", dir.display()))
    };
    let is_save = |name: &str| name.ends_with(".sav") && !name.starts_with('.');
    let mut found = Vec::new();
    let mut take = |path: PathBuf, relative: PathBuf| -> Result<(), String> {
        let about = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if !about.is_file() {
            return Err(format!("{} is not an ordinary file", path.display()));
        }
        if about.len() > MAX_SAVE_BYTES {
            return Err(format!("{} is too large to be a save", path.display()));
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        found.push((relative, bytes));
        Ok(())
    };
    for entry in list(folder)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let is_disk_folder = name.len() == 24 && name.bytes().all(|b| b.is_ascii_hexdigit());
        if kind.is_dir() && !is_disk_folder && !name.starts_with(ADDED) {
            for inner in list(&entry.path())? {
                let inner_name = inner.file_name().to_string_lossy().into_owned();
                if is_save(&inner_name) {
                    take(inner.path(), Path::new(&name).join(&inner_name))?;
                }
            }
        } else if is_save(&name) {
            take(entry.path(), PathBuf::from(&name))?;
        }
    }
    found.sort();
    Ok(found)
}

/// The disks in a game's folder that the player added, by name.
fn added_disks(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let list = |dir: &Path| -> Result<Vec<std::fs::DirEntry>, String> {
        std::fs::read_dir(dir)
            .and_then(Iterator::collect)
            .map_err(|e| format!("cannot look for save disks: {e}"))
    };
    let mut added = Vec::new();
    for entry in list(folder)? {
        let is_added = entry.file_name().to_string_lossy().starts_with(ADDED);
        if is_added && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            for disk in list(&entry.path())? {
                if disk.file_type().is_ok_and(|kind| kind.is_file())
                    && !disk.file_name().to_string_lossy().starts_with('.')
                {
                    added.push(disk.path());
                }
            }
        }
    }
    added.sort_by_key(|path| path.file_name().map(std::ffi::OsStr::to_owned));
    Ok(added)
}

/// Adds an empty formatted disk called `name` to the private disks of the game
/// `content` is a disk of, for it to save onto. Nothing that is there is
/// changed. Returns the disk.
pub(crate) fn add_save_disk(
    root: &Path,
    platform_id: &str,
    content: &Path,
    name: &str,
    history: History,
) -> Result<PathBuf, String> {
    let format = save_disk::format_for(platform_id, content)
        .ok_or("EmuWiz does not know a blank disk this game's emulator takes")?;
    let name = save_disk::checked_name(name)?;
    let (_, folders) = keep_own_disks(root, content, history, false, &[])?;
    let file = format!("{name}.{format}");
    for folder in &folders {
        let taken = disks_in(folder);
        if taken.iter().any(|disk| disk.eq_ignore_ascii_case(&file)) {
            return Err(format!("this game already has a disk called {file}"));
        }
    }
    let home = folders.first().ok_or("the game has no disk")?;
    // Not its contents' digest: nothing it is made from can be looked up again.
    let key = hex(&Sha256::digest(file.to_ascii_lowercase()));
    let folder = home.join(format!("{ADDED}{}", &key[..24]));
    ensure_private_dir(&folder)?;
    // A drive tells by its ID that another disk has been put in.
    let mut random = [0u8; 2];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut random))
        .map_err(|e| e.to_string())?;
    let id = random.map(|b| b'A' + b % 26);
    let disk = folder.join(file);
    create_whole(&disk, &save_disk::blank_d64(name, id))?;
    Ok(disk)
}

/// Whether `folder` is kept for another version of the game, which is still
/// there: one that shares a disk with this one, but not all of them.
fn is_of_another_version(folder: &Path, content: &Path, disks: &[LooseDisk]) -> bool {
    let others = |disk: &LooseDisk| {
        let own = folder.join(&disk.digest[..24]);
        let holds = |inside: &Path| {
            std::fs::symlink_metadata(inside.join(&disk.names[0])).is_ok_and(|m| m.is_file())
        };
        !own.exists()
            && std::fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| holds(&entry.path()))
    };
    let played = played_from(folder);
    disks.iter().any(others)
        && played.iter().all(|path| path.parent() != content.parent())
        && played.iter().any(|path| path.is_file())
}

/// [`keep_loose_disks`] without what was added, and the folders they are in,
/// `content`'s first.
/// `copy_names`: each disk is given by its copy, under the name the copy has,
/// never by a link with the disk's name now.
///
/// Once the game has a private copy, a disk found beside it since is not
/// taken in by itself: the copy is never rebuilt without the player. Only the
/// disks in `take_in` are ([`take_in_disks`], from the one step that adds
/// found disks, with its preview, backup and Undo); a game started from a
/// disk not in its copy is refused with [`NOT_IN_COPY`], and the game's page
/// offers that step, then plays. Nothing already in the copy changes.
fn keep_own_disks(
    root: &Path,
    content: &Path,
    history: History,
    copy_names: bool,
    take_in: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let (mut disks, of_another) = look_at_disks(root, content, history)?;
    if disks.iter().any(|d| !d.held.is_empty()) {
        if disks
            .first()
            .is_some_and(|d| d.held.is_empty() && !take_in.contains(&d.source))
        {
            return Err(NOT_IN_COPY.into());
        }
        disks.retain(|d| !d.held.is_empty() || take_in.contains(&d.source));
    }
    let holds = |folder: &Path| {
        disks
            .iter()
            .filter(|d| d.held.iter().any(|(held, _)| held == folder))
            .count()
    };
    // The folder that holds the disk started, or most of the others.
    let home = disks
        .iter()
        .find(|d| !d.held.is_empty())
        .and_then(|d| d.held.iter().max_by_key(|(folder, _)| holds(folder)))
        .map(|(folder, _)| folder.clone());
    let home = match home {
        Some(home) => home,
        None => {
            let id = set_digest(
                disks
                    .iter()
                    .take(1)
                    .map(|d| (d.names[0].as_str(), d.digest.as_str())),
            );
            let named =
                |id: &str| root.join(&hex(&Sha256::digest(format!("loose disks {id}")))[..24]);
            let own = named(&id);
            if of_another.contains(&own) {
                let all = disks
                    .iter()
                    .map(|d| (d.names[0].as_str(), d.digest.as_str()));
                named(&format!("all of {}", set_digest(all)))
            } else {
                own
            }
        }
    };
    ensure_private_dir(root)?;
    let mut kept = Vec::new();
    let mut folders: Vec<PathBuf> = Vec::new();
    for disk in &disks {
        // A disk played by itself before it was known to be this game's keeps
        // the progress it has, where it is.
        let held = disk
            .held
            .iter()
            .find(|(folder, _)| *folder == home)
            .or(disk.held.first());
        let (folder, name) = match held {
            Some((folder, name)) => (folder.clone(), name.clone()),
            None => (home.clone(), disk.names[0].clone()),
        };
        refuse_unsettled(&folder)?;
        ensure_private_dir(&folder)?;
        let marker = folder.join(LOOSE_DISKS);
        if !marker.exists() {
            create_whole(&marker, b"{\"format_version\":1}")?;
        }
        let copy = small_working_copy_as(&disk.source, std::ffi::OsStr::new(&name), &folder)?;
        if copy.parent() != Some(folder.join(&disk.digest[..24]).as_path()) {
            return Err("a disk changed while it was being read".into());
        }
        note_played(&folder, content)?;
        note_played(&folder, &disk.source)?;
        let current = disk.source.file_name().ok_or("the disk has no name")?;
        kept.push(if copy_names || copy.file_name() == Some(current) {
            copy
        } else {
            named_link(root, &copy, current)?
        });
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    Ok((kept, folders))
}

/// A game started from a disk found beside it after its private copy was made.
pub const NOT_IN_COPY: &str = "this disk is not in the game's private copy yet. The game's page \
    offers to add it, with a preview, a backup of the copy first and Undo, and then plays";

/// The game's disks, where their copies are, and the kept folders that are
/// another version's, which are left out.
fn look_at_disks(
    root: &Path,
    content: &Path,
    history: History,
) -> Result<(Vec<LooseDisk>, Vec<PathBuf>), String> {
    let mut disks = Vec::new();
    for disk in loose_disk_set::disks_of(content)? {
        disks.push(LooseDisk::look(root, &disk, history)?);
    }
    let of_another: Vec<PathBuf> = disks
        .iter()
        .flat_map(|d| &d.held)
        .map(|(folder, _)| folder)
        .filter(|folder| is_of_another_version(folder, content, &disks))
        .cloned()
        .collect();
    for disk in &mut disks {
        disk.held.retain(|(held, _)| !of_another.contains(held));
    }
    Ok((disks, of_another))
}

/// The disks named with the loose disk game `content` (one game by their
/// names) that are not in the private copy it already has, with their
/// SHA-256. `None` when it has no copy: its first launch takes in every disk.
/// Makes no copy.
pub(crate) fn disks_not_in_copy(
    root: &Path,
    platform_id: &str,
    content: &Path,
    history: History,
) -> Result<Option<Vec<(PathBuf, String)>>, String> {
    if !is_loose_single_file(platform_id, content) || !is_loose_disk(platform_id, content) {
        return Ok(None);
    }
    let (disks, _) = look_at_disks(root, content, history)?;
    if disks.iter().all(|d| d.held.is_empty()) {
        return Ok(None);
    }
    Ok(Some(
        disks
            .into_iter()
            .filter(|d| d.held.is_empty())
            .map(|d| (d.source, d.digest))
            .collect(),
    ))
}

/// The most files looked at beside a game for disks of another name.
const MAX_BESIDE: usize = 4_096;

/// Disks of the game `content`'s format in its folder that its name does not
/// group with it, and that its private copy holds no disk of that name of.
/// Only candidates: each is the game's only if something else (a DAT) says so.
pub(crate) fn other_disks_beside(
    root: &Path,
    platform_id: &str,
    content: &Path,
    history: History,
) -> Result<Vec<PathBuf>, String> {
    let Some(_) = disks_not_in_copy(root, platform_id, content, history)? else {
        return Ok(Vec::new());
    };
    let format = content.extension().ok_or("the disk has no format")?;
    let set = loose_disk_set::disks_of(content)?;
    let (_, folders) = held_folders(root, content, history)?;
    let held: Vec<String> = folders
        .iter()
        .flat_map(|folder| disks_in(folder))
        .map(|name| name.to_lowercase())
        .collect();
    let folder = content.parent().ok_or("the disk has no folder")?;
    let mut found = Vec::new();
    for (seen, entry) in std::fs::read_dir(folder)
        .map_err(|e| format!("cannot look beside the game: {e}"))?
        .flatten()
        .enumerate()
    {
        if seen >= MAX_BESIDE {
            break;
        }
        let path = entry.path();
        let same_format = path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case(format));
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if same_format
            && !set.contains(&path)
            && !held.contains(&name)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// The kept folders that hold the disks of the game `content` is a disk of,
/// whichever of them was played: also when `content` itself never was.
/// Makes nothing.
pub(crate) fn copy_folders(
    root: &Path,
    content: &Path,
    history: History,
) -> Result<Vec<PathBuf>, String> {
    held_folders(root, content, history).map(|(_, folders)| folders)
}

/// The kept folders holding the game's disks now, `content`'s first. Makes
/// nothing.
fn held_folders(
    root: &Path,
    content: &Path,
    history: History,
) -> Result<(Vec<LooseDisk>, Vec<PathBuf>), String> {
    let (disks, _) = look_at_disks(root, content, history)?;
    let mut folders: Vec<PathBuf> = Vec::new();
    for (folder, _) in disks.iter().flat_map(|d| &d.held) {
        if !folders.contains(folder) {
            folders.push(folder.clone());
        }
    }
    Ok((disks, folders))
}

/// Copies `disk`, one of [`other_disks_beside`], into the private copy of the
/// game `content` as a disk added to it, under its own name: kept, swapped,
/// backed up and restored like a blank save disk. Nothing there changes.
pub(crate) fn add_disk_copy(
    root: &Path,
    platform_id: &str,
    content: &Path,
    history: History,
    disk: &Path,
) -> Result<PathBuf, String> {
    if !other_disks_beside(root, platform_id, content, history)?.contains(&disk.to_path_buf()) {
        return Err("the disk to add is no longer one found beside the game".into());
    }
    let (_, folders) = keep_own_disks(root, content, history, false, &[])?;
    let home = folders.first().ok_or("the game has no disk")?;
    let about = std::fs::symlink_metadata(disk).map_err(|e| e.to_string())?;
    if !about.is_file() || about.len() > crate::zip_floppy_set::MAX_FLOPPY_DISK_BYTES {
        return Err(format!("{} is not a disk EmuWiz copies", disk.display()));
    }
    let digest = digest_of(disk)?;
    let bytes = std::fs::read(disk).map_err(|e| e.to_string())?;
    if hex(&Sha256::digest(&bytes)) != digest {
        return Err("a disk changed while it was being read".into());
    }
    let folder = home.join(format!("{ADDED}{}", &digest[..24]));
    ensure_private_dir(&folder)?;
    let copy = folder.join(disk.file_name().ok_or("the disk has no name")?);
    create_whole(&copy, &bytes)?;
    Ok(copy)
}

/// Copies `disks`, each found beside the game `content` and not in its private
/// copy ([`disks_not_in_copy`]), into the copy. Nothing in the copy changes.
pub(crate) fn take_in_disks(
    root: &Path,
    platform_id: &str,
    content: &Path,
    history: History,
    disks: &[PathBuf],
) -> Result<(), String> {
    let found = disks_not_in_copy(root, platform_id, content, history)?.unwrap_or_default();
    if disks.is_empty() || disks.iter().any(|d| !found.iter().any(|(f, _)| f == d)) {
        return Err("the disks to add are no longer the ones found beside the game".into());
    }
    let copy_names = computer_play::saves_kept_with_copy(platform_id);
    keep_own_disks(root, content, history, copy_names, disks).map(drop)
}

/// The disks a kept folder (or a backup of one) holds, by name.
pub fn disks_in(folder: &Path) -> Vec<String> {
    if let Ok(text) = std::fs::read(folder.join(SET_RECEIPT))
        && let Ok(receipt) = serde_json::from_slice::<SetReceipt>(&text)
    {
        return receipt.disks.into_iter().map(|disk| disk.name).collect();
    }
    let mut disks: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .flat_map(|entry| {
            std::fs::read_dir(entry.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    disks.sort();
    disks
}

/// Writes the private list of a game's kept disks an emulator swaps them by.
fn disk_list(
    root: &Path,
    content: &Path,
    kept: &[PathBuf],
    format: &str,
    heading: &str,
) -> Result<PathBuf, String> {
    let mut list = heading.to_string();
    for disk in kept {
        let disk = disk.to_str().ok_or("a disk name is not valid text")?;
        if disk.contains(['\n', '\r']) {
            return Err("a disk name cannot be put in a disk list".into());
        }
        list.push_str(disk);
        list.push('\n');
    }
    let first = kept.first().ok_or("the game has no disk")?;
    let names = root.join("by-name");
    ensure_private_dir(&names)?;
    let key = hex(&Sha256::digest(first.as_os_str().as_encoded_bytes()));
    let folder = names.join(&key[..24]);
    ensure_private_dir(&folder)?;
    let name = content.with_extension(format);
    let path = folder.join(name.file_name().ok_or("the disk has no name")?);
    replace(&path, list.as_bytes()).map_err(|e| format!("cannot write the disk list: {e}"))?;
    Ok(path)
}

/// The game's kept folder and its saves are found again by this.
pub(crate) fn digest_of(path: &Path) -> Result<String, String> {
    crate::identity_source::mounted_reads::read_as_archived(path, |crc| digest_once(path, crc))
}

fn digest_once(
    path: &Path,
    mut crc: Option<&mut crate::identity_source::hashing::Crc32>,
) -> Result<String, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("cannot open the game: {e}"))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(hex(&hash.finalize())),
            Ok(read) => {
                hash.update(&buffer[..read]);
                if let Some(crc) = crc.as_deref_mut() {
                    crc.update(&buffer[..read]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("cannot read the game: {e}")),
        }
    }
}

/// Keeps the loose file `content`. Returns what the emulator is given for it.
fn keep_loose(root: &Path, content: &Path, history: History) -> Result<PathBuf, String> {
    let folder = root.join(&digest_of(content)?[..24]);
    let is_file = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    let name = name_of_copy(
        content,
        &|name| is_file(&folder.join(name)),
        &|| {
            std::fs::read_dir(&folder).is_ok_and(|list| {
                list.flatten()
                    .any(|e| is_file(&e.path()) && !is_note(&e.path()))
            })
        },
        history,
    )?;
    refuse_unsettled(&folder)?;
    let copy = small_working_copy_as(content, std::ffi::OsStr::new(&name), root)?;
    if copy.parent() != Some(folder.as_path()) {
        return Err("the game changed while it was being read".into());
    }
    note_played(&folder, content)?;
    let current = content.file_name().ok_or("the game has no name")?;
    if copy.file_name() == Some(current) {
        Ok(copy)
    } else {
        named_link(root, &copy, current)
    }
}

/// `copy` under another name: a private link, outside the folder backups copy.
fn named_link(root: &Path, copy: &Path, name: &std::ffi::OsStr) -> Result<PathBuf, String> {
    let names = root.join("by-name");
    ensure_private_dir(&names)?;
    let key = copy.strip_prefix(root).map_err(|e| e.to_string())?;
    let key = hex(&Sha256::digest(key.as_os_str().as_encoded_bytes()));
    let folder = names.join(&key[..24]);
    ensure_private_dir(&folder)?;
    let target = copy.to_path_buf();
    let link = folder.join(name);
    match std::os::unix::fs::symlink(&target, &link) {
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && std::fs::read_link(&link).is_ok_and(|now| now == target) => {}
        result => result.map_err(|e| format!("cannot name the private copy: {e}"))?,
    }
    Ok(link)
}

/// `emuwiz-played-from-<path digest>.json` in a kept folder: one file it was
/// played from, so its game can be found.
const PLAYED_FROM: &str = "emuwiz-played-from-";

pub(crate) fn is_note(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| (n.starts_with(PLAYED_FROM) && n.ends_with(".json")) || n == ROW_NOTE)
}

fn note_played(folder: &Path, source: &Path) -> Result<(), String> {
    let digest = hex(&Sha256::digest(source.as_os_str().as_encoded_bytes()));
    let note = folder.join(format!("{PLAYED_FROM}{}.json", &digest[..16]));
    if note.exists() {
        return Ok(());
    }
    // A name that is not valid text cannot be written down; Play is not refused for it.
    let Ok(text) = serde_json::to_vec(source) else {
        return Ok(());
    };
    match create_whole(&note, &text) {
        Err(e) if !note.exists() => Err(format!(
            "cannot record which game the private copy is for: {e}"
        )),
        _ => Ok(()),
    }
}

/// The files the kept folder `folder` (or a backup of one) was played from.
pub fn played_from(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_note(path))
        .filter(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024)
        })
        .filter_map(|path| serde_json::from_slice(&std::fs::read(path).ok()?).ok())
        .collect()
}

/// A copy a restore is still changing, or left half changed, is not played.
fn refuse_unsettled(folder: &Path) -> Result<(), String> {
    if crate::save_snapshots::kept_copies::restore_unsettled(folder) {
        return Err(
            "a restore of this game's private copy has not finished. Open the game's Saves page \
             to finish or undo it"
                .into(),
        );
    }
    Ok(())
}

fn set_digest<'a>(disks: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut whole = Sha256::new();
    for (name, digest) in disks {
        whole.update(name.as_bytes());
        whole.update([0]);
        whole.update(digest.as_bytes());
    }
    hex(&whole.finalize())
}

/// The first disk of the set kept in `folder`, as it came.
fn first_disk(folder: &Path) -> Option<SetDisk> {
    let receipt: SetReceipt =
        serde_json::from_slice(&std::fs::read(folder.join(SET_RECEIPT)).ok()?).ok()?;
    receipt.disks.into_iter().next()
}

/// Name of the receipt in a set's folder.
pub const SET_RECEIPT: &str = "emuwiz-working-set.json";
/// Name of the note staging leaves beside the disks it extracted.
const SOURCE_NOTE: &str = ".emuwiz-source.json";
/// The name of the blank disk a one-disk game gets in its second drive.
const BLANK_DISK: &str = "Blank disk for saves.hdm";
/// 77 cylinders, 2 heads, 8 sectors of 1024 bytes.
const BLANK_DISK_BYTES: usize = 77 * 2 * 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SourceNote {
    system: String,
    source_path: PathBuf,
    source_size: u64,
}

/// One disk of a kept set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisk {
    /// The name the disk has in the archive.
    pub name: String,
    /// Where it is, relative to the set's folder.
    pub path: PathBuf,
    /// Its SHA-256 as it came out of the archive.
    pub pristine_sha256: String,
    /// Added by EmuWiz; not part of the game.
    pub blank: bool,
}

/// What a kept set is, written once beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetReceipt {
    pub format_version: u32,
    pub system: String,
    pub emulator: String,
    /// The archive the set was first made from.
    pub source_path: PathBuf,
    pub source_size: u64,
    /// SHA-256 over the disks' names and digests, in order.
    pub set_sha256: String,
    /// In drive order.
    pub disks: Vec<SetDisk>,
    pub created_unix: u64,
}

/// Records, for [`redirect_for_launch`], which archive a staged set is from.
pub(crate) fn note_source(folder: &Path, source: &Path, system: &str) -> Result<(), String> {
    let note = SourceNote {
        system: system.to_string(),
        source_path: source.to_path_buf(),
        source_size: std::fs::metadata(source)
            .map_err(|e| format!("cannot inspect the archive: {e}"))?
            .len(),
    };
    let text = serde_json::to_string(&note).map_err(|e| e.to_string())?;
    create_new(&folder.join(SOURCE_NOTE), text.as_bytes())
        .map_err(|e| format!("cannot describe the staged disks: {e}"))
}

fn create_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn whole(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile, String> {
    let folder = path.parent().ok_or("no folder")?;
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    Ok(file)
}

/// Replaces `path` whole, so a crash never leaves half a file.
pub(super) fn replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file = whole(path, bytes)?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

/// [`replace`] for other launch modules.
pub(super) fn replace_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    replace(path, bytes)
}

/// [`replace`] for a file that must not be there yet.
pub(super) fn create_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file = whole(path, bytes)?;
    file.persist_noclobber(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// [`redirect_set_as`] without a Rename History.
#[cfg(test)]
fn redirect_set_into(
    root: &Path,
    platform_id: &str,
    content: &Path,
    arguments: &mut [OsString],
) -> Result<PathBuf, String> {
    redirect_set_as(root, platform_id, content, arguments, &|_| Ok(Vec::new()))
}

/// Keeps the staged set `content` belongs to and points the command at it.
fn redirect_set_as(
    root: &Path,
    platform_id: &str,
    content: &Path,
    arguments: &mut [OsString],
    history: History,
) -> Result<PathBuf, String> {
    let folder = content.parent().ok_or("the disk has no folder")?;
    let staged_set = crate::zip_cartridge_stage::is_staged_copy(content);
    let note: SourceNote = if staged_set {
        std::fs::read(folder.join(SOURCE_NOTE))
            .map_err(|e| format!("the staged disks are not described: {e}"))
            .and_then(|text| serde_json::from_slice(&text).map_err(|e| e.to_string()))?
    } else {
        SourceNote {
            system: platform_id.to_string(),
            source_path: content.to_path_buf(),
            source_size: std::fs::metadata(content)
                .map_err(|e| format!("cannot inspect the disk: {e}"))?
                .len(),
        }
    };
    if note.source_size == 0
        || (!staged_set && note.source_size > crate::zip_floppy_set::MAX_FLOPPY_DISK_BYTES)
    {
        return Err("the disk is empty or too large".into());
    }
    let playlist = content.with_extension("m3u");
    // Staging wrote the playlist itself: plain file names, one per line. A
    // playlist beside a loose disk is somebody else's and is not read.
    let found = if staged_set {
        std::fs::read_to_string(&playlist)
    } else {
        Err(std::io::ErrorKind::NotFound.into())
    };
    let (loaded, names) = match found {
        Ok(text) => (
            playlist.as_path(),
            text.lines().map(str::to_string).collect::<Vec<_>>(),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = content
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("the disk has no name")?;
            (content, vec![name.to_string()])
        }
        Err(e) => return Err(format!("cannot read the disk list: {e}")),
    };
    let mut staged: Vec<(String, PathBuf, String, bool)> = Vec::new();
    for name in names {
        let path = folder.join(&name);
        let digest = digest_of(&path).map_err(|e| format!("{name}: {e}"))?;
        staged.push((name, path, digest, false));
    }
    if !staged_set {
        let (_, _, digest, _) = &staged[0];
        let name = name_of_copy(
            content,
            &|name| {
                let id = set_digest([(name, digest.as_str())].into_iter());
                first_disk(&root.join(&id[..24]))
                    .is_some_and(|disk| disk.name == name && disk.pristine_sha256 == *digest)
            },
            &|| {
                std::fs::read_dir(root).is_ok_and(|list| {
                    list.flatten().any(|set| {
                        first_disk(&set.path()).is_some_and(|d| d.pristine_sha256 == *digest)
                    })
                })
            },
            history,
        )?;
        staged[0].0 = name;
    }
    let set_sha256 = set_digest(
        staged
            .iter()
            .map(|(name, _, digest, _)| (name.as_str(), digest.as_str())),
    );
    // PX68k remembers what was in each drive and puts it back, so a game with
    // one disk would find the last game's disk in the second drive and could
    // save onto it. It gets a blank disk of its own there instead.
    let spare = tempfile::tempdir().map_err(|e| format!("no temporary folder: {e}"))?;
    // A hard-disk game starts from its image; a floppy beside it is not wanted.
    if staged.len() == 1
        && note.system == floppy_set_stage::X68000
        && !has_extension(&staged[0].1, "hdf")
    {
        let path = spare.path().join(BLANK_DISK);
        let bytes = vec![0xE5u8; BLANK_DISK_BYTES];
        create_new(&path, &bytes).map_err(|e| format!("cannot make a blank disk: {e}"))?;
        staged.push((
            BLANK_DISK.to_string(),
            path,
            hex(&Sha256::digest(&bytes)),
            true,
        ));
    }
    let (set, disks) = keep_set(root, note, "RetroArch", staged, set_sha256)?;
    // A PC-8801 game always starts from the set's own folder, which is what
    // its disk writes are turned on for.
    let started = if disks.len() == 1 && platform_id != floppy_set_stage::PC_8801 {
        set.join(&disks[0].path)
    } else {
        let name = playlist.file_name().ok_or("the disk has no name")?;
        let path = set.join(name);
        replace(&path, list_of(&disks)?.as_bytes())
            .map_err(|e| format!("cannot write the disk list: {e}"))?;
        path
    };
    redirect_arguments(arguments, loaded, &started)?;
    Ok(started)
}

fn list_of(disks: &[SetDisk]) -> Result<String, String> {
    let mut list = String::new();
    for disk in disks {
        list.push_str(disk.path.to_str().ok_or("a disk name is not valid text")?);
        list.push('\n');
    }
    Ok(list)
}

/// Keeps a staged set, boot disk first, for `emulator` and returns the kept
/// disks in the same order. The same disks always get the same folder, so an
/// emulator that remembers where a disk was (an FS-UAE save state names its
/// disks' paths) finds it again after a restart; different sets never share
/// one. The source archive is never written.
pub(crate) fn keep_staged_disks(
    system: &str,
    emulator: &str,
    source: &Path,
    disks: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    keep_disks_in(&root()?, system, emulator, source, disks)
}

pub(crate) fn keep_disks_in(
    root: &Path,
    system: &str,
    emulator: &str,
    source: &Path,
    disks: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let note = SourceNote {
        system: system.to_string(),
        source_path: source.to_path_buf(),
        source_size: std::fs::metadata(source)
            .map_err(|e| format!("cannot inspect the archive: {e}"))?
            .len(),
    };
    let mut staged = Vec::with_capacity(disks.len());
    let mut whole = Sha256::new();
    for path in disks {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("the disk has no name")?
            .to_string();
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read {name}: {e}"))?;
        let digest = hex(&Sha256::digest(&bytes));
        whole.update(name.as_bytes());
        whole.update([0]);
        whole.update(digest.as_bytes());
        staged.push((name, path.clone(), digest, false));
    }
    if staged.is_empty() {
        return Err("there are no disks to keep".into());
    }
    let (set, kept) = keep_set(root, note, emulator, staged, hex(&whole.finalize()))?;
    Ok(kept.iter().map(|disk| set.join(&disk.path)).collect())
}

/// Copies each disk into the set's folder once (never over an existing copy)
/// and writes the set's receipt the first time.
fn keep_set(
    root: &Path,
    note: SourceNote,
    emulator: &str,
    staged: Vec<(String, PathBuf, String, bool)>,
    set_sha256: String,
) -> Result<(PathBuf, Vec<SetDisk>), String> {
    ensure_private_dir(root)?;
    let set = root.join(&set_sha256[..24]);
    refuse_unsettled(&set)?;
    ensure_private_dir(&set)?;
    note_played(&set, &note.source_path)?;
    let mut disks = Vec::new();
    for (at, (name, path, digest, blank)) in staged.into_iter().enumerate() {
        // A folder per disk: two equal disks must stay two disks.
        let kept = small_working_copy_as(
            &path,
            std::ffi::OsStr::new(&name),
            &set.join(format!("{:02}", at + 1)),
        )?;
        let relative = kept
            .strip_prefix(&set)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        disks.push(SetDisk {
            name,
            path: relative,
            pristine_sha256: digest,
            blank,
        });
    }
    let receipt = set.join(SET_RECEIPT);
    if std::fs::symlink_metadata(&receipt).is_err() {
        let value = SetReceipt {
            format_version: 1,
            system: note.system,
            emulator: emulator.into(),
            source_path: note.source_path,
            source_size: note.source_size,
            set_sha256,
            disks: disks.clone(),
            created_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        let text = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        replace(&receipt, &text).map_err(|e| format!("cannot write the receipt: {e}"))?;
    }
    Ok((set, disks))
}

fn redirect_into(root: &Path, content: &Path, arguments: &mut [OsString]) -> Result<(), String> {
    // Before anything is put in it.
    refuse_unsettled(&root.join(&digest_of(content)?[..24]))?;
    let copy = small_working_copy_for(content, root)?;
    let folder = copy.parent().ok_or("the copy has no folder")?;
    refuse_unsettled(folder)?;
    let note = content.with_file_name(SOURCE_NOTE);
    if let Ok(text) = std::fs::read(&note)
        && let Ok(note) = serde_json::from_slice::<SourceNote>(&text)
    {
        note_played(folder, &note.source_path)?;
    }
    redirect_arguments(arguments, content, &copy)
}

/// The same for a cartridge or disk started in VICE itself, which writes into
/// the file. A tape or program it starts is not written to.
///
/// VICE gets a flip list of the game's kept disks, so its own "next disk" key
/// stays with them. A disk picked by hand in its file window is not kept.
pub(crate) fn redirect_vice(arguments: &mut Vec<OsString>) -> Result<(), String> {
    redirect_vice_into(&root()?, arguments, &names_in_history)
}

fn redirect_vice_into(
    root: &Path,
    arguments: &mut Vec<OsString>,
    history: History,
) -> Result<(), String> {
    use super::vice_command::{VICE_ATTACH_CRT, VICE_AUTOSTART};
    let named = |option: &str| arguments.iter().position(|a| a.as_os_str() == option);
    let at = match (named(VICE_ATTACH_CRT), named(VICE_AUTOSTART)) {
        (Some(at), _) | (None, Some(at)) => at,
        (None, None) => return Ok(()),
    };
    let named = PathBuf::from(arguments.get(at + 1).ok_or("no game is named")?);
    // A game linked into the library is kept from the real file the shared
    // link gate resolves it to: every open below refuses a link, and the
    // copy must be of the game, not of the link. The original is only read.
    let content = match super::linked_content::linked_real_file(&named) {
        Some(real) => real.map_err(|reason| format!("the linked game cannot be used: {reason}"))?,
        None => named.clone(),
    };
    if !is_loose_single_file(COMMODORE_64, &content) {
        return Ok(());
    }
    if !is_loose_disk(COMMODORE_64, &content) {
        let started = keep_loose(root, &content, history)?;
        return redirect_arguments(arguments, &named, &started);
    }
    let kept = keep_loose_disks(root, &content, history)?;
    redirect_arguments(arguments, &named, &kept[0])?;
    if kept.len() > 1 {
        let heading = "# Vice fliplist file\n\nUNIT 8\n";
        let list = disk_list(root, &content, &kept, "vfl", heading)?;
        arguments.splice(at..at, ["-flipname".into(), list.into_os_string()]);
    }
    Ok(())
}

#[path = "game_working_copy_rows.rs"]
mod rows;
pub use rows::{
    KeptDisk, KeptRefusal, ROW_NOTE, RowKeptStatus, RowNote, keep_disk_for_row,
    keep_disk_for_row_as, keep_saved_for_row, kept_status_for_row, kept_status_for_row_held,
    kept_status_for_row_known, play_folder_for_row, read_row_note, shared_with_rows, single_disk,
    start_again_for_row,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::execution::tests::staging_serial;
    use crate::zip_cartridge_stage::{stage_zip_cartridge_for_launch, zip_cartridge_member_fits};
    use std::fs;
    use std::io::Write;

    fn zip(dir: &Path, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join(name);
        let mut writer = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for (member, bytes) in members {
            writer
                .start_file(*member, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    fn crt(signature: &[u8; 16]) -> Vec<u8> {
        let mut bytes = signature.to_vec();
        bytes.resize(16_464, 0);
        bytes
    }

    #[test]
    fn a_save_beside_a_zipped_msx_cartridge_survives_the_next_launch() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Game.zip",
            &[("Game (Japan).rom", &[0x41; 4096])],
        );
        let before = fs::read(&source).unwrap();
        let play = || {
            let staged = stage_zip_cartridge_for_launch(&source, "MSX").unwrap();
            assert!(applies("MSX", staged.path()));
            let mut arguments = vec!["-L".into(), staged.path().as_os_str().to_owned()];
            redirect_into(&root, staged.path(), &mut arguments).unwrap();
            PathBuf::from(arguments[1].clone())
        };
        let first = play();
        assert!(first.starts_with(&root));
        assert_eq!(fs::read(&first).unwrap(), [0x41; 4096]);
        fs::write(first.with_extension("sav"), b"progress").unwrap();
        // The temporary folder is gone by now; the copy and its save are not.
        let second = play();
        assert_eq!(second, first);
        assert_eq!(fs::read(second.with_extension("sav")).unwrap(), b"progress");
        assert_eq!(fs::read(&source).unwrap(), before);
    }

    #[test]
    fn a_save_written_into_the_game_file_is_never_overwritten() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Game.zip",
            &[("Game.crt", &crt(b"C64 CARTRIDGE   "))],
        );
        let play = || {
            let staged = stage_zip_cartridge_for_launch(&source, "Commodore 64").unwrap();
            let mut arguments = vec![staged.path().as_os_str().to_owned()];
            redirect_into(&root, staged.path(), &mut arguments).unwrap();
            PathBuf::from(arguments[0].clone())
        };
        let copy = play();
        fs::write(&copy, b"cartridge with a save in its flash").unwrap();
        assert_eq!(
            fs::read(play()).unwrap(),
            b"cartridge with a save in its flash"
        );
    }

    /// FS-UAE's save states name their disks' paths: the same disks, staged
    /// again into a new temporary folder, are kept at the same paths, and a
    /// different set never shares them.
    #[test]
    fn the_same_disks_are_always_kept_at_the_same_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = dir.path().join("Game.zip");
        fs::write(&source, b"zip").unwrap();
        let stage = |folder: &str, disks: &[(&str, &[u8])]| {
            let at = dir.path().join(folder);
            fs::create_dir_all(&at).unwrap();
            disks
                .iter()
                .map(|(name, bytes)| {
                    fs::write(at.join(name), bytes).unwrap();
                    at.join(name)
                })
                .collect::<Vec<_>>()
        };
        let set = [("Disk 1.ipf", &b"one"[..]), ("Disk 2.ipf", &b"two"[..])];
        let first = keep_disks_in(&root, "Amiga", "FS-UAE", &source, &stage("a", &set)).unwrap();
        let again = keep_disks_in(&root, "Amiga", "FS-UAE", &source, &stage("b", &set)).unwrap();
        assert_eq!(first, again);
        assert!(first.iter().all(|disk| disk.starts_with(&root)));
        assert_eq!(fs::read(&first[1]).unwrap(), b"two");
        let other = keep_disks_in(
            &root,
            "Amiga",
            "FS-UAE",
            &source,
            &stage("c", &[("Disk 1.ipf", &b"another game"[..])]),
        )
        .unwrap();
        assert_ne!(other[0].parent(), first[0].parent());
        assert_eq!(
            fs::read(&first[0]).unwrap(),
            b"one",
            "untouched by another set"
        );
        let receipt: SetReceipt = serde_json::from_slice(
            &fs::read(first[0].ancestors().nth(3).unwrap().join(SET_RECEIPT)).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt.emulator, "FS-UAE");
        assert_eq!(fs::read(&source).unwrap(), b"zip");
    }

    /// Codex review on #599: a cartridge taken out of a ZIP went the loose-file
    /// way, so its copy did not name the ZIP and the game's Saves page and
    /// automatic backups could not find it.
    #[test]
    fn a_zipped_c64_cartridge_copy_names_its_archive() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Game.zip",
            &[("Game.crt", &crt(b"C64 CARTRIDGE   "))],
        );
        let staged = stage_zip_cartridge_for_launch(&source, "Commodore 64").unwrap();
        assert!(applies("Commodore 64", staged.path()));
        assert!(!is_loose_single_file("Commodore 64", staged.path()));
        let mut arguments = vec![staged.path().as_os_str().to_owned()];
        let profile = ProfileRef {
            profile_kind: crate::emulator_environment::retroarch::ProfileKind::Flatpak,
            scope: crate::emulator_environment::retroarch::ProfileScope::User,
        };
        redirect_for_launch_at(
            &root,
            "Commodore 64",
            staged.path(),
            &profile,
            &mut arguments,
        )
        .unwrap();
        let copy = PathBuf::from(&arguments[0]);
        assert!(copy.starts_with(&root), "{copy:?}");
        assert_eq!(played_from(copy.parent().unwrap()), vec![source.clone()]);
        // A loose .crt in the library is still kept by itself.
        let loose = dir.path().join("Loose.crt");
        fs::write(&loose, crt(b"C64 CARTRIDGE   ")).unwrap();
        assert!(is_loose_single_file("Commodore 64", &loose));
    }

    #[test]
    fn only_one_cartridge_of_the_system_is_taken_out() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let good = crt(b"C64 CARTRIDGE   ");
        let fits = |name: &str, members: &[(&str, &[u8])], system: &str| {
            zip_cartridge_member_fits(&zip(dir.path(), name, members), system)
        };
        assert_eq!(fits("a.zip", &[("a.rom", b"x")], "MSX2"), Some(true));
        assert_eq!(fits("b.zip", &[("b.MX1", b"x")], "MSX"), Some(true));
        assert_eq!(
            fits("c.zip", &[("c.crt", &good)], "Commodore 64"),
            Some(true)
        );
        // Disks and tapes are written to; two cartridges are not guessed at.
        assert_eq!(fits("d.zip", &[("d.dsk", b"x")], "MSX"), Some(false));
        assert_eq!(
            fits("e.zip", &[("e.d64", b"x")], "Commodore 64"),
            Some(false)
        );
        assert_eq!(
            fits(
                "f.zip",
                &[("1.crt", &good), ("2.crt", &good)],
                "Commodore 64"
            ),
            Some(false)
        );
        assert_eq!(fits("g.zip", &[("g.rom", b"")], "MSX"), Some(false));
        // A name is not enough for a C64 cartridge.
        for other in [b"VIC20 CARTRIDGE ", b"raw rom dump 16b"] {
            let path = zip(dir.path(), "h.zip", &[("h.crt", &crt(other))]);
            assert!(stage_zip_cartridge_for_launch(&path, "Commodore 64").is_err());
        }
    }

    #[test]
    fn of_several_roms_only_the_one_named_like_the_zip_is_chosen() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let path = dir.path().join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for member in ["F-18 Hornet (USA).a78", "F-18 Hornet [b1].a78"] {
                zip.start_file(member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(member.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
            path
        };
        let named = make("F-18 Hornet (USA).zip");
        assert_eq!(
            crate::zip_cartridge_stage::zip_cartridge_member_fits(&named, "Atari7800"),
            Some(true)
        );
        let staged = stage_zip_cartridge_for_launch(&named, "Atari7800").unwrap();
        assert_eq!(staged.path().file_name().unwrap(), "F-18 Hornet (USA).a78");
        // With no member of that name, nothing is chosen.
        let other = make("F-18 Hornet.zip");
        assert_eq!(
            crate::zip_cartridge_stage::zip_cartridge_member_fits(&other, "Atari7800"),
            Some(false)
        );
        assert!(stage_zip_cartridge_for_launch(&other, "Atari7800").is_err());
    }
    #[test]
    fn a_loose_game_is_never_redirected() {
        assert!(!applies("MSX", Path::new("/library/msx/Game.rom")));
        assert!(!applies(
            "SNES",
            &std::env::temp_dir().join("emuwiz-zip-rom-x/Game.sfc")
        ));
    }

    #[test]
    fn a_zipped_x68000_hard_disk_game_starts_from_its_own_kept_image() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Game [HD].zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&source).unwrap());
        zip.start_file("Game.hdf", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&[7u8; 4096]).unwrap();
        zip.finish().unwrap();
        let before = fs::read(&source).unwrap();

        let started = launch_set(&dir.path().join("kept"), &source);
        // The image itself, with no playlist and no blank floppy beside it.
        assert_eq!(started.file_name().unwrap(), "Game.hdf");
        fs::write(&started, [9u8; 4096]).unwrap();
        assert_eq!(launch_set(&dir.path().join("kept"), &source), started);
        assert_eq!(fs::read(&started).unwrap(), [9u8; 4096]);
        assert_eq!(fs::read(&source).unwrap(), before);
    }

    fn launch_set(root: &Path, source: &Path) -> PathBuf {
        let staged = stage_zip_cartridge_for_launch(source, "Sharp X68000").unwrap();
        assert!(applies("Sharp X68000", staged.path()));
        let loaded = staged.playlist().unwrap_or(staged.path()).to_owned();
        let mut arguments = vec![loaded.into_os_string()];
        redirect_set_into(root, "Sharp X68000", staged.path(), &mut arguments).unwrap();
        PathBuf::from(arguments[0].clone())
    }

    fn listed(playlist: &Path) -> Vec<PathBuf> {
        fs::read_to_string(playlist)
            .unwrap()
            .lines()
            .map(|line| playlist.parent().unwrap().join(line))
            .collect()
    }

    #[test]
    fn a_floppy_set_keeps_its_saves_and_leaves_the_archive_alone() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(
            dir.path(),
            "Ys [FD].zip",
            &[
                ("alts/Ys (Disk B) [Alt 1].hdm", b"spare"),
                ("Ys (Disk B).hdm", b"user"),
                ("Ys (Disk A).hdm", b"boot"),
            ],
        );
        let before = fs::read(&source).unwrap();
        let playlist = launch_set(&root, &source);
        assert_eq!(playlist.extension().unwrap(), "m3u");
        let disks = listed(&playlist);
        assert_eq!(fs::read(&disks[0]).unwrap(), b"boot");
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user");
        fs::write(&disks[1], b"user+save").unwrap();
        // The next session finds the same disks, the save included.
        assert_eq!(launch_set(&root, &source), playlist);
        assert_eq!(listed(&playlist), disks);
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user+save");
        assert_eq!(fs::read(&source).unwrap(), before);

        let receipt: SetReceipt =
            serde_json::from_slice(&fs::read(playlist.with_file_name(SET_RECEIPT)).unwrap())
                .unwrap();
        assert_eq!(receipt.system, "Sharp X68000");
        assert_eq!(receipt.source_path, source);
        let saved: Vec<bool> = receipt
            .disks
            .iter()
            .map(|disk| {
                let now = fs::read(playlist.with_file_name(&disk.path)).unwrap();
                hex(&Sha256::digest(&now)) != disk.pristine_sha256
            })
            .collect();
        assert_eq!(saved, [false, true], "only the written disk has changed");
    }

    #[test]
    fn games_sharing_a_disk_do_not_share_saves() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let one = zip(
            dir.path(),
            "1.zip",
            &[("A (Disk A).hdm", b"a1"), ("A (Disk B).hdm", b"blank")],
        );
        let two = zip(
            dir.path(),
            "2.zip",
            &[("A (Disk A).hdm", b"a2"), ("A (Disk B).hdm", b"blank")],
        );
        let first = listed(&launch_set(&root, &one));
        fs::write(&first[1], b"saved").unwrap();
        let second = listed(&launch_set(&root, &two));
        assert_ne!(first[1], second[1]);
        assert_eq!(fs::read(&second[1]).unwrap(), b"blank");
    }

    #[test]
    fn a_one_disk_game_gets_a_second_disk_of_its_own() {
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = zip(dir.path(), "Solo.zip", &[("Solo.hdm", b"solo")]);
        let disks = listed(&launch_set(&root, &source));
        assert_eq!(disks.len(), 2);
        assert_eq!(fs::read(&disks[0]).unwrap(), b"solo");
        assert_eq!(fs::metadata(&disks[1]).unwrap().len(), 1_261_568);
        fs::write(&disks[1], b"formatted, with a save").unwrap();
        let again = listed(&launch_set(&root, &source));
        assert_eq!(fs::read(&again[1]).unwrap(), b"formatted, with a save");
    }

    #[test]
    fn a_loose_disk_is_never_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let library = dir.path().join("library");
        fs::create_dir(&library).unwrap();
        for (system, name) in [("NEC PC-8801", "Solo.d88"), ("Sharp X68000", "Solo.hdm")] {
            let disk = library.join(name);
            fs::write(&disk, b"disk").unwrap();
            // Not a playlist EmuWiz made: it must not be followed.
            fs::write(library.join("Solo.m3u"), "Other.d88\n").unwrap();
            assert!(applies(system, &disk));
            let mut arguments = vec![disk.clone().into_os_string()];
            redirect_set_into(&root, system, &disk, &mut arguments).unwrap();
            let started = PathBuf::from(&arguments[0]);
            assert!(started.starts_with(&root), "{}", started.display());
            let copy = if started.extension().unwrap() == "m3u" {
                listed(&started).remove(0)
            } else {
                started
            };
            fs::write(&copy, b"disk+save").unwrap();
            assert_eq!(fs::read(&disk).unwrap(), b"disk");
        }
        assert_eq!(fs::read_dir(&library).unwrap().count(), 3);
        // A command that names anything else is refused, not started as it is.
        let disk = library.join("Solo.d88");
        let mut other = vec![OsString::from("/library/Other.m3u")];
        assert!(redirect_set_into(&root, "NEC PC-8801", &disk, &mut other).is_err());
    }

    #[test]
    fn a_loose_cartridge_or_hard_disk_is_never_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        for (system, name) in [("Commodore 64", "Solo.CRT"), ("Sharp X68000", "Solo.hdf")] {
            let game = dir.path().join(name);
            fs::write(&game, name).unwrap();
            assert!(applies(system, &game));
            assert!(!applies("MSX", &game));
            let play = || {
                let mut arguments = vec![game.clone().into_os_string()];
                redirect_loose_into(&root, &game, &mut arguments, &|_| Ok(Vec::new())).unwrap();
                PathBuf::from(&arguments[0])
            };
            let copy = play();
            assert!(copy.starts_with(&root) && copy.ends_with(name));
            fs::write(&copy, "saved").unwrap();
            assert_eq!(play(), copy);
            assert_eq!(fs::read_to_string(&copy).unwrap(), "saved");
            assert_eq!(fs::read_to_string(&game).unwrap(), name);
            // A link is not followed to whatever it names.
            let link = dir.path().join(format!("Link {name}"));
            std::os::unix::fs::symlink(&game, &link).unwrap();
            let mut arguments = vec![link.clone().into_os_string()];
            assert!(redirect_loose_into(&root, &link, &mut arguments, &|_| Ok(vec![])).is_err());
        }
    }

    #[test]
    fn a_cpc_games_saves_folder_is_the_kept_folder_that_holds_its_disks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let disk = |side: &str| dir.path().join(format!("Game (Side {side}).dsk"));
        for side in ["A", "B"] {
            fs::write(disk(side), format!("pristine {side}")).unwrap();
        }
        let mut arguments = vec![disk("A").into_os_string()];
        let (started, home) =
            redirect_loose_disks_home(&root, &disk("A"), &mut arguments, &|_| Ok(Vec::new()), true)
                .unwrap();
        // Started from a list kept elsewhere; both disks are in `home`, which
        // the game's backups take in whole.
        assert!(started.ends_with("Game (Side A).m3u"));
        assert!(!started.starts_with(&home));
        let disks = listed(&started);
        assert_eq!(disks.len(), 2);
        for copy in &disks {
            let real = fs::canonicalize(copy).unwrap();
            assert!(
                real.starts_with(fs::canonicalize(&home).unwrap()),
                "{copy:?}"
            );
        }
        // One disk alone: its own copy, in the same kind of folder.
        let solo = dir.path().join("Solo.dsk");
        fs::write(&solo, "solo").unwrap();
        let mut arguments = vec![solo.clone().into_os_string()];
        let (started, home) =
            redirect_loose_disks_home(&root, &solo, &mut arguments, &|_| Ok(Vec::new()), true)
                .unwrap();
        assert!(started.starts_with(&home));
        for side in ["A", "B"] {
            assert_eq!(
                fs::read_to_string(disk(side)).unwrap(),
                format!("pristine {side}")
            );
        }
    }

    #[test]
    fn a_cpc_disk_renamed_by_emuwiz_is_still_started_by_the_name_its_saves_have() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let old = dir.path().join("Old.dsk");
        fs::write(&old, "disk").unwrap();
        let start = |path: &Path, history: History, by_name: bool| {
            let mut arguments = vec![path.as_os_str().to_owned()];
            redirect_loose_disks_home(&root, path, &mut arguments, history, by_name).unwrap()
        };
        let (first, home) = start(&old, &|_| Ok(Vec::new()), true);
        assert!(first.ends_with("Old.dsk") && first.starts_with(&home));
        // cap32 kept its changes by that name.
        fs::write(home.join("Old.dsk.sav"), "progress").unwrap();
        // Renamed through EmuWiz: the Rename History knows the old name.
        let new = dir.path().join("New.dsk");
        fs::rename(&old, &new).unwrap();
        let was = old.clone();
        let history = move |_: &Path| Ok(vec![was.clone()]);
        let (again, home_again) = start(&new, &history, true);
        assert_eq!(again, first, "the same copy, by the name its saves have");
        assert_eq!(home_again, home);
        assert!(home.join("Old.dsk.sav").exists());
        // Without it (VICE writes into the disk), the current name is given.
        let (named, _) = start(&new, &history, false);
        assert!(named.ends_with("New.dsk"));
    }

    /// Codex on #695: once copied in, the game saves over it in its saves
    /// folder; the original left in the other folder is then no conflict.
    /// One changed there since it was copied in still is.
    #[test]
    fn a_save_copied_in_and_played_on_does_not_stop_the_next_launch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let side = |s: &str| dir.path().join(format!("Game (Side {s}).dsk"));
        let away = dir.path().join("away A");
        let start = |path: &Path| {
            let mut arguments = vec![path.as_os_str().to_owned()];
            redirect_loose_disks_home(&root, path, &mut arguments, &|_| Ok(Vec::new()), true)
        };
        fs::write(side("A"), "side a").unwrap();
        let (_, folder_a) = start(&side("A")).unwrap();
        fs::write(folder_a.join("Game (Side A).dsk.sav"), "a progress").unwrap();
        fs::rename(side("A"), &away).unwrap();
        fs::write(side("B"), "side b").unwrap();
        let (_, folder_b) = start(&side("B")).unwrap();
        fs::write(folder_b.join("Game (Side B).dsk.sav"), "b progress").unwrap();
        fs::rename(&away, side("A")).unwrap();
        // First launch together: each copied into the one saves folder.
        let (_, home) = start(&side("A")).unwrap();
        let other = if home == folder_a {
            &folder_b
        } else {
            &folder_a
        };
        let moved_on = |name: &str| {
            fs::write(home.join(name), "played on").unwrap();
        };
        // The game saves on, there, over both.
        moved_on("Game (Side A).dsk.sav");
        moved_on("Game (Side B).dsk.sav");
        assert_eq!(start(&side("A")).unwrap().1, home);
        assert_eq!(start(&side("B")).unwrap().1, home);
        assert_eq!(
            fs::read_to_string(home.join("Game (Side A).dsk.sav")).unwrap(),
            "played on"
        );
        // The original changed since it was copied in: refused, nothing changed.
        let original = fs::read_dir(other)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == "sav"))
            .unwrap();
        fs::write(&original, "changed there").unwrap();
        let refused = start(&side("A")).unwrap_err();
        assert!(refused.contains("two different saves"), "{refused}");
        assert_eq!(fs::read_to_string(&original).unwrap(), "changed there");
    }

    #[test]
    fn a_cpc_game_played_side_by_side_before_keeps_every_sides_saves_in_one_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let side = |s: &str| dir.path().join(format!("Game (Side {s}).dsk"));
        let away = |s: &str| dir.path().join(format!("away {s}"));
        let start = |path: &Path| {
            let mut arguments = vec![path.as_os_str().to_owned()];
            redirect_loose_disks_home(&root, path, &mut arguments, &|_| Ok(Vec::new()), true)
        };
        // Each side played by itself first: a folder each, a save each.
        fs::write(side("A"), "side a").unwrap();
        let (_, folder_a) = start(&side("A")).unwrap();
        fs::write(folder_a.join("Game (Side A).dsk.sav"), "a progress").unwrap();
        fs::rename(side("A"), away("A")).unwrap();
        fs::write(side("B"), "side b").unwrap();
        let (_, folder_b) = start(&side("B")).unwrap();
        fs::create_dir(folder_b.join("cap32")).unwrap();
        fs::write(folder_b.join("cap32/Game (Side B).dsk.sav"), "b progress").unwrap();
        assert_ne!(folder_a, folder_b);
        fs::rename(away("A"), side("A")).unwrap();
        // Both there now: one folder, whichever side starts, with both saves.
        let (_, from_a) = start(&side("A")).unwrap();
        let (_, from_b) = start(&side("B")).unwrap();
        assert_eq!(from_a, from_b);
        let home = from_a;
        let other = if home == folder_a {
            &folder_b
        } else {
            &folder_a
        };
        assert_eq!(
            fs::read_to_string(home.join("Game (Side A).dsk.sav")).unwrap(),
            "a progress"
        );
        assert_eq!(
            fs::read_to_string(home.join("cap32/Game (Side B).dsk.sav")).unwrap(),
            "b progress"
        );
        // Copied, never moved: the other folder keeps what it had.
        let kept_there = if other == &folder_a {
            other.join("Game (Side A).dsk.sav")
        } else {
            other.join("cap32/Game (Side B).dsk.sav")
        };
        assert!(kept_there.exists());
        // Two different saves for one disk: refused, nothing changed.
        let clash = if other == &folder_a {
            other.join("cap32/Game (Side B).dsk.sav")
        } else {
            other.join("Game (Side A).dsk.sav")
        };
        if let Some(parent) = clash.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&clash, "other progress").unwrap();
        let refused = start(&side("A")).unwrap_err();
        assert!(refused.contains("two different saves"), "{refused}");
        assert_eq!(fs::read_to_string(&clash).unwrap(), "other progress");
        assert!(home.join("Game (Side A).dsk.sav").exists());
        assert_eq!(fs::read_to_string(side("A")).unwrap(), "side a");
    }

    #[test]
    fn every_disk_of_a_c64_game_is_kept_and_swapped_from_a_private_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let disk = |n: u8| dir.path().join(format!("Game (Disk {n}).d64"));
        for n in [1, 2] {
            fs::write(disk(n), format!("pristine {n}")).unwrap();
        }
        let play = |n: u8| {
            assert!(applies("Commodore 64", &disk(n)));
            let mut arguments = vec![disk(n).into_os_string()];
            redirect_loose_disks(&root, &disk(n), &mut arguments, &|_| Ok(Vec::new())).unwrap();
            PathBuf::from(&arguments[0])
        };
        let playlist = play(1);
        assert!(playlist.starts_with(&root) && playlist.ends_with("Game (Disk 1).m3u"));
        let first = listed(&playlist);
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|copy| copy.starts_with(&root)));
        fs::write(&first[1], "saved on disk 2").unwrap();
        // Started from the other disk: the same copies, that one first.
        let second = listed(&play(2));
        assert_eq!(second, [first[1].clone(), first[0].clone()]);
        // A disk put beside the game later is not taken in by a launch:
        // the copy is never rebuilt without the player.
        fs::write(disk(3), "pristine 3").unwrap();
        assert_eq!(listed(&play(1)), first);
        assert_eq!(listed(&play(2)), second);
        let mut arguments = vec![disk(3).into_os_string()];
        let refused = redirect_loose_disks(&root, &disk(3), &mut arguments, &|_| Ok(Vec::new()));
        assert_eq!(refused.unwrap_err(), NOT_IN_COPY);
        // Taken in when the player adds it, it changes nothing for the others.
        take_in_disks(
            &root,
            "Commodore 64",
            &disk(1),
            &|_| Ok(Vec::new()),
            &[disk(3)],
        )
        .unwrap();
        let third = listed(&play(1));
        assert_eq!(third[..2], first[..]);
        assert_eq!(third.len(), 3);
        assert_eq!(fs::read_to_string(&first[1]).unwrap(), "saved on disk 2");
        for n in [1, 2] {
            assert_eq!(
                fs::read_to_string(disk(n)).unwrap(),
                format!("pristine {n}")
            );
        }
        // Every copy is found from the disk the game is played by.
        let folder = first[0].parent().unwrap().parent().unwrap();
        for copy in &third {
            assert_eq!(copy.parent().unwrap().parent().unwrap(), folder);
        }
        for n in [1, 2, 3] {
            assert!(played_from(folder).contains(&disk(n)));
        }
        assert_eq!(disks_in(folder).len(), 3);
        // A blank disk the player adds comes last, whichever disk is started,
        // and is there again with what was saved on it.
        let add = |name: &str| {
            let none = &|_: &Path| Ok(Vec::new());
            add_save_disk(&root, "Commodore 64", &disk(2), name, none)
        };
        let save = add("My saves").unwrap();
        assert!(save.starts_with(folder) && save.ends_with("My saves.d64"));
        assert_eq!(fs::metadata(&save).unwrap().len(), 174_848);
        fs::write(&save, "saved").unwrap();
        for n in [1, 2] {
            let with = listed(&play(n));
            assert_eq!(with.len(), 4);
            assert_eq!(with[3], save);
        }
        // One that is there is never replaced, and no game's disk is.
        assert!(add("my SAVES").is_err());
        assert!(add("../elsewhere").is_err());
        assert_eq!(fs::read_to_string(&save).unwrap(), "saved");
        assert_eq!(disks_in(folder).len(), 4);
        fs::rename(save.parent().unwrap(), dir.path().join("set aside")).unwrap();
        // Found again from a disk added later, with the first two gone.
        for n in [1, 2] {
            fs::rename(disk(n), dir.path().join(format!("away{n}"))).unwrap();
        }
        assert_eq!(play(3), third[2]);
        for n in [1, 2] {
            fs::rename(dir.path().join(format!("away{n}")), disk(n)).unwrap();
        }
        // VICE itself: the same copies, swapped by its own flip list.
        let mut arguments: Vec<OsString> = vec!["-autostart".into(), disk(1).into()];
        redirect_vice_into(&root, &mut arguments, &|_| Ok(Vec::new())).unwrap();
        assert_eq!(arguments[0], "-flipname");
        assert_eq!(arguments[2], "-autostart");
        assert_eq!(arguments[3], first[0]);
        let flips = fs::read_to_string(&arguments[1]).unwrap();
        assert!(flips.starts_with("# Vice fliplist file\n\nUNIT 8\n"));
        let flips: Vec<PathBuf> = flips.lines().skip(3).map(PathBuf::from).collect();
        assert_eq!(flips, third);
        // One disk alone starts as itself.
        let solo = dir.path().join("Solo.D81");
        fs::write(&solo, "solo").unwrap();
        let mut arguments = vec![solo.clone().into_os_string()];
        redirect_loose_disks(&root, &solo, &mut arguments, &|_| Ok(Vec::new())).unwrap();
        assert!(Path::new(&arguments[0]).ends_with("Solo.D81"));
        for tape in ["T.t64", "T.tap", "T.prg"] {
            assert!(!applies("Commodore 64", &dir.path().join(tape)));
        }
        assert!(applies("Commodore 128", &disk(1)));
        assert!(!applies("Commodore Plus-4", &disk(1)));
        // A CPC disk plays from a copy; the same file for another system
        // that shares the container does not.
        let cpc = dir.path().join("Game.dsk");
        assert!(applies("Amstrad CPC", &cpc));
        assert!(!applies("ZX Spectrum", &cpc));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_c64_disk_is_saved_into_its_kept_copy_and_a_replaced_original_never_overwrites_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let store = dir.path().join("store");
        let library = dir.path().join("library");
        fs::create_dir(&store).unwrap();
        fs::create_dir(&library).unwrap();
        let original = store.join("Real (1987).d64");
        fs::write(&original, b"disk one").unwrap();
        let modified = fs::metadata(&original).unwrap().modified().unwrap();
        let link = library.join("Game.d64");
        std::os::unix::fs::symlink(&original, &link).unwrap();
        // What VICE is started with for the library row.
        let start = || {
            let mut arguments: Vec<OsString> = vec!["-autostart".into(), link.clone().into()];
            redirect_vice_into(&root, &mut arguments, &|_| Ok(Vec::new())).unwrap();
            PathBuf::from(arguments.last().unwrap())
        };
        // Session 1: VICE is handed EmuWiz's copy and the game saves into it.
        let copy = start();
        assert!(copy.starts_with(&root), "{}", copy.display());
        assert_eq!(fs::read(&copy).unwrap(), b"disk one");
        fs::write(&copy, b"disk one + save").unwrap();
        // Session 2: the same copy, with the save.
        assert_eq!(start(), copy);
        assert_eq!(fs::read(&copy).unwrap(), b"disk one + save");
        // The original and the link are as they were.
        assert_eq!(fs::read(&original).unwrap(), b"disk one");
        assert_eq!(
            fs::metadata(&original).unwrap().modified().unwrap(),
            modified
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // The link now leads to a different disk: that disk gets a copy of
        // its own; the saved one is neither overwritten nor removed.
        let other = store.join("Other (1988).d64");
        fs::write(&other, b"another disk").unwrap();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let second = start();
        assert_ne!(second, copy);
        assert_eq!(fs::read(&second).unwrap(), b"another disk");
        assert_eq!(fs::read(&copy).unwrap(), b"disk one + save");
    }

    /// A library game, renamed and renamed back by EmuWiz itself.
    struct Renamed {
        dir: tempfile::TempDir,
        db: crate::Database,
        library: PathBuf,
    }

    impl Renamed {
        fn new(name: &str, system: &str) -> (Self, PathBuf) {
            let dir = tempfile::tempdir().unwrap();
            let library = dir.path().join("games");
            fs::create_dir_all(library.join("set")).unwrap();
            let game = library.join("set").join(name);
            fs::write(&game, b"pristine").unwrap();
            let mut db =
                crate::Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
            db.register_source_folders(std::slice::from_ref(&library))
                .unwrap();
            let folder = db.list_source_folders().unwrap()[0].id;
            let archive = crate::Archive::from_path_in_root(&game, &library).unwrap();
            let id = db
                .upsert_archive(folder, &library, &archive)
                .unwrap()
                .archive_id;
            db.set_manual_platform(id, system).unwrap();
            (Self { dir, db, library }, game)
        }

        fn journal(&self) -> PathBuf {
            self.dir.path().join("journal")
        }

        fn rename(&self, game: &Path, name: &str) -> PathBuf {
            use crate::dat::rom_organisation::game_rename::*;
            let none = RetroArchSaveLocations::default();
            let preview = preview_game_rename(&self.db, game, name, 1, &none).unwrap();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            apply_game_rename(
                &preview,
                &crate::dat::rom_organisation::game_rename::approve_preview(
                    &[&preview],
                    crate::dat::rom_organisation::game_rename::ApprovalSurface::RenamePageButton,
                ),
                &self.db,
                &self.journal(),
                &cancel,
                &none,
            )
            .unwrap();
            preview.destination
        }

        fn undo(&self, renamed: &Path) {
            let (all, _) = crate::dat::rename_apply::journal::list_journals(&self.journal());
            let last = all
                .iter()
                .find(|t| t.entries.iter().any(|e| e.destination_path == renamed))
                .unwrap();
            let mut open = crate::dat::rom_organisation::open_history_transaction_for_undo(
                &self.journal(),
                last,
            )
            .unwrap();
            crate::dat::rom_organisation::rollback_organisation_transaction(
                &mut open,
                &self.journal(),
                &std::sync::atomic::AtomicBool::new(false),
                &self.library,
            )
            .unwrap();
        }

        /// What the emulator is given, and the file its saves go into.
        fn play(&self, system: &str, game: &Path) -> (PathBuf, PathBuf) {
            let root = self.dir.path().join("game-working");
            let history = |path: &Path| names_in(&self.journal(), path);
            let mut arguments = vec![game.to_path_buf().into_os_string()];
            if is_loose_single_file(system, game) {
                redirect_loose_into(&root, game, &mut arguments, &history).unwrap();
                let started = PathBuf::from(&arguments[0]);
                let file = started.canonicalize().unwrap();
                (started, file)
            } else {
                let started =
                    redirect_set_as(&root, system, game, &mut arguments, &history).unwrap();
                let file = listed(&started).remove(0);
                (started, file)
            }
        }
    }

    /// A mounted disk read wrongly names no folder: its saves are not lost
    /// from sight behind a new copy of wrong bytes.
    #[test]
    fn a_mounted_disk_read_wrongly_gets_no_copy() {
        use crate::identity_source::mounted_reads::{pretend, stored_zip};
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        fs::create_dir(&point).unwrap();
        stored_zip(&zip, &[("Game.xdf", b"pristine")]);
        pretend(&point, &zip);
        let (root, game) = (dir.path().join("game-working"), point.join("Game.xdf"));
        let play = || {
            let mut arguments = vec![game.clone().into_os_string()];
            redirect_set_as(&root, "Sharp X68000", &game, &mut arguments, &|_| {
                Ok(Vec::new())
            })
        };
        fs::write(&game, b"pristine").unwrap();
        let kept = listed(&play().unwrap()).remove(0);
        fs::write(&kept, b"progress").unwrap();
        let folders = || fs::read_dir(&root).unwrap().count();
        let before = folders();
        fs::write(&game, b"wrong!!!").unwrap();
        let refused = play().unwrap_err();
        assert!(refused.contains("nothing was copied"), "{refused}");
        assert_eq!(folders(), before);
        fs::write(&game, b"pristine").unwrap();
        assert_eq!(listed(&play().unwrap()).remove(0), kept);
        assert_eq!(fs::read(&kept).unwrap(), b"progress");
    }

    #[test]
    fn a_game_emuwiz_renames_keeps_its_saves() {
        for (system, name) in [
            ("NEC PC-8801", "Old.d88"),
            ("Sharp X68000", "Old.xdf"),
            ("Commodore 64", "Old.crt"),
        ] {
            let (library, game) = Renamed::new(name, system);
            let (_, kept) = library.play(system, &game);
            fs::write(&kept, b"progress").unwrap();
            let newer = library.rename(&game, "Newer");
            let newest = library.rename(&newer, "Newest");
            let (started, found) = library.play(system, &newest);
            assert_eq!(found, kept, "{name}");
            assert_eq!(fs::read(&found).unwrap(), b"progress");
            // Save states go by the present name.
            assert_eq!(started.file_stem().unwrap(), "Newest");
            assert_eq!(library.play(system, &newest).0, started);
            // Progress made under the new name is there after the renames are undone.
            fs::write(&found, b"more progress").unwrap();
            library.undo(&newest);
            library.undo(&newer);
            assert!(game.exists());
            let (started, found) = library.play(system, &game);
            assert_eq!(
                (started.file_stem().unwrap(), found),
                ("Old".as_ref(), kept)
            );
            assert_eq!(fs::read(&game).unwrap(), b"pristine");
        }
    }

    #[test]
    fn a_game_first_played_under_a_name_later_undone_keeps_its_saves() {
        let (library, game) = Renamed::new("Old.d88", "NEC PC-8801");
        let newer = library.rename(&game, "Newer");
        let (_, kept) = library.play("NEC PC-8801", &newer);
        fs::write(&kept, b"progress").unwrap();
        library.undo(&newer);
        assert_eq!(library.play("NEC PC-8801", &game).1, kept);
    }

    #[test]
    fn nothing_but_the_same_bytes_renamed_by_emuwiz_is_reconnected() {
        for (system, name, other) in [
            ("NEC PC-8801", "Old.d88", "Other.d88"),
            ("Commodore 64", "Old.crt", "Other.crt"),
        ] {
            let (library, game) = Renamed::new(name, system);
            let (_, kept) = library.play(system, &game);
            fs::write(&kept, b"progress").unwrap();
            // The same bytes under a name EmuWiz did not give them.
            let twin = game.with_file_name(other);
            fs::copy(&game, &twin).unwrap();
            let (_, own) = library.play(system, &twin);
            assert_ne!(own, kept);
            assert_eq!(fs::read(&own).unwrap(), b"pristine");
            // Other bytes under the name EmuWiz gave.
            let newer = library.rename(&game, "Newer");
            fs::write(&newer, b"another game").unwrap();
            let (_, own) = library.play(system, &newer);
            assert_ne!(own, kept);
            assert_eq!(fs::read(&own).unwrap(), b"another game");
            assert_eq!(fs::read(&kept).unwrap(), b"progress");
        }
    }

    #[test]
    fn an_unreadable_history_refuses_only_what_may_have_been_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let unreadable = |_: &Path| Err("unreadable".to_string());
        for (system, name, renamed) in [
            ("NEC PC-8801", "Old.d88", "New.d88"),
            ("Commodore 64", "Old.crt", "New.crt"),
        ] {
            let play = |game: &Path| {
                let mut arguments = vec![game.to_path_buf().into_os_string()];
                if is_loose_single_file(system, game) {
                    redirect_loose_into(&root, game, &mut arguments, &unreadable)
                } else {
                    redirect_set_as(&root, system, game, &mut arguments, &unreadable).map(|_| ())
                }
            };
            let game = dir.path().join(name);
            fs::write(&game, name).unwrap();
            // A first play, and the next one, do not need the history.
            play(&game).unwrap();
            play(&game).unwrap();
            let moved = dir.path().join(renamed);
            fs::rename(&game, &moved).unwrap();
            let refusal = play(&moved).unwrap_err();
            assert!(refusal.contains("Nothing was changed"), "{refusal}");
        }
    }

    #[test]
    fn a_7z_floppy_set_is_kept_like_a_zipped_one() {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        if !crate::archive_mount_stage::tests::tools_available() {
            return;
        }
        let _serial = staging_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game-working");
        let source = dir.path().join("Ys [FD].7z");
        let mut writer = ArchiveWriter::create(&source).unwrap();
        for (name, bytes) in [
            ("alts/Ys (Disk A) [Alt 1].d88", "spare"),
            ("Ys (Disk A).d88", "boot"),
            ("Ys (User disk).d88", "user"),
        ] {
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(bytes.as_bytes()))
                .unwrap();
        }
        writer.finish().unwrap();
        let before = fs::read(&source).unwrap();
        // This writer packs the directory of several files, as 7-Zip does; it
        // is decoded within its bounds and answered.
        let fits = |path: &Path| zip_cartridge_member_fits(path, "NEC PC-8801");
        assert_eq!(fits(&source), Some(true));
        assert!(crate::zip_cartridge_stage::zip_cartridge_may_fit(
            &source,
            "NEC PC-8801"
        ));
        assert_eq!(zip_cartridge_member_fits(&source, "Sharp X68000"), None);
        // So is one of a single file, either way.
        for (name, answer) in [("Solo.d88", true), ("Solo.txt", false)] {
            let path = dir.path().join(format!("{name}.7z"));
            let mut writer = ArchiveWriter::create(&path).unwrap();
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(&b"solo"[..]))
                .unwrap();
            writer.finish().unwrap();
            assert_eq!(fits(&path), Some(answer), "{name}");
        }
        let play = || {
            let staged = stage_zip_cartridge_for_launch(&source, "NEC PC-8801").unwrap();
            let loaded = staged.playlist().unwrap().to_owned();
            let mut arguments = vec![loaded.into_os_string()];
            redirect_set_into(&root, "NEC PC-8801", staged.path(), &mut arguments).unwrap();
            listed(Path::new(&arguments[0]))
        };
        let disks = play();
        assert_eq!(fs::read(&disks[0]).unwrap(), b"boot");
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user");
        assert_eq!(disks.len(), 2);
        fs::write(&disks[1], b"user+save").unwrap();
        assert_eq!(play(), disks);
        assert_eq!(fs::read(&disks[1]).unwrap(), b"user+save");
        assert_eq!(fs::read(&source).unwrap(), before);
    }
}
