//! "Install missing plugin" for an emulator component EmuWiz can supply from
//! this computer, with a confirmation that lists every file and an Undo
//! (core `recovery::component_install`). Nothing is read or written until
//! the person presses a button; the plan is built on that press.
use super::*;
use archivefs_core::recovery::component_install::{
    self, ComponentInstallPlan, FSUAE_CAPSIMG, InstallReceipt,
};

#[derive(Clone, Default)]
enum RepairState {
    #[default]
    Idle,
    Confirming(ComponentInstallPlan),
    Installed(InstallReceipt),
    Message(String),
    /// No copy of the library on this computer: offer to fetch it.
    Offer(String),
    /// The fetch runs in the background; its answer lands in the slot.
    Fetching(std::sync::Arc<std::sync::Mutex<Option<Result<(), String>>>>),
}

/// Every folder that may hold a `capsimg.so` to install FS-UAE's plugin from:
/// RetroArch's system folders and EmuWiz's own fetched copy.
fn plugin_sources() -> Vec<PathBuf> {
    use archivefs_core::recovery::capsimg_fetch;
    let mut sources = archivefs_core::launch::amiga_caps_plugin::retroarch_system_folders();
    if let Some(folder) = archivefs_core::app_dirs::data_dir()
        .ok()
        .and_then(|root| capsimg_fetch::usable_managed_folder(&root))
    {
        sources.push(folder);
    }
    sources
}

fn start_fetch() -> std::sync::Arc<std::sync::Mutex<Option<Result<(), String>>>> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let done = slot.clone();
    std::thread::spawn(move || {
        use archivefs_core::identity_source::managed_snapshot::HttpsManagedSourceTransport;
        use archivefs_core::recovery::capsimg_fetch;
        let answer = archivefs_core::app_dirs::data_dir()
            .map_err(|e| e.to_string())
            .and_then(|root| {
                capsimg_fetch::fetch(
                    &root,
                    &HttpsManagedSourceTransport::default(),
                    capsimg_fetch::PINNED_ARCHIVE_SHA256,
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            });
        if let Ok(mut guard) = done.lock() {
            *guard = Some(answer);
        }
    });
    slot
}

fn state_id(root: &Path) -> egui::Id {
    egui::Id::new(("component-repair", FSUAE_CAPSIMG, root.to_path_buf()))
}

/// FS-UAE's IPF plugin for `plugins_dir`: the install offer while it is
/// missing, and Undo for an install EmuWiz made.
pub(super) fn show_fsuae_plugin_repair(ui: &mut egui::Ui, plugins_dir: &Path) {
    show_fsuae_plugin_repair_if(ui, plugins_dir, true);
}

/// The plugins folder FS-UAE uses for the readiness `profile` (its profile id
/// as the card names it), read from the person's own FS-UAE settings.
/// Cached for a few seconds: this runs every frame the card is open.
pub(crate) fn plugins_dir_for_profile(ui: &egui::Ui, profile: &str) -> Option<PathBuf> {
    let id = egui::Id::new(("fsuae-plugins-dir", profile.to_string()));
    let cached: Option<(std::time::Instant, Option<PathBuf>)> = ui.data(|d| d.get_temp(id));
    if let Some((at, found)) = cached
        && at.elapsed() < std::time::Duration::from_secs(3)
    {
        return found;
    }
    use archivefs_core::patch_manager::{
        AmigaEmulatorKind, AmigaProfileDiscoveryRoots, discover_amiga_profiles,
    };
    let found = AmigaProfileDiscoveryRoots::from_environment().and_then(|roots| {
        let discovery = discover_amiga_profiles(&roots);
        let fsuae = || {
            discovery
                .profiles
                .iter()
                .filter(|p| p.emulator == AmigaEmulatorKind::FsUae)
        };
        let chosen = fsuae()
            .find(|p| p.profile_id == profile)
            .or_else(|| fsuae().next())?;
        let config = chosen.global_config_path.as_ref()?;
        Some(archivefs_core::launch::amiga_caps_plugin::fsuae_plugins_dir(config, &roots.home))
    });
    ui.data_mut(|d| d.insert_temp(id, (std::time::Instant::now(), found.clone())));
    found
}

