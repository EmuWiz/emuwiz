//! Explore for arcade games: carries out a discovery's checked steps
//! ([`ActivationStep`]) in a disposable session of the player's own MAME.
//!
//! - The steps are written as plain numbered lines into the session folder and
//!   performed by one fixed script that ships with EmuWiz
//!   (`explore_player.lua`). A discovery can never bring its own script.
//! - MAME reads the game files only; a "program change" is made to the copy in
//!   MAME's memory, and only over the bytes the discovery says must be there.
//! - Settings, battery memory, states and pictures all live in the session
//!   folder; the player's own MAME settings and saves are not used.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::arcade_mame_routing::{VerifyProblemKind, VerifyReport, rompath_argument};
use crate::patch_manager::{ActivationStep, EXPLORE_MAME, KnownLaunch};
use crate::research_launch::{Prepared, Refusal, new_session_folder};

const PLAYER: &str = include_str!("research_launch_mame/explore_player.lua");
const RESULT: &str = "explore-result.txt";

pub struct MameExplore<'a> {
    pub launch: &'a KnownLaunch,
    /// The player's own MAME program.
    pub executable: &'a Path,
    /// The version it reports (`0.264`).
    pub version: &'a str,
    /// The player's copy of the game: its set folder or archive.
    pub set: &'a Path,
    pub extra_rompaths: &'a [PathBuf],
    pub scratch_parent: &'a Path,
    pub passthrough_env: Vec<(OsString, OsString)>,
}

/// One step as the line the player script reads.
fn line(step: &ActivationStep) -> String {
    let or_dash = |v: &Option<u32>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
    match step {
        ActivationStep::Switch {
            port, mask, value, ..
        } => format!("switch|{port}|{mask}|{value}"),
        ActivationStep::Press {
            at,
            frames,
            port,
            mask,
            ..
        } => format!("press|{at}|{frames}|{port}|{mask}"),
        ActivationStep::Write {
            first,
            last,
            area,
            address,
            width,
            value,
            expect,
            below,
        } => format!(
            "write|{first}|{last}|{area}|{address}|{width}|{value}|{}|{}",
            or_dash(expect),
            or_dash(below)
        ),
        ActivationStep::Restart { at } => format!("restart|{at}"),
    }
}

