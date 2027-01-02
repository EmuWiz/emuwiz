//! A disc image inside a 7z or RAR, made openable for one play.
//!
//! Neither format can be read at random: reaching a byte means decoding
//! everything before it, so mounting such an archive would stall a disc. The
//! one disc image is unpacked into a private folder in EmuWiz's cache (never
//! beside the game, never on the game drive), after the free space and the
//! size cap are checked, with progress and Cancel. The folder is removed when
//! the play ends, and a crash's leftover is swept at the next start (only
//! folders this feature made: its own prefix and a still-valid owner pid).
//! The archive is only ever read. Saves follow the game's own identity, not
//! the temporary file's path (each launcher reads it from the image).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::archive_member::{Confidence, MemberKey, ResolvedMember, list_members};
use crate::archive_member_stage::{StageError, StageRequest, stage_member};
use crate::disc_keep::{DiscPlayMode, DiscPlaySettings};
use crate::zip_cartridge_stage::StagedCartridge;

/// Prefix of the unpacked copies' folders, `<prefix><owner pid>-<random>`.
const PREFIX: &str = "emuwiz-disc-archive-";
const DISC_EXTENSIONS: [&str; 6] = ["iso", "gcm", "rvz", "wbfs", "ciso", "cso"];

/// The disc image in an archive, as its directory describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscInArchive {
    pub member: String,
    /// What it is unpacked to: shown before anything is unpacked.
    pub size: u64,
}

/// Where the unpacked copies are made: in the cache, never beside the game
/// and never on the game drive.
pub fn archive_play_folder() -> Result<PathBuf, String> {
    let folder = crate::disc_zip_stage::emuwiz_cache()?.join("disc-archive-play");
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("the cache folder could not be made: {error}"))?;
    Ok(folder)
}

/// Whether `path` is a 7z or RAR.
pub fn is_sevenz_or_rar(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("7z") || e.eq_ignore_ascii_case("rar"))
}

/// The one disc image inside `archive`. Reads only its directory.
pub fn disc_in_archive(archive: &Path) -> Result<DiscInArchive, String> {
    if !is_sevenz_or_rar(archive) {
        return Err("this is not a 7z or RAR archive".into());
    }
    let listing = list_members(archive, &AtomicBool::new(false))
        .map_err(|error| format!("the archive could not be read: {error:?}"))?;
    if listing.truncated {
        return Err("the archive holds too many files".into());
    }
    let mut discs = listing.members.iter().filter(|member| {
        !member.is_dir
            && Path::new(&member.name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| DISC_EXTENSIONS.iter().any(|d| e.eq_ignore_ascii_case(d)))
    });
    let disc = discs.next().ok_or("the archive holds no disc image")?;
    if discs.next().is_some() {
        return Err("the archive holds more than one disc image".into());
    }
    if disc.is_link || disc.encrypted {
        return Err("the disc image in this archive cannot be unpacked".into());
    }
    let size = disc
        .size
        .filter(|s| *s > 0)
        .ok_or("the disc image's size is not known")?;
    Ok(DiscInArchive {
        member: disc.name.clone(),
        size,
    })
}

/// The same, or `None` when the archive is a link that cannot be followed
/// without reading remote storage (or at all): nothing is opened then, because
/// looking inside would download it.
pub fn local_disc_in_archive(archive: &Path) -> Option<DiscInArchive> {
    let is_link = std::fs::symlink_metadata(archive).is_ok_and(|m| m.file_type().is_symlink());
    if is_link {
        let trusted = crate::scan_links::library_link_roots(archive);
        if crate::safe_read::library_link_cause(archive, &trusted).is_some() {
            return None;
        }
    }
    disc_in_archive(archive).ok()
}

/// How the disc of an archive is made openable for one play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveAccess {
    /// Ratarmount, read-only, in place.
    Mount,
    /// The one image unpacked to a temporary file.
    Extract,
}

/// The method chosen, and the specific reason when it is not the one asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessPlan {
    pub method: ArchiveAccess,
    pub note: Option<String>,
}