/// As [`show_fsuae_plugin_repair`]; with `offer` false a missing plugin is not
/// offered (the game needs none), but an install EmuWiz made can still be undone.
pub(crate) fn show_fsuae_plugin_repair_if(ui: &mut egui::Ui, plugins_dir: &Path, offer: bool) {
    let Some(receipts) = component_install::default_receipts_folder() else {
        return;
    };
    let id = state_id(plugins_dir);
    let mut state: RepairState = ui.data(|data| data.get_temp(id)).unwrap_or_default();
    let missing =
        archivefs_core::launch::amiga_caps_plugin::require_fsuae_caps_plugin(plugins_dir).is_err();
    let mut next = None;
    ui.group(|ui| match &state {
        RepairState::Idle if missing && offer => {
            ui.label("FS-UAE needs its IPF plugin to start this game.");
            if ui.button("Install missing plugin").clicked() {
                next = Some(
                    match component_install::plan_fsuae_caps_plugin(plugins_dir, &plugin_sources())
                    {
                        Ok(plan) => RepairState::Confirming(plan),
                        Err(reason) if reason.starts_with("No usable capsimg.so") => {
                            RepairState::Offer(reason)
                        }
                        Err(reason) => RepairState::Message(reason),
                    },
                );
            }
        }
        RepairState::Idle => {
            if let Some(receipt) =
                component_install::find_receipt(&receipts, FSUAE_CAPSIMG, plugins_dir)
            {
                ui.label(format!("{} was installed by EmuWiz.", receipt.title));
                if ui.button("Undo plugin install").clicked() {
                    next = Some(undo_message(&component_install::undo(&receipt, &receipts)));
                }
            }
        }
        RepairState::Confirming(plan) => {
            ui.label(egui::RichText::new(format!("Install {}?", plan.title)).strong());
            for line in plan.describe() {
                ui.label(egui::RichText::new(line).small());
            }
            ui.label(
                egui::RichText::new(
                    "Nothing existing is changed. Undo removes exactly these files.",
                )
                .small(),
            );
            ui.horizontal(|ui| {
                if ui.button("Install").clicked() {
                    next = Some(match component_install::apply(plan, &receipts) {
                        Ok(receipt) => RepairState::Installed(receipt),
                        Err(reason) => RepairState::Message(reason),
                    });
                }
                if ui.button("Cancel").clicked() {
                    next = Some(RepairState::Idle);
                }
            });
        }
        RepairState::Installed(receipt) => {
            let ready = !missing;
            ui.label(if ready {
                format!(
                    "{} is installed. FS-UAE can now start IPF games.",
                    receipt.title
                )
            } else {
                format!(
                    "{} was installed, but FS-UAE still cannot load it.",
                    receipt.title
                )
            });
            ui.horizontal(|ui| {
                if ui.button("Undo plugin install").clicked() {
                    next = Some(undo_message(&component_install::undo(receipt, &receipts)));
                }
                if ui.button("Done").clicked() {
                    next = Some(RepairState::Idle);
                }
            });
        }
        RepairState::Offer(reason) => {
            ui.label(reason.as_str());
            ui.label(egui::RichText::new(archivefs_core::recovery::capsimg_fetch::NOTICE).small());
            ui.horizontal(|ui| {
                if ui.button("Get capsimg").clicked() {
                    next = Some(RepairState::Fetching(start_fetch()));
                }
                if ui.button("Not now").clicked() {
                    next = Some(RepairState::Idle);
                }
            });
        }
        RepairState::Fetching(slot) => {
            let answer = slot.lock().ok().and_then(|mut guard| guard.take());
            match answer {
                None => {
                    ui.label("Fetching capsimg…");
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(300));
                }
                Some(Err(why)) => {
                    next = Some(RepairState::Message(format!(
                        "capsimg was not fetched: {why}. Nothing was changed."
                    )));
                }
                Some(Ok(())) => {
                    next = Some(
                        match component_install::plan_fsuae_caps_plugin(
                            plugins_dir,
                            &plugin_sources(),
                        ) {
                            Ok(plan) => RepairState::Confirming(plan),
                            Err(reason) => RepairState::Message(reason),
                        },
                    );
                }
            }
        }
        RepairState::Message(text) => {
            ui.label(text.as_str());
            if ui.button("OK").clicked() {
                next = Some(RepairState::Idle);
            }
        }
    });
    if let Some(next) = next {
        state = next;
    }
    ui.data_mut(|data| data.insert_temp(id, state));
}

