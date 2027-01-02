//! Launch-time extraction of the single verified ROM member of a zipped
//! cartridge. Kept apart from `game_identity`, whose production code must stay
//! read-only; this module writes only inside a fresh private temporary
//! directory and never touches the ZIP.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use zip::ZipArchive;

use crate::game_identity::{
    IdentityPlatform, IdentityStatus, StableFileMetadata, open_read_only_regular, still_same_file,
    supported_loose_rom_format,
};
use crate::scan_links::library_link_roots;
use crate::zip_cartridge_select::{
    ZipCartridgeMember, is_loose_cartridge_platform, select_single_member_of_formats,
    select_zip_cartridge_member, validated_file_entries, within_member_limits,
};

/// How long [`zip_cartridge_member_fits`] reuses an answer for an unchanged
/// file. Only an offer: staging decides again from the file itself.
const ANSWER_LIFETIME: Duration = Duration::from_secs(5);
const ANSWER_LIMIT: usize = 256;

/// The cartridge format whose member rules stage `platform_id`'s ZIPs. A
/// Sega Pico ROM is a Mega Drive-format cartridge (same header layout, `.md`
/// member), so its ZIP is staged under the Mega Drive member rules; the
/// launch itself stays Sega Pico, and the Pico-versus-Mega Drive decision is
/// the separate header check (`launch::unverified_media::is_sega_pico_rom`).
pub(crate) fn staging_platform(platform_id: &str) -> IdentityPlatform {
    if platform_id == crate::launch::unverified_media::SEGA_PICO_PLATFORM {
        return IdentityPlatform::MegaDrive;
    }
    IdentityPlatform::from_catalogue(Some(platform_id))
}

/// The cartridge files a home computer's ZIP is staged for. Cartridges only:
/// these systems write saves into disk and tape images, which a copy removed
/// at exit would lose. `None` for every other system.
pub fn computer_cartridge_formats(platform_id: &str) -> Option<&'static [&'static str]> {
    match platform_id {
        "MSX" => Some(&["rom", "mx1"]),
        "MSX2" => Some(&["rom", "mx2"]),
        COMMODORE_64 => Some(&["crt"]),
        _ => None,
    }
}

const COMMODORE_64: &str = "Commodore 64";

/// Prefix of the private folder a ZIP member is extracted to for one launch.
pub const STAGE_PREFIX: &str = "emuwiz-zip-rom-";

#[cfg(test)]
thread_local! {
    /// A test that counts staged folders gives its own thread a folder of its
    /// own to stage in, so no other test or program sharing the temporary
    /// folder can change its count.
    static OWN_STAGING_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Stages in `root` on this thread until the guard is dropped (tests only).
#[cfg(test)]
pub(crate) struct OwnStagingRoot;

#[cfg(test)]
impl OwnStagingRoot {
    pub(crate) fn use_folder(root: &Path) -> Self {
        OWN_STAGING_ROOT.with(|own| *own.borrow_mut() = Some(root.to_path_buf()));
        Self
    }
}

#[cfg(test)]
impl Drop for OwnStagingRoot {
    fn drop(&mut self) {
        OWN_STAGING_ROOT.with(|own| *own.borrow_mut() = None);
    }
}

/// The folder staged copies are made in: the temporary folder.
fn staging_parent() -> PathBuf {
    #[cfg(test)]
    if let Some(own) = OWN_STAGING_ROOT.with(|own| own.borrow().clone()) {
        return own;
    }
    std::env::temp_dir()
}

/// Whether `path` is inside such a folder: directly, or in the one folder
/// [`StagedCartridge::in_folder_named`] makes there.
pub(crate) fn is_staged_copy(path: &Path) -> bool {
    let parent = staging_parent();
    path.ancestors().skip(1).take(2).any(|folder| {
        folder.parent() == Some(parent.as_path())
            && folder
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(STAGE_PREFIX))
    })
}

/// Whether `path` is an archive a home computer's game is taken out of.
pub fn is_computer_archive(path: &Path, platform_id: &str) -> bool {
    crate::floppy_set_stage::is_request(path, platform_id)
        || (computer_cartridge_formats(platform_id).is_some()
            && is_zipped_cartridge_request(path, platform_id))
}

