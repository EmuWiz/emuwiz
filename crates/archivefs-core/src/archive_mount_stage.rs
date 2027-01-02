//! Play-time mounting of an archive its emulator cannot open by itself.
//!
//! The archive is mounted read-only through the existing
//! [`RatarmountBackend`] on a fresh private folder for one launch, and
//! RetroArch is handed the game file inside it: nothing is unpacked to disk
//! and the archive is never written. The result is the same
//! [`StagedCartridge`] zipped cartridges use, so every identity, save-location
//! and lifetime check of that route applies unchanged.
//!
//! Only content that is never saved *into* is accepted: cartridge ROMs, CD
//! images and ZX Spectrum tapes and snapshots (RetroArch keeps saves and
//! states in its own folders). Floppy systems write to the disk image and
//! would lose those saves on a read-only mount, so they are left out.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::archive_member::{CatalogueHint, ResolveRequest, list_members, resolve_member};
use crate::archive_member_stage::{StageRequest, stage_member};
use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::sevenz::SevenZArchiveSource;
use crate::game_identity::{
    MAX_LOOSE_ROM_BYTES, StableFileMetadata, open_read_only_regular, supported_loose_rom_format,
};
use crate::launch::unverified_media::{ZX_PLATFORM, platform_lists_extension};
use crate::recovery::{DiscSetLimits, DiscSetRefusal, inspect_disc_zip};
use crate::safe_read::TrustedRoots;
use crate::zip_cartridge_select::is_loose_cartridge_platform;
use crate::zip_cartridge_stage::{StageZipError, StagedCartridge, staging_platform};
use crate::{MountBackend, RatarmountBackend};

/// Prefix of the private mount folders, `<prefix><owner pid>-<random>`.
pub const MOUNT_PREFIX: &str = "emuwiz-play-mount-";
const CACHE_LIMIT: usize = 256;
/// Reading backwards in a ZIP member starts again at its beginning, so a large
/// track can pause the game. This is a cautious limit for direct Play taken
/// from one measurement (about 190 MB/s), not a claim that larger discs cannot
/// work; a larger Saturn disc needs the prepared copy `recovery` makes.
const MAX_ZIPPED_TRACK_BYTES: u64 = 64 * 1024 * 1024;
const TRACK_TOO_LARGE: &str = "one of its disc tracks is too large to read smoothly from a ZIP";
/// How long a "does not fit" answer, which a read error can also cause, and
/// the search for Ratarmount are remembered.
const RECHECK: Duration = Duration::from_secs(5);

/// Whether `path` is an archive this route serves for `platform_id`: a `.7z`
/// or `.rar` on a cartridge system or the ZX Spectrum, or a `.zip` on a disc system that reads cue sheets.
/// A system that takes the archive itself (arcade sets, DOS) never matches.
/// Judged by name only; [`mounted_member`] looks inside.
pub fn is_archive_mount_request(path: &Path, platform_id: &str) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    if platform_lists_extension(platform_id, &extension) {
        return false;
    }
    match extension.as_str() {
        "7z" | "rar" => {
            platform_id == ZX_PLATFORM || is_loose_cartridge_platform(staging_platform(platform_id))
        }
        "zip" => platform_lists_extension(platform_id, "cue"),
        _ => false,
    }
}

/// Whether the archive member `name` is a game file this route hands over.
fn is_game(name: &Path, platform_id: &str) -> bool {
    let extension = name
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if platform_id == ZX_PLATFORM {
        // Tapes and snapshots only: the emulator loads them whole. Disk
        // formats (dsk, trd, scl) are written to.
        return matches!(extension.as_str(), "tap" | "tzx" | "z80");
    }
    // Disk images on cartridge systems are written to as well, and cores
    // refuse the `.unh` spelling, which a mount cannot rename.
    !matches!(extension.as_str(), "atr" | "atx" | "xfd" | "fds" | "unh")
        && supported_loose_rom_format(name, staging_platform(platform_id)).is_some()
}

/// Whether the mounted game passes its system's own structure check, where
/// that check is not already part of its launch identity: tapes are validated
/// by their key, a snapshot by its parser here.
fn structure_ok(path: &Path, platform_id: &str) -> bool {
    platform_id != ZX_PLATFORM
        || !path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("z80"))
        || crate::zx_spectrum_snapshot::inspect_spectrum_snapshot_file(path).is_ok()
}