/// Checks the recipe and the game copy's name, then builds
/// the session and the command that starts it. Starts nothing. Whether the
/// copy is complete and exact is MAME's own verdict, asked by the caller.
pub fn prepare(request: &MameExplore<'_>) -> Result<Prepared, Refusal> {
    use std::os::unix::fs::DirBuilderExt;
    let launch = request.launch;
    launch.validate().map_err(Refusal::Launch)?;
    let Some(method) = launch.activation().filter(|_| launch.core == EXPLORE_MAME) else {
        return Err(Refusal::UnsupportedCore(launch.core.clone()));
    };
    let name =
        |part: Option<&std::ffi::OsStr>| part.and_then(|s| s.to_str()) == Some(&launch.machine);
    if !name(request.set.file_name()) && !name(request.set.file_stem()) {
        return Err(Refusal::Setting(format!(
            "it was made for the MAME set {}, and this copy is {}.",
            launch.machine,
            request
                .set
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        )));
    }
    let parent = request
        .set
        .parent()
        .ok_or_else(|| Refusal::RomUnreadable("its folder is not known".into()))?;

    let scratch = new_session_folder(request.scratch_parent);
    let make = |path: &Path| {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))
    };
    make(&scratch)?;
    let folders = [
        ("-cfg_directory", "cfg"),
        ("-nvram_directory", "nvram"),
        ("-snapshot_directory", "snap"),
        ("-diff_directory", "diff"),
        ("-state_directory", "states"),
        ("-input_directory", "input"),
        ("-comment_directory", "comments"),
        ("-homepath", "home"),
    ];
    for (_, folder) in folders {
        make(&scratch.join(folder))?;
    }
    let write = |name: &str, text: &str| {
        let path = scratch.join(name);
        std::fs::write(&path, text)
            .map(|()| path.clone())
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))
    };
    let steps: String = method.actions.iter().map(|s| line(s) + "\n").collect();
    write("explore-steps.txt", &steps)?;
    let player = write("explore_player.lua", PLAYER)?;

    let mut args: Vec<OsString> = vec![
        launch.machine.clone().into(),
        // No settings file of the player's is read; every folder is named.
        "-noreadconfig".into(),
        "-rompath".into(),
        rompath_argument(parent, request.extra_rompaths),
    ];
    for (option, folder) in folders {
        args.push(option.into());
        args.push(scratch.join(folder).into_os_string());
    }
    args.extend(["-window", "-skip_gameinfo", "-autoboot_delay", "0"].map(OsString::from));
    args.push("-autoboot_script".into());
    args.push(player.into_os_string());

    let mut env = request.passthrough_env.clone();
    if env.iter().any(|(k, _)| k == "EMUWIZ_EXPLORE_NO_INPUT") {
        args.push("-nojoystick".into());
    }
    env.retain(|(k, _)| k != "EMUWIZ_EXPLORE_NO_INPUT");
    let home = scratch.join("home");
    for (key, sub) in [
        ("HOME", ""),
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        env.push((key.into(), home.join(sub).into_os_string()));
    }
    env.push((
        "EMUWIZ_EXPLORE_FOLDER".into(),
        scratch.clone().into_os_string(),
    ));

    let mut instructions = vec![
        "EmuWiz presses the buttons for you at first. Wait until the message says the controls \
         are yours."
            .to_string(),
        "MAME may first show a warning about the game. Press any key and EmuWiz carries on."
            .to_string(),
    ];
    // Another version may time things differently. Nothing of the player's is
    // at risk in a disposable session, and program changes are still checked,
    // so it starts and says so.
    if request.version != launch.core_version {
        instructions.push(format!(
            "This was tested with MAME {}. Yours is {}, so it may not open the same way.",
            launch.core_version, request.version
        ));
    }
    instructions.extend(launch.steps.iter().cloned());
    instructions.push(
        "This session has its own settings and battery memory. Your games and saves are not \
         changed, and everything is deleted when you close it."
            .into(),
    );
    Ok(Prepared {
        scratch,
        program: request.executable.to_path_buf(),
        args,
        env,
        instructions,
    })
}

/// Why MAME's own check says the copy is not exactly the tested one. MAME
/// lets some wrong dumps play with a notice; a hidden feature's recipe is only
/// used on the exact files. Files no dump exists for, or that only another
/// BIOS version uses, are not a difference.
#[must_use]
pub fn not_exact(verify: &VerifyReport) -> Option<String> {
    let differing: Vec<&str> = verify
        .problems
        .iter()
        .filter(|p| match &p.kind {
            VerifyProblemKind::IncorrectLength | VerifyProblemKind::IncorrectChecksum => true,
            // "Needs redump" is the very file MAME expects, marked as an
            // imperfect dump of the chip: the tested copy has it too.
            VerifyProblemKind::Other(status) => !status.starts_with("NEEDS REDUMP"),
            VerifyProblemKind::NotFound { .. } | VerifyProblemKind::NotFoundNoGoodDump => false,
        })
        .map(|p| p.file.as_str())
        .collect();
    (!differing.is_empty()).then(|| {
        format!(
            "MAME says these files in your copy differ from the exact set: {}. Explore will \
             not switch a hidden feature on over them.",
            differing.join(", ")
        )
    })
}

