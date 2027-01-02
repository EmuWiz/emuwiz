//! A disc image kept in a ZIP, made openable for one play.
//!
//! An uncompressed member is mounted read-only with the existing Ratarmount
//! route. A compressed one cannot be: Ratarmount reads ZIP members through
//! Python's `zipfile`, so every backward seek decompresses from the start
//! again, and a disc never finishes loading. Those are unpacked into a
//! private folder that is removed when the emulator exits, unless the player
//! chose to keep it (see [`crate::disc_keep`]). The ZIP is only ever read.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::disc_archive_stage::{HEAD_BYTES, HeadCheck, nintendo_disc_head_ok};
use crate::disc_keep::{DiscPlayMode, DiscPlaySettings, KEPT_PREFIX, KeptSource};
use crate::game_identity::{StableFileMetadata, open_read_only_regular, still_same_file};
use crate::scan_links::library_link_roots;
use crate::zip_cartridge_stage::StagedCartridge;

/// Prefix of the unpacked copies' folders, `<prefix><owner pid>-<random>`.
const PREFIX: &str = "emuwiz-disc-play-";
/// Space left free after unpacking.
pub(crate) const RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
/// A full original Xbox disc dump, and where its game partition starts. xemu
/// boots the partition, not the whole dump.
const XBOX_FULL_DUMP_BYTES: u64 = 7_825_162_240;
const XBOX_PARTITION_OFFSET: u64 = 405_798_912;

/// The disc image in a ZIP, as its directory describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscInZip {
    member: String,
    /// The image's size.
    pub size: u64,
    /// Kept without compression.
    pub stored: bool,
    /// Bytes at the start the emulator must not see.
    skip: u64,
}

impl DiscInZip {
    /// Whether playing it needs an unpacked copy rather than a mount.
    pub fn needs_copy(&self) -> bool {
        !self.stored || self.skip > 0 || !crate::archive_mount_stage::ratarmount_installed()
    }

    /// The size of the unpacked copy.
    pub fn copy_bytes(&self) -> u64 {
        self.size.saturating_sub(self.skip)
    }

    fn why_not_mounted(&self) -> &'static str {
        if !self.stored {
            "This disc is compressed inside its ZIP, so it cannot be played in place."
        } else if self.skip > 0 {
            "This disc is a full dump, and xemu needs only its game partition."
        } else {
            "Ratarmount is not installed, so nothing can be mounted."
        }
    }

    fn file_name(&self) -> &str {
        self.member.rsplit('/').next().unwrap_or(&self.member)
    }
}

/// The disc image forms taken out of a ZIP for this system: what its emulator
/// is started with.
pub fn disc_forms(platform_id: &str) -> &'static [&'static str] {
    if is_nintendo(platform_id) {
        &["iso", "gcm", "rvz", "ciso", "wbfs"]
    } else {
        &["iso"]
    }
}

fn is_nintendo(platform_id: &str) -> bool {
    matches!(platform_id, "GameCube" | "Wii")
}

/// The one disc image inside `zip`, in a form this system's emulator is
/// started with. Reads only the ZIP's directory.
pub fn disc_in_zip(zip: &Path, platform_id: &str) -> Result<DiscInZip, String> {
    let file = open_read_only_regular(zip, &library_link_roots(zip))?;
    disc_in(file, platform_id)
}

