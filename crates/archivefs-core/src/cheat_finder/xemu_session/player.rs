//! Starting a Cheat Finder session on the player's own xemu, from a game
//! file alone: the one way in for the command line and for Blue.
//!
//! Uses the xemu the player chose, or the only one there is; the Flatpak is
//! never chosen for them (owner 2026-12-22: each xemu has its own hard disk
//! and saves). Reads which firmware and hard disk their settings name,
//! and starts the session on copies and over the hard disk without ever
//! writing it. Refusals are worded for a player: no terminal commands.

use std::path::PathBuf;

use super::super::disc_key;
use super::super::finder::StartFailure;
use super::super::kept_log::default_kept_logs_dir;
use super::super::profiles::{self, XEMU_PROFILE_ID};
use super::super::standalone::flatpak::Devices;
use super::super::standalone::run::{StandaloneArgs, StandaloneRun};
use super::super::standalone::{Environment, SaveChoice, Waits};
use super::super::verified_builds::installed_flatpak_commit;
use super::super::xemu_backend::RETAIL_RAM;
use super::{APP_ID, QemuImg, SILENT, XemuEmulator, XemuFiles, XemuFlatpak};
use crate::patch_manager::{
    XemuGameRequest, XemuInstallationType, XemuProfile, XemuProfileDiscoveryRoots,
    XemuSystemFileKind, discover_xemu_profiles, inspect_xemu_game,
};

/// What the player chose for a session on xemu.
#[derive(Debug, Clone, Default)]
pub struct XemuStart {
    /// A fresh game (the blank hard disk) or the player's own saves.
    pub fresh: bool,
    /// Search without the frame counter's help.
    pub blind: bool,
    /// Hide every device from xemu, render in software and bind the
    /// keyboard: for a session on a test display.
    pub test_display: bool,
    /// The player's xemu settings file, when not the one EmuWiz finds.
    pub config: Option<PathBuf>,
    /// The older xemu program setting: a choice when none is saved, so a
    /// session names the same program as Play (the owner's xemu-kvm beside
    /// another xemu in one settings folder).
    pub program_setting: Option<PathBuf>,
    /// EmuWiz-managed xemu programs: candidates, never a choice.
    pub managed: Vec<PathBuf>,
    /// The xemu setup Play remembers.
    pub remembered: Option<String>,
    /// The player's saved emulator choices. `None`: not loaded (nothing is
    /// known, so nothing starts); `Err`: the file cannot be read (nothing
    /// starts either); `Ok`: what is saved, by the same precedence the game's
    /// card uses (a game's own choice above the system's).
    pub saved_choices: Option<Result<Vec<crate::launch::launch_choice::LaunchPreference>, String>>,
}

/// The xemu setup the saved choices name for the Xbox game with this title
/// ID, by the card's own precedence (`effective_choice`: the game's own
/// choice, including one saved under an earlier key of the same disc, then
/// the system's). `Err` when the choices were not loaded or cannot be read:
/// that is not "nothing chosen".
///
/// # Errors
/// The reason nothing may be started.
pub fn xemu_choice_from_saved(
    saved: &Option<Result<Vec<crate::launch::launch_choice::LaunchPreference>, String>>,
    title_id: &str,
) -> Result<Option<String>, String> {
    let preferences = match saved {
        None => {
            return Err(
                "EmuWiz has not loaded your saved emulator choices yet, so it cannot \
                        tell which xemu you chose. Nothing was started; try again in a moment."
                    .into(),
            );
        }
        Some(Err(why)) => {
            return Err(format!(
                "EmuWiz could not read your saved emulator choices ({why}), so it will not \
                 guess which xemu to start. Nothing was started."
            ));
        }
        Some(Ok(all)) => all,
    };
    let chosen = crate::launch::launch_choice::effective_choice(
        crate::launch::XEMU_SUPPORTED_PLATFORM_ID,
        Some(title_id),
        crate::launch::launch_choice::LaunchChoiceInputs {
            once: None,
            preferences: Ok(preferences),
        },
    )?;
    Ok(chosen.and_then(|(_, option)| option.strip_prefix("standalone/xemu/").map(str::to_owned)))
}