/// The disks of a home computer's zipped floppy game, in drive order.
fn select_floppies(
    archive: &mut ZipArchive<std::fs::File>,
    platform_id: &str,
) -> Result<Vec<ZipCartridgeMember>, String> {
    let entries = validated_file_entries(archive, &mut 0).map_err(|(_, message)| message)?;
    let names: Vec<(&str, u64)> = entries
        .iter()
        .map(|e| (std::str::from_utf8(&e.name).unwrap_or_default(), e.declared))
        .collect();
    crate::floppy_set_stage::select(&names, platform_id)?
        .into_iter()
        .map(|(at, format)| {
            let entry = &entries[at];
            within_member_limits(entry.declared, entry.compressed)
                .map_err(|(_, message)| message)?;
            Ok(ZipCartridgeMember {
                index: entry.index,
                name: entry.name.clone(),
                declared: entry.declared,
                format,
            })
        })
        .collect()
}

/// The file type of the ROM `platform_id`'s staging would extract from the
/// ZIP at `path`, or `None` when it would extract nothing. Reads the listing.
pub(crate) fn selected_member_extension(path: &Path, platform_id: &str) -> Option<String> {
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut archive = crate::zip_open::open_zip(file).ok()?;
    let member = select_member(&mut archive, path, platform_id).ok()?;
    let entry = archive.by_index_raw(member.index).ok()?;
    let name = crate::zip_member_name::owned(entry.name()).ok()?;
    Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// The member `platform_id`'s staging would extract.
fn select_member(
    archive: &mut ZipArchive<std::fs::File>,
    zip: &Path,
    platform_id: &str,
) -> Result<ZipCartridgeMember, String> {
    let platform = staging_platform(platform_id);
    match computer_cartridge_formats(platform_id) {
        Some(formats) => select_single_member_of_formats(archive, formats, &mut 0),
        None => {
            select_zip_cartridge_member(archive, platform, &mut 0).or_else(
                |refusal| match refusal.0 {
                    IdentityStatus::Ambiguous => {
                        member_named_after(archive, zip, platform).ok_or(refusal)
                    }
                    _ => Err(refusal),
                },
            )
        }
    }
    .map_err(|(_, message)| message)
}

/// Among several ROMs, the one named exactly like the ZIP: a set keeps its
/// good dump under the archive's own name beside its variants.
fn member_named_after(
    archive: &mut ZipArchive<std::fs::File>,
    zip: &Path,
    platform: IdentityPlatform,
) -> Option<ZipCartridgeMember> {
    let wanted = zip.file_stem()?.to_str()?;
    let mut found = None;
    for entry in validated_file_entries(archive, &mut 0).ok()? {
        let name = Path::new(std::str::from_utf8(&entry.name).unwrap_or_default());
        let Some(format) = supported_loose_rom_format(name, platform) else {
            continue;
        };
        if name
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case(wanted))
        {
            if found.is_some() {
                return None;
            }
            within_member_limits(entry.declared, entry.compressed).ok()?;
            found = Some(ZipCartridgeMember {
                index: entry.index,
                name: entry.name.clone(),
                declared: entry.declared,
                format,
            });
        }
    }
    found
}

/// Whether a launch request is for a zipped cartridge, i.e. staging applies:
/// a `.zip` on a loose-cartridge platform or a home computer with zipped
/// cartridges ([`computer_cartridge_formats`]), or an Amiga `.zip` (a floppy game
/// whose IPF disks are staged as one set, `zip_floppy_set`). Arcade, disc
/// and other platforms' ZIPs are native content and never match.
pub fn is_zipped_cartridge_request(content: &Path, platform_id: &str) -> bool {
    let platform = staging_platform(platform_id);
    if crate::floppy_set_stage::is_request(content, platform_id) {
        return true;
    }
    content
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
        && (is_loose_cartridge_platform(platform)
            || platform == IdentityPlatform::Amiga
            || computer_cartridge_formats(platform_id).is_some())
}

