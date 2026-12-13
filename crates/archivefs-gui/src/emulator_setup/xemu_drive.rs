//! Which xemu Play uses, and the virtual hard drive its Xbox saves are in.
//! Each xemu setup has its own drive, so changing one changes where saves go.

use std::path::{Path, PathBuf};

use eframe::egui;

use crate::emulator_readiness_state::EmulatorReadinessState;
use crate::emulator_setup_overrides::OverridableEmulator;

#[derive(Default)]
pub(crate) struct XemuDriveNote {
    /// Read once, then kept until the choice changes.
    now: Option<Result<(PathBuf, Option<PathBuf>), String>>,
    /// What the last change of program did to the save location.
    changed: Option<String>,
}

/// What the player is told after choosing a different program.
fn what_changed(before: Option<&Path>, after: Option<&Path>) -> String {
    match (before, after) {
        (Some(before), Some(after)) if before == after => {
            "Xbox saves stay where they were: both use the same virtual hard drive.".into()
        }
        (before, after) => {
            let name = |drive: Option<&Path>| match drive {
                Some(drive) => drive.display().to_string(),
                None => "no drive that could be read".into(),
            };
            format!(
                "This changed where Xbox saves are kept. Before: {}. Now: {}. Nothing was \
                 copied or moved: saves made before are still on the old drive and will not \
                 appear in games until you switch back.",
                name(before),
                name(after)
            )
        }
    }
}

impl EmulatorReadinessState {
    fn read_xemu(&self) -> Result<(PathBuf, Option<PathBuf>), String> {
        let chosen = self
            .emulator_setup_overrides
            .executable(OverridableEmulator::Xemu);
        let roots = super::readiness_input::xemu_launch_roots(chosen, Vec::new())
            .ok_or("the home folder could not be read")?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::launch::xemu_choice(&roots, remembered)
            .map(|choice| (choice.program, choice.drive))
    }

    /// Saves a program chosen in Emulator Setup. For xemu the earlier
    /// remembered setup is forgotten, or it would silently win over this
    /// choice, and the effect on the save location is noted.
    pub(crate) fn choose_program(&mut self, emulator: OverridableEmulator, path: Option<PathBuf>) {
        let xemu = emulator == OverridableEmulator::Xemu;
        let before = xemu.then(|| self.read_xemu().ok().and_then(|(_, drive)| drive));
        self.emulator_setup_overrides.set_executable(emulator, path);
        let Some(before) = before else { return };
        #[cfg(not(test))]
        let forgotten = archivefs_core::patch_manager::forget_emulator_profile_default("xemu");
        #[cfg(test)]
        let forgotten: Result<(), String> = Ok(());
        if let Err(error) = forgotten {
            self.xemu_drive.changed = Some(format!(
                "The earlier xemu choice could not be cleared, so it still applies: {error}"
            ));
            self.xemu_drive.now = None;
            return;
        }
        self.remembered_emulator_profiles
            .retain(|profile| profile.adapter != "xemu");
        let now = self.read_xemu();
        let after = now.as_ref().ok().and_then(|(_, drive)| drive.as_deref());
        self.xemu_drive.changed = Some(what_changed(before.as_deref(), after));
        self.xemu_drive.now = Some(now);
    }

    /// The xemu in use and where its saves are.
    pub(crate) fn show_xemu_drive(&mut self, ui: &mut egui::Ui) {
        if self.xemu_drive.now.is_none() {
            self.xemu_drive.now = Some(self.read_xemu());
        }
        match &self.xemu_drive.now {
            Some(Ok((program, drive))) => {
                let program = if program.file_name().is_some_and(|name| name == "flatpak") {
                    "the Flatpak xemu".to_string()
                } else {
                    program.display().to_string()
                };
                ui.label(format!("Original Xbox games use {program}."));
                match drive {
                    Some(drive) => ui.label(format!(
                        "Their saves are inside its virtual hard drive: {}",
                        drive.display()
                    )),
                    None => ui.label("Its settings name no virtual hard drive yet."),
                };
            }
            Some(Err(why)) => {
                ui.label(format!("Original Xbox: {why}."));
            }
            None => {}
        }
        if let Some(changed) = &self.xemu_drive.changed {
            ui.label(egui::RichText::new(changed).strong());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_different_drive_is_said_plainly_and_the_same_one_is_not_alarming() {
        let (a, b) = (Path::new("/a/hdd.qcow2"), Path::new("/b/hdd.qcow2"));
        let said = what_changed(Some(a), Some(b));
        assert!(
            said.contains("Before: /a/hdd.qcow2. Now: /b/hdd.qcow2"),
            "{said}"
        );
        assert!(said.contains("Nothing was copied or moved"));
        assert!(what_changed(Some(a), Some(a)).contains("stay where they were"));
    }
}
