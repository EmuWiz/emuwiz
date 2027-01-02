//! Play an Xbox or Xbox 360 disc, or a PlayStation disc kept as a CUE sheet and its
//! tracks, that is inside a ZIP. The disc is mounted or
//! unpacked on the launch's own worker thread, with progress and a Cancel.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use archivefs_core::disc_zip_stage;
use archivefs_core::patch_manager::{XemuProfileDiscoveryRoots, XeniaProfileDiscoveryRoots};
use eframe::egui;

use super::StandaloneProcess;

/// Shared between the unpacking thread and the screen.
#[derive(Debug, Default)]
pub(crate) struct DiscProgress {
    pub(super) done: AtomicU64,
    pub(super) total: AtomicU64,
    pub(super) cancel: AtomicBool,
    /// Why a way other than the one chosen was used, once known.
    pub(super) note: std::sync::Mutex<Option<String>>,
    /// A 7z or RAR is being prepared (the words say "archive", not "ZIP").
    pub(super) archive: AtomicBool,
    /// When the disc started being prepared, for the elapsed time shown.
    pub(super) started: std::sync::Mutex<Option<std::time::Instant>>,
}

#[derive(Clone, Debug)]
pub(crate) enum DiscZipRoots {
    /// With the xemu setup the person chose to keep using, if any.
    Xbox(
        Box<XemuProfileDiscoveryRoots>,
        Option<String>,
        Box<XemuZipChoices>,
    ),
    Xbox360(XeniaProfileDiscoveryRoots),
    /// A PlayStation disc (CUE sheet and tracks): the DuckStation the shared
    /// resolver authorised, chosen when Play was pressed.
    Ps1(Box<Ps1ZipSetup>),
    /// A PlayStation 2 disc image: the PCSX2 profile that can be started.
    Ps2(Box<Ps2ZipSetup>),
    /// A PSP disc image: the PSP emulator profile that can be started.
    Psp(Box<PspZipSetup>),
    /// A GameCube or Wii disc image: the Dolphin profile that can be started.
    Dolphin(Box<DolphinZipSetup>),
}

/// What starts Dolphin on a disc unpacked from an archive.
#[derive(Clone, Debug)]
pub(crate) struct DolphinZipSetup {
    pub(crate) roots: archivefs_core::patch_manager::DolphinLocalDiscoveryRoots,
    pub(crate) profile: archivefs_core::patch_manager::DolphinLocalProfile,
    /// The game ID the library knows for this game, if any.
    pub(crate) known_game_id: Option<String>,
}

/// What starts the PSP emulator on a disc unpacked from a ZIP.
#[derive(Clone, Debug)]
pub(crate) struct PspZipSetup {
    pub(crate) roots: archivefs_core::patch_manager::PpssppProfileDiscoveryRoots,
    pub(crate) profile: archivefs_core::patch_manager::PpssppProfile,
    /// The disc ID the library knows for this game, if any.
    pub(crate) known_disc_id: Option<String>,
}

/// What starts PCSX2 on a disc unpacked from a ZIP.
#[derive(Clone, Debug)]
pub(crate) struct Ps2ZipSetup {
    pub(crate) roots: archivefs_core::patch_manager::Pcsx2ProfileDiscoveryRoots,
    pub(crate) profile: archivefs_core::patch_manager::Pcsx2Profile,
    pub(crate) firmware_evidence:
        Vec<archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord>,
    /// What the card said about the BIOS when Play was pressed: the same
    /// answer an ordinary PS2 Play carries.
    pub(crate) expected_firmware: archivefs_core::launch::Pcsx2ExpectedFirmware,
    /// The serial the library knows for this game, if any: the unpacked disc
    /// must be that game.
    pub(crate) known_serial: Option<String>,
}

impl DiscZipRoots {
    /// Sets the BIOS answer shown at the press (PlayStation 2 only).
    pub(crate) fn with_pcsx2_firmware(
        mut self,
        firmware: archivefs_core::launch::Pcsx2ExpectedFirmware,
    ) -> Self {
        if let Self::Ps2(setup) = &mut self {
            setup.expected_firmware = firmware;
        }
        self
    }

