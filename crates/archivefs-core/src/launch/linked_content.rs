//! The one seam between the standalone launchers and the shared link engine
//! ([`crate::scan_links`]). It holds no link logic of its own: every
//! decision (what may be read, broken and looping links, unchecked remote
//! mounts, what a game is bound to) is made by `scan_links`.
//!
//! Two shapes of launcher use it:
//!
//! - Launchers whose emulator names saves after the content path it is given
//!   keep handing over the row (link) path and bind the opened target's
//!   identity: [`linked_file_identity`].
//! - Launchers whose emulator keys saves by a title ID inside its own profile
//!   and loads the game's other files relative to the path it is given
//!   (RPCS3, shadPS4, Xenia) resolve the row first and run every existing
//!   check on the real path: [`resolve_launch_content`].

use crate::launch::process_spawn::CapturedFileIdentity;
use crate::scan_links;
use std::path::{Path, PathBuf};

/// A library row resolved for an emulator that is handed the real path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchContent {
    /// The library row path, exactly as requested.
    pub row: PathBuf,
    /// Where the game really is: `row` itself when no link is involved.
    pub real: PathBuf,
    /// What the shared gate bound the real file or folder to (`None` when
    /// no link is involved). Resolving the row again just before the start
    /// and comparing the whole value catches a link that now leads
    /// elsewhere, even to a game that looks the same.
    pub bound: Option<CapturedFileIdentity>,
}

impl LaunchContent {
    /// Whether the row is a link or sits below a linked folder.
    pub fn linked(&self) -> bool {
        self.bound.is_some()
    }
}

/// Resolves a row to the real file or folder to check and hand over. A row
/// that involves no link is returned as it is, untouched and unchecked (the
/// launcher's own checks follow). `Err` is a plain reason for the player.
pub fn resolve_launch_content(row: &Path) -> Result<LaunchContent, String> {
    if !scan_links::runs_through_link(row) {
        return Ok(LaunchContent {
            row: row.to_path_buf(),
            real: row.to_path_buf(),
            bound: None,
        });
    }
    let (real, binding) = match scan_links::linked_game_folder(row) {
        Ok(folder) => (folder.real, folder.binding),
        // Not a folder (or not there at all): the file gate gives the real
        // file, or the reason nothing can be used.
        Err(folder_refusal) => match scan_links::linked_game_binding(row) {
            Ok(binding) => (binding.target.clone(), binding),
            Err(file_refusal) => {
                return Err(if std::fs::metadata(row).is_ok_and(|m| m.is_dir()) {
                    folder_refusal
                } else {
                    file_refusal
                });
            }
        },
    };
    Ok(LaunchContent {
        row: row.to_path_buf(),
        real,
        bound: Some(binding.captured_identity()),
    })
}

/// For launchers that hand the emulator the row (link) path: the identity of
/// the game file as opened through the link. `None` when the row involves no
/// link (the launcher's own capture applies). Capture it at the offer and
/// compare again just before start.
pub fn linked_file_identity(row: &Path) -> Option<Result<CapturedFileIdentity, String>> {
    scan_links::runs_through_link(row)
        .then(|| scan_links::linked_game_binding(row).map(|binding| binding.captured_identity()))
}

/// The identity re-inspection a launcher runs before a start, for a library
/// row that may be reached through a link. Local use only (Play offer and
/// launch re-check): nothing it reads is sent anywhere.
pub fn inspect_row_identity(
    row: &Path,
    platform_hint: Option<&str>,
) -> crate::game_identity::GameIdentityReport {
    crate::game_identity::inspect_library_game_identity(row, platform_hint)
}

/// For sandbox grants: the real file a linked row leads to (`None` when the
/// row involves no link). Grant exactly this file, read-only.
pub fn linked_real_file(row: &Path) -> Option<Result<PathBuf, String>> {
    scan_links::runs_through_link(row)
        .then(|| scan_links::linked_game_binding(row).map(|binding| binding.target))
}

/// For launchers whose own checks read and bind a canonical, link-free path
/// (Amiberry floppies, Atari800, Caprice32): for a game file below a followed
/// folder link, the real file the shared gate resolves it to. Any other row
/// is returned as it is, so those checks still refuse a row that is itself a
/// symbolic link (or was swapped for one). The row stays what the launch, the
/// kept disk and the library go by; the launch sandbox resolves it again
/// through the same gate and copies from the real file.
pub fn file_to_check(row: &Path) -> Result<PathBuf, String> {
    let row_is_a_link = std::fs::symlink_metadata(row).is_ok_and(|m| m.file_type().is_symlink());
    if row_is_a_link || !scan_links::parent_runs_through_link(row) {
        return Ok(row.to_path_buf());
    }
    scan_links::linked_game_binding(row).map(|binding| binding.target)
}