fn disc_in(file: File, platform_id: &str) -> Result<DiscInZip, String> {
    let mut archive = crate::zip_open::open_zip_for_use(file)
        .map_err(|error| format!("the ZIP could not be read: {error}"))?;
    let mut found = None;
    for index in 0..archive.len() {
        let member = archive
            .by_index_raw(index)
            .map_err(|error| format!("the ZIP could not be read: {error}"))?;
        let name = crate::zip_member_name::owned(member.name())
            .map_err(|_| "a file name in this ZIP cannot be read")?;
        let fits = Path::new(&name)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                disc_forms(platform_id)
                    .iter()
                    .any(|form| extension.eq_ignore_ascii_case(form))
            });
        if !fits {
            continue;
        }
        if found.is_some() {
            return Err("the ZIP holds more than one disc image".into());
        }
        let size = member.size();
        let skip = if platform_id == "Xbox" && size == XBOX_FULL_DUMP_BYTES {
            XBOX_PARTITION_OFFSET
        } else {
            0
        };
        found = Some(DiscInZip {
            member: name,
            size,
            stored: member.compression() == zip::CompressionMethod::Stored,
            skip,
        });
    }
    let disc = found.ok_or_else(|| {
        let forms = disc_forms(platform_id).join(", .");
        format!("the ZIP holds no .{forms} disc image")
    })?;
    let plain = Path::new(&disc.member)
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)));
    if !plain || disc.member.contains(['\\', '\0']) || disc.file_name().starts_with('.') {
        return Err("the disc image in this ZIP has an unsafe name".into());
    }
    Ok(disc)
}

/// EmuWiz's folder in the user's cache. Only its name: nothing is made.
pub(crate) fn emuwiz_cache() -> Result<PathBuf, String> {
    let absolute = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let cache = absolute("EMUWIZ_CACHE_HOME")
        .or_else(|| absolute("XDG_CACHE_HOME"))
        .or_else(|| absolute("HOME").map(|home| home.join(".cache")))
        .ok_or("no cache folder is known")?;
    Ok(cache.join("emuwiz"))
}

/// Where unpacked copies are made: in the cache, never beside the game.
pub fn disc_play_folder() -> Result<PathBuf, String> {
    let folder = emuwiz_cache()?.join("disc-play");
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("the cache folder could not be made: {error}"))?;
    Ok(folder)
}

/// Makes the disc image in `zip` openable for one play, as `settings` say.
/// `progress` is told bytes done of bytes to do while unpacking; setting
/// `cancel` stops it and leaves nothing behind. Slow: never call it on the
/// GUI thread.
pub fn stage_disc_for_play(
    zip: &Path,
    platform_id: &str,
    folder: &Path,
    settings: &DiscPlaySettings,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<StagedCartridge, String> {
    let file = open_read_only_regular(zip, &library_link_roots(zip))?;
    let before = StableFileMetadata::from_file(&file).map_err(|error| error.to_string())?;
    let disc = disc_in(file, platform_id)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let mode = settings.mode;
    if matches!(mode, DiscPlayMode::Automatic | DiscPlayMode::Keep) {
        let source = KeptSource::read(zip, &disc.member, disc.skip)?;
        if let Some(path) = crate::disc_keep::reuse(&settings.kept_folder()?, &source) {
            return Ok(StagedCartridge::kept(path));
        }
    }
    let mount = match mode {
        DiscPlayMode::Automatic => !disc.needs_copy(),
        DiscPlayMode::Mount if disc.needs_copy() => {
            return Err(format!(
                "{} Choose Automatic or Temporary extraction for this disc.",
                disc.why_not_mounted()
            ));
        }
        DiscPlayMode::Mount => true,
        DiscPlayMode::Temporary | DiscPlayMode::Keep => false,
    };
    // A Ratarmount that can read this ZIP wrongly: unpacked instead.
    if mount && crate::archive_mount_stage::faulty_reader(zip).is_none() {
        let mount = crate::archive_mount_stage::mount_briefly(zip, &before)?;
        let path = mount.root().join(&disc.member);
        let shown = std::fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_file() && meta.len() == disc.size);
        if !shown {
            return Err("the mounted ZIP does not show the disc image it listed".into());
        }
        if is_nintendo(platform_id) {
            let mut head = Vec::new();
            File::open(&path)
                .and_then(|file| file.take(HEAD_BYTES as u64).read_to_end(&mut head))
                .map_err(|error| format!("the disc image could not be read: {error}"))?;
            nintendo_disc_head_ok(&head)?;
        }
        // Cancelled while mounting: dropping the mount takes it down.
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        return Ok(StagedCartridge::mounted(mount, path));
    }
    if mode == DiscPlayMode::Keep {
        let check = is_nintendo(platform_id).then_some(nintendo_disc_head_ok as HeadCheck);
        return keep(zip, &before, &disc, settings, check, cancel, progress);
    }
    sweep(folder, PREFIX);
    let dir = private_folder(folder, PREFIX)?;
    let path = dir.path().join(disc.file_name());
    let check = is_nintendo(platform_id).then_some(nintendo_disc_head_ok as HeadCheck);
    unpack(zip, &before, &disc, &path, check, cancel, progress)?;
    Ok(StagedCartridge::copied(dir, path))
}

