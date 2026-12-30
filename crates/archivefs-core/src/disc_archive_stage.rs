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
use crate::disc_keep::DiscPlaySettings;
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
    let needed = bytes_needed(&disc);
    let free = crate::recovery::prepared_media::available_bytes(folder)?;
    if free < needed {
        return Err(format!(
            "not enough free space to unpack this disc: {} GB needed, {} GB free",
            needed.div_ceil(1_000_000_000),
            free / 1_000_000_000
        ));
    }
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
        &mut |done, total| progress(done, total.unwrap_or(disc.size)),
    )
    .map_err(|error| match error {
        StageError::Cancelled => "cancelled".to_string(),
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
    fn diagnose_stream() {
        use crate::dat::archive::limits::ArchiveLimits;
        use crate::dat::archive::sevenz::SevenZArchiveSource;
        let temp = tempfile::tempdir().unwrap();
        let archive = archive(
            temp.path(),
            &[("Game.iso", 3 * 1024 * 1024 + 5), ("readme.txt", 10)],
        );
        let trusted =
            crate::safe_read::TrustedRoots::from_paths([temp.path().canonicalize().unwrap()]);
        let mut source = SevenZArchiveSource::open(
            &archive,
            &trusted,
            ArchiveLimits::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let names: Vec<_> = source
            .member_metadata()
            .map(|(n, s)| (n.to_string(), s))
            .collect();
        let mut chunks: Vec<usize> = Vec::new();
        let result = source.stream_member(0, 1 << 30, &AtomicBool::new(false), &mut |c| {
            chunks.push(c.len());
            Ok(())
        });
        let got = (
            chunks.len(),
            chunks.iter().sum::<usize>(),
            chunks.iter().rev().take(3).copied().collect::<Vec<_>>(),
        );
        let mut source2 = SevenZArchiveSource::open(
            &archive,
            &trusted,
            ArchiveLimits::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut c2 = 0usize;
        let r2 = source2.stream_member(1, 1 << 30, &AtomicBool::new(false), &mut |c| {
            c2 += c.len();
            Ok(())
        });
        let one = self::tests::archive(temp.path(), &[("Only.iso", 1_000_003)]);
        let mut source3 = SevenZArchiveSource::open(
            &one,
            &trusted,
            ArchiveLimits::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut c3 = 0usize;
        let r3 = source3.stream_member(0, 1 << 30, &AtomicBool::new(false), &mut |c| {
            c3 += c.len();
            Ok(())
        });
        let got = format!("{got:?} idx1={c2}:{r2:?} single={c3}:{r3:?}");
        panic!("DIAG names={names:?} got={got} result={result:?}");
    }
}