    /// Sets the serial the library knows for the game (PlayStation only).
    pub(crate) fn with_known_serial(mut self, serial: Option<String>) -> Self {
        match &mut self {
            Self::Ps1(setup) => setup.known_serial = serial,
            Self::Ps2(setup) => setup.known_serial = serial,
            Self::Psp(setup) => setup.known_disc_id = serial,
            Self::Dolphin(setup) => setup.known_game_id = serial,
            _ => {}
        }
        self
    }
}

/// Turned-on PlayStation 2 cheats are started by a path a ZIP copy does not
/// take yet: said, and nothing is started, rather than starting without them.
const PS2_CHEATS_FROM_ZIP: &str = "This game has cheats turned on in Game Details, and they cannot be started from a ZIP yet. Turn them off, or unpack the game, then press Play again. Nothing was started.";

/// A disc is refused before anything is unpacked when the copy
/// would leave too little free; only a copy into the temporary folder counts.
fn check_room_for_iso(
    zip: &std::path::Path,
    folder: &std::path::Path,
    settings: &archivefs_core::disc_keep::DiscPlaySettings,
    platform: &str,
) -> Result<(), String> {
    use archivefs_core::disc_keep::DiscPlayMode;
    let disc = disc_zip_stage::disc_in_zip(zip, platform)?;
    // Before a single byte is unpacked: a game with saved cheats of its size.
    if platform == "PS2" && super::library_cheats::ps2_cheats_may_be_on_for_size(disc.size) {
        return Err(PS2_CHEATS_FROM_ZIP.into());
    }
    let copies = match settings.mode {
        DiscPlayMode::Temporary => true,
        DiscPlayMode::Automatic | DiscPlayMode::Mount => {
            (settings.mode == DiscPlayMode::Automatic && disc.needs_copy())
                || archivefs_core::archive_mount_stage::faulty_reader(zip).is_some()
        }
        DiscPlayMode::Keep => false,
    };
    if !copies {
        return Ok(());
    }
    archivefs_core::zip_disc_set::check_room_after_unpacking(
        folder,
        disc.copy_bytes(),
        archivefs_core::zip_disc_set::FLOOR_AFTER_UNPACKING_BYTES,
        settings.keep_folder.as_deref(),
    )
}

/// What starts DuckStation on a disc unpacked from a ZIP.
#[derive(Clone, Debug)]
pub(crate) struct Ps1ZipSetup {
    pub(crate) roots: archivefs_core::patch_manager::DuckStationProfileDiscoveryRoots,
    pub(crate) profile: archivefs_core::patch_manager::DuckStationProfile,
    pub(crate) firmware_evidence:
        Vec<archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord>,
    /// The serial the library knows for this game, if any.
    pub(crate) known_serial: Option<String>,
}

/// The saved xemu choices as they were when Play was pressed. A ZIP's game is
/// not known before it is unpacked, so the one for the system starts the
/// first check; once the disc is unpacked the choice for that very game
/// (when there is one) is read from the same snapshot.
#[derive(Clone, Debug)]
pub(crate) struct XemuZipChoices {
    pub(crate) once: Option<archivefs_core::launch::launch_choice::LaunchOnceChoice>,
    pub(crate) preferences:
        Result<Vec<archivefs_core::launch::launch_choice::LaunchPreference>, String>,
}

impl XemuZipChoices {
    pub(crate) fn of(
        inputs: archivefs_core::launch::launch_choice::LaunchChoiceInputs<'_>,
    ) -> Self {
        Self {
            once: inputs.once.cloned(),
            preferences: inputs.preferences.map(<[_]>::to_vec).map_err(str::to_owned),
        }
    }

    /// The same choices after the disc is unpacked, read again from what is
    /// saved now (`fresh`): a choice changed meanwhile decides, exactly as it
    /// does directly before an .iso starts. A one-time choice made for this
    /// start stays. `Err` when the saved choices cannot be read any more
    /// (and no one-time choice stands for this start): nothing is started.
    pub(crate) fn after_unpacking(
        &self,
        fresh: Result<Vec<archivefs_core::launch::launch_choice::LaunchPreference>, String>,
    ) -> Result<Self, String> {
        if let (Err(why), None) = (&fresh, &self.once) {
            return Err(format!(
                "EmuWiz could not read your saved emulator choices ({why}), so it will not \
                 guess which xemu to start. Nothing was started."
            ));
        }
        Ok(Self {
            once: self.once.clone(),
            preferences: fresh,
        })
    }