/// Whether a launch request is served from a temporary place, by extraction
/// (zipped cartridge) or by mounting. Cheats and playlists refuse both.
pub fn is_staged_request(path: &Path, platform_id: &str) -> bool {
    crate::zip_cartridge_stage::is_zipped_cartridge_request(path, platform_id)
        || is_archive_mount_request(path, platform_id)
}

/// Whether every track of a zipped disc is small enough for direct Play.
pub(crate) fn disc_plays_directly(disc: &crate::recovery::DiscSetInspection) -> bool {
    disc.members
        .iter()
        .all(|member| member.size_bytes <= MAX_ZIPPED_TRACK_BYTES)
}

/// The one game file inside `path` that would be launched, with its size, or
/// why there is none. Reads only the archive's own directory (and a disc
/// ZIP's cue sheet), never game data.
pub fn mounted_member(path: &Path, platform_id: &str) -> Result<(PathBuf, u64), String> {
    let (name, size) = if path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
    {
        let disc = inspect_disc_zip(
            path,
            &TrustedRoots::none(),
            &DiscSetLimits::default(),
            &AtomicBool::new(false),
        )
        .map_err(|refusal| format!("not one complete cue/bin disc: {refusal}"))?;
        if !disc_plays_directly(&disc) {
            return Err(TRACK_TOO_LARGE.into());
        }
        (disc.cue_name().to_string(), disc.members[0].size_bytes)
    } else if is_rar(path) {
        let listing = list_members(path, &AtomicBool::new(false))
            .map_err(|error| format!("the RAR archive could not be read: {error:?}"))?;
        if listing.truncated {
            return Err("the RAR archive holds too many files".into());
        }
        let games: Vec<_> = listing
            .members
            .iter()
            .filter(|member| !member.is_dir && !member.is_link && !member.encrypted)
            .filter(|member| is_game(Path::new(&member.name), platform_id))
            .collect();
        let [game] = games.as_slice() else {
            return Err("it does not hold exactly one game file".into());
        };
        let size = game.size.unwrap_or(0);
        if size == 0 || size > MAX_LOOSE_ROM_BYTES {
            return Err("its game file is empty or too large".into());
        }
        (game.name.clone(), size)
    } else {
        let parent = path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .ok_or("the archive's folder could not be opened")?;
        let source = SevenZArchiveSource::open(
            path,
            &TrustedRoots::from_paths([parent]),
            ArchiveLimits::default(),
            &AtomicBool::new(false),
        )
        .map_err(|error| crate::archive_member_stage::plain_7z_error(&error))?;
        let mut games = source
            .member_metadata()
            .filter(|(name, _)| is_game(Path::new(name), platform_id));
        let (name, size) = games
            .next()
            .ok_or("it holds no game file for this system")?;
        if games.next().is_some() {
            return Err("it holds more than one game file".into());
        }
        if size == 0 || size > MAX_LOOSE_ROM_BYTES {
            return Err("its game file is empty or too large".into());
        }
        (name.to_string(), size)
    };
    let member = PathBuf::from(&name);
    let plain = !name.contains(['\\', '\0'])
        && member
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if !plain || name.is_empty() {
        return Err("its game file has an unsafe name".into());
    }
    Ok((member, size))
}

/// Whether Play could mount `path` for `platform_id`: `None` when the route
/// does not apply, otherwise whether it holds one game and Ratarmount is
/// installed. The archive listing is cached by (path, size, mtime, system).
pub fn mounted_member_fits(path: &Path, platform_id: &str) -> Option<bool> {
    type Key = (PathBuf, u64, Option<std::time::SystemTime>, String);
    static CACHE: OnceLock<Mutex<HashMap<Key, (bool, Instant)>>> = OnceLock::new();
    if !is_archive_mount_request(path, platform_id) {
        return None;
    }
    // A 7z or RAR game can be unpacked without Ratarmount; a disc cannot.
    let unpackable = !path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("zip"));
    if !unpackable && !ratarmount_installed() {
        return Some(false);
    }
    // Asked every time: another Ratarmount may be set up meanwhile, and a
    // choice for one game ends.
    let may_mount = || unpackable || may_be_mounted_with(path).is_none();
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Some(false);
    };
    let key = (
        path.to_path_buf(),
        metadata.len(),
        metadata.modified().ok(),
        platform_id.to_string(),
    );
    let cache = CACHE.get_or_init(Default::default);
    if let Some((fits, at)) = cache.lock().ok().and_then(|map| map.get(&key).copied())
        && (fits || at.elapsed() < RECHECK)
    {
        return Some(fits && may_mount());
    }
    let fits = mounted_member(path, platform_id).is_ok();
    if let Ok(mut map) = cache.lock() {
        if map.len() >= CACHE_LIMIT {
            map.clear();
        }
        map.insert(key, (fits, Instant::now()));
    }
    Some(fits && may_mount())
}