/// Whether `zip` holds exactly one ROM member that `platform_id`'s zipped
/// cartridge staging would accept: `None` when staging does not apply to that
/// system (not a `.zip`, or not a loose-cartridge platform), otherwise
/// whether [`select_zip_cartridge_member`] selects a member (also `None` for
/// an odd ZIP on remote storage, which is not read whole to find out, or a
/// 7z whose directory is packed). Reads only the
/// central directory; nothing is decompressed or written.
pub fn zip_cartridge_member_fits(zip: &Path, platform_id: &str) -> Option<bool> {
    if !is_zipped_cartridge_request(zip, platform_id) {
        return None;
    }
    // Pages ask on every frame, and the ZIP may be remote.
    type Key = (PathBuf, String, u64, Option<std::time::SystemTime>);
    type Answers = HashMap<Key, (Option<bool>, Instant)>;
    static ANSWERS: OnceLock<Mutex<Answers>> = OnceLock::new();
    let Ok(metadata) = std::fs::symlink_metadata(zip) else {
        return Some(false);
    };
    let key = (
        zip.to_path_buf(),
        platform_id.to_string(),
        metadata.len(),
        metadata.modified().ok(),
    );
    let answers = ANSWERS.get_or_init(Default::default);
    if let Some((fits, at)) = answers.lock().ok().and_then(|map| map.get(&key).copied())
        && at.elapsed() < ANSWER_LIFETIME
    {
        return fits;
    }
    let fits = member_fits(zip, platform_id);
    if let Ok(mut map) = answers.lock() {
        if map.len() >= ANSWER_LIMIT {
            map.clear();
        }
        map.insert(key, (fits, Instant::now()));
    }
    fits
}

/// Whether a chosen system's staging may be asked for this ZIP: its member
/// fits, or the ZIP could not be looked into without reading all of it (an odd
/// ZIP on remote storage), which staging itself does when the game is played.
pub fn zip_cartridge_may_fit(zip: &Path, platform_id: &str) -> bool {
    is_zipped_cartridge_request(zip, platform_id)
        && zip_cartridge_member_fits(zip, platform_id) != Some(false)
}

fn member_fits(zip: &Path, platform_id: &str) -> Option<bool> {
    let platform = staging_platform(platform_id);
    if crate::floppy_set_stage::is_request(zip, platform_id) && crate::floppy_set_stage::is_7z(zip)
    {
        return crate::floppy_set_stage::sevenz_fits(zip, platform_id);
    }
    let Ok(file) = open_read_only_regular(zip, &library_link_roots(zip)) else {
        return Some(false);
    };
    let mut archive = match crate::zip_open::open_zip(file) {
        Ok(archive) => archive,
        Err(error) => return (!crate::zip_open::is_unsearched(&error)).then_some(false),
    };
    if platform == IdentityPlatform::Amiga {
        return Some(
            crate::zip_floppy_set::select_amiga_ipf_disk_set(&mut archive, &mut 0).is_ok(),
        );
    }
    if crate::floppy_set_stage::is_request(zip, platform_id) {
        return Some(select_floppies(&mut archive, platform_id).is_ok());
    }
    Some(select_member(&mut archive, zip, platform_id).is_ok())
}

/// The loose-ROM format and the first `n` bytes of the one member
/// `platform_id`'s zipped-cartridge staging would extract, read without
/// extracting anything: the central directory and at most `n` bytes of that
/// member. `None` when staging does not apply, the ZIP cannot be looked into
/// or holds no single acceptable member.
pub fn zip_cartridge_member_head(
    zip: &Path,
    platform_id: &str,
    n: usize,
) -> Option<(&'static str, Vec<u8>)> {
    if !is_zipped_cartridge_request(zip, platform_id) {
        return None;
    }
    let file = open_read_only_regular(zip, &library_link_roots(zip)).ok()?;
    let mut archive = crate::zip_open::open_zip(file).ok()?;
    let member = select_member(&mut archive, zip, platform_id).ok()?;
    let mut entry = archive.by_index(member.index).ok()?;
    let mut head = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut entry, n as u64), &mut head).ok()?;
    Some((member.format, head))
}

/// A zipped cartridge ROM (or a zipped Amiga game's disk set) extracted for
/// one launch into a private, owner-only temporary directory outside the
/// library, or an archive mounted there read-only (`archive_mount_stage`).
/// Dropping it removes the directory, so failure paths and process exit clean
/// up. The archive is never modified.
#[derive(Debug)]
pub struct StagedCartridge {
    _backing: Backing,
    path: PathBuf,
    /// For a disk set of more than one disk: the M3U playlist (beside the
    /// disks, naming them in boot order) the emulator is given instead of
    /// [`Self::path`], so every disk can be swapped in.
    playlist: Option<PathBuf>,
}

/// What keeps the staged file available until it is dropped.
#[derive(Debug)]
#[allow(dead_code)]
enum Backing {
    Copy(tempfile::TempDir),
    Mount(crate::archive_mount_stage::PrivateMount),
    /// A copy the player chose to keep: never removed by being dropped.
    Kept,
}

