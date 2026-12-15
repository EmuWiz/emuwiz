//! A finder session with the Flatpak RetroArch (owner 2026-12-13).
//!
//! The program is named by its own file inside the Flatpak installation,
//! `<installation>/app/<id>/<arch>/<branch>/<commit>/files/bin/retroarch`.
//! That path says which application and which exact build it is, and its hash
//! is the hash of what runs. It is started with the standalone emulators'
//! isolated launcher ([`FlatpakApp`]): the session's scratch folder is its
//! home, only that folder is granted, and a check inside the same sandbox
//! proves both before RetroArch starts.
//!
//! The sandbox cannot see the player's cores, so the core and its
//! information file are copied into scratch; the originals are only read.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::cheat_finder::standalone::flatpak::{Devices, FlatpakApp};
use crate::cheat_finder::standalone::{LaunchPlan, proven};
use crate::cheat_finder::verified_builds::{flatpak_system_dir, installed_flatpak};
use crate::emulator_environment::retroarch::FLATPAK_APP_ID;

/// The folder in scratch that holds the copied core.
pub(super) const CORE_DIR: &str = "core";

/// The Flatpak RetroArch a program path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatpakRetroArch {
    installation: PathBuf,
    commit: String,
    files: PathBuf,
}

impl FlatpakRetroArch {
    /// `None`: `program` is not a deployed Flatpak RetroArch.
    pub fn of(program: &Path) -> Option<Self> {
        let files = program
            .strip_prefix("/")
            .ok()
            .and(program.parent()?.parent())?;
        let commit_dir = files.parent()?;
        let app = commit_dir.parent()?.parent()?.parent()?;
        let commit = commit_dir.file_name()?.to_str()?;
        (program.ends_with("files/bin/retroarch")
            && app.file_name() == Some(OsStr::new(FLATPAK_APP_ID))
            && app.parent()?.file_name() == Some(OsStr::new("app"))
            && commit.len() == 64
            && commit.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| {
            Some(Self {
                installation: app.parent()?.parent()?.to_path_buf(),
                commit: commit.to_string(),
                files: files.to_path_buf(),
            })
        })?
    }

    /// RetroArch's core information files in this build.
    pub(super) fn info_dir(&self) -> PathBuf {
        self.files.join("share/libretro/info")
    }

    /// How to start it with `arguments`, seeing only `scratch`.
    pub(super) fn plan(
        &self,
        scratch: &Path,
        arguments: Vec<OsString>,
        path: &OsStr,
        home: Option<&Path>,
        has_display: bool,
    ) -> Result<LaunchPlan, String> {
        let flatpak = std::env::split_paths(path)
            .map(|dir| dir.join("flatpak"))
            .find(|p| p.is_absolute() && p.is_file())
            .ok_or("the flatpak program was not found")?;
        FlatpakApp {
            flatpak,
            user_dir: self.installation.clone(),
            system: self.installation == flatpak_system_dir(),
            app_id: FLATPAK_APP_ID.into(),
            commit: Some(self.commit.clone()),
            read_write: vec![scratch.to_path_buf()],
            read_only: Vec::new(),
            // The player's controller, as in a native session.
            devices: Devices::AsInstalled,
            must_not_write: home
                .map(|h| h.join(".var/app").join(FLATPAK_APP_ID))
                .into_iter()
                .collect(),
            // Qt stops the program when it finds no display at all.
            inside_environment: if has_display {
                Vec::new()
            } else {
                vec![("QT_QPA_PLATFORM".into(), "offscreen".into())]
            },
            extra_options: Vec::new(),
        }
        .plan(scratch, arguments, Vec::new())
    }

    /// Runs the launcher's proof. `Err`: nothing may be started.
    pub(super) fn prove(
        plan: &LaunchPlan,
        environment: &[(OsString, OsString)],
        scratch: &Path,
    ) -> Result<(), String> {
        let preflight = plan
            .preflight
            .as_ref()
            .ok_or("the Flatpak launch has no check of its own")?;
        proven(&plan.program, preflight, environment, scratch)
    }
}

/// RetroArch's own program for a launch command's `executable`: the deployed
/// file when that is the `flatpak` command, else the executable itself.
pub fn own_program(executable: &Path) -> Result<PathBuf, String> {
    if executable.file_name() != Some(OsStr::new("flatpak")) {
        return Ok(executable.to_path_buf());
    }
    let user = std::env::var_os("FLATPAK_USER_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share/flatpak")))
        .ok_or("HOME is not set")?;
    let system = flatpak_system_dir();
    let (_, in_system) = installed_flatpak(&user, &system, FLATPAK_APP_ID)?;
    let folder = if in_system { system } else { user };
    let program = folder
        .join("app")
        .join(FLATPAK_APP_ID)
        .join("current/active/files/bin/retroarch");
    std::fs::canonicalize(&program).map_err(|e| format!("{}: {e}", program.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_deployed_flatpak_retroarch_is_one() {
        let commit = "9c".repeat(32);
        let at = |app: &str, commit: &str, end: &str| {
            PathBuf::from(format!(
                "/home/p/.local/share/flatpak/app/{app}/x86_64/stable/{commit}/files/{end}"
            ))
        };
        let found = FlatpakRetroArch::of(&at(FLATPAK_APP_ID, &commit, "bin/retroarch")).unwrap();
        assert_eq!(
            found.installation,
            Path::new("/home/p/.local/share/flatpak")
        );
        assert_eq!(found.commit, commit);
        assert!(found.info_dir().ends_with("files/share/libretro/info"));
        for other in [
            PathBuf::from("/usr/bin/retroarch"),
            PathBuf::from("/usr/bin/flatpak"),
            at("org.other.App", &commit, "bin/retroarch"),
            at(FLATPAK_APP_ID, "active", "bin/retroarch"),
            at(FLATPAK_APP_ID, &commit, "bin/retroarch-cg2glsl"),
        ] {
            assert_eq!(FlatpakRetroArch::of(&other), None, "{}", other.display());
        }
        assert_eq!(
            own_program(Path::new("/usr/bin/retroarch")).unwrap(),
            Path::new("/usr/bin/retroarch")
        );
    }

    #[test]
    fn it_sees_only_the_session_and_runs_the_named_build() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("flatpak"), "").unwrap();
        let commit = "ab".repeat(32);
        let app = FlatpakRetroArch::of(Path::new(&format!(
            "/opt/fp/app/{FLATPAK_APP_ID}/x86_64/stable/{commit}/files/bin/retroarch"
        )))
        .unwrap();
        let scratch = Path::new("/s/scratch");
        let plan = app
            .plan(
                scratch,
                vec!["--config".into()],
                tmp.path().as_os_str(),
                Some(Path::new("/home/p")),
                false,
            )
            .unwrap();
        let text: Vec<String> = plan
            .arguments
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for needed in [
            format!("--commit={commit}"),
            "--nofilesystem=host:reset".into(),
            "--unshare=network".into(),
            "--filesystem=/s/scratch".into(),
            "--env=QT_QPA_PLATFORM=offscreen".into(),
        ] {
            assert!(text.contains(&needed), "{needed} in {text:?}");
        }
        assert_eq!(
            text.iter()
                .filter(|a| a.starts_with("--filesystem"))
                .count(),
            1
        );
        assert_eq!(text[text.len() - 2..], [FLATPAK_APP_ID, "--config"]);
        assert!(plan.preflight.is_some(), "proved before it starts");
    }
}