/// The one choice point. Automatic unpacks: a 7z or RAR cannot be read at
/// random (reaching a byte decodes everything before it), so a mounted disc
/// would stall on seeks; this stays until measurements on real discs say
/// otherwise. Asking for Mount uses it when Ratarmount is installed and says
/// why when it falls back. Keep is a ZIP setting; here it unpacks.
pub fn plan_access(mode: DiscPlayMode, ratarmount_installed: bool) -> AccessPlan {
    match mode {
        DiscPlayMode::Mount if ratarmount_installed => {
            AccessPlan { method: ArchiveAccess::Mount, note: None }
        }
        DiscPlayMode::Mount => AccessPlan {
            method: ArchiveAccess::Extract,
            note: Some(
                "Ratarmount is not installed, so this disc is unpacked to a temporary copy instead."
                    .into(),
            ),
        },
        DiscPlayMode::Keep => AccessPlan {
            method: ArchiveAccess::Extract,
            note: Some(
                "Keeping an unpacked copy is only offered for ZIP discs, so this disc is unpacked for this play only."
                    .into(),
            ),
        },
        DiscPlayMode::Automatic | DiscPlayMode::Temporary => {
            AccessPlan { method: ArchiveAccess::Extract, note: None }
        }
    }
}

/// Makes the disc openable by the chosen method, falling back from Mount to
/// unpacking (with the reason) when the mount cannot be made. `note` is told
/// any reason a method other than the chosen one was used.
#[allow(
    clippy::too_many_arguments,
    reason = "one call per play, each argument a distinct callback or setting"
)]
pub fn stage_disc_archive_with(
    archive: &Path,
    folder: &Path,
    settings: &DiscPlaySettings,
    mode: DiscPlayMode,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
    note: &mut dyn FnMut(&str),
    head_check: Option<HeadCheck>,
) -> Result<StagedCartridge, String> {
    let plan = plan_access(mode, crate::archive_mount_stage::ratarmount_installed());
    if let Some(reason) = &plan.note {
        note(reason);
    }
    if plan.method == ArchiveAccess::Mount {
        match stage_disc_archive_mounted(archive, cancel) {
            Ok(staged) => return Ok(staged),
            Err(error) if error == "cancelled" => return Err(error),
            Err(error) => note(&format!(
                "{error} The disc is unpacked to a temporary copy instead."
            )),
        }
    }
    stage_disc_archive_checked(archive, folder, settings, cancel, progress, head_check)
}

/// The disc image served in place by Ratarmount, read-only. The archive is
/// only read; the mount is taken down when the play ends.
fn stage_disc_archive_mounted(
    archive: &Path,
    cancel: &AtomicBool,
) -> Result<StagedCartridge, String> {
    use crate::game_identity::{StableFileMetadata, open_read_only_regular};
    let disc = disc_in_archive(archive)?;
    let file = open_read_only_regular(archive, &crate::scan_links::library_link_roots(archive))?;
    let before = StableFileMetadata::from_file(&file).map_err(|error| error.to_string())?;
    drop(file);
    let mount = crate::archive_mount_stage::mount_briefly(archive, &before)?;
    let path = mount.root().join(&disc.member);
    let shown = std::fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.is_file() && meta.len() == disc.size);
    if !shown {
        return Err("the mounted archive does not show the disc image it listed.".into());
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    Ok(StagedCartridge::mounted(mount, path))
}

/// Said before anything is written when the cache drive is too full.
fn enough_room(needed: u64, free: u64) -> Result<(), String> {
    if free < needed {
        return Err(format!(
            "There is not enough free space to unpack this disc: {:.1} GB are needed (the disc and a safety margin) and {:.1} GB are free. Free some space, or choose another folder for the cache. Nothing was unpacked and your archive was not changed.",
            needed as f64 / 1e9,
            free as f64 / 1e9
        ));
    }
    Ok(())
}

/// What the unpacking would need on disk: the image and a margin.
pub fn bytes_needed(disc: &DiscInArchive) -> u64 {
    disc.size
        .saturating_add(crate::disc_zip_stage::RESERVE_BYTES)
}