fn undo_message(report: &component_install::UndoReport) -> RepairState {
    RepairState::Message(if report.kept.is_empty() {
        "The plugin install was undone.".into()
    } else {
        format!(
            "Undone, except {} changed since it was installed and was left as it is.",
            report
                .kept
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// The running version, its state count, the counts kept from other
/// versions, and how many disks have progress EmuWiz moves between versions.
type StatesSummary = (String, usize, Vec<(String, usize)>, usize);

type StatesCache = (PathBuf, PathBuf, std::time::Instant, Option<StatesSummary>);

thread_local! {
    static STATES: std::cell::RefCell<Option<StatesCache>> = const { std::cell::RefCell::new(None) };
}

/// This game's FS-UAE states: the running version, how many it has, and
/// those kept from other versions. Reused for a few seconds, because
/// reading the version hashes the executable.
fn states_for(
    request: &archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest,
) -> Option<StatesSummary> {
    use archivefs_core::launch::fsuae_ipf_zip as route;
    let root = request.states_root.clone();
    let executable = request.fsuae.expected_executable.clone();
    let key = &request.fsuae.expected_game_key;
    STATES.with(|cache| {
        if let Some(hit) = cache.borrow().as_ref()
            && hit.0 == root.join(key)
            && hit.1 == executable
            && hit.2.elapsed() < std::time::Duration::from_secs(5)
        {
            return hit.3.clone();
        }
        let value = route::current_build(&executable).ok().map(|build| {
            (
                build.folder_name(),
                route::states_for_this_version(&root, &build, key),
                route::states_from_other_versions(&root, &build, key),
                archivefs_core::launch::fsuae_disk_progress::kept_disks(&root, key),
            )
        });
        *cache.borrow_mut() = Some((
            root.join(key),
            executable,
            std::time::Instant::now(),
            value.clone(),
        ));
        value
    })
}

/// This game's FS-UAE save states. Each FS-UAE version keeps its own, so an
/// update never writes over or loads older ones; those are listed here, not
/// hidden, until the Save Manager can check and try them.
pub(super) fn show_fsuae_states(
    ui: &mut egui::Ui,
    request: &archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest,
) {
    let Some((version, here, others, progress_disks)) = states_for(request) else {
        return;
    };
    if here == 0 && others.is_empty() {
        return;
    }
    ui.group(|ui| {
        if here > 0 {
            ui.label(format!("Save states for FS-UAE {version}: {here}."));
        }
        for (other, count) in &others {
            ui.label(
                egui::RichText::new(format!(
                    "{count} save state(s) from FS-UAE {other} are kept. They are not loaded in FS-UAE {version}, which may not read them; trying them comes with the Save Manager's compatibility check."
                ))
                .small(),
            );
        }
        if states_may_miss_disk_progress(here, others.len(), progress_disks) {
            ui.label(egui::RichText::new(STATES_AND_DISK_PROGRESS).color(ui.visuals().warn_fg_color));
        }
    });
}

/// Shown beside save states once this game's disk progress moves between
/// FS-UAE versions: a save state holds the disk as it was when it was made.
const STATES_AND_DISK_PROGRESS: &str = "A save state holds this game's disk as it was when the state was made. EmuWiz gives every FS-UAE version this game's latest disk progress, so loading an older save state, especially after changing FS-UAE version, may not match the disk: the game can misbehave or write older progress over newer saves on its disk. Nothing is deleted; restoring a state together with its disk comes with the Save Manager.";

/// Whether this game has both save states and disk progress EmuWiz carries
/// between versions, so a state may not match the disk it is loaded beside.
fn states_may_miss_disk_progress(
    here: usize,
    other_versions: usize,
    progress_disks: usize,
) -> bool {
    progress_disks > 0 && (here > 0 || other_versions > 0)
}

type ProgressCache = (
    PathBuf,
    std::time::Instant,
    usize,
    Vec<archivefs_core::launch::fsuae_disk_progress::ProgressConflict>,
    Vec<archivefs_core::launch::fsuae_disk_progress::DamagedBackup>,
);

thread_local! {
    static PROGRESS: std::cell::RefCell<Option<ProgressCache>> = const { std::cell::RefCell::new(None) };
}

/// This game's disk progress: how many disks EmuWiz keeps a copy of across
/// FS-UAE versions, and any disk whose progress waits for a choice.
pub(super) fn show_fsuae_disk_progress(
    ui: &mut egui::Ui,
    request: &archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest,
) {
    use archivefs_core::launch::fsuae_disk_progress as progress;
    let root = &request.states_root;
    let key = &request.fsuae.expected_game_key;
    let place = progress::progress_folder(root, key);
    let (kept, conflicts, damaged) = PROGRESS.with(|cache| {
        if let Some(hit) = cache.borrow().as_ref()
            && hit.0 == place
            && hit.1.elapsed() < std::time::Duration::from_secs(2)
        {
            return (hit.2, hit.3.clone(), hit.4.clone());
        }
        let value = (
            progress::kept_disks(root, key),
            progress::conflicts(root, key),
            progress::damaged_backups(root, key),
        );
        *cache.borrow_mut() = Some((
            place.clone(),
            std::time::Instant::now(),
            value.0,
            value.1.clone(),
            value.2.clone(),
        ));
        value
    });
    if kept == 0 && conflicts.is_empty() && damaged.is_empty() {
        return;
    }
    let mut message = None;
    ui.group(|ui| {
        if kept > 0 {
            ui.label(format!(
                "In-game disk progress: EmuWiz keeps it for {kept} disk(s) and gives it to whichever FS-UAE version you play with. Earlier copies are kept."
            ));
        }
        for conflict in &conflicts {
            ui.label(
                egui::RichText::new(format!(
                    "The progress on {} differs between its copies (changed in more than one place, or outside EmuWiz) and EmuWiz cannot tell which is newest. Choose which to continue with: EmuWiz backs up the current copy first and keeps every other copy. Not sure? Leave it: nothing changes until you choose, and RetroArch can still play the game.",
                    conflict.disk
                ))
                .strong(),
            );
            for candidate in &conflict.candidates {
                let from = if candidate.source == progress::EMUWIZ_COPY {
                    "Continue with EmuWiz's copy".to_string()
                } else {
                    format!("Continue with the progress from FS-UAE {}", candidate.source)
                };
                if ui.button(from).clicked() {
                    message = Some(
                        progress::choose(root, key, &conflict.disk, &candidate.sha256).err(),
                    );
                }
            }
        }
        for backup in &damaged {
            ui.label(
                egui::RichText::new(format!(
                    "A backup of this game's disk progress failed its check (damaged, or changed outside EmuWiz), so FS-UAE cannot start it: {}",
                    backup.path.display()
                ))
                .strong(),
            );
            if ui
                .button("Set the damaged backup aside and continue")
                .on_hover_text(
                    "Moves it, unchanged, into kept/damaged/ (never deleted), makes and checks a fresh backup of the current progress, then press Play again.",
                )
                .clicked()
            {
                message = Some(Some(
                    match progress::set_aside_damaged_backup(root, key, &backup.name) {
                        Ok(aside) => format!("Set aside at {}. Press Play again.", aside.display()),
                        Err(error) => error,
                    },
                ));
            }
        }
    });
    if let Some(note) = message {
        PROGRESS.with(|cache| *cache.borrow_mut() = None);
        if let Some(note) = note {
            ui.label(note);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::states_may_miss_disk_progress;

    /// The warning appears only for a game that has both save states and
    /// disk progress: Turrican II, which never writes its disks, gets none.
    #[test]
    fn save_states_beside_moved_disk_progress_are_warned_about() {
        assert!(states_may_miss_disk_progress(1, 0, 1));
        assert!(
            states_may_miss_disk_progress(0, 1, 1),
            "states from another version"
        );
        assert!(!states_may_miss_disk_progress(1, 1, 0), "no disk progress");
        assert!(!states_may_miss_disk_progress(0, 0, 2), "no save states");
    }
}