/// The largest game read to judge it before Play; Spectrum tapes and
/// snapshots are far smaller.
const MAX_JUDGED_MEMBER_BYTES: u64 = 8 * 1024 * 1024;

/// A ZIP asked as Amiga, by name only; nothing is read.
pub fn is_amiga_disk_zip(path: &Path, platform_id: &str) -> bool {
    platform_id == "Amiga"
        && path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
}

/// Whether `platform_id` is the Spectrum and the one game inside the `.7z` at
/// `path` is itself Spectrum media by the rules a loose file is held to.
/// Decompresses that game (bounded), so never call it while drawing. Never
/// read on storage that cannot show a replaced file (network, archive mount):
/// the answer could outlive the content. It says
/// nothing about which game it is, and staging repeats every check at Play.
///
/// A zipped Amiga game answers from its IPF disks in the same way.
pub fn mounted_member_shows_system(path: &Path, platform_id: &str) -> bool {
    if is_amiga_disk_zip(path, platform_id) {
        return crate::zip_floppy_set::ipf_set_shows_amiga(path);
    }
    if platform_id != ZX_PLATFORM
        || !path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("7z"))
        || crate::identity_source::hashing::storage_is_weak(path)
        || mounted_member_fits(path, platform_id) != Some(true)
    {
        return false;
    }
    let observe = || {
        open_read_only_regular(path, &TrustedRoots::none())
            .ok()
            .and_then(|file| StableFileMetadata::from_file(&file).ok())
    };
    let before = observe();
    let Ok((member, size)) = mounted_member(path, platform_id) else {
        return false;
    };
    let (Some(name), Some(parent)) = (
        member.to_str(),
        path.parent().and_then(|parent| parent.canonicalize().ok()),
    ) else {
        return false;
    };
    let cancel = AtomicBool::new(false);
    let shows = size <= MAX_JUDGED_MEMBER_BYTES
        && SevenZArchiveSource::open(
            path,
            &TrustedRoots::from_paths([parent]),
            ArchiveLimits::default(),
            &cancel,
        )
        .ok()
        .and_then(|mut source| source.read_member(name, MAX_JUDGED_MEMBER_BYTES, &cancel))
        .is_some_and(|bytes| {
            crate::launch::unverified_media::spectrum_member_shows_system(&member, &bytes)
        });
    shows && before.is_some() && observe() == before
}

/// Why Play cannot mount an archive for its system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountRefusal {
    /// Ratarmount, which opens a zipped disc in place, cannot be run.
    ToolMissing,
    /// A complete disc, with a track over [`MAX_ZIPPED_TRACK_BYTES`].
    TooLarge,
    /// The Ratarmount in use can read this ZIP wrongly; why and what helps.
    FaultyReader(String),
    /// A readable ZIP on a disc system this route does not serve.
    NotFromZip,
    /// What the archive itself holds stops it, in [`mounted_member`]'s words.
    Contents(String),
}

/// Whether `path` is a ZIP on a disc system that lists ZIP as a type of its
/// own (PlayStation, PlayStation 2), which keeps it off this route. By name
/// only.
pub fn is_unserved_disc_zip(path: &Path, platform_id: &str) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
        && platform_lists_extension(platform_id, "zip")
        && platform_lists_extension(platform_id, "cue")
}

/// Why [`mounted_member_fits`] says no, or why a disc ZIP is not served at
/// all; `None` when Play can mount it or another route decides. Reads the archive's directory: never on
/// the drawing thread.
pub fn mount_refusal(path: &Path, platform_id: &str) -> Option<MountRefusal> {
    if is_unserved_disc_zip(path, platform_id) {
        let looked = inspect_disc_zip(
            path,
            &TrustedRoots::none(),
            &DiscSetLimits::default(),
            &AtomicBool::new(false),
        );
        return Some(match looked {
            Err(why @ (DiscSetRefusal::Source(_) | DiscSetRefusal::Archive(_))) => {
                MountRefusal::Contents(why.to_string())
            }
            _ => MountRefusal::NotFromZip,
        });
    }
    if mounted_member_fits(path, platform_id) != Some(false) {
        return None;
    }
    match mounted_member(path, platform_id) {
        Err(why) if why == TRACK_TOO_LARGE => Some(MountRefusal::TooLarge),
        Err(why) => Some(MountRefusal::Contents(why)),
        Ok(_) if !ratarmount_installed() => Some(MountRefusal::ToolMissing),
        Ok(_) => may_be_mounted_with(path).map(MountRefusal::FaultyReader),
    }
}

