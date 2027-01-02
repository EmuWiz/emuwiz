//! What the Play card says for Acorn Archimedes, Acorn Electron and Casio
//! Loopy, which MAME plays through a machine and a ROM zip.
//!
//! The check looks at a few files, so it runs on a short-lived background
//! thread and the card only ever reads the last answer. Nothing is written.

use archivefs_core::launch::mame_software::{SoftwareSetup, configured_rom_paths, setup_for};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Cache {
    checked: Option<(Instant, Vec<(&'static str, SoftwareSetup)>)>,
    /// The first of MAME's ROM folders that is there.
    rom_folder: Option<std::path::PathBuf>,
    running: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    checked: None,
    rom_folder: None,
    running: false,
});

type Checked = (
    Vec<(&'static str, SoftwareSetup)>,
    Option<std::path::PathBuf>,
);

fn check_now() -> Checked {
    if cfg!(test) {
        return (Vec::new(), None);
    }
    let program = super::one_per_game::mame_program();
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let folders = home
        .as_deref()
        .map(configured_rom_paths)
        .unwrap_or_default();
    let answers = archivefs_core::launch::mame_software::SOFTWARE_MACHINES
        .iter()
        .filter_map(|machine| {
            Some((
                machine.platform,
                setup_for(machine.platform, program.as_deref(), &folders)?,
            ))
        })
        .collect();
    (answers, folders.into_iter().find(|folder| folder.is_dir()))
}

/// Where a missing system ROM belongs, as the last check found it.
pub(crate) fn rom_folder() -> Option<std::path::PathBuf> {
    CACHE.lock().ok()?.rom_folder.clone()
}

/// " Put it in FOLDER ...": what to do about a missing system ROM.
pub(crate) fn where_it_belongs(folder: Option<&std::path::Path>) -> String {
    folder.map_or_else(
        || "Put it in the ROM folder MAME is set to use.".to_string(),
        |folder| format!("Put it in {}, as it is, still zipped.", folder.display()),
    )
}

/// The last answer for `platform`: `None` for a system MAME does not play this
/// way, `Some(None)` while the first check is still running.
pub(crate) fn setup(platform: &str) -> Option<Option<SoftwareSetup>> {
    archivefs_core::launch::mame_software::machine_for_platform(platform)?;
    let mut cache = CACHE.lock().ok()?;
    let stale = cache
        .checked
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() > FRESH);
    if stale && !cache.running {
        cache.running = true;
        std::thread::spawn(|| {
            let (answer, rom_folder) = check_now();
            if let Ok(mut cache) = CACHE.lock() {
                cache.rom_folder = rom_folder;
                cache.checked = Some((Instant::now(), answer));
                cache.running = false;
            }
        });
    }
    Some(cache.checked.as_ref().and_then(|(_, list)| {
        list.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(platform))
            .map(|(_, setup)| setup.clone())
    }))
}

/// The card for one of these systems when it has no ordinary launch option.
pub(crate) fn summary_text(setup: &SoftwareSetup) -> (&'static str, String) {
    match setup {
        SoftwareSetup::MameMissing => (
            "MAME is needed for this system",
            setup.message().unwrap_or_default(),
        ),
        SoftwareSetup::BiosMissing(zip) => (
            "This system needs its ROM file",
            format!(
                "MAME needs the system ROM file {zip} for this system. {} Then press Check again.",
                where_it_belongs(rom_folder().as_deref())
            ),
        ),
        SoftwareSetup::Ready => (
            "MAME cannot take this file as it is",
            "MAME and what it needs for this system are in place. EmuWiz hands it a loose game file, or a ZIP that holds just that one file.".into(),
        ),
    }
}
