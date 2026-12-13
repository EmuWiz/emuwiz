//! How the game launches, for the Cheat Finder: read only. It uses the same
//! checks as Game Details' launch preview (the Bezel page's chain): nothing
//! is started, staged, extracted or written. The finder then starts its own
//! private RetroArch from these paths.

use std::io::Read;
use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::finder::{
    FinderArgs, Mode, default_scratch_parent, scratch_parent,
};
use archivefs_core::cheat_finder::kept_log::default_kept_logs_dir;
use archivefs_core::cheat_finder::profiles::Profile;
use archivefs_core::cheat_finder::progress::{self, StartChoices};
use archivefs_core::cheat_finder::retroarch_stdin::FinderEnvironment;
use archivefs_core::cheat_finder::retroarch_stdin::session::FinderProgress;
use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::emulator_environment::retroarch::DiscoveryEnvironment;
use archivefs_core::launch::{RetroArchLaunchRequest, preflight_retroarch_cheat_launch};
use eframe::egui;

use super::LaunchPaths;
use crate::gui_v2::App;
use crate::gui_v2::native_workflows::NativeWorkflows;

/// Bytes read from the start of the game file to decide whether another
/// core suits it, and which machine it is for.
pub(in crate::gui_v2) const HEAD_BYTES: u64 = archivefs_core::cheat_finder::profiles::GAME_HEAD;

impl App {
    /// The RetroArch program, core, game file and seed config this game's
    /// normal launch would use. Read only.
    pub(in crate::gui_v2) fn finder_launch(
        &mut self,
        ctx: &egui::Context,
        game_id: i64,
    ) -> Result<LaunchPaths, String> {
        resolve_launch(self.finder_launch_request(ctx, game_id, true)?)
    }

    /// The launch request of this game's normal launch, from what EmuWiz
    /// already worked out (in memory; `revalidate` first re-checks the
    /// RetroArch install as the launch pages do). Read only, no process.
    pub(in crate::gui_v2) fn finder_launch_request(
        &mut self,
        ctx: &egui::Context,
        game_id: i64,
        revalidate: bool,
    ) -> Result<RetroArchLaunchRequest, String> {
        let path = self
            .library
            .game(game_id)
            .map(|game| game.archive.absolute_path.clone())
            .ok_or("This game is no longer in the current library.")?;
        let workflows = self
            .native_workflows
            .get_or_insert_with(|| Box::new(NativeWorkflows::new(ctx.clone())));
        if revalidate {
            workflows.revalidate_retroarch(ctx);
        }
        let request = workflows.retroarch_bezel_request(game_id, &path)?;
        if request.expected_appimage_executable.is_some() {
            return Err(
                "The Cheat Finder needs RetroArch's own program; a RetroArch AppImage is not \
                 supported yet."
                    .into(),
            );
        }
        Ok(request)
    }
}