/// A linked multi-file game (a CUE or GDI sheet with its tracks, an M3U list)
/// staged for one launch by the shared engine
/// ([`crate::launch::linked_media`]). Keep it for as long as the emulator
/// runs; [`StagedForLaunch::retire`] after it exits.
#[derive(Debug, Default)]
pub struct StagedForLaunch(Option<crate::launch::linked_media::StagedLinkedMedia>);

impl StagedForLaunch {
    /// The file the emulator was given instead of the row, when staged.
    pub fn launch_path(&self) -> Option<&Path> {
        self.0.as_ref().map(|staged| staged.launch_path.as_path())
    }

    /// After the emulator has exited: removes what the layout made (never a
    /// save or anything else an emulator wrote there). Safe to call twice.
    pub fn retire(&mut self) {
        if let Some(staged) = self.0.take() {
            let _ = crate::launch::linked_media::retire_linked_media(staged);
        }
    }

    /// [`Self::retire`] on its own thread, for a window that polls every
    /// frame: looking at the running programs never waits on its thread.
    pub fn retire_in_background(&mut self) {
        if let Some(staged) = self.0.take() {
            crate::launch::linked_media::retire_linked_media_in_background(staged);
        }
    }
}

/// Immediately before a spawn: when `row` is a linked multi-file game, stages
/// its complete layout, puts the layout's launch file in place of `row` in
/// `arguments`, and re-checks every file. A Flatpak launch (`flatpak run …`)
/// also gets read-only grants for exactly the layout folder and the real
/// files. Anything else is left untouched. `Err` is a plain reason; nothing
/// is then left staged.
pub fn stage_linked_media_for_spawn(
    arguments: &mut Vec<std::ffi::OsString>,
    row: &Path,
) -> Result<StagedForLaunch, String> {
    stage_linked_media_in(
        &crate::launch::linked_media::linked_media_root(),
        arguments,
        row,
    )
}

/// [`stage_linked_media_for_spawn`] with the managed layout root given.
pub fn stage_linked_media_in(
    root: &Path,
    arguments: &mut Vec<std::ffi::OsString>,
    row: &Path,
) -> Result<StagedForLaunch, String> {
    use crate::launch::linked_media;
    let Some(media) = linked_media::resolve_linked_media(row)? else {
        return Ok(StagedForLaunch(None));
    };
    // Layouts a crashed earlier launch left behind (never one in use).
    let tidy = linked_media::retire_idle_linked_layouts(root);
    if !tidy.busy.is_empty() {
        log::info!(
            "linked-game clean-up left {} layout(s) that another launch or a running game still uses",
            tidy.busy.len()
        );
    }
    let staged = linked_media::stage_linked_media(root, &media)?;
    let handed_over = match arguments
        .iter_mut()
        .find(|argument| argument.as_os_str() == row.as_os_str())
    {
        Some(slot) => {
            *slot = staged.launch_path.clone().into_os_string();
            linked_media::recheck_linked_media(&staged)
        }
        None => Err(format!(
            "{} is not what this launch would start",
            row.display()
        )),
    };
    if let Err(reason) = handed_over {
        let _ = linked_media::retire_linked_media(staged);
        return Err(reason);
    }
    grant_staged_layout(arguments, &staged);
    Ok(StagedForLaunch(Some(staged)))
}

/// For a sandboxed (Flatpak) launch of a staged linked game: adds read-only
/// grants for exactly the layout folder and the real files it leads to, in
/// front of the application id of a `flatpak run …` argument list. Any other
/// argument list (native, AppImage) is left untouched.
pub fn grant_staged_layout(
    arguments: &mut Vec<std::ffi::OsString>,
    staged: &crate::launch::linked_media::StagedLinkedMedia,
) {
    if !(arguments.first().is_some_and(|first| first == "run")
        && arguments
            .iter()
            .any(|argument| argument.to_string_lossy().starts_with("--filesystem=")))
    {
        return;
    }
    let mut grants = vec![staged.dir.clone()];
    grants.extend(staged.media.real_files().into_iter().map(Path::to_path_buf));
    for (offset, path) in grants.into_iter().enumerate() {
        let mut option = std::ffi::OsString::from("--filesystem=");
        option.push(path.as_os_str());
        option.push(":ro");
        arguments.insert(1 + offset, option);
    }
}