impl StagedCartridge {
    /// An unpacked file that is removed with its folder.
    pub(crate) fn copied(dir: tempfile::TempDir, path: PathBuf) -> Self {
        Self {
            _backing: Backing::Copy(dir),
            path,
            playlist: None,
        }
    }

    /// A disc copy the player chose to keep.
    pub(crate) fn kept(path: PathBuf) -> Self {
        Self {
            _backing: Backing::Kept,
            path,
            playlist: None,
        }
    }

    pub(crate) fn mounted(mount: crate::archive_mount_stage::PrivateMount, path: PathBuf) -> Self {
        Self {
            _backing: Backing::Mount(mount),
            path,
            playlist: None,
        }
    }

    /// The extracted ROM, or a disk set's first (boot) disk: the file the
    /// launch's identity and preflight checks are held to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The same copy in a folder called `name` inside its private folder. Only
    /// a file that is there alone is moved (no disks, list or note beside it);
    /// anything else, and a copy that cannot be moved, stays as it is.
    pub(crate) fn in_folder_named(mut self, name: &str) -> Self {
        let Backing::Copy(dir) = &self._backing else {
            return self;
        };
        let alone = std::fs::read_dir(dir.path()).is_ok_and(|files| files.count() == 1)
            && self.path.parent() == Some(dir.path());
        let (Some(file), true) = (self.path.file_name(), alone && self.playlist.is_none()) else {
            return self;
        };
        let folder = dir.path().join(name);
        let target = folder.join(file);
        if std::fs::create_dir(&folder).is_ok() {
            if std::fs::rename(&self.path, &target).is_ok() {
                self.path = target;
            } else {
                let _ = std::fs::remove_dir(&folder);
            }
        }
        self
    }

    /// Whether [`Self::path`] is inside a read-only mount, not a copy.
    pub fn is_mounted(&self) -> bool {
        matches!(self._backing, Backing::Mount(_))
    }

    /// The disk-set playlist the emulator should load in place of
    /// [`Self::path`], when there is more than one disk.
    pub fn playlist(&self) -> Option<&Path> {
        self.playlist.as_deref()
    }

    /// Leaves the directory in place (used when the emulator may still be
    /// running); it is then the OS temp cleaner's to remove.
    pub fn keep(self) {
        std::mem::forget(self);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageZipError {
    /// Not a ZIP on a loose-cartridge platform: nothing to stage.
    NotApplicable,
    /// The ZIP is not safe to stage; the text says why.
    Refused(String),
    /// The caller's check of the opened ZIP (its content-bound key) failed:
    /// it is not the file that was approved.
    NotAccepted,
}

/// `#` is an ordinary character in a name, except where RetroArch or a disk
/// list reads more into it: first, or right after an archive's ending, where it
/// means "the file inside".
fn hash_is_plain(name: &str) -> bool {
    !name.match_indices('#').any(|(at, _)| {
        let before = name[..at].to_lowercase();
        at == 0
            || [".zip", ".apk", ".7z"]
                .iter()
                .any(|ending| before.ends_with(ending))
    })
}

fn staged_file_name(member_name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(member_name)
        .ok()?
        .rsplit('/')
        .next()?
        .to_string();
    let safe = !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && hash_is_plain(&name)
        && name.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    ' ' | '.'
                        | '_'
                        | '-'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | ','
                        | '\''
                        | '&'
                        | '!'
                        | '+'
                        | '~'
                        | '#'
                )
        });
    safe.then_some(name)
}

/// Extracts the single validated cartridge ROM member of `zip` for one launch.
/// Applies the same member selection as identity inspection, counts the bytes
/// actually written against the declared size (aborting past it), writes only
/// a validated plain file name with `O_EXCL|O_NOFOLLOW` into a fresh 0700
/// directory, and re-checks that the ZIP itself did not change. The caller's
/// own preflight must still re-verify the staged file's identity.
#[cfg(unix)]
pub fn stage_zip_cartridge_for_launch(
    zip: &Path,
    platform_hint: &str,
) -> Result<StagedCartridge, StageZipError> {
    stage_zip_cartridge_for_launch_checked(zip, platform_hint, |_| true)
}