    /// Why the saved choices cannot be read, when they cannot: a ZIP then
    /// holds before it is unpacked, as an .iso does.
    pub(crate) fn unreadable(&self) -> Option<&str> {
        self.preferences.as_ref().err().map(String::as_str)
    }

    /// [`Self::for_game`] for the disc that was unpacked, where saved choices
    /// that cannot be read are an error (a one-time choice for another game
    /// does not stand in for them), never "nothing chosen".
    pub(crate) fn try_for_game(&self, game_key: &str) -> Result<Option<String>, String> {
        let chosen = archivefs_core::launch::launch_choice::effective_choice(
            archivefs_core::launch::XEMU_SUPPORTED_PLATFORM_ID,
            Some(game_key),
            archivefs_core::launch::launch_choice::LaunchChoiceInputs {
                once: self.once.as_ref(),
                preferences: self.preferences.as_deref().map_err(String::as_str),
            },
        )
        .map_err(|why| {
            format!(
                "EmuWiz could not read your saved emulator choices ({why}), so it will not \
                 guess which xemu to start. Nothing was started."
            )
        })?;
        Ok(chosen
            .and_then(|(_, option)| option.strip_prefix("standalone/xemu/").map(str::to_owned)))
    }

    /// The xemu setup chosen for `game_key` (or for the whole system when
    /// `None`), by the same precedence the game's card uses.
    pub(crate) fn for_game(&self, game_key: Option<&str>) -> Option<String> {
        crate::emulator_setup::readiness_input::xemu_choice_for(
            archivefs_core::launch::launch_choice::LaunchChoiceInputs {
                once: self.once.as_ref(),
                preferences: self.preferences.as_deref().map_err(String::as_str),
            },
            game_key,
        )
    }
}