/// Why no Ratarmount that is set up may mount `path` (see
/// [`crate::ratarmount_runtime`]).
pub(crate) fn faulty_reader(path: &Path) -> Option<String> {
    RatarmountBackend::new(ratarmount_program()).refusal(path)
}

/// [`faulty_reader`], unless the person chose to play it once anyway.
fn may_be_mounted_with(path: &Path) -> Option<String> {
    if chosen_once(path) {
        return None;
    }
    faulty_reader(path)
}

/// One game, as its file was when it was chosen, and when that was.
type Once = Option<(PathBuf, u64, Option<std::time::SystemTime>, Instant)>;
static ONCE: Mutex<Once> = Mutex::new(None);
/// A start takes seconds; a choice that led to none does not linger.
const ONCE_LASTS: Duration = Duration::from_secs(120);

/// "Play once anyway": the next start of this game may use a Ratarmount that
/// can read its ZIP wrongly. Ends with that start, is never saved, and counts
/// for no checksum and no identification.
pub fn play_once_although_faulty(path: &Path) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if let Ok(mut once) = ONCE.lock() {
        *once = Some((
            path.to_path_buf(),
            metadata.len(),
            metadata.modified().ok(),
            Instant::now(),
        ));
    }
}

fn chosen_once(path: &Path) -> bool {
    let Ok(once) = ONCE.lock() else {
        return false;
    };
    once.as_ref().is_some_and(|(chosen, len, modified, at)| {
        chosen == path
            && at.elapsed() < ONCE_LASTS
            && std::fs::symlink_metadata(path)
                .is_ok_and(|now| now.len() == *len && now.modified().ok() == *modified)
    })
}

static RATARMOUNT: Mutex<Option<(bool, Instant)>> = Mutex::new(None);

/// The person asked to check again: Ratarmount is looked for anew. A search
/// running right now is new enough and is not waited for.
pub fn look_for_ratarmount_again() {
    if let Ok(mut answer) = RATARMOUNT.try_lock() {
        *answer = None;
    }
}

/// Whether Ratarmount can be run; asked while drawing, so briefly remembered.
pub(crate) fn ratarmount_installed() -> bool {
    let mut answer = RATARMOUNT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((installed, at)) = *answer
        && at.elapsed() < RECHECK
    {
        return installed;
    }
    let installed = RatarmountBackend::new(ratarmount_program()).available();
    *answer = Some((installed, Instant::now()));
    installed
}

/// Where private mounts are made. Unit tests use their own folder, so they
/// never sweep mounts of a real EmuWiz.
pub(crate) fn mount_base() -> PathBuf {
    #[cfg(test)]
    {
        let base = std::env::temp_dir().join(format!("emuwiz-unit-mounts-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("unit test mount base");
        base
    }
    #[cfg(not(test))]
    std::env::temp_dir()
}

/// Whether some process of this user was started with a file inside `root`:
/// an emulator that loaded its game and closed the file still counts.
pub(crate) fn named_by_a_process(root: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut inside = root.as_os_str().as_bytes().to_vec();
    inside.push(b'/');
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return true;
    };
    processes.filter_map(Result::ok).any(|entry| {
        std::fs::read(entry.path().join("cmdline")).is_ok_and(|arguments| {
            arguments
                .split(|byte| *byte == 0)
                .any(|argument| argument.starts_with(&inside))
        })
    })
}

/// The configured Ratarmount, or the plain command when there is no config.
fn ratarmount_program() -> String {
    crate::Config::load_default().map_or_else(|_| "ratarmount".into(), |c| c.ratarmount_bin)
}

/// One launch's read-only mount. Dropping it unmounts (never lazily, never by
/// force) and removes the then-empty folder; a mount still in use is left for
/// [`sweep_unused_mounts`] at a later launch.
#[derive(Debug)]
pub(crate) struct PrivateMount {
    root: PathBuf,
}

/// Mounts of this process whose launch has ended but whose release failed.
/// Only these are swept while this process lives: never one a launch holds.
fn leftovers() -> &'static Mutex<HashSet<PathBuf>> {
    static LEFTOVERS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    LEFTOVERS.get_or_init(Default::default)
}

