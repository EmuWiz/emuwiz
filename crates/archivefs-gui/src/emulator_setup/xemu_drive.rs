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
    /// The drive Play used before the choice now being saved, read while
    /// the earlier choice still applied (see
    /// [`EmulatorReadinessState::note_xemu_drive_before_choice`]).
    before: Option<Option<PathBuf>>,
    /// Tests only: the home folder to read instead of the real one.
    #[cfg(test)]
    pub(crate) test_roots: Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots>,
}

/// How the Emulator Setup page names a copy Play does not use: by its
/// program, or by its settings folder when no single program uses it.
fn other_xemu_name(other: &archivefs_core::launch::XemuInstall) -> String {
    if other.flatpak {
        return "the Flatpak xemu".to_string();
    }
    let folder = other
        .profile_id
        .strip_prefix("xemu:")
        .unwrap_or(&other.profile_id);
    match other.programs.as_slice() {
        [one] => format!("xemu at {}", one.display()),
        [] => format!("xemu settings at {folder} (no program found)"),
        several => format!(
            "xemu settings at {folder} (used by: {})",
            several
                .iter()
                .map(|program| program.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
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
    /// path; Play then uses that Flatpak (never another copy in its place).
    fn chosen_xemu(&self) -> Option<PathBuf> {
        self.emulator_setup_overrides
            .executable(OverridableEmulator::Xemu)
            .map(Path::to_path_buf)
            .or_else(|| crate::emulator_install_choice::chosen_program("xemu"))
    }

    /// The xemu installs Play is not using, each with its own virtual hard
    /// drive. Reads settings files only.
    fn read_other_xemus(&self) -> Vec<archivefs_core::launch::XemuInstall> {
        let Some(roots) =
            self.xemu_roots(super::readiness_input::xemu_play_program(None).as_deref())
        else {
            return Vec::new();
        };
        let in_use = self.read_xemu_profile();
        let mut all = archivefs_core::launch::xemu_installs(&roots, in_use.as_deref());
        if !all.is_empty() && in_use.is_some() {
            all.remove(0);
        }
        all
    }

    /// Play's xemu roots for `program` ([`super::readiness_input::xemu_roots_for_program`]).
    fn xemu_roots(
        &self,
        program: Option<&Path>,
    ) -> Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots> {
        #[cfg(test)]
        if let Some(roots) = &self.xemu_drive.test_roots {
            return Some(super::readiness_input::xemu_roots_on(
                roots.clone(),
                program,
                Vec::new(),
            ));
        }
        // The managed copies Play counts too, so this page names the same
        // drive Play uses (reviewer A).
        super::readiness_input::xemu_roots_for_program(
            program,
            super::managed_appimage_explicit_executables(
                &archivefs_core::diagnostics::profiles::discover_managed_appimage_installations(),
                "xemu",
            ),
        )
    }

    /// Play's xemu roots now: the chosen copy, or the program setting.
    fn xemu_play_roots(&self) -> Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots> {
        self.xemu_roots(
            super::readiness_input::xemu_play_program(self.chosen_xemu().as_deref()).as_deref(),
        )
    }

    fn read_xemu_profile(&self) -> Option<String> {
        let roots = self.xemu_play_roots()?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::launch::xemu_choice_with(
            &roots,
            archivefs_core::launch::XemuDecisionInputs {
                choice_profile: super::readiness_input::xemu_system_choice(
                    self.launch_choices.inputs(),
                )
                .as_deref(),
                remembered,
            },
        )
        .ok()
        .map(|choice| choice.profile_id)
    }

    fn read_xemu(&self) -> Result<(PathBuf, Option<PathBuf>), String> {
        let roots = self
            .xemu_play_roots()
            .ok_or("the home folder could not be read")?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::launch::xemu_choice_with(
            &roots,
            archivefs_core::launch::XemuDecisionInputs {
                choice_profile: super::readiness_input::xemu_system_choice(
                    self.launch_choices.inputs(),
                )
                .as_deref(),
                remembered,
            },
        )
        .map(|choice| (choice.program, choice.drive))
    }

    /// Call before an xemu installation choice is saved or forgotten: the
    /// drive Play uses until then, read while the earlier choice (a chosen
    /// Flatpak too) still applies. `choose_program` compares it with the
    /// drive Play uses afterwards. Reads settings files only.
    pub(crate) fn note_xemu_drive_before_choice(&mut self, emulator_id: &str) {
        if emulator_id.eq_ignore_ascii_case("xemu") {
            let drive = self.read_xemu().ok().and_then(|(_, drive)| drive);
            self.xemu_drive.before = Some(drive);
        }
    }

    /// Without a noted drive (the program setting changed with no choice
    /// saved): the drive Play used with the program setting as it still is.
    /// Never the choice, which may already be the new one.
    fn read_drive_before_choice(&self) -> Option<PathBuf> {
        let roots = self.xemu_roots(
            self.emulator_setup_overrides
                .executable(OverridableEmulator::Xemu),
        )?;
        let remembered = self
            .remembered_emulator_profiles
            .iter()
            .find(|profile| profile.adapter == "xemu")
            .map(|profile| profile.profile_id.as_str());
        archivefs_core::emulator_install_choice::without_choice(|| {
            archivefs_core::launch::xemu_choice_with(
                &roots,
                archivefs_core::launch::XemuDecisionInputs {
                    choice_profile: super::readiness_input::xemu_system_choice(
                        self.launch_choices.inputs(),
                    )
                    .as_deref(),
                    remembered,
                },
            )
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
        let noted = self.xemu_drive.before.take();
        let before = xemu.then(|| noted.unwrap_or_else(|| self.read_drive_before_choice()));
        // Test builds never write the player's settings files.
        #[cfg(not(test))]
        self.emulator_setup_overrides.set_executable(emulator, path);
        #[cfg(test)]
        if emulator.supports_executable_override() {
            self.emulator_setup_overrides
                .set_executable_in_memory(emulator, path);
        }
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
            let name = other_xemu_name(other);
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
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};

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
                programs: vec!["/old/xemu".into()],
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

    /// The owner's Xbox setup in a scratch folder: xemu-kvm with the native
    /// settings and the Flatpak with its own, each naming its own (fake)
    /// drive. Nothing is started; only settings files are read.
    struct Xbox {
        _temp: tempfile::TempDir,
        roots: archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
        kvm: PathBuf,
        kvm_drive: PathBuf,
        flatpak_drive: PathBuf,
    }

    fn xbox() -> Xbox {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().unwrap();
        let home = temp.path().join("home");
        let kvm = home.join("Applications/xemu-kvm");
        std::fs::create_dir_all(kvm.parent().unwrap()).unwrap();
        std::fs::write(&kvm, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&kvm, std::fs::Permissions::from_mode(0o755)).unwrap();
        let native = home.join(".local/share/xemu/xemu");
        let flatpak = home.join(".var/app/app.xemu.xemu/data/xemu/xemu");
        let (kvm_drive, flatpak_drive) = (
            native.join("xbox_hdd.qcow2"),
            flatpak.join("xbox_hdd.qcow2"),
        );
        for (folder, drive) in [(&native, &kvm_drive), (&flatpak, &flatpak_drive)] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(drive, b"drive").unwrap();
            std::fs::write(
                folder.join("xemu.toml"),
                format!("[sys.files]\nhdd_path = '{}'\n", drive.display()),
            )
            .unwrap();
        }
        std::fs::create_dir_all(home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
        let roots = archivefs_core::patch_manager::XemuProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            candidate_executables: Vec::new(),
            once: None,
            known_version_outputs: std::collections::BTreeMap::new(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        Xbox {
            _temp: temp,
            roots,
            kvm,
            kvm_drive,
            flatpak_drive,
        }
    }

    /// "Use this installation" or Browse for xemu-kvm, as the callers do it:
    /// the drive is noted, the new choice saved, then `choose_program`.
    /// What the page says afterwards.
    fn choose_kvm(xbox: &Xbox, earlier: Option<Choice>, note: bool) -> String {
        set_in_memory_for_test("xemu", earlier);
        let mut state = EmulatorReadinessState::default();
        state.xemu_drive.test_roots = Some(xbox.roots.clone());
        if note {
            state.note_xemu_drive_before_choice("xemu");
        }
        set_in_memory_for_test(
            "xemu",
            Some(Choice::Path {
                path: xbox.kvm.clone(),
            }),
        );
        state.installation_choice_changed("xemu");
        state.choose_program(OverridableEmulator::Xemu, Some(xbox.kvm.clone()));
        set_in_memory_for_test("xemu", None);
        state.xemu_drive.changed.clone().unwrap_or_default()
    }

    /// Moving Play to xemu-kvm names the drive Play really used before: a
    /// chosen Flatpak's drive, named beside the new one (never "stay where
    /// they were"); with nothing chosen, whichever xemu Play itself picked
    /// then. Also when the drive was not noted first: the program setting
    /// alone is read then, never the choice that is already the new one.
    #[test]
    fn moving_play_to_xemu_kvm_names_the_flatpak_drive_as_before() {
        let xbox = xbox();
        let flatpak = Choice::Flatpak {
            app_id: "app.xemu.xemu".into(),
        };
        let honest = format!(
            "This changed where Xbox saves are kept. Before: {}. Now: {}.",
            xbox.flatpak_drive.display(),
            xbox.kvm_drive.display()
        );
        // A Flatpak launcher that can start (set for this test, so every
        // computer gives the same answer).
        let launcher = xbox._temp.path().join("bin/flatpak");
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, b"#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher));
        // A chosen Flatpak: the drive before is the Flatpak's, named as such.
        let said = choose_kvm(&xbox, Some(flatpak), true);
        assert!(said.starts_with(&honest), "flatpak chosen: {said}");
        assert!(!said.contains("stay where they were"), "{said}");
        // Nothing chosen and two xemus that can start: Play used to prefer the
        // Flatpak; it now asks (owner rule 2026-12-22), so there was no drive
        // Play itself used before. The honest words say so and never claim
        // the saves stay, and never name the Flatpak's drive as "before".
        for note in [true, false] {
            let said = choose_kvm(&xbox, None, note);
            assert!(
                said.starts_with(&format!(
                    "This changed where Xbox saves are kept. Before: no drive that could be read. Now: {}.",
                    xbox.kvm_drive.display()
                )),
                "nothing chosen, two xemus, noted {note}: {said}"
            );
            assert!(!said.contains("stay where they were"), "{said}");
        }
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(
            xbox._temp.path().join("no/flatpak"),
        ));
        for note in [true, false] {
            let said = choose_kvm(&xbox, None, note);
            assert_eq!(
                said, "Xbox saves stay where they were: both use the same virtual hard drive.",
                "nothing chosen, no Flatpak launcher, noted {note}"
            );
        }
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
    }
}
