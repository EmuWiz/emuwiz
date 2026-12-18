//! Is somebody playing right now? Background identification steps aside.
//!
//! Automatic identification reads game files with the lowest CPU and disk
//! priority, but a person gaming or streaming should not have it running at
//! all. This looks for the programs people play and stream with among the
//! running processes, by their short names only (nothing is read from them).
//! It is a courtesy check, not a security one: a name it does not know is
//! simply not noticed, and then the low priority is what protects the game.
use std::path::Path;

/// Emulators, game launchers' game wrappers and streaming hosts, by process
/// name (what `/proc/<pid>/comm` shows, at most 15 characters).
const GAMING_PROGRAMS: &[&str] = &[
    // Emulators EmuWiz launches or is used beside.
    "retroarch",
    "dolphin-emu",
    "pcsx2",
    "pcsx2-qt",
    "rpcs3",
    "ppsspp",
    "ppssppsdl",
    "duckstation-qt",
    "duckstation-nogu",
    "cemu",
    "xemu",
    "xemu-kvm",
    "yuzu",
    "ryujinx",
    "mgba",
    "mgba-qt",
    "mame",
    "flycast",
    "snes9x",
    "mednafen",
    "fs-uae",
    "amiberry",
    "scummvm",
    "dosbox",
    "dosbox-x",
    "x64sc",
    "mesen",
    "melonds",
    "desmume",
    "citra",
    "azahar",
    "redream",
    "sameboy",
    // Steam runs every game under its "reaper" wrapper.
    "reaper",
    // Streaming hosts and game-display compositors.
    "sunshine",
    "moonlight",
    "parsecd",
    "gamescope",
    "gamescope-wl",
];

/// The first running program that looks like a game, an emulator or a
/// stream, from a list of process names. Pure, so it is tested without
/// starting anything.
pub fn gaming_among<'a, I>(names: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    names.into_iter().find(|name| {
        let name = name.trim();
        GAMING_PROGRAMS
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
    })
}

/// [`gaming_among`] over the processes under `proc_root` (`/proc`).
pub fn gaming_activity_in(proc_root: &Path) -> Option<String> {
    let entries = std::fs::read_dir(proc_root).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        if !file_name
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if let Some(found) = gaming_among(std::iter::once(comm.trim())) {
            return Some(found.to_string());
        }
    }
    None
}

/// Whether a game, emulator or stream is running now, and which program.
pub fn gaming_activity() -> Option<String> {
    gaming_activity_in(Path::new("/proc"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_game_programs_are_noticed() {
        assert_eq!(
            gaming_among(["bash", "RetroArch", "sshd"]),
            Some("RetroArch")
        );
        assert_eq!(gaming_among(["sunshine"]), Some("sunshine"));
        assert_eq!(gaming_among(["reaper"]), Some("reaper"));
    }

    #[test]
    fn ordinary_programs_are_not() {
        assert_eq!(gaming_among(["bash", "firefox", "emuwiz", "sshd"]), None);
        assert_eq!(gaming_among(Vec::<&str>::new()), None);
    }

    #[test]
    fn a_fake_proc_tree_is_read_by_name_only() {
        let dir = tempfile::tempdir().unwrap();
        for (pid, comm) in [
            ("101", "bash\n"),
            ("202", "pcsx2-qt\n"),
            ("self", "rpcs3\n"),
        ] {
            let p = dir.path().join(pid);
            std::fs::create_dir(&p).unwrap();
            std::fs::write(p.join("comm"), comm).unwrap();
        }
        assert_eq!(gaming_activity_in(dir.path()).as_deref(), Some("pcsx2-qt"));
        let quiet = tempfile::tempdir().unwrap();
        let p = quiet.path().join("7");
        std::fs::create_dir(&p).unwrap();
        std::fs::write(p.join("comm"), "bash\n").unwrap();
        assert_eq!(gaming_activity_in(quiet.path()), None);
    }
}