impl PrivateMount {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for PrivateMount {
    fn drop(&mut self) {
        if release(&self.root) {
            return;
        }
        log::warn!(
            "{} is still in use; a later launch releases it",
            self.root.display()
        );
        if let Ok(mut leftovers) = leftovers().lock() {
            leftovers.insert(self.root.clone());
        }
    }
}

/// Unmounts `root` and removes its empty folder; whether it is gone.
fn release(root: &Path) -> bool {
    let mounted = crate::current_mount_paths().map_or(true, |paths| paths.contains(root));
    if mounted && RatarmountBackend::new("ratarmount").unmount(root).is_err() {
        return false;
    }
    // Only ever an empty folder: a still-mounted one refuses.
    let _ = std::fs::remove_dir(root);
    !root.exists()
}

/// Releases mounts no launch holds any more: those of an EmuWiz that is gone,
/// and leftovers of this one. The plain unmount refuses while an
/// emulator still has a file open, and one started with a file inside keeps
/// its mount even when it has closed it.
fn sweep_unused_mounts(base: &Path) {
    use std::os::unix::fs::MetadataExt;
    // The mount table, and the paths emulators are started with, are real ones.
    let Ok(base) = base.canonicalize() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let Ok(mounted) = crate::current_mount_paths() else {
        return;
    };
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|name| name.strip_prefix(MOUNT_PREFIX))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        let Some(owner) = owner else { continue };
        let unowned = if owner == std::process::id() {
            leftovers()
                .lock()
                .is_ok_and(|leftovers| leftovers.contains(&entry.path()))
        } else {
            !Path::new(&format!("/proc/{owner}")).exists()
        };
        let root = entry.path();
        // A mount whose Ratarmount died cannot be examined, only listed.
        let ours = mounted.contains(&root)
            || std::fs::symlink_metadata(&root)
                .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid);
        if unowned && ours && !named_by_a_process(&root) {
            release(&root);
        }
    }
}

/// Mounts `archive` for one launch. `accept` is run first on the opened
/// archive (its content-bound key); the archive must be the same unchanged
/// file once mounted. The caller's preflight then re-checks the game file
/// itself through the mount, exactly as for an extracted copy.
pub fn stage_archive_mount_for_launch(
    archive: &Path,
    platform_id: &str,
    accept: impl FnOnce(&mut std::fs::File) -> bool,
) -> Result<StagedCartridge, StageZipError> {
    if is_archive_mount_request(archive, platform_id)
        && (is_rar(archive) || (!is_zip(archive) && !ratarmount_installed()))
    {
        return stage_unpacked(archive, platform_id, accept);
    }
    let backend = RatarmountBackend::new(ratarmount_program());
    if !chosen_once(archive) {
        return stage_with(archive, platform_id, accept, &backend, &mount_base());
    }
    let staged = stage_with(
        archive,
        platform_id,
        accept,
        &backend.although_faulty(),
        &mount_base(),
    );
    if staged.is_ok()
        && let Ok(mut once) = ONCE.lock()
    {
        *once = None;
    }
    staged
}

fn is_rar(path: &Path) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("rar"))
}

fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
}