/// The Xbox title ID of a disc, read from the disc itself (bounded, nothing
/// started), or `None` when it cannot be confirmed.
#[must_use]
pub fn disc_title_id(content: &std::path::Path) -> Option<String> {
    crate::game_identity::inspect_catalogued_game_identity_in_roots_with_budget(
        content,
        Some("xbox"),
        &crate::safe_read::TrustedRoots::none(),
        disc_key::BUDGET,
    )
    .verified_xbox_title_id()
    .map(str::to_owned)
}

fn refusal(reason: impl Into<String>) -> StartFailure {
    StartFailure {
        reason: reason.into(),
        closing: None,
        diagnostics: None,
        kept_log: None,
    }
}

fn file_name(kind: XemuSystemFileKind) -> &'static str {
    match kind {
        XemuSystemFileKind::McpxBootRom => "MCPX boot ROM",
        XemuSystemFileKind::FlashBios => "BIOS (flash ROM)",
        XemuSystemFileKind::Eeprom => "EEPROM",
        XemuSystemFileKind::HddImage => "hard disk",
        XemuSystemFileKind::DvdImage => "game disc",
    }
}

/// The xemu a session uses. Without a choice it is only ever the single one
/// there is, and never the Flatpak: another program EmuWiz cannot see may be
/// the one Play starts, with other saves.
fn pick<'a>(
    profiles: &'a [XemuProfile],
    config: Option<&PathBuf>,
) -> Result<&'a XemuProfile, String> {
    let usable = |p: &&XemuProfile| p.eligible;
    if let Some(config) = config {
        return profiles
            .iter()
            .filter(usable)
            .find(|p| &p.config_path == config)
            .ok_or_else(|| {
                format!(
                    "The xemu you chose cannot be used now (its settings file is {}). Nothing \
                     was started, and EmuWiz did not switch to another xemu, because its saves \
                     would be different",
                    config.display()
                )
            });
    }
    let mut found = profiles.iter().filter(usable);
    match (found.next(), found.next()) {
        (Some(only), None) if only.installation_type != XemuInstallationType::FlatpakUser => {
            Ok(only)
        }
        (Some(_), _) => Err(
            "Choose which xemu to use first. Each one has its own hard disk and saves, so \
             EmuWiz does not choose for you. Nothing was started"
                .into(),
        ),
        (None, _) => Err(
            "EmuWiz found no xemu it can use. Install xemu, start it once so that it makes its \
             settings, then try again"
                .into(),
        ),
    }
}

/// The xemu a session uses: with a copy chosen in Emulator Setup, exactly
/// the one Play starts (`play`, from
/// [`crate::launch::play_installation::xemu_chosen_copy`]), with its own
/// settings, hard disk and EEPROM, or a refusal saying why; otherwise
/// [`pick`] among `found()`.
fn session_copy(
    play: Option<Result<XemuProfile, String>>,
    found: impl FnOnce() -> Vec<XemuProfile>,
    config: Option<&PathBuf>,
) -> Result<XemuProfile, String> {
    match play {
        Some(Ok(copy)) if config.is_none_or(|config| *config == copy.config_path) => Ok(copy),
        Some(Ok(copy)) => Err(format!(
            "Play uses the xemu whose settings file is {}, chosen in Emulator Setup, not the \
             one this session asked for. Nothing was started; check again, or choose another \
             copy in Emulator Setup",
            copy.config_path.display()
        )),
        Some(Err(why)) => Err(format!(
            "Play can't use the xemu chosen in Emulator Setup: {why}. Nothing was started, and \
             EmuWiz did not switch to another xemu, because its saves would be different. Open \
             Emulator Setup to fix it or choose another copy"
        )),
        None => pick(&found(), config).cloned(),
    }
}

/// The program for the player's own xemu: the one chosen in EmuWiz, else the
/// only one there is. Two that share one settings file are never told apart
/// by a guess (`xemu-kvm` beside the ordinary `xemu`).
#[cfg(test)]
use crate::patch_manager::XemuExecutable;