/// The paths a launch request resolves to: the read-only preflight and the
/// check that the program is RetroArch's own (ELF). Reads files only and
/// starts no process; safe to run off the GUI thread.
pub(in crate::gui_v2) fn resolve_launch(
    request: RetroArchLaunchRequest,
) -> Result<LaunchPaths, String> {
    let command = preflight_retroarch_cheat_launch(
        &request,
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .map_err(|e| {
        format!(
            "EmuWiz could not check how this game launches: {}",
            e.detail
        )
    })?;
    let retroarch =
        archivefs_core::cheat_finder::retroarch_stdin::flatpak::own_program(&command.executable)?;
    if !is_program(&retroarch) {
        return Err(
            "The Cheat Finder needs RetroArch's own program, not a script, so that closing \
             the game reaches RetroArch itself."
                .into(),
        );
    }
    // The player's folders, read only, for starting from their progress.
    let folders = archivefs_core::launch::cheat_runtime_retroarch::real_retroarch_folders(
        &command,
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    );
    Ok(LaunchPaths {
        retroarch,
        core: command.selection.core_library,
        content: command.selection.content_path,
        seed_config: request.expected_configuration_file.clone(),
        folders,
    })
}

/// The finder's start, from the launch check and the chosen profile. The
/// core is the launched one, or the chosen profile's core next to it (128K
/// uses the same Fuse core; gambatte sits beside mgba). The finder checks
/// the core again by its real file name before anything starts.
pub(in crate::gui_v2) fn finder_args(
    paths: &LaunchPaths,
    profile: &'static Profile,
    mode: Mode,
    progress: Option<FinderProgress>,
) -> Result<FinderArgs, String> {
    let launched = paths.core.file_stem().and_then(|s| s.to_str());
    let core = if launched == Some(profile.core_file) {
        paths.core.clone()
    } else {
        paths
            .core
            .with_file_name(format!("{}.so", profile.core_file))
    };
    Ok(FinderArgs {
        profile,
        mode,
        retroarch: paths.retroarch.clone(),
        core,
        content: paths.content.clone(),
        seed_config: paths.seed_config.clone(),
        firmware: Vec::new(),
        scratch_parent: scratch_parent(None, default_scratch_parent)?,
        environment: FinderEnvironment::from_process(),
        blind: false,
        // A failed start shows RetroArch's last output (Advanced details).
        diagnostics: true,
        kept_logs: default_kept_logs_dir(),
        progress,
    })
}

/// The player's saves and states this finder profile may start from,
/// through CHRONOS's gate (read only; local storage only). The core's own
/// folder is the finder core's; a save kept under the launched core's
/// folder is offered too (a battery save is the game's, not the core's),
/// but a state only for the core that made it.
pub(in crate::gui_v2) fn start_choices(
    paths: &LaunchPaths,
    profile: &'static Profile,
) -> StartChoices {
    let folders = match &paths.folders {
        Ok(f) => f,
        Err(why) => {
            return StartChoices {
                not_offered: vec![format!("Your RetroArch save folders were not found: {why}")],
                ..StartChoices::default()
            };
        }
    };
    let finder_core = paths
        .core
        .with_file_name(format!("{}.so", profile.core_file));
    let name = |core: &Path| folders.core_name(core).unwrap_or_default().to_string();
    // The same folders Play with cheats backs up: RetroArch's save folders,
    // plus the game's own folder when a settings or override file keeps
    // saves beside it (CHRONOS's effective_save_folders).
    let refused = |why: String| StartChoices {
        not_offered: vec![why],
        ..StartChoices::default()
    };
    let environment = DiscoveryEnvironment::from_process_environment();
    let home = environment.home.as_ref().map(std::path::PathBuf::from);
    let overrides = archivefs_core::launch::retroarch_overrides::discover_retroarch_overrides(
        &folders.config,
        &name(&paths.core),
        &paths.content,
        home.as_deref(),
    );
    if let Some(why) = overrides.refusal() {
        return refused(why);
    }
    // Every applicable override, not only those setting a pinned key: one
    // may keep saves beside the game.
    let override_files = overrides.applicable.clone();
    let save_folders = match progress::player_save_folders(
        &folders.config,
        &override_files,
        &folders.saves,
        &folders.states,
        &paths.content,
    ) {
        Ok(f) => f,
        Err(why) => return refused(why),
    };
    let mut choices = progress::start_choices(
        &save_folders,
        &name(&finder_core),
        &paths.content,
        &progress::chronos_gate,
        &progress::state_trust_until_records,
    );
    let launched = name(&paths.core);
    if launched != name(&finder_core) && !launched.is_empty() {
        let other = progress::start_choices(
            &save_folders,
            &launched,
            &paths.content,
            &progress::chronos_gate,
            &progress::state_trust_until_records,
        );
        for save in other.saves {
            if !choices.saves.contains(&save) {
                choices.saves.push(save);
            }
        }
    }
    choices
}

/// The start of the game file, read only, at most [`HEAD_BYTES`].
pub(in crate::gui_v2) fn game_head(content: &Path) -> Vec<u8> {
    let mut head = Vec::new();
    if let Ok(file) = std::fs::File::open(content) {
        let _ = file.take(HEAD_BYTES).read_to_end(&mut head);
    }
    head
}

/// A real program (ELF), not a script that might start RetroArch as a
/// child the finder could not stop.
fn is_program(path: &PathBuf) -> bool {
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}