/// The game unpacked by the staging engine into a private folder for one
/// launch: the route for RAR, and for 7z where Ratarmount is not installed.
fn stage_unpacked(
    archive: &Path,
    platform_id: &str,
    accept: impl FnOnce(&mut std::fs::File) -> bool,
) -> Result<StagedCartridge, StageZipError> {
    let refuse = |message: &str| StageZipError::Refused(message.to_string());
    let mut file =
        open_read_only_regular(archive, &TrustedRoots::none()).map_err(StageZipError::Refused)?;
    if !accept(&mut file) {
        return Err(StageZipError::NotAccepted);
    }
    let (member, _) = mounted_member(archive, platform_id).map_err(StageZipError::Refused)?;
    let name = member.to_str().ok_or_else(|| refuse("unsafe game name"))?;
    let cancel = AtomicBool::new(false);
    let listing = list_members(archive, &cancel)
        .map_err(|error| StageZipError::Refused(format!("{error:?}")))?;
    let hint = CatalogueHint {
        member_name: Some(name.to_string()),
        member_index: None,
        crc32: None,
        sha1: None,
    };
    let chosen = resolve_member(
        &listing,
        &ResolveRequest {
            platform: platform_id,
            title: None,
            catalogue: Some(&hint),
            archive_id: None,
        },
    )
    .map_err(|_| refuse("the game file in the archive could not be chosen"))?;
    if chosen.member.name != name {
        return Err(refuse("the game file in the archive could not be chosen"));
    }
    let dir = crate::zip_cartridge_stage::private_folder().map_err(StageZipError::Refused)?;
    let cache = dir.path().join("unpacking");
    let staged = stage_member(
        &StageRequest {
            archive,
            format: listing.format,
            member: &chosen,
            expected_sha1: None,
            cache_dir: &cache,
            max_member_bytes: MAX_LOOSE_ROM_BYTES,
            max_cache_bytes: MAX_LOOSE_ROM_BYTES,
        },
        &cancel,
        &mut |_, _| {},
    )
    .map_err(|error| StageZipError::Refused(error.explain()))?;
    // Directly in the private folder, where every staged copy is looked for.
    let target = dir.path().join(
        staged
            .path
            .file_name()
            .ok_or_else(|| refuse("unsafe game name"))?,
    );
    std::fs::rename(&staged.path, &target)
        .and_then(|()| std::fs::remove_dir_all(&cache))
        .map_err(|error| StageZipError::Refused(error.to_string()))?;
    if !structure_ok(&target, platform_id) {
        return Err(refuse("the game file inside is not a valid snapshot"));
    }
    Ok(StagedCartridge::copied(dir, target))
}

/// Mounts `archive` read-only for as long as the result is kept, for a file
/// to be copied out of it. It must still be the file `before` describes.
pub(crate) fn mount_briefly(
    archive: &Path,
    before: &StableFileMetadata,
) -> Result<PrivateMount, String> {
    mount_with(
        archive,
        before,
        &RatarmountBackend::new(ratarmount_program()),
        &mount_base(),
    )
}

fn mount_with(
    archive: &Path,
    before: &StableFileMetadata,
    backend: &RatarmountBackend,
    base: &Path,
) -> Result<PrivateMount, String> {
    sweep_unused_mounts(base);
    let root = tempfile::Builder::new()
        .prefix(&format!("{MOUNT_PREFIX}{}-", std::process::id()))
        .tempdir_in(base)
        .map_err(|e| format!("no private folder could be made: {e}"))?
        .keep();
    // The mount table lists real paths.
    let root = root.canonicalize().unwrap_or(root);
    let mount = PrivateMount { root };
    backend
        .mount_for_play(archive, &mount.root)
        .and_then(|()| backend.verify_mounted(&mount.root))
        .map_err(|e| format!("the archive could not be mounted: {e}"))?;
    // The file checked is the file mounted.
    let unchanged = open_read_only_regular(archive, &TrustedRoots::none())
        .ok()
        .and_then(|file| StableFileMetadata::from_file(&file).ok())
        .is_some_and(|after| after == *before);
    if !unchanged {
        return Err("the archive changed while it was mounted".into());
    }
    Ok(mount)
}

fn stage_with(
    archive: &Path,
    platform_id: &str,
    accept: impl FnOnce(&mut std::fs::File) -> bool,
    backend: &RatarmountBackend,
    base: &Path,
) -> Result<StagedCartridge, StageZipError> {
    if !is_archive_mount_request(archive, platform_id) {
        return Err(StageZipError::NotApplicable);
    }
    let refuse = StageZipError::Refused;
    let mut file = open_read_only_regular(archive, &TrustedRoots::none()).map_err(refuse)?;
    let before = StableFileMetadata::from_file(&file).map_err(|e| refuse(e.to_string()))?;
    if !accept(&mut file) {
        return Err(StageZipError::NotAccepted);
    }
    let (member, size) = mounted_member(archive, platform_id).map_err(refuse)?;
    let mount = mount_with(archive, &before, backend, base).map_err(refuse)?;
    // The game is a plain file inside the mount (no link can lead out of it).
    let path = mount.root.join(&member);
    let inside = path.canonicalize().is_ok_and(|real| real == path)
        && std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == size);
    if !inside {
        return Err(refuse(
            "the mounted archive does not show the game file it listed".into(),
        ));
    }
    if !structure_ok(&path, platform_id) {
        return Err(refuse(
            "the game file inside is not a valid snapshot".into(),
        ));
    }
    Ok(StagedCartridge::mounted(mount, path))
}

#[cfg(test)]
pub(crate) mod tests;