/// Why the player script stopped the session, if it did.
#[must_use]
pub fn stopped_because(scratch: &Path) -> Option<String> {
    let text = std::fs::read_to_string(scratch.join(RESULT)).ok()?;
    let why = text.strip_prefix("refused\n")?.trim();
    Some(format!(
        "EmuWiz stopped, because this game is not exactly the one the discovery was made on: {why}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> KnownLaunch {
        serde_json::from_str(
            r#"{"core":"mame","core_version":"0.264","machine":"guardian","steps":["Stick moves"],
              "methods":[{"actions":[
                {"do":"switch","port":":DSW1","mask":4,"value":0},{"do":"restart","at":2},
                {"do":"press","at":10,"frames":6,"port":":IN0","mask":1024},
                {"do":"write","first":300,"last":216000,"area":"memory","address":1113728,"width":2,"value":65535,"below":12582912},
                {"do":"write","first":9,"last":9,"area":":maincpu","address":112462,"width":2,"value":20081,"expect":17004}]}]}"#,
        )
        .unwrap()
    }

    fn explore(set: &Path, version: &str, parent: &Path) -> Result<Prepared, Refusal> {
        prepare(&MameExplore {
            launch: &launch(),
            executable: Path::new("/usr/games/mame"),
            version,
            set,
            extra_rompaths: &[],
            scratch_parent: parent,
            passthrough_env: vec![("DISPLAY".into(), ":9".into())],
        })
    }

    #[test]
    fn a_session_names_only_its_own_folders_and_carries_the_steps_as_data() {
        let dir = tempfile::tempdir().unwrap();
        let set = dir.path().join("roms/guardian");
        std::fs::create_dir_all(&set).unwrap();
        let ready = explore(&set, "0.264", dir.path()).unwrap();
        let steps = std::fs::read_to_string(ready.scratch.join("explore-steps.txt")).unwrap();
        assert_eq!(
            steps,
            "switch|:DSW1|4|0\nrestart|2\npress|10|6|:IN0|1024\n\
             write|300|216000|memory|1113728|2|65535|-|12582912\n\
             write|9|9|:maincpu|112462|2|20081|17004|-\n"
        );
        assert_eq!(ready.args[0], "guardian");
        assert!(ready.args.contains(&"-noreadconfig".into()));
        for pair in ready.args.windows(2) {
            let option = pair[0].to_string_lossy();
            if option.ends_with("_directory") || option == "-homepath" {
                assert!(Path::new(&pair[1]).starts_with(&ready.scratch), "{option}");
            }
        }
        for (key, value) in &ready.env {
            if key == "HOME" || key.to_string_lossy().starts_with("XDG_") {
                assert!(Path::new(value).starts_with(&ready.scratch), "{key:?}");
            }
        }
        assert_eq!(std::fs::read_dir(&set).unwrap().count(), 0);
    }

    #[test]
    fn another_set_is_refused_before_anything_is_made_and_another_mame_is_only_mentioned() {
        let dir = tempfile::tempdir().unwrap();
        let before = || std::fs::read_dir(dir.path()).unwrap().count();
        let other = explore(&dir.path().join("guardianj"), "0.264", dir.path()).unwrap_err();
        assert!(other.explain().contains("guardianj"), "{other:?}");
        assert_eq!(before(), 0);
        let set = dir.path().join("guardian.zip");
        let newer = explore(&set, "0.270", dir.path()).unwrap();
        assert!(newer.instructions.iter().any(|l| l.contains("0.270")));
        let same = explore(&set, "0.264", dir.path()).unwrap();
        assert!(!same.instructions.iter().any(|l| l.contains("0.264")));
    }

    #[test]
    fn a_wrong_dump_is_not_exact_but_a_missing_dump_nobody_has_is() {
        use crate::arcade_mame_routing::{VerifyProblem, VerifyState};
        let report = |kind| VerifyReport {
            state: VerifyState::Bad,
            problems: vec![VerifyProblem {
                file: "bm05.4k".into(),
                is_disk: false,
                size: Some(1),
                kind,
            }],
        };
        for wrong in [
            VerifyProblemKind::IncorrectChecksum,
            VerifyProblemKind::IncorrectLength,
        ] {
            assert!(not_exact(&report(wrong)).unwrap().contains("bm05.4k"));
        }
        assert!(not_exact(&report(VerifyProblemKind::NotFoundNoGoodDump)).is_none());
        let redump = VerifyProblemKind::Other("NEEDS REDUMP".into());
        assert!(not_exact(&report(redump)).is_none());
        let unknown = VerifyProblemKind::Other("SOMETHING NEW".into());
        assert!(not_exact(&report(unknown)).is_some());
    }

    #[test]
    fn a_stopped_session_says_why_and_a_good_one_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(stopped_because(dir.path()).is_none());
        std::fs::write(dir.path().join(RESULT), "ready\n\n").unwrap();
        assert!(stopped_because(dir.path()).is_none());
        std::fs::write(
            dir.path().join(RESULT),
            "refused\nat 1b74e this copy has 0\n",
        )
        .unwrap();
        assert!(stopped_because(dir.path()).unwrap().contains("1b74e"));
    }
}