impl DiscZipRoots {
    /// The check made before anything is unpacked: the emulator that would
    /// start must exist and the saved choices must be readable.
    pub(crate) fn hold_before_unpacking(&self) -> Result<(), String> {
        match self {
            DiscZipRoots::Xbox(roots, remembered, choice) => {
                if let Some(why) = choice.unreadable() {
                    return Err(format!(
                        "EmuWiz could not read your saved emulator choices ({why}), so it will \
                         not guess which xemu to start. Nothing was unpacked or started."
                    ));
                }
                archivefs_core::launch::xemu_for_disc_with(
                    roots,
                    archivefs_core::launch::XemuDecisionInputs {
                        choice_profile: choice.for_game(None).as_deref(),
                        remembered: remembered.as_deref(),
                    },
                )
                .map(drop)
            }
            DiscZipRoots::Xbox360(roots) => archivefs_core::launch::xenia_for_disc(roots).map(drop),
            // The profile was resolved when Play was pressed; the start checks it again.
            DiscZipRoots::Ps1(_)
            | DiscZipRoots::Ps2(_)
            | DiscZipRoots::Psp(_)
            | DiscZipRoots::Dolphin(_) => Ok(()),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DiscZipRequest {
    pub(crate) zip: PathBuf,
    pub(crate) roots: DiscZipRoots,
    pub(super) progress: Arc<DiscProgress>,
}

impl DiscZipRequest {
    pub(crate) fn new(zip: PathBuf, roots: DiscZipRoots) -> Self {
        Self {
            zip,
            roots,
            progress: Arc::default(),
        }
    }

    pub(super) fn adapter(&self) -> &'static str {
        match self.roots {
            DiscZipRoots::Xbox(..) => "xemu",
            DiscZipRoots::Xbox360(_) => "xenia",
            DiscZipRoots::Ps1(_) => "duckstation",
            DiscZipRoots::Ps2(_) => "pcsx2",
            DiscZipRoots::Psp(_) => "ppsspp",
            DiscZipRoots::Dolphin(_) => "dolphin",
        }
    }

    pub(crate) fn is_xemu(&self) -> bool {
        matches!(self.roots, DiscZipRoots::Xbox(..))
    }

    pub(super) fn execute(self) -> Result<StandaloneProcess, String> {
        self.roots.hold_before_unpacking()?;
        if let DiscZipRoots::Ps1(setup) = &self.roots {
            return self.execute_ps1(setup);
        }
        let platform = match self.roots {
            DiscZipRoots::Xbox(..) => "Xbox",
            DiscZipRoots::Xbox360(_) => "Xbox360",
            DiscZipRoots::Ps1(_) => unreachable!("a PlayStation disc is started by execute_ps1"),
            DiscZipRoots::Ps2(_) => "PS2",
            DiscZipRoots::Psp(_) => "PSP",
            DiscZipRoots::Dolphin(_) => "GameCube",
        };
        let folder = disc_zip_stage::disc_play_folder()?;
        let settings = archivefs_core::disc_keep::DiscPlaySettings::load();
        // A 7z or RAR is unpacked by its own bounded stage (cap, free space,
        // progress, Cancel); a ZIP by the ZIP stage.
        let archive = archivefs_core::disc_archive_stage::is_sevenz_or_rar(&self.zip);
        if !archive {
            match &self.roots {
                DiscZipRoots::Ps2(_) => check_room_for_iso(&self.zip, &folder, &settings, "PS2")?,
                DiscZipRoots::Psp(_) => check_room_for_iso(&self.zip, &folder, &settings, "PSP")?,
                DiscZipRoots::Dolphin(_) => {
                    check_room_for_iso(&self.zip, &folder, &settings, platform)?;
                }
                _ => {}
            }
        } else if matches!(self.roots, DiscZipRoots::Ps2(_)) {
            let disc = archivefs_core::disc_archive_stage::disc_in_archive(&self.zip)?;
            if super::library_cheats::ps2_cheats_may_be_on_for_size(disc.size) {
                return Err(PS2_CHEATS_FROM_ZIP.into());
            }
        }
        let progress = &self.progress;
        if let Ok(mut started) = progress.started.lock() {
            started.get_or_insert_with(std::time::Instant::now);
        }
        let mut report = |done: u64, total: u64| {
            progress.total.store(total, Ordering::Relaxed);
            progress.done.store(done, Ordering::Relaxed);
        };
        let staged = if archive {
            progress.archive.store(true, Ordering::Relaxed);
            let game_key = match &self.roots {
                DiscZipRoots::Dolphin(setup) => setup.known_game_id.as_deref(),
                _ => None,
            };
            let mode = settings.mode_for(platform, game_key);
            archivefs_core::disc_archive_stage::stage_disc_archive_with(
                &self.zip,
                &archivefs_core::disc_archive_stage::archive_play_folder()?,
                &settings,
                mode,
                &progress.cancel,
                &mut report,
                &mut |reason| {
                    if let Ok(mut note) = progress.note.lock() {
                        *note = Some(reason.to_string());
                    }
                },
                matches!(self.roots, DiscZipRoots::Dolphin(_))
                    .then_some(archivefs_core::disc_archive_stage::nintendo_disc_head_ok as _),
            )?
        } else {
            disc_zip_stage::stage_disc_for_play(
                &self.zip,
                platform,
                &folder,
                &settings,
                &progress.cancel,
                &mut report,
            )?
        };
        // Cancel pressed as the disc became ready: start nothing.
        if progress.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        match self.roots {
            DiscZipRoots::Xbox(roots, remembered, choice) => {
                // Directly before the start, with the same rule as an .iso:
                // what is saved now decides (a one-time choice excepted).
                #[cfg(not(test))]
                let choice = choice.after_unpacking(
                    crate::launch_readiness_page::launch_choice::LaunchChoiceState::load_default()
                        .preferences,
                )?;
                archivefs_core::launch::launch_xemu_from_zip(
                    staged,
                    &roots,
                    remembered.as_deref(),
                    &|game_key| choice.try_for_game(game_key),
                )
                .map(StandaloneProcess::Xemu)
            }
            DiscZipRoots::Xbox360(roots) => {
                archivefs_core::launch::launch_xenia_from_zip(staged, &roots)
                    .map(StandaloneProcess::Xenia)
            }
            DiscZipRoots::Ps1(_) => unreachable!("a PlayStation disc is started by execute_ps1"),
            DiscZipRoots::Ps2(setup) => archivefs_core::launch::launch_pcsx2_from_zip(
                staged,
                &setup.profile,
                &setup.roots,
                &setup.firmware_evidence,
                setup.expected_firmware,
                setup.known_serial.as_deref(),
                &|request| {
                    super::library_cheats::has_ps2_cheats_on(request)
                        .then(|| PS2_CHEATS_FROM_ZIP.to_string())
                },
            )
            .map(StandaloneProcess::Pcsx2),
            DiscZipRoots::Psp(setup) => archivefs_core::launch::launch_ppsspp_from_zip(
                staged,
                &setup.profile,
                &setup.roots,
                setup.known_disc_id.as_deref(),
            )
            .map(StandaloneProcess::Ppsspp),
            DiscZipRoots::Dolphin(setup) => archivefs_core::launch::launch_dolphin_from_archive(
                staged,
                &setup.profile,
                &setup.roots,
                setup.known_game_id.as_deref(),
            )
            .map(StandaloneProcess::Dolphin),
        }
    }

    /// A PlayStation disc: the CUE sheet and every track it names are checked
    /// in the ZIP first (a missing or differently capitalised name is refused
    /// by name, nothing is unpacked), then only the disc is unpacked and
    /// DuckStation is started on it through its ordinary launch checks.
    fn execute_ps1(&self, setup: &Ps1ZipSetup) -> Result<StandaloneProcess, String> {
        let set = archivefs_core::zip_disc_set::disc_set_in_zip(&self.zip)?;
        let folder = disc_zip_stage::disc_play_folder()?;
        archivefs_core::zip_disc_set::check_room_after_unpacking(
            &folder,
            set.copy_bytes(),
            archivefs_core::zip_disc_set::FLOOR_AFTER_UNPACKING_BYTES,
            // A PlayStation disc set is never kept: its refusal must not
            // point at the Keep setting.
            None,
        )?;
        let progress = &self.progress;
        progress.total.store(set.copy_bytes(), Ordering::Relaxed);
        let staged = archivefs_core::zip_disc_set::stage_set_for_play(
            &self.zip,
            &set,
            &folder,
            &progress.cancel,
            &mut |done, total| {
                progress.total.store(total, Ordering::Relaxed);
                progress.done.store(done, Ordering::Relaxed);
            },
        )?;
        // Cancel pressed as the disc became ready: start nothing.
        if progress.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        archivefs_core::launch::launch_duckstation_from_zip(
            staged,
            &setup.profile,
            &setup.roots,
            &setup.firmware_evidence,
            setup.known_serial.as_deref(),
        )
        .map(StandaloneProcess::DuckStation)
    }
}

/// The floating "preparing the disc" box, shown on whichever page is open.
pub(super) fn show(context: &egui::Context, progress: &DiscProgress) {
    egui::Window::new("Getting the disc ready")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -70.0))
        .show(context, |ui| {
            let done = progress.done.load(Ordering::Relaxed);
            let total = progress.total.load(Ordering::Relaxed);
            let what = if progress.archive.load(Ordering::Relaxed) {
                "archive"
            } else {
                "ZIP"
            };
            if total == 0 {
                ui.label(format!(
                    "Opening the {what}. A disc played in place can take several minutes to appear."
                ));
            } else {
                ui.label(format!(
                    "Unpacking the disc: {:.1} of {:.1} GB. Your {what} is not changed.",
                    done as f64 / 1e9,
                    total as f64 / 1e9
                ));
                ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_width(420.0));
            }
            if let Some(started) = progress.started.lock().ok().and_then(|started| *started) {
                let seconds = started.elapsed().as_secs();
                ui.weak(format!("Elapsed: {}:{:02}", seconds / 60, seconds % 60));
            }
            if let Some(reason) = progress.note.lock().ok().and_then(|note| note.clone()) {
                ui.weak(reason);
            }
            if ui.button("Cancel").clicked() {
                progress.cancel.store(true, Ordering::Relaxed);
            }
        });
    context.request_repaint_after(std::time::Duration::from_millis(250));
}
