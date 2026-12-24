//! Play an Xbox or Xbox 360 disc that is inside a ZIP. The disc is mounted or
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
        }
    }

    pub(super) fn execute(self) -> Result<StandaloneProcess, String> {
        let platform = match self.roots {
            DiscZipRoots::Xbox(..) => "Xbox",
            DiscZipRoots::Xbox360(_) => "Xbox360",
        };
        match &self.roots {
            DiscZipRoots::Xbox(roots, remembered, choice) => {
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
        }?;
        let folder = disc_zip_stage::disc_play_folder()?;
        let settings = archivefs_core::disc_keep::DiscPlaySettings::load();
        let progress = &self.progress;
        let staged = disc_zip_stage::stage_disc_for_play(
            &self.zip,
            platform,
            &folder,
            &settings,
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
        match self.roots {
            DiscZipRoots::Xbox(roots, remembered, choice) => {
                archivefs_core::launch::launch_xemu_from_zip(
                    staged,
                    &roots,
                    remembered.as_deref(),
                    &|game_key| choice.for_game(Some(game_key)),
                )
                .map(StandaloneProcess::Xemu)
            }
            DiscZipRoots::Xbox360(roots) => {
                archivefs_core::launch::launch_xenia_from_zip(staged, &roots)
                    .map(StandaloneProcess::Xenia)
            }
        }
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
            if total == 0 {
                ui.label("Opening the ZIP. An uncompressed disc is played in place and can take several minutes to appear.");
            } else {
                ui.label(format!(
                    "Unpacking the disc: {:.1} of {:.1} GB. Your ZIP is not changed.",
                    done as f64 / 1e9,
                    total as f64 / 1e9
                ));
                ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_width(420.0));
            }
            if ui.button("Cancel").clicked() {
                progress.cancel.store(true, Ordering::Relaxed);
            }
        });
    context.request_repaint_after(std::time::Duration::from_millis(250));
}