/// Unpacks into a kept copy, within the player's limit.
fn keep(
    zip: &Path,
    before: &StableFileMetadata,
    disc: &DiscInZip,
    settings: &DiscPlaySettings,
    check: Option<HeadCheck>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<StagedCartridge, String> {
    let kept = settings.kept_folder()?;
    std::fs::create_dir_all(&kept)
        .map_err(|error| format!("the folder for kept copies could not be made: {error}"))?;
    sweep_unfinished(&kept);
    let used: u64 = crate::disc_keep::kept_copies(&kept)
        .iter()
        .map(|copy| copy.bytes)
        .sum();
    if used.saturating_add(disc.copy_bytes()) > settings.limit_bytes() {
        return Err(format!(
            "keeping this disc needs {} GB, and kept copies already use {} of the {} GB allowed. \
             Remove a kept copy, raise the limit, or choose Temporary extraction.",
            disc.copy_bytes().div_ceil(1_000_000_000),
            used.div_ceil(1_000_000_000),
            settings.limit_gb
        ));
    }
    // Never a self-deleting folder: whatever goes wrong, only the file named
    // in the marker is removed, and the folder only if nothing else is in it.
    let folder = private_folder(&kept, KEPT_PREFIX)?.keep();
    let path = folder.join(disc.file_name());
    let made = crate::disc_keep::begin(&path)
        .and_then(|()| unpack(zip, before, disc, &path, check, cancel, progress))
        .and_then(|()| {
            crate::disc_keep::finish(&path, KeptSource::read(zip, &disc.member, disc.skip)?)
        });
    if let Err(error) = made {
        crate::disc_keep::discard_unfinished(&folder);
        return Err(error);
    }
    // Finished: from here only the player removes it.
    Ok(StagedCartridge::kept(path))
}

/// Removes unpacked copies left by a crash (their EmuWiz is gone and no
/// process has a file inside). Never touches a copy in use.
pub(crate) fn sweep_abandoned(folder: &Path) {
    sweep(folder, PREFIX);
}

/// A private folder for one play's unpacked copy; removed when dropped.
pub(crate) fn private_play_folder(folder: &Path) -> Result<tempfile::TempDir, String> {
    private_folder(folder, PREFIX)
}

fn private_folder(folder: &Path, prefix: &str) -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix(&format!("{prefix}{}-", std::process::id()))
        .tempdir_in(folder)
        .map_err(|error| format!("no private folder could be made: {error}"))
}

