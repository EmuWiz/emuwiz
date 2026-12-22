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
    /// Every other xemu that could be started, each with its own drive.
    others: Vec<archivefs_core::launch::XemuInstall>,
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
    /// The xemu program the player chose: in Emulator Setup, or the
    /// installation choice every page shares. A Flatpak choice has no program
    /// path; Play then uses the Flatpak by default.
    fn chosen_xemu(&self) -> Option<PathBuf> {
        self.emulator_setup_overrides
            .executable(OverridableEmulator::Xemu)
            .map(Path::to_path_buf)
            .or_else(|| crate::emulator_install_choice::chosen_program("xemu"))
    }

    /// The xemu installs Play is not using, each with its own virtual hard
    /// drive. Reads settings files only.
    fn read_other_xemus(&self) -> Vec<archivefs_core::launch::XemuInstall> {
        let Some(roots) = super::readiness_input::xemu_launch_roots(None, Vec::new()) else {
            return Vec::new();
        };
        let in_use = self.read_xemu_profile();
        let mut all = archivefs_core::launch::xemu_installs(&roots, in_use.as_deref());
        if !all.is_empty() && in_use.is_some() {
            all.remove(0);
        }
        all
    }

    fn read_xemu_profile(&self) -> Option<String> {
        let roots =
            super::readiness_input::xemu_launch_roots(self.chosen_xemu().as_deref(), Vec::new())?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::launch::xemu_choice(&roots, remembered)
            .ok()
            .map(|choice| choice.profile_id)
    }

    fn read_xemu(&self) -> Result<(PathBuf, Option<PathBuf>), String> {
        let chosen = self.chosen_xemu();
        let roots = super::readiness_input::xemu_launch_roots(chosen.as_deref(), Vec::new())
            .ok_or("the home folder could not be read")?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::launch::xemu_choice(&roots, remembered)
            .map(|choice| (choice.program, choice.drive))
    }

    /// The drive Play used before the choice now being made: read with the
    /// program setting as it still is, whatever the new choice keeps.
    fn read_drive_before_choice(&self) -> Option<PathBuf> {
        let roots = super::readiness_input::xemu_roots_for_program(
            self.chosen_xemu().as_deref(),
            Vec::new(),
        )?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::emulator_install_choice::without_choice(|| {
            archivefs_core::launch::xemu_choice(&roots, remembered)
        })
        .ok()
        .and_then(|choice| choice.drive)
    }

    /// After xemu's installation choice changed: which xemu Play uses and
    /// every other copy are read again when next shown.
    pub(crate) fn forget_xemu_drive_reads(&mut self) {
        self.xemu_drive.now = None;
        self.xemu_drive.others.clear();
    }

    /// Saves a program chosen in Emulator Setup. For xemu the earlier
    /// remembered setup is forgotten, or it would silently win over this
    /// choice, and the effect on the save location is noted.
    pub(crate) fn choose_program(&mut self, emulator: OverridableEmulator, path: Option<PathBuf>) {
        let xemu = emulator == OverridableEmulator::Xemu;
        let before = xemu.then(|| self.read_drive_before_choice());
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
        self.xemu_drive.others = self.read_other_xemus();
    }

    /// The xemu in use and where its saves are.
    pub(crate) fn show_xemu_drive(&mut self, ui: &mut egui::Ui) {
        if self.xemu_drive.now.is_none() {
            self.xemu_drive.now = Some(self.read_xemu());
            self.xemu_drive.others = self.read_other_xemus();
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
        for other in &self.xemu_drive.others {
            let name = if other.flatpak {
                "the Flatpak xemu".to_string()
            } else {
                format!("xemu at {}", other.program.display())
            };
            let drive = other.drive.as_ref().map_or_else(
                || "no virtual hard drive named in its settings".to_string(),
                |drive| drive.display().to_string(),
            );
            ui.label(format!(
                "Also found: {name}, not used by Play. Its own drive: {drive}"
            ));
        }
        if !self.xemu_drive.others.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Each xemu keeps its Xbox saves in its own drive. Choose which one Play \
                     uses in Emulator Setup; nothing is moved or merged between drives.",
                )
                .weak(),
            );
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

    /// Switching xemu's copy in Emulator Setup makes the page look again at
    /// which xemu Play uses and at every other copy; another emulator's
    /// change leaves what was read alone.
    #[test]
    fn a_new_xemu_choice_makes_every_xemu_read_happen_again() {
        let read = |state: &mut EmulatorReadinessState| {
            state.xemu_drive.now = Some(Err("old answer".into()));
            state.xemu_drive.others = vec![archivefs_core::launch::XemuInstall {
                profile_id: "xemu:/old".into(),
                program: "/old/xemu".into(),
                flatpak: false,
                drive: None,
                eeprom: None,
            }];
        };
        let mut state = EmulatorReadinessState::default();
        read(&mut state);
        state.installation_choice_changed("PCSX2");
        assert!(state.xemu_drive.now.is_some());
        assert_eq!(state.xemu_drive.others.len(), 1);
        for id in ["xemu", "Xemu"] {
            read(&mut state);
            state.installation_choice_changed(id);
            assert!(state.xemu_drive.now.is_none(), "{id}");
            assert!(state.xemu_drive.others.is_empty(), "{id}");
        }
    }
}