/// Unpacks the disc image of `archive` for one play. `progress` gets bytes
/// done and bytes to do; setting `cancel` stops it and leaves nothing behind.
/// Slow: never call it on the GUI thread.
pub fn stage_disc_archive_for_play(
    archive: &Path,
    folder: &Path,
    settings: &DiscPlaySettings,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<StagedCartridge, String> {
    stage_disc_archive_checked(archive, folder, settings, cancel, progress, None)
}

/// A look at the first bytes of the disc image while it unpacks: `Err` is the
/// plain reason the image is not the kind of disc the emulator plays.
pub type HeadCheck = fn(&[u8]) -> Result<(), String>;

/// How many bytes at the start of the image the check is given.
pub const HEAD_BYTES: usize = 0x40;

/// The first bytes of a GameCube or Wii disc image: a raw disc (its magic
/// words at 0x18 and 0x1C) or one of the container formats Dolphin reads.
/// Judged on the head alone, so a file that is not a disc is refused after
/// the first chunk and not after unpacking all of it.
pub fn nintendo_disc_head_ok(head: &[u8]) -> Result<(), String> {
    const WII: [u8; 4] = [0x5D, 0x1C, 0x9E, 0xA3];
    const GAMECUBE: [u8; 4] = [0xC2, 0x33, 0x9F, 0x3D];
    const CONTAINERS: [&[u8; 4]; 7] = [
        b"RVZ\x01",
        b"WIA\x01",
        b"WBFS",
        b"CISO",
        &[0x01, 0xC0, 0x0B, 0xB1],
        &[0xB1, 0x0B, 0xC0, 0x01],
        &[0xA2, 0x37, 0x05, 0xFE],
    ];
    if head.len() < 0x20 {
        return Err(NOT_A_NINTENDO_DISC.into());
    }
    let magic = &head[..4];
    let raw = head[0x18..0x1C] == WII || head[0x1C..0x20] == GAMECUBE;
    let container = CONTAINERS.iter().any(|known| magic == known.as_slice())
        || magic == [0xFE, 0x05, 0x37, 0xA2];
    if raw || container {
        Ok(())
    } else {
        Err(NOT_A_NINTENDO_DISC.into())
    }
}

const NOT_A_NINTENDO_DISC: &str = "the disc image in this archive does not start like a GameCube or Wii disc, so it was not unpacked any further. Nothing was started and your archive was not changed.";

fn stage_disc_archive_checked(
    archive: &Path,
    folder: &Path,
    settings: &DiscPlaySettings,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
    head_check: Option<HeadCheck>,
) -> Result<StagedCartridge, String> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let disc = disc_in_archive(archive)?;
    let limit = settings.temporary_limit_bytes();
    if disc.size > limit {
        return Err(format!(
            "this disc unpacks to {} GB, more than the {} GB limit for temporary copies. Raise the limit in the disc settings, or unpack the game yourself.",
            disc.size.div_ceil(1_000_000_000),
            settings.temporary_limit_gb
        ));
    }
    enough_room(
        bytes_needed(&disc),
        crate::recovery::prepared_media::available_bytes(folder)?,
    )?;
    sweep_abandoned(folder);
    let dir = tempfile::Builder::new()
        .prefix(&format!("{PREFIX}{}-", std::process::id()))
        .tempdir_in(folder)
        .map_err(|error| format!("no private folder could be made: {error}"))?;
    let listing = list_members(archive, cancel)
        .map_err(|error| format!("the archive could not be read: {error:?}"))?;
    // The one disc image was chosen above from this same listing.
    let member = listing
        .members
        .iter()
        .find(|member| member.name == disc.member)
        .ok_or("the disc image in the archive could not be found")?
        .clone();
    let chosen = ResolvedMember {
        key: MemberKey {
            archive_id: None,
            member_name: member.name.clone(),
            sha1: None,
        },
        member,
        confidence: Confidence::OnlyCandidate,
        companions: Vec::new(),
        disagrees_with_catalogue: false,
    };
    let cache = dir.path().join("unpacking");
    let refused: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
    let checked = std::cell::Cell::new(head_check.is_none());
    let staged = stage_member(
        &StageRequest {
            archive,
            format: listing.format,
            member: &chosen,
            expected_sha1: None,
            cache_dir: &cache,
            max_member_bytes: limit,
            max_cache_bytes: limit,
        },
        cancel,
        &mut |done, total| {
            // The first chunk is in the private file: look at its head once,
            // and stop at once when it is not a disc.
            if !checked.get()
                && done >= HEAD_BYTES as u64
                && let Some(check) = head_check
            {
                checked.set(true);
                if let Some(head) = read_unpacking_head(&cache)
                    && let Err(why) = check(&head)
                {
                    *refused.borrow_mut() = Some(why);
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            progress(done, total.unwrap_or(disc.size));
        },
    )
    .map_err(|error| match error {
        StageError::Cancelled => refused
            .borrow_mut()
            .take()
            .unwrap_or_else(|| "cancelled".to_string()),
        other => other.explain(),
    })?;
    let target = dir.path().join(
        staged
            .path
            .file_name()
            .ok_or("the disc image has an unsafe name")?,
    );
    std::fs::rename(&staged.path, &target)
        .and_then(|()| std::fs::remove_dir_all(&cache))
        .map_err(|error| error.to_string())?;
    Ok(StagedCartridge::copied(dir, target))
}

/// The first bytes of the file being unpacked into `cache`.
fn read_unpacking_head(cache: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let entry = std::fs::read_dir(cache.join("tmp"))
        .ok()?
        .filter_map(Result::ok)
        .find(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))?;
    let mut head = vec![0_u8; HEAD_BYTES];
    let mut file = std::fs::File::open(entry.path()).ok()?;
    let mut filled = 0;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(count) => filled += count,
        }
    }
    head.truncate(filled);
    Some(head)
}