/// [`stage_zip_cartridge_for_launch`], with `accept` first run on the very
/// handle the member is then extracted from (before anything is read or
/// written). A launch whose authority is a content-bound key re-derives it
/// here, so a ZIP renamed over the approved one cannot be extracted in its
/// place. `accept` returning `false` refuses the launch.
#[cfg(unix)]
pub fn stage_zip_cartridge_for_launch_checked(
    zip: &Path,
    platform_hint: &str,
    accept: impl FnOnce(&mut std::fs::File) -> bool,
) -> Result<StagedCartridge, StageZipError> {
    use std::io::{Seek, SeekFrom};

    let platform = staging_platform(platform_hint);
    if !is_zipped_cartridge_request(zip, platform_hint) {
        return Err(StageZipError::NotApplicable);
    }
    let refuse = |message: String| StageZipError::Refused(message);
    let mut file = open_read_only_regular(zip, &library_link_roots(zip)).map_err(refuse)?;
    let before = StableFileMetadata::from_file(&file).map_err(|e| refuse(e.to_string()))?;
    if !accept(&mut file) {
        return Err(StageZipError::NotAccepted);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|error| refuse(format!("could not re-read the ZIP: {error}")))?;
    if crate::floppy_set_stage::is_request(zip, platform_hint)
        && crate::floppy_set_stage::is_7z(zip)
    {
        return stage_7z_floppies(zip, platform_hint, &before).map_err(refuse);
    }
    let mut archive = crate::zip_open::open_zip_for_use(file)
        .map_err(|error| refuse(format!("invalid ZIP: {error}")))?;
    let members = if platform == IdentityPlatform::Amiga {
        crate::zip_floppy_set::select_amiga_ipf_disk_set(&mut archive, &mut 0)
            .map_err(|(_, message)| refuse(message))?
    } else if crate::floppy_set_stage::is_request(zip, platform_hint) {
        select_floppies(&mut archive, platform_hint).map_err(refuse)?
    } else {
        vec![select_member(&mut archive, zip, platform_hint).map_err(refuse)?]
    };
    let dir = private_folder().map_err(refuse)?;
    let mut staged = Vec::with_capacity(members.len());
    for member in &members {
        staged.push(extract_member(&mut archive, member, dir.path()).map_err(refuse)?);
    }
    // A disk that says it is for another machine is refused likewise.
    if platform == IdentityPlatform::Amiga
        && staged.iter().any(|disk| {
            matches!(
                crate::launch::unverified_media::media_system_evidence(disk, "Amiga"),
                crate::launch::unverified_media::MediaSystemEvidence::Contradicts(_)
            )
        })
    {
        return Err(refuse(
            "a disk in this ZIP says it is for another machine, not the Amiga".into(),
        ));
    }
    // The name alone does not make a C64 cartridge: a raw ROM dump or another
    // machine's cartridge is refused before any emulator sees it.
    if platform_hint == COMMODORE_64
        && crate::launch::unverified_media::vice_crt_machine(&staged[0]) != Some(COMMODORE_64)
    {
        return Err(refuse(
            "the cartridge inside is not a Commodore 64 cartridge image".into(),
        ));
    }
    let playlist = if staged.len() > 1 {
        Some(write_disk_playlist(dir.path(), &staged).map_err(refuse)?)
    } else {
        None
    };
    if !still_same_file(zip, &library_link_roots(zip), &before) {
        return Err(refuse(
            "ZIP changed while the ROM was being extracted".into(),
        ));
    }
    if crate::floppy_set_stage::is_request(zip, platform_hint)
        || computer_cartridge_formats(platform_hint).is_some()
    {
        crate::launch::game_working_copy::note_source(dir.path(), zip, platform_hint)
            .map_err(refuse)?;
    }
    let path = staged.swap_remove(0);
    Ok(StagedCartridge {
        _backing: Backing::Copy(dir),
        path,
        playlist,
    })
}

#[cfg(unix)]
pub(crate) fn private_folder() -> Result<tempfile::TempDir, String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempdir_in(staging_parent())
        .map_err(|error| format!("could not create the private directory: {error}"))?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("could not secure the private directory: {error}"))?;
    Ok(dir)
}

