//! An Xbox or Xbox 360 disc image kept in a ZIP, made openable for one play.
//!
//! An uncompressed member is mounted read-only with the existing Ratarmount
//! route. A compressed one cannot be: Ratarmount reads ZIP members through
//! Python's `zipfile`, so every backward seek decompresses from the start
//! again, and a disc never finishes loading. Those are unpacked into a
//! private folder that is removed when the emulator exits. The ZIP is only
//! ever read.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::game_identity::{StableFileMetadata, open_read_only_regular, still_same_file};
use crate::safe_read::TrustedRoots;
use crate::zip_cartridge_stage::StagedCartridge;

/// Prefix of the unpacked copies' folders, `<prefix><owner pid>-<random>`.
const PREFIX: &str = "emuwiz-disc-play-";
/// Space left free after unpacking.
const RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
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

    fn file_name(&self) -> &str {
        self.member.rsplit('/').next().unwrap_or(&self.member)
    }
}

/// The one `.iso` inside `zip`. Reads only the ZIP's directory.
pub fn disc_in_zip(zip: &Path, platform_id: &str) -> Result<DiscInZip, String> {
    let file = open_read_only_regular(zip, &TrustedRoots::none())?;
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
        if !name.to_ascii_lowercase().ends_with(".iso") {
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
    let disc = found.ok_or("the ZIP holds no .iso disc image")?;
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

/// Mounts or unpacks the disc image in `zip` for one play. `progress` is told
/// bytes done of bytes to do while unpacking; setting `cancel` stops it and
/// leaves nothing behind. Slow: never call it on the GUI thread.
pub fn stage_disc_for_play(
    zip: &Path,
    platform_id: &str,
    folder: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<StagedCartridge, String> {
    let file = open_read_only_regular(zip, &TrustedRoots::none())?;
    let before = StableFileMetadata::from_file(&file).map_err(|error| error.to_string())?;
    let disc = disc_in(file, platform_id)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    if !disc.needs_copy() {
        let mount = crate::archive_mount_stage::mount_briefly(zip, &before)?;
        let path = mount.root().join(&disc.member);
        let shown = std::fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_file() && meta.len() == disc.size);
        if !shown {
            return Err("the mounted ZIP does not show the disc image it listed".into());
        }
        // Cancelled while mounting: dropping the mount takes it down.
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        return Ok(StagedCartridge::mounted(mount, path));
    }
    unpack(zip, &before, &disc, folder, cancel, progress)
}

fn unpack(
    zip: &Path,
    before: &StableFileMetadata,
    disc: &DiscInZip,
    folder: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<StagedCartridge, String> {
    sweep(folder);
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
    let dir = tempfile::Builder::new()
        .prefix(&format!("{PREFIX}{}-", std::process::id()))
        .tempdir_in(folder)
        .map_err(|error| format!("no private folder could be made: {error}"))?;
    let path = dir.path().join(disc.file_name());
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| format!("the copy could not be created: {error}"))?;
    let file = open_read_only_regular(zip, &TrustedRoots::none())?;
    let mut archive = crate::zip_open::open_zip_for_use(file)
        .map_err(|error| format!("the ZIP could not be read: {error}"))?;
    let mut member = archive
        .by_name(&disc.member)
        .map_err(|error| format!("the disc image could not be opened: {error}"))?;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut read_total = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        // Reading to the end is what makes the ZIP's checksum be checked.
        let read = member
            .read(&mut buffer)
            .map_err(|error| format!("the ZIP is damaged: {error}"))?;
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
    if !still_same_file(zip, &TrustedRoots::none(), before) {
        return Err("the ZIP changed while it was unpacked".into());
    }
    Ok(StagedCartridge::copied(dir, path))
}

/// Removes copies whose EmuWiz is gone (a crash or forced quit), unless an
/// emulator was started with a file inside.
fn sweep(folder: &Path) {
    let Ok(folder) = folder.canonicalize() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let owner = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(PREFIX))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        let Some(owner) = owner else { continue };
        let real_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if real_folder
            && owner != std::process::id()
            && !Path::new(&format!("/proc/{owner}")).exists()
            && !crate::archive_mount_stage::named_by_a_process(&entry.path())
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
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
            &AtomicBool::new(true),
            &mut |_, _| {},
        );
        assert_eq!(refused.unwrap_err(), "cancelled");
        assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        let zip = zip_with(temp.path(), &["a.iso", "b.iso"], &[1_u8; 16]);
        assert!(disc_in_zip(&zip, "Xbox360").is_err());
    }
}