/// Removes copies a crash left: their EmuWiz is gone and no process has a
/// file inside. Only folders of this feature's prefix; never one in use.
pub fn sweep_abandoned(folder: &Path) {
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
        let gone = entry.file_type().is_ok_and(|kind| kind.is_dir())
            && owner != std::process::id()
            && !PathBuf::from(format!("/proc/{owner}")).exists()
            && !crate::archive_mount_stage::named_by_a_process(&entry.path());
        if gone {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(dir: &Path, names: &[(&str, usize)]) -> PathBuf {
        let path = dir.join("game.7z");
        // Not repetitive: the reader refuses a suspiciously small file list.
        let bodies: Vec<Vec<u8>> = names
            .iter()
            .map(|(_, size)| {
                let mut state = 0x9E37_79B9_u32;
                (0..*size)
                    .map(|_| {
                        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (state >> 24) as u8
                    })
                    .collect()
            })
            .collect();
        let files: Vec<(&str, &[u8])> = names
            .iter()
            .zip(&bodies)
            .map(|((name, _), body)| (*name, body.as_slice()))
            .collect();
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let mut writer = ArchiveWriter::new(std::fs::File::create(&path).unwrap()).unwrap();
        for (name, bytes) in &files {
            let mut entry = ArchiveEntry::new_file(name);
            entry.size = bytes.len() as u64;
            writer
                .push_archive_entry(entry, Some(std::io::Cursor::new(*bytes)))
                .unwrap();
        }
        writer.finish().unwrap();
        path
    }

    fn settings(limit_gb: u64) -> DiscPlaySettings {
        DiscPlaySettings {
            temporary_limit_gb: limit_gb,
            ..DiscPlaySettings::default()
        }
    }

    #[test]
    fn one_disc_is_unpacked_to_the_cache_and_removed_when_the_play_ends() {
        let temp = tempfile::tempdir().unwrap();
        let play = temp.path().join("play");
        std::fs::create_dir(&play).unwrap();
        let archive = archive(
            temp.path(),
            &[("Game.iso", 3 * 1024 * 1024 + 5), ("readme.txt", 10)],
        );
        let before = std::fs::read(&archive).unwrap();
        let disc = disc_in_archive(&archive).unwrap();
        assert_eq!(disc.size, 3 * 1024 * 1024 + 5);
        let mut last = (0, 0);
        let staged = stage_disc_archive_for_play(
            &archive,
            &play,
            &settings(1),
            &AtomicBool::new(false),
            &mut |done, total| last = (done, total),
        )
        .unwrap();
        let copy = staged.path().to_path_buf();
        assert!(
            copy.starts_with(&play),
            "the copy is in the cache folder, not beside the game"
        );
        assert_eq!(std::fs::metadata(&copy).unwrap().len(), disc.size);
        assert_eq!(last.0, disc.size);
        drop(staged);
        assert!(!copy.exists());
        assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        assert_eq!(
            std::fs::read(&archive).unwrap(),
            before,
            "the archive is never written"
        );
    }

    #[test]
    fn a_disc_over_the_cap_or_the_free_space_is_refused_before_anything_is_written() {
        let temp = tempfile::tempdir().unwrap();
        let play = temp.path().join("play");
        std::fs::create_dir(&play).unwrap();
        let archive = archive(temp.path(), &[("Game.iso", 4096)]);
        let over = DiscPlaySettings {
            temporary_limit_gb: 0,
            ..DiscPlaySettings::default()
        };
        let error = stage_disc_archive_for_play(
            &archive,
            &play,
            &over,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(error.contains("limit"), "{error}");
        assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        let huge = DiscInArchive {
            member: "x.iso".into(),
            size: u64::MAX / 2,
        };
        assert!(
            bytes_needed(&huge) > crate::recovery::prepared_media::available_bytes(&play).unwrap()
        );
    }

    #[test]
    fn cancelling_leaves_nothing_and_two_discs_or_none_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let play = temp.path().join("play");
        std::fs::create_dir(&play).unwrap();
        let one = archive(temp.path(), &[("Game.iso", 8 * 1024 * 1024)]);
        let error = stage_disc_archive_for_play(
            &one,
            &play,
            &settings(1),
            &AtomicBool::new(true),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert_eq!(error, "cancelled");
        assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        let two = archive(temp.path(), &[("a.iso", 16), ("b.iso", 16)]);
        assert!(disc_in_archive(&two).unwrap_err().contains("more than one"));
        let none = archive(temp.path(), &[("readme.txt", 16)]);
        assert!(
            disc_in_archive(&none)
                .unwrap_err()
                .contains("no disc image")
        );
    }

    #[test]
    fn a_file_that_is_not_a_disc_is_refused_after_its_first_chunk() {
        let temp = tempfile::tempdir().unwrap();
        let play = temp.path().join("play");
        std::fs::create_dir(&play).unwrap();
        let total = 24 * 1024 * 1024;
        let one = archive(temp.path(), &[("Game.iso", total)]);
        let mut last_done = 0_u64;
        let error = stage_disc_archive_checked(
            &one,
            &play,
            &settings(1),
            &AtomicBool::new(false),
            &mut |done, _| last_done = done,
            Some(nintendo_disc_head_ok),
        )
        .unwrap_err();
        assert!(
            error.contains("does not start like a GameCube or Wii disc"),
            "{error}"
        );
        assert!(last_done < total as u64, "unpacked {last_done} of {total}");
        assert_eq!(std::fs::read_dir(&play).unwrap().count(), 0);
        // Without the check the same file is unpacked in full.
        let staged = stage_disc_archive_checked(
            &one,
            &play,
            &settings(1),
            &AtomicBool::new(false),
            &mut |_, _| {},
            None,
        )
        .unwrap();
        assert!(staged.path().is_file());
    }

    #[test]
    fn the_head_of_a_gamecube_or_wii_disc_or_container_passes() {
        let mut gamecube = vec![0_u8; 0x40];
        gamecube[0x1C..0x20].copy_from_slice(&[0xC2, 0x33, 0x9F, 0x3D]);
        let mut wii = vec![0_u8; 0x40];
        wii[0x18..0x1C].copy_from_slice(&[0x5D, 0x1C, 0x9E, 0xA3]);
        let mut rvz = vec![0_u8; 0x40];
        rvz[..4].copy_from_slice(b"RVZ\x01");
        let mut wbfs = vec![0_u8; 0x40];
        wbfs[..4].copy_from_slice(b"WBFS");
        for head in [&gamecube, &wii, &rvz, &wbfs] {
            assert!(nintendo_disc_head_ok(head).is_ok());
        }
        assert!(nintendo_disc_head_ok(&[0_u8; 0x40]).is_err());
        assert!(nintendo_disc_head_ok(b"short").is_err());
    }

    #[test]
    fn a_crashed_runs_folder_is_swept_but_other_folders_are_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let stale = temp.path().join(format!("{PREFIX}4294967295-abc"));
        let other = temp.path().join("someone-elses");
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join("Game.iso"), b"x").unwrap();
        std::fs::create_dir(&other).unwrap();
        let mine = temp
            .path()
            .join(format!("{PREFIX}{}-live", std::process::id()));
        std::fs::create_dir(&mine).unwrap();
        sweep_abandoned(temp.path());
        assert!(!stale.exists());
        assert!(other.exists());
        assert!(mine.exists());
    }

    #[test]
    fn a_member_before_the_end_of_a_solid_block_is_delivered_alone() {
        let temp = tempfile::tempdir().unwrap();
        let archive = archive(temp.path(), &[("a.iso", 700_001), ("readme.txt", 10)]);
        let trusted =
            crate::safe_read::TrustedRoots::from_paths([temp.path().canonicalize().unwrap()]);
        let mut source = crate::dat::archive::sevenz::SevenZArchiveSource::open(
            &archive,
            &trusted,
            crate::dat::archive::limits::ArchiveLimits::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut total = 0_u64;
        let streamed = source
            .stream_member(0, 1 << 30, &AtomicBool::new(false), &mut |chunk| {
                total += chunk.len() as u64;
                Ok(())
            })
            .unwrap();
        assert_eq!((streamed, total), (700_001, 700_001));
    }

    #[test]
    fn a_link_that_cannot_be_followed_is_never_opened_to_look_inside() {
        let temp = tempfile::tempdir().unwrap();
        let real = archive(temp.path(), &[("Game.iso", 4096)]);
        let good = temp.path().join("good.7z");
        let broken = temp.path().join("broken.7z");
        std::os::unix::fs::symlink(&real, &good).unwrap();
        std::os::unix::fs::symlink(temp.path().join("nowhere.7z"), &broken).unwrap();
        assert!(local_disc_in_archive(&real).is_some());
        assert!(local_disc_in_archive(&good).is_some());
        assert!(local_disc_in_archive(&broken).is_none());
    }

    #[test]
    fn a_copy_an_emulator_was_started_with_is_kept_until_that_process_ends() {
        let temp = tempfile::tempdir().unwrap();
        let stale = temp.path().join(format!("{PREFIX}4294967295-held"));
        std::fs::create_dir(&stale).unwrap();
        let image = stale.join("Game.iso");
        std::fs::write(&image, b"x").unwrap();
        // Stands in for the emulator: started with a file inside the folder.
        let mut emulator = std::process::Command::new("sh")
            .args(["-c", "sleep 30", "emulator"])
            .arg(&image)
            .spawn()
            .unwrap();
        sweep_abandoned(temp.path());
        assert!(stale.exists(), "a copy in use must survive the sweep");
        emulator.kill().unwrap();
        emulator.wait().unwrap();
        sweep_abandoned(temp.path());
        assert!(!stale.exists());
    }

    #[test]
    fn automatic_unpacks_and_a_mount_that_cannot_be_made_says_why() {
        let auto = plan_access(DiscPlayMode::Automatic, true);
        assert_eq!((auto.method, auto.note), (ArchiveAccess::Extract, None));
        let mount = plan_access(DiscPlayMode::Mount, true);
        assert_eq!((mount.method, mount.note), (ArchiveAccess::Mount, None));
        let missing = plan_access(DiscPlayMode::Mount, false);
        assert_eq!(missing.method, ArchiveAccess::Extract);
        assert!(
            missing
                .note
                .unwrap()
                .contains("Ratarmount is not installed")
        );
        let keep = plan_access(DiscPlayMode::Keep, true);
        assert_eq!(keep.method, ArchiveAccess::Extract);
        assert!(keep.note.unwrap().contains("ZIP"));
        assert_eq!(plan_access(DiscPlayMode::Temporary, true).note, None);
    }

    #[test]
    fn too_little_room_is_said_plainly_before_anything_is_unpacked() {
        let message = enough_room(2_500_000_000, 1_000_000_000).unwrap_err();
        assert!(message.contains("not enough free space"), "{message}");
        assert!(
            message.contains("2.5 GB") && message.contains("1.0 GB"),
            "{message}"
        );
        assert!(message.contains("Nothing was unpacked"), "{message}");
        assert!(enough_room(1, 1).is_ok());
    }
}