fn unpack(
    zip: &Path,
    before: &StableFileMetadata,
    disc: &DiscInZip,
    path: &Path,
    mut check: Option<HeadCheck>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let folder = path.parent().ok_or("the copy has no folder")?;
    let total = disc.copy_bytes();
    let needed = total.saturating_add(RESERVE_BYTES);
    let free = crate::recovery::prepared_media::available_bytes(folder)?;
    if free < needed {
        return Err(format!(
            "not enough free space to unpack this disc: {} GB needed, {} GB free",
            needed.div_ceil(1_000_000_000),
            free / 1_000_000_000
        ));
    }
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("the copy could not be created: {error}"))?;
    let file = open_read_only_regular(zip, &library_link_roots(zip))?;
    let mut archive = crate::zip_open::open_zip_for_use(file)
        .map_err(|error| format!("the ZIP could not be read: {error}"))?;
    let mut member = archive
        .by_name(&disc.member)
        .map_err(|error| format!("the disc image could not be opened: {error}"))?;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut read_total = 0_u64;
    let mut head = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        // Reading to the end is what makes the ZIP's checksum be checked.
        let read = member
            .read(&mut buffer)
            .map_err(|error| format!("the ZIP is damaged: {error}"))?;
        // A file that is no disc of this system is refused at its first bytes.
        if let Some(head_ok) = check {
            head.extend(&buffer[..read.min(HEAD_BYTES - head.len())]);
            let whole = read_total + read as u64 >= disc.size;
            if head.len() == HEAD_BYTES || whole || read == 0 {
                head_ok(&head)?;
                check = None;
            }
        }
        if read == 0 {
            break;
        }
        let skipped = disc.skip.saturating_sub(read_total).min(read as u64) as usize;
        read_total += read as u64;
        if read_total > disc.size {
            return Err("the disc image is larger than the ZIP says".into());
        }
        out.write_all(&buffer[skipped..read])
            .map_err(|error| format!("the copy could not be written: {error}"))?;
        progress(read_total.saturating_sub(disc.skip), total);
    }
    if read_total != disc.size {
        return Err("the disc image is shorter than the ZIP says".into());
    }
    if !still_same_file(zip, &library_link_roots(zip), before) {
        return Err("the ZIP changed while it was unpacked".into());
    }
    Ok(())
}

/// Removes copies whose EmuWiz is gone (a crash or forced quit), unless an
/// emulator was started with a file inside.
fn sweep(folder: &Path, prefix: &str) {
    for (path, _) in abandoned(folder, prefix) {
        let _ = std::fs::remove_dir_all(path);
    }
}

/// The same for a kept copy that was never finished. A finished one has its
/// note and is left alone.
fn sweep_unfinished(kept: &Path) {
    for (path, finished) in abandoned(kept, KEPT_PREFIX) {
        if !finished {
            crate::disc_keep::discard_unfinished(&path);
        }
    }
}