/// The disks of a 7z floppy game, staged exactly as a ZIP's are.
#[cfg(unix)]
fn stage_7z_floppies(
    path: &Path,
    platform_id: &str,
    before: &StableFileMetadata,
) -> Result<StagedCartridge, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    // Of the archive itself, also when the game is a link to it.
    let length = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if length.len() > crate::zip_floppy_set::MAX_FLOPPY_SET_BYTES {
        return Err("the archive is larger than one floppy game may be".into());
    }
    // Mounted only while its disks are copied out.
    let mount = crate::archive_mount_stage::mount_briefly(path, before)?;
    let set = crate::floppy_set_stage::select_mounted(mount.root(), platform_id)?;
    let dir = private_folder()?;
    let mut staged = Vec::new();
    for (member, size) in set {
        let name = member
            .file_name()
            .and_then(|name| staged_file_name(name.as_encoded_bytes()))
            .ok_or("a disk's file name is not safe to extract")?;
        let target = dir.path().join(name);
        let from = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(mount.root().join(&member))
            .map_err(|error| format!("a disk could not be read: {error}"))?;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&target)
            .map_err(|error| format!("could not create the staged disk: {error}"))?;
        let copied = std::io::copy(&mut from.take(size.saturating_add(1)), &mut out)
            .map_err(|error| format!("a disk could not be copied: {error}"))?;
        if copied != size {
            return Err("a disk is not the size the archive lists".into());
        }
        staged.push(target);
    }
    drop(mount);
    if !still_same_file(path, &library_link_roots(path), before) {
        return Err("the archive changed while it was being read".into());
    }
    let playlist = if staged.len() > 1 {
        Some(write_disk_playlist(dir.path(), &staged)?)
    } else {
        None
    };
    crate::launch::game_working_copy::note_source(dir.path(), path, platform_id)?;
    let path = staged.swap_remove(0);
    Ok(StagedCartridge {
        _backing: Backing::Copy(dir),
        path,
        playlist,
    })
}

/// Writes one selected member into `dir` under its validated plain name with
/// `O_EXCL|O_NOFOLLOW`, counting the bytes actually written against the
/// declared size (aborting past it).
#[cfg(unix)]
fn extract_member(
    archive: &mut ZipArchive<std::fs::File>,
    member: &crate::zip_cartridge_select::ZipCartridgeMember,
    dir: &Path,
) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let name = staged_file_name(&member.name)
        .ok_or_else(|| "ROM member file name is not safe to extract".to_string())?;
    // Cores only accept headerless No-Intro NES dumps under `.nes`; the
    // bytes are not changed (no header is added).
    let name = if member.format == "unh" {
        format!(
            "{}.nes",
            name.rsplit_once('.')
                .map_or(name.as_str(), |(stem, _)| stem)
        )
    } else {
        name
    };
    let path = dir.join(&name);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|error| format!("could not create the staged ROM: {error}"))?;
    {
        let entry = archive
            .by_index(member.index)
            .map_err(|error| error.to_string())?;
        // The entry read must be the one the selector validated.
        if entry.name_raw() != member.name.as_slice() {
            return Err("ZIP entry changed since it was selected".into());
        }
        let mut limited = entry.take(member.declared.saturating_add(1));
        let copied = io::copy(&mut limited, &mut out)
            .map_err(|error| format!("ROM member is corrupt or truncated: {error}"))?;
        if copied != member.declared {
            return Err(format!(
                "ROM member inflated to {copied} bytes but its header declares {}",
                member.declared
            ));
        }
    }
    out.sync_all().ok();
    Ok(path)
}

/// An M3U naming the staged disks (plain names, same directory) in order.
/// It is named after the boot disk (`<disk 1 stem>.m3u`) because RetroArch
/// names saves and states after the content it loads: one shared name would
/// mix different games' states.
#[cfg(unix)]
fn write_disk_playlist(dir: &Path, disks: &[PathBuf]) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut text = String::new();
    for disk in disks {
        let name = disk
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "staged disk name is not valid text".to_string())?;
        text.push_str(name);
        text.push('\n');
    }
    let stem = disks
        .first()
        .and_then(|d| d.file_stem())
        .and_then(|n| n.to_str())
        .ok_or_else(|| "staged disk name is not valid text".to_string())?;
    let path = dir.join(format!("{stem}.m3u"));
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|error| format!("could not create the disk playlist: {error}"))?;
    out.write_all(text.as_bytes())
        .map_err(|error| format!("could not write the disk playlist: {error}"))?;
    Ok(path)
}

#[cfg(not(unix))]
pub fn stage_zip_cartridge_for_launch(
    _zip: &Path,
    _platform_hint: &str,
) -> Result<StagedCartridge, StageZipError> {
    Err(StageZipError::NotApplicable)
}

#[cfg(not(unix))]
pub fn stage_zip_cartridge_for_launch_checked(
    _zip: &Path,
    _platform_hint: &str,
    _accept: impl FnOnce(&mut std::fs::File) -> bool,
) -> Result<StagedCartridge, StageZipError> {
    Err(StageZipError::NotApplicable)
}