/// Opens a game file row for reading, with the identity to compare against
/// what was captured at the offer: through the shared link gate when the row
/// involves a link, otherwise as a regular file that is not a link (opened
/// without blocking). For hashing and header reads before a launch.
pub fn open_content_file(row: &Path) -> Result<(std::fs::File, CapturedFileIdentity), String> {
    if scan_links::runs_through_link(row) {
        let target = scan_links::game_file_target(row, &scan_links::library_link_roots(row))
            .map_err(|refusal| format!("linked game file cannot be used: {}", refusal.detail()))?;
        let identity = target.binding.captured_identity();
        return Ok((target.file.into_file(), identity));
    }
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(row)
        .map_err(|error| error.to_string())?;
    let identity = CapturedFileIdentity::capture(&file.metadata().map_err(|e| e.to_string())?);
    Ok((file, identity))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// `store/` holds the real two-track disc, `library/psx/` the link to its
    /// sheet, `data/` the managed layouts.
    fn linked_disc() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["library/psx", "store", "data"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for (name, fill) in [("Game (Track 1).bin", 1_u8), ("Game (Track 2).bin", 2)] {
            fs::write(root.join("store").join(name), vec![fill; 2352 * 2]).unwrap();
        }
        let cue = root.join("store/Game.cue");
        fs::write(
            &cue,
            "FILE \"Game (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n\
             FILE \"Game (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n",
        )
        .unwrap();
        let link = root.join("library/psx/My Game.cue");
        symlink(&cue, &link).unwrap();
        let managed = root.join("data/linked-launch");
        (dir, root, link, managed)
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_linked_cue_game_is_handed_over_complete_and_keeps_its_save_name() {
        let (_dir, root, link, managed) = linked_disc();
        let store_before = names(&root.join("store"));
        let library_before = names(&root.join("library/psx"));
        let mut arguments = vec![OsString::from("-batch"), link.clone().into_os_string()];
        let mut staged = stage_linked_media_in(&managed, &mut arguments, &link).unwrap();
        let launch = staged
            .launch_path()
            .expect("a linked sheet is staged")
            .to_path_buf();
        // The emulator is given the layout's sheet, named as the library
        // link is named, so a save named after the content keeps its name.
        assert_eq!(arguments[1], launch.clone().into_os_string());
        assert_eq!(launch.file_name(), link.file_name());
        // Every track the sheet names is there, and is the real track.
        let layout = launch.parent().unwrap().to_path_buf();
        for track in ["Game (Track 1).bin", "Game (Track 2).bin"] {
            assert_eq!(
                fs::read(layout.join(track)).unwrap(),
                fs::read(root.join("store").join(track)).unwrap()
            );
        }
        // An emulator saves beside the content; the save survives the launch
        // and the next launch of the same game uses the same folder.
        fs::write(layout.join("My Game.sav"), b"progress").unwrap();
        staged.retire();
        assert_eq!(fs::read(layout.join("My Game.sav")).unwrap(), b"progress");
        let mut again = vec![link.clone().into_os_string()];
        let mut second = stage_linked_media_in(&managed, &mut again, &link).unwrap();
        assert_eq!(second.launch_path(), Some(launch.as_path()));
        second.retire();
        // Nothing was written beside the link or beside the real files.
        assert_eq!(names(&root.join("store")), store_before);
        assert_eq!(names(&root.join("library/psx")), library_before);
    }

    #[test]
    fn a_linked_cue_with_a_missing_track_is_refused_and_nothing_stays_staged() {
        let (_dir, root, link, managed) = linked_disc();
        fs::remove_file(root.join("store/Game (Track 2).bin")).unwrap();
        let mut arguments = vec![link.clone().into_os_string()];
        let refusal = stage_linked_media_in(&managed, &mut arguments, &link).unwrap_err();
        assert!(refusal.contains("Game (Track 2).bin"), "{refusal}");
        assert_eq!(arguments, vec![link.into_os_string()]);
    }

    #[test]
    fn an_unlinked_game_and_a_linked_single_file_are_left_exactly_as_they_are() {
        let (_dir, root, link, managed) = linked_disc();
        let plain = root.join("store/Game.cue");
        let mut arguments = vec![plain.clone().into_os_string()];
        let staged = stage_linked_media_in(&managed, &mut arguments, &plain).unwrap();
        assert!(staged.launch_path().is_none());
        assert_eq!(arguments, vec![plain.into_os_string()]);
        assert!(!managed.exists());
        let _ = link;
    }

    #[test]
    fn a_folder_link_resolves_to_the_real_folder_and_a_retarget_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["real/a/Game", "real/b/Game", "library"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        symlink(root.join("real/a"), root.join("library/ps3")).unwrap();
        let row = root.join("library/ps3/Game");
        let first = resolve_launch_content(&row).unwrap();
        assert!(first.linked());
        assert_eq!(first.real, root.join("real/a/Game"));
        assert_eq!(resolve_launch_content(&row).unwrap(), first);
        fs::remove_file(root.join("library/ps3")).unwrap();
        symlink(root.join("real/b"), root.join("library/ps3")).unwrap();
        assert_ne!(resolve_launch_content(&row).unwrap(), first);
        let plain = resolve_launch_content(&root.join("real/a/Game")).unwrap();
        assert!(!plain.linked());
        assert_eq!(plain.real, root.join("real/a/Game"));
    }
}