/// Folders of `prefix` whose maker has exited and nothing names, each with
/// whether it holds a kept copy's note.
fn abandoned(folder: &Path, prefix: &str) -> Vec<(PathBuf, bool)> {
    let Ok(folder) = folder.canonicalize() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let owner = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(prefix))
                .and_then(|rest| rest.split('-').next())
                .and_then(|pid| pid.parse::<u32>().ok())?;
            let gone = entry.file_type().is_ok_and(|kind| kind.is_dir())
                && owner != std::process::id()
                && !Path::new(&format!("/proc/{owner}")).exists()
                && !crate::archive_mount_stage::named_by_a_process(&entry.path());
            let finished = entry.path().join("emuwiz-kept.json").exists();
            gone.then(|| (entry.path(), finished))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(dir: &Path, names: &[&str], body: &[u8]) -> PathBuf {
        let path = dir.join("game.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for name in names {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn a_compressed_disc_is_unpacked_whole_and_removed_when_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let body = vec![7_u8; 3 * 1024 * 1024 + 5];
        let zip = zip_with(temp.path(), &["Game.iso"], &body);
        let original = std::fs::read(&zip).unwrap();
        let mut last = (0, 0);
        let staged = stage_disc_for_play(
            &zip,
            "Xbox360",
            temp.path(),
            &settings(temp.path(), DiscPlayMode::Automatic),
            &AtomicBool::new(false),
            &mut |done, total| last = (done, total),
        )
        .unwrap();
        let copy = staged.path().to_path_buf();
        assert_eq!(std::fs::read(&copy).unwrap(), body);
        assert_eq!(last, (body.len() as u64, body.len() as u64));
        drop(staged);
        assert!(!copy.exists());
        assert_eq!(std::fs::read(&zip).unwrap(), original);
    }

    #[test]
    fn cancelling_leaves_nothing_behind_and_two_discs_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let play = temp.path().join("play");
        std::fs::create_dir(&play).unwrap();
        let zip = zip_with(temp.path(), &["Game.iso"], &[1_u8; 4096]);
        let refused = stage_disc_for_play(
            &zip,
            "Xbox360",
            &play,
            &settings(temp.path(), DiscPlayMode::Temporary),
            &AtomicBool::new(true),
            &mut |_, _| {},
        );
        assert_eq!(refused.unwrap_err(), "cancelled");
        assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        let zip = zip_with(temp.path(), &["a.iso", "b.iso"], &[1_u8; 16]);
        assert!(disc_in_zip(&zip, "Xbox360").is_err());
    }

    /// A made-up disc that starts like a GameCube one.
    fn gamecube_disc() -> Vec<u8> {
        let mut disc = vec![3_u8; 2 * 1024 * 1024 + 7];
        disc[0x1C..0x20].copy_from_slice(&[0xC2, 0x33, 0x9F, 0x3D]);
        disc
    }

    #[test]
    fn a_gamecube_or_wii_disc_is_unpacked_in_every_form_dolphin_starts() {
        let mut container = vec![9_u8; 4096];
        container[..4].copy_from_slice(b"RVZ\x01");
        for (platform, name, body) in [
            ("GameCube", "Game.iso", gamecube_disc()),
            ("GameCube", "Game.GCM", gamecube_disc()),
            ("GameCube", "folder/Game.rvz", container.clone()),
            ("Wii", "Game.rvz", container),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let zip = zip_with(temp.path(), &[name], &body);
            let original = std::fs::read(&zip).unwrap();
            let staged = stage_disc_for_play(
                &zip,
                platform,
                temp.path(),
                &settings(temp.path(), DiscPlayMode::Temporary),
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap();
            let copy = staged.path().to_path_buf();
            assert!(name.ends_with(copy.file_name().unwrap().to_str().unwrap()));
            assert_eq!(std::fs::read(&copy).unwrap(), body, "{name}");
            drop(staged);
            assert!(!copy.exists());
            assert_eq!(std::fs::read(&zip).unwrap(), original);
        }
    }

    #[test]
    fn a_file_that_is_no_gamecube_disc_is_refused_and_other_systems_take_only_iso() {
        let temp = tempfile::tempdir().unwrap();
        let play = temp.path().join("play");
        std::fs::create_dir(&play).unwrap();
        // Three megabytes, and ten bytes: shorter than what is looked at.
        for body in [vec![1_u8; 3 * 1024 * 1024], vec![1_u8; 10]] {
            let zip = zip_with(temp.path(), &["Game.iso"], &body);
            let mut done = 0;
            let refused = stage_disc_for_play(
                &zip,
                "GameCube",
                &play,
                &settings(temp.path(), DiscPlayMode::Temporary),
                &AtomicBool::new(false),
                &mut |now, _| done = now,
            );
            assert!(refused.unwrap_err().contains("GameCube or Wii disc"));
            assert_eq!(done, 0, "refused at its first bytes");
            assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        }
        let zip = zip_with(temp.path(), &["Game.rvz"], &[1_u8; 16]);
        for platform in ["PS2", "PSP", "Xbox", "Xbox360"] {
            let refused = disc_in_zip(&zip, platform).unwrap_err();
            assert_eq!(refused, "the ZIP holds no .iso disc image");
        }
        let zip = zip_with(temp.path(), &["Disc 1.iso", "Disc 2.rvz"], &[1_u8; 16]);
        assert!(disc_in_zip(&zip, "GameCube").is_err(), "never a guess");
        assert!(disc_in_zip(&zip, "PS2").is_ok());
    }

    fn settings(dir: &Path, mode: DiscPlayMode) -> DiscPlaySettings {
        DiscPlaySettings {
            mode,
            keep_folder: Some(dir.join("kept")),
            limit_gb: 1,
            ..DiscPlaySettings::default()
        }
    }

    fn stage(
        zip: &Path,
        temp: &Path,
        settings: &DiscPlaySettings,
    ) -> Result<StagedCartridge, String> {
        stage_disc_for_play(
            zip,
            "Xbox360",
            temp,
            settings,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_that_is_a_link_is_unpacked_from_its_real_file() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["store", "library", "play"] {
            std::fs::create_dir(temp.path().join(name)).unwrap();
        }
        let body = vec![5_u8; 4096];
        let real = zip_with(&temp.path().join("store"), &["Game.iso"], &body);
        let original = std::fs::read(&real).unwrap();
        let link = temp.path().join("library/Game.zip");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(disc_in_zip(&link, "Xbox360").unwrap().size, 4096);
        for mode in [DiscPlayMode::Temporary, DiscPlayMode::Keep] {
            let play = temp.path().join("play");
            let staged = stage(&link, &play, &settings(temp.path(), mode)).unwrap();
            assert_eq!(std::fs::read(staged.path()).unwrap(), body);
        }
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&real).unwrap(), original);
        std::fs::remove_file(&real).unwrap();
        assert!(disc_in_zip(&link, "Xbox360").is_err(), "its target is gone");
    }

    #[test]
    fn a_kept_copy_is_reused_listed_and_removed_without_touching_the_zip() {
        let temp = tempfile::tempdir().unwrap();
        let zip = zip_with(temp.path(), &["Game.iso"], &[5_u8; 4096]);
        let original = std::fs::read(&zip).unwrap();
        let keep = settings(temp.path(), DiscPlayMode::Keep);
        let first = stage(&zip, temp.path(), &keep).unwrap();
        let copy = first.path().to_path_buf();
        drop(first);
        assert!(copy.exists(), "a kept copy outlives the play");
        let again = stage(
            &zip,
            temp.path(),
            &settings(temp.path(), DiscPlayMode::Automatic),
        );
        assert_eq!(again.unwrap().path(), copy);

        let kept = keep.kept_folder().unwrap();
        let listed = crate::disc_keep::kept_copies(&kept);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].bytes, 4096);
        // Something of the player's own in the folder is never deleted.
        let other = listed[0].folder.join("mine.sav");
        std::fs::write(&other, b"save").unwrap();
        assert!(crate::disc_keep::remove_kept(&kept, &listed[0].folder).is_err());
        assert!(other.exists());
        assert!(crate::disc_keep::remove_kept(&kept, temp.path()).is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), original);
    }

    /// Makes a folder look as if a process that has since exited made it.
    fn orphaned(folder: &Path) -> PathBuf {
        let name = folder.file_name().unwrap().to_str().unwrap();
        let rest = name.strip_prefix(KEPT_PREFIX).unwrap();
        let tail = rest.split_once('-').unwrap().1;
        let moved = folder.with_file_name(format!("{KEPT_PREFIX}4194301-{tail}"));
        std::fs::rename(folder, &moved).unwrap();
        moved
    }

    #[test]
    fn a_players_file_survives_removal_and_the_next_sweep() {
        let temp = tempfile::tempdir().unwrap();
        let zip = zip_with(temp.path(), &["Game.iso"], &[5_u8; 4096]);
        let keep = settings(temp.path(), DiscPlayMode::Keep);
        drop(stage(&zip, temp.path(), &keep).unwrap());
        let kept = keep.kept_folder().unwrap();
        let folder = crate::disc_keep::kept_copies(&kept)[0].folder.clone();
        let mine = folder.join("mine.sav");
        std::fs::write(&mine, b"my progress").unwrap();
        // The removal stops at the folder; the player's file stays.
        assert!(crate::disc_keep::remove_kept(&kept, &folder).is_err());
        // Refused before anything was removed: still a listed kept copy.
        assert_eq!(crate::disc_keep::kept_copies(&kept).len(), 1);
        assert!(folder.join("emuwiz-kept.json").exists());
        let folder = orphaned(&folder);
        // Another Keep launch, with the first process gone, sweeps.
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let other = zip_with(&elsewhere, &["Other.iso"], &[6_u8; 4096]);
        drop(stage(&other, temp.path(), &keep).unwrap());
        assert_eq!(
            std::fs::read(folder.join("mine.sav")).unwrap(),
            b"my progress"
        );
    }

    #[test]
    fn an_interrupted_copy_is_cleared_but_a_foreign_file_beside_it_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let zip = zip_with(temp.path(), &["Game.iso"], &[5_u8; 4096]);
        let keep = settings(temp.path(), DiscPlayMode::Keep);
        let kept = keep.kept_folder().unwrap();
        std::fs::create_dir_all(&kept).unwrap();
        // A copy interrupted part-way: marker written, disc half there.
        let broken = kept.join(format!("{KEPT_PREFIX}4194301-aaaa"));
        std::fs::create_dir(&broken).unwrap();
        let half = broken.join("Game.iso");
        crate::disc_keep::begin(&half).unwrap();
        std::fs::write(&half, [1_u8; 100]).unwrap();
        std::fs::write(broken.join("mine.sav"), b"my progress").unwrap();
        // One with nothing foreign in it goes completely.
        let clean = kept.join(format!("{KEPT_PREFIX}4194301-bbbb"));
        std::fs::create_dir(&clean).unwrap();
        crate::disc_keep::begin(&clean.join("Game.iso")).unwrap();
        std::fs::write(clean.join("Game.iso"), [1_u8; 100]).unwrap();
        // One with no marker at all: nothing in it can be named, so it stays.
        let unknown = kept.join(format!("{KEPT_PREFIX}4194301-cccc"));
        std::fs::create_dir(&unknown).unwrap();
        std::fs::write(unknown.join("something"), b"x").unwrap();
        drop(stage(&zip, temp.path(), &keep).unwrap());
        assert!(!half.exists());
        assert_eq!(
            std::fs::read(broken.join("mine.sav")).unwrap(),
            b"my progress"
        );
        assert!(!clean.exists());
        assert!(unknown.join("something").exists());
    }

    #[test]
    fn a_cancelled_keep_leaves_no_folder() {
        let temp = tempfile::tempdir().unwrap();
        let zip = zip_with(temp.path(), &["Game.iso"], &[5_u8; 4096]);
        let keep = settings(temp.path(), DiscPlayMode::Keep);
        let refused = stage_disc_for_play(
            &zip,
            "Xbox360",
            temp.path(),
            &keep,
            &AtomicBool::new(true),
            &mut |_, _| {},
        );
        assert_eq!(refused.unwrap_err(), "cancelled");
        let left = std::fs::read_dir(keep.kept_folder().unwrap())
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(left, 0);
    }

    #[test]
    fn the_limit_stops_a_copy_and_a_compressed_disc_cannot_be_mounted() {
        let temp = tempfile::tempdir().unwrap();
        let zip = zip_with(temp.path(), &["Game.iso"], &[5_u8; 4096]);
        let mut small = settings(temp.path(), DiscPlayMode::Keep);
        small.limit_gb = 0;
        let refused = stage(&zip, temp.path(), &small).unwrap_err();
        assert!(refused.contains("Remove a kept copy"), "{refused}");
        let refused = stage(
            &zip,
            temp.path(),
            &settings(temp.path(), DiscPlayMode::Mount),
        );
        assert!(refused.unwrap_err().contains("compressed"));
    }
}