#[cfg(test)]
fn program(profile: &XemuProfile) -> Result<PathBuf, String> {
    let chosen = |e: &&XemuExecutable| e.installation_type == XemuInstallationType::Explicit;
    let all = &profile.executable_candidates;
    let only = |found: Vec<&XemuExecutable>| match found[..] {
        [one] => Some(one.path.clone()),
        _ => None,
    };
    only(all.iter().filter(chosen).collect())
        .or_else(|| only(all.iter().collect()))
        .ok_or_else(|| {
            if all.is_empty() {
                "EmuWiz found your xemu settings but not the xemu program. Choose it in Emulator \
                 Setup, then try again. Nothing was started"
            } else {
                "There is more than one xemu program here. Choose the one you play with in \
                 Emulator Setup, then try again. Nothing was started"
            }
            .into()
        })
}

/// Starts a Cheat Finder session for `content` on the player's xemu.
/// `parent` is where the session's own folder is made.
pub fn start_for_player(
    content: PathBuf,
    parent: PathBuf,
    options: &XemuStart,
) -> Result<StandaloneRun<XemuEmulator>, StartFailure> {
    let profile = profiles::by_id(XEMU_PROFILE_ID)
        .ok_or_else(|| refusal("Cheat Finder has no Xbox support in this version of EmuWiz"))?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| refusal("EmuWiz could not find your home folder"))?;
    // The game must be a verified Xbox disc: xemu must then hold exactly
    // this title before anything is searched or changed. Bounded: the
    // disc's directory and executable header, never the whole image.
    let identity = crate::game_identity::inspect_catalogued_game_identity_in_roots_with_budget(
        &content,
        Some("xbox"),
        &crate::safe_read::TrustedRoots::none(),
        disc_key::BUDGET,
    );
    let title_id = identity
        .verified_xbox_title_id()
        .and_then(|id| u32::from_str_radix(id, 16).ok())
        .ok_or_else(|| {
            refusal(
                "EmuWiz could not confirm which Xbox game this file is, so Cheat Finder cannot \
                 make sure xemu is running the same game. Nothing was started",
            )
        })?;
    let mut roots = XemuProfileDiscoveryRoots::from_environment().map_err(|_| {
        refusal("EmuWiz could not work out where xemu keeps its settings on this computer")
    })?;
    // The same decision as Play: the saved choice (read by the roots), else
    // the older program setting; a managed copy is one more candidate.
    if crate::emulator_install_choice::get("xemu").is_none()
        && crate::emulator_install_choice::choices_unreadable().is_none()
    {
        match &options.program_setting {
            Some(program) => roots.explicit_executables = vec![program.clone()],
            None => roots.candidate_executables = options.managed.clone(),
        }
    }
    // ONE decision for Play and this session (`decide_xemu`): the xemu Play
    // would start, or nothing starts and the reason is said.
    let choice = xemu_choice_from_saved(
        &options.saved_choices,
        identity.verified_xbox_title_id().unwrap_or_default(),
    )
    .map_err(refusal)?;
    let (play_profile, play_program) = match crate::launch::decide_xemu(
        &roots,
        crate::launch::XemuDecisionInputs {
            choice_profile: choice.as_deref(),
            remembered: options.remembered.as_deref(),
        },
    ) {
        crate::launch::XemuDecision::Start {
            profile_id,
            program,
        } => (profile_id, program),
        crate::launch::XemuDecision::Ask(words) => {
            return Err(refusal(format!("{words}. Nothing was started")));
        }
        crate::launch::XemuDecision::CannotStart { reason, .. } => {
            return Err(refusal(format!(
                "Play can't use an xemu now: {reason}. Nothing was started, and EmuWiz did \
                 not switch to another xemu, because its saves would be different"
            )));
        }
    };
    let decided = crate::launch::roots_for_start(&roots, &play_profile, &play_program);
    let play_copy = discover_xemu_profiles(&decided)
        .profiles
        .into_iter()
        .find(|profile| profile.profile_id == play_profile)
        .ok_or_else(|| refusal("the xemu Play would start can't be found now"))?;
    let chosen =
        session_copy(Some(Ok(play_copy)), Vec::new, options.config.as_ref()).map_err(refusal)?;
    let chosen = &chosen;
    let inspected = inspect_xemu_game(chosen, &XemuGameRequest::default());
    let file = |kind: XemuSystemFileKind| {
        inspected
            .config
            .system_files
            .iter()
            .find(|f| f.kind == kind)
            .and_then(|f| f.configured_path.clone())
            .ok_or_else(|| {
                refusal(format!(
                    "Your xemu settings do not name the {} file. Choose it in xemu's own \
                     Settings, under System, then try again",
                    file_name(kind)
                ))
            })
    };
    let files = XemuFiles {
        bootrom: file(XemuSystemFileKind::McpxBootRom)?,
        flashrom: file(XemuSystemFileKind::FlashBios)?,
        eeprom: file(XemuSystemFileKind::Eeprom)?,
        hard_disk: file(XemuSystemFileKind::HddImage)?,
    };
    let executable = if chosen.installation_type == XemuInstallationType::FlatpakUser {
        // The Flatpak is started through `flatpak`, set below.
        PathBuf::from("/usr/bin/xemu")
    } else {
        play_program
    };
    let mut emulator = XemuEmulator::new(executable, files, RETAIL_RAM, title_id);
    if chosen.installation_type == XemuInstallationType::FlatpakUser {
        // Flatpak's own variable first, as `flatpak` itself reads it.
        let user_dir = std::env::var_os("FLATPAK_USER_DIR")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .unwrap_or_else(|| home.join(".local/share/flatpak"));
        let commit = installed_flatpak_commit(&user_dir, APP_ID).map_err(|_| {
            refusal(
                "EmuWiz could not tell which version of the xemu Flatpak is installed, so it \
                 was not started",
            )
        })?;
        let mut protect = vec![
            home.join(".var/app").join(APP_ID),
            home.join(".local/share/xemu"),
        ];
        if let Some(folder) = inspected.config.path.parent() {
            protect.push(folder.to_path_buf());
        }
        emulator.flatpak = Some(XemuFlatpak {
            flatpak: PathBuf::from("/usr/bin/flatpak"),
            user_dir,
            commit,
            devices: if options.test_display {
                Devices::GraphicsOnly
            } else {
                Devices::AsInstalled
            },
            protect,
            extra_options: if options.test_display {
                vec![
                    "--env=LIBGL_ALWAYS_SOFTWARE=1".into(),
                    format!("--env={}={}", SILENT.0, SILENT.1).into(),
                ]
            } else {
                Vec::new()
            },
        });
    }
    emulator.keyboard = options.test_display;
    emulator.silent = options.test_display;
    emulator.verified_store = StandaloneRun::<XemuEmulator>::default_store().ok();
    let qemu_img = PathBuf::from("/usr/bin/qemu-img");
    if std::fs::metadata(&qemu_img).is_ok_and(|m| m.is_file()) {
        emulator.disk_tool = Some(Box::new(QemuImg { program: qemu_img }));
    }
    emulator.blank_hard_disk = crate::xemu_blank_hdd::stored_default();
    let run = StandaloneRun::start(
        emulator,
        StandaloneArgs {
            profile,
            scratch_parent: parent,
            content,
            saves: if options.fresh {
                SaveChoice::Fresh
            } else {
                SaveChoice::PlayersCopies
            },
            environment: Environment::from_process(),
            waits: Waits::default(),
            kept_logs: default_kept_logs_dir(),
            store_root: StandaloneRun::<XemuEmulator>::default_store(),
            blind: options.blind,
        },
    )?;
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game's own choice stands above the system's; a game without one
    /// takes the system's; unreadable or unloaded choices are an error, not
    /// "nothing chosen".
    #[test]
    fn a_games_own_xemu_choice_beats_the_systems() {
        use crate::launch::launch_choice::LaunchPreference as P;
        let saved = Some(Ok(vec![
            P::system("Xbox", "standalone/xemu/xemu:/flatpak"),
            P::game("Xbox", "4D530002", "standalone/xemu/xemu:/native"),
        ]));
        assert_eq!(
            xemu_choice_from_saved(&saved, "4D530002"),
            Ok(Some("xemu:/native".into()))
        );
        assert_eq!(
            xemu_choice_from_saved(&saved, "4D530003"),
            Ok(Some("xemu:/flatpak".into()))
        );
        assert_eq!(
            xemu_choice_from_saved(&Some(Ok(Vec::new())), "4D530002"),
            Ok(None)
        );
        assert!(xemu_choice_from_saved(&None, "4D530002").is_err());
        assert!(xemu_choice_from_saved(&Some(Err("bad".into())), "4D530002").is_err());
    }

    /// The owner's rule (2026-12-22): the Flatpak is an alternative, never a
    /// fallback, and an unclear or missing choice starts nothing.
    #[test]
    fn the_flatpak_is_never_chosen_for_the_player() {
        use XemuInstallationType::{FlatpakUser, Native};
        let one = |kind, name: &str, eligible| XemuProfile {
            profile_id: name.into(),
            installation_type: kind,
            scope: crate::patch_manager::XemuProfileScope::User,
            configuration_path: PathBuf::from("/h").join(name),
            config_path: PathBuf::from("/h").join(name).join("xemu.toml"),
            provenance: "test",
            eligible,
            blockers: Vec::new(),
            executable_candidates: Vec::new(),
            once: None,
        };
        let (own, flatpak) = (one(Native, "own", true), one(FlatpakUser, "flat", true));
        let both = [flatpak.clone(), own.clone()];
        let id = |found: Result<&XemuProfile, String>| found.map(|p| p.profile_id.clone());
        assert!(pick(&both, None).is_err());
        assert!(pick(std::slice::from_ref(&flatpak), None).is_err());
        assert_eq!(id(pick(std::slice::from_ref(&own), None)), Ok("own".into()));
        assert_eq!(id(pick(&both, Some(&own.config_path))), Ok("own".into()));
        let asked = id(pick(&both, Some(&flatpak.config_path)));
        assert_eq!(asked, Ok("flat".into()));
        // Their own one is there but cannot be used, or is gone altogether.
        let broken = [flatpak.clone(), one(Native, "own", false)];
        assert!(pick(&broken, None).is_err());
        for left in [&broken[..], std::slice::from_ref(&flatpak)] {
            let why = pick(left, Some(&own.config_path)).unwrap_err();
            assert!(why.contains("did not switch"), "{why}");
        }
        assert!(pick(&[], None).is_err());
    }

    /// With a copy chosen in Emulator Setup the session uses exactly Play's
    /// copy (even the Flatpak, when that is the choice), refuses a page's
    /// stale pick of another one, and refuses with the reason when the
    /// chosen copy cannot be started: never another copy. With no choice
    /// the page's own rule is unchanged.
    #[test]
    fn a_session_uses_the_copy_play_starts_or_refuses() {
        use XemuInstallationType::{FlatpakUser, Native};
        let one = |kind, name: &str| XemuProfile {
            profile_id: name.into(),
            installation_type: kind,
            scope: crate::patch_manager::XemuProfileScope::User,
            configuration_path: PathBuf::from("/h").join(name),
            config_path: PathBuf::from("/h").join(name).join("xemu.toml"),
            provenance: "test",
            eligible: true,
            blockers: Vec::new(),
            executable_candidates: Vec::new(),
            once: None,
        };
        let (own, flatpak) = (one(Native, "own"), one(FlatpakUser, "flat"));
        let both = || vec![own.clone(), flatpak.clone()];
        let never = || -> Vec<XemuProfile> { panic!("Play's copy is not looked up again") };
        // The Flatpak chosen: it is the session's copy, by itself.
        let id = |found: Result<XemuProfile, String>| found.map(|p| p.profile_id);
        assert_eq!(
            id(session_copy(Some(Ok(flatpak.clone())), never, None)),
            Ok("flat".into())
        );
        assert_eq!(
            id(session_copy(
                Some(Ok(flatpak.clone())),
                never,
                Some(&flatpak.config_path)
            )),
            Ok("flat".into())
        );
        // A page still holding the other copy is refused, never followed.
        let stale = session_copy(Some(Ok(flatpak.clone())), never, Some(&own.config_path));
        assert!(
            stale
                .as_ref()
                .is_err_and(|why| why.contains("Emulator Setup")),
            "{stale:?}"
        );
        // The chosen copy is gone: the reason, and nothing else is used.
        let gone = session_copy(
            Some(Err("the xemu you chose can't be found".into())),
            never,
            Some(&own.config_path),
        );
        let why = gone.unwrap_err();
        assert!(
            why.contains("can't be found") && why.contains("did not switch"),
            "{why}"
        );
        // No choice: the page's own rule (the Flatpak is never picked alone).
        assert!(session_copy(None, both, None).is_err());
        assert_eq!(
            id(session_copy(None, both, Some(&own.config_path))),
            Ok("own".into())
        );
    }

    #[test]
    fn the_chosen_program_is_used_and_two_are_never_guessed_between() {
        use XemuInstallationType::{Explicit, Native};
        let with = |programs: &[(&str, XemuInstallationType)]| XemuProfile {
            profile_id: "own".into(),
            installation_type: Native,
            scope: crate::patch_manager::XemuProfileScope::User,
            configuration_path: "/h".into(),
            config_path: "/h/xemu.toml".into(),
            provenance: "test",
            eligible: true,
            blockers: Vec::new(),
            executable_candidates: programs
                .iter()
                .map(|(path, kind)| XemuExecutable {
                    installation_type: *kind,
                    version: None,
                    path: path.into(),
                })
                .collect(),
            once: None,
        };
        let kvm = Ok(PathBuf::from("/b/xemu-kvm"));
        let (plain, own) = (("/b/xemu", Native), ("/b/xemu-kvm", Explicit));
        assert_eq!(program(&with(&[plain, own])), kvm);
        assert_eq!(program(&with(&[("/b/xemu-kvm", Native)])), kvm);
        assert!(program(&with(&[plain, ("/b/xemu-kvm", Native)])).is_err());
        assert!(program(&with(&[])).is_err());
    }

    /// Blue holds the session as `Box<dyn LaneSession + Send>`: xemu's own
    /// part must be sendable. (The whole run is, once the shared run's
    /// keep-progress hook is `Send`: asked of its owner 2026-12-05.)
    #[test]
    fn the_emulator_can_be_handed_to_another_thread() {
        fn is_send<T: Send>() {}
        is_send::<XemuEmulator>();
    }

    fn program_at_path(base: &std::path::Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = base.join("pathdir");
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("xemu");
        std::fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    /// Owner's setup: one xemu settings folder, two programs (xemu-kvm beside
    /// another xemu), only the older program setting. Cheat Finder and Play
    /// name the same program (reviewer A, L1).
    #[test]
    fn with_one_folder_and_two_programs_a_session_and_play_name_the_older_setting() {
        use std::os::unix::fs::PermissionsExt;
        crate::emulator_install_choice::set_in_memory_for_test("xemu", None);
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let folder = home.join(".local/share/xemu/xemu");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("xemu.toml"), b"[sys]\n").unwrap();
        let mut programs = Vec::new();
        for relative in ["Applications/xemu-kvm", ".local/bin/xemu"] {
            let path = home.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            programs.push(path);
        }
        let roots = |setting: Option<PathBuf>| XemuProfileDiscoveryRoots {
            home: home.clone(),
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: setting.into_iter().collect(),
            candidate_executables: Vec::new(),
            once: None,
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        // Nothing set: two programs share the folder; no guess.
        let profile = discover_xemu_profiles(&roots(None))
            .profiles
            .into_iter()
            .find(|p| p.eligible)
            .unwrap();
        assert!(program(&profile).is_err(), "two programs, nothing set");
        // The older setting names xemu-kvm: the session's program, also with
        // another xemu on PATH (the owner's setup): it STARTS, it does not refuse.
        let kvm = programs[0].clone();
        let on_path = program_at_path(temp.path());
        let mut set = roots(Some(kvm.clone()));
        set.path_override = Some(vec![on_path]);
        let chosen = crate::launch::play_installation::xemu_chosen_copy(&set)
            .expect("a set program is a choice")
            .unwrap();
        assert_eq!(program(&chosen).unwrap(), kvm);
        // Play names the same program.
        let (_, play) = crate::launch::xemu_for_disc(&set, None).unwrap();
        assert_eq!(play, kvm);
    }
}
