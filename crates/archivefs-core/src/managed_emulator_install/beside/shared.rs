//! The SHARED kind of a copy installed beside: it uses the ordinary settings
//! and saves of the emulator, so a verified backup of them is made before it
//! first starts, and nothing puts them back by itself (S1-S7 of the
//! side-by-side conditions). The backup itself is CHRONOS's
//! (`save_snapshots::emulator_backup`); this file connects it to the copy's
//! record and to the one common start.
use super::*;
use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::EmulatorUseStatus;
use crate::save_snapshots::emulator_backup::{
    BackupSummary, EmulatorBackup, EmulatorBackupError, EmulatorBackupRequest, EmulatorPlaces,
    EmulatorRestore, RecoveryReport, RestoreScope, back_up_emulator_for_shared, backup_summary,
    emulator_places, list_emulator_backups, newer_save_files, recover_interrupted_restores,
    restore_emulator_backup,
};

/// What the one common start says for a shared copy whose backup is not
/// recorded. The person's existing version still starts.
pub const SHARED_NO_BACKUP_SENTENCE: &str = "This version shares your settings and saves with your existing one, and EmuWiz has not backed them up yet, so it was not started. Nothing was changed.";

/// What Undo of a shared copy says: it never touches the shared folders.
pub const SHARED_UNDO_NOTE: &str = "Your settings and saves are left as they are now. To go back to the ones from before this version, use \"Put back the settings from before\" on its card.";

/// The state-inventory name of an emulator EmuWiz can back up, if any.
#[must_use]
pub fn shared_state_emulator(emulator_id: &str) -> Option<StateEmulator> {
    match emulator_id.to_ascii_lowercase().as_str() {
        "ppsspp" => Some(StateEmulator::Ppsspp),
        "cemu" => Some(StateEmulator::Cemu),
        "pcsx2" => Some(StateEmulator::Pcsx2),
        "duckstation" => Some(StateEmulator::DuckStation),
        "rpcs3" => Some(StateEmulator::Rpcs3),
        _ => None,
    }
}

/// The ordinary settings folder of the emulator under the person's own
/// configuration folder (`XDG_CONFIG_HOME`, else `~/.config`), whatever
/// exists there; `emulator_places` then says what it holds.
pub fn shared_profile_root(emulator_id: &str) -> Result<PathBuf, String> {
    let name = match emulator_id.to_ascii_lowercase().as_str() {
        "ppsspp" => "ppsspp",
        "cemu" => "Cemu",
        "pcsx2" => "PCSX2",
        "rpcs3" => "rpcs3",
        _ => return Err("EmuWiz does not know where this emulator keeps its settings.".into()),
    };
    let absolute = |p: PathBuf| p.is_absolute().then_some(p);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .and_then(absolute)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .and_then(absolute)
                .map(|home| home.join(".config"))
        })
        .ok_or_else(|| "EmuWiz could not find your settings folder.".to_string())?;
    Ok(config.join(name))
}

/// Whether a shared copy may be offered for this emulator, with what its
/// backup takes and leaves out, or why not in plain words.
pub fn shared_summary_in(emulator_id: &str, profile_root: &Path) -> Result<BackupSummary, String> {
    let Some(emulator) = shared_state_emulator(emulator_id) else {
        return Err(
            "EmuWiz does not know exactly where this emulator keeps its settings and saves, so it cannot back them up first."
                .into(),
        );
    };
    backup_summary(emulator, profile_root).map_err(|error| error.to_string())
}

/// [`shared_summary_in`] for the person's ordinary folder.
pub fn shared_summary(emulator_id: &str) -> Result<BackupSummary, String> {
    shared_summary_in(emulator_id, &shared_profile_root(emulator_id)?)
}

/// The offer for a shared copy at `profile_root`: `Ok` only where
/// `emulator_places` knows every folder.
pub(super) fn shared_offer_at(emulator_id: &str, profile_root: &Path) -> Result<(), String> {
    let Some(emulator) = shared_state_emulator(emulator_id) else {
        return Err(
            "EmuWiz does not know exactly where this emulator keeps its settings and saves, so it cannot back them up first."
                .into(),
        );
    };
    match emulator_places(emulator, profile_root) {
        EmulatorPlaces::Known(_) => Ok(()),
        EmulatorPlaces::NotKnown(why) => Err(why),
    }
}

/// The recorded backup of a shared copy, if its first backup was made.
#[must_use]
pub fn shared_backup_of(journal: &BesideJournal) -> Option<&str> {
    journal.shared_backup_id.as_deref()
}

/// Makes the backup a shared copy needs before it first starts, once, and
/// records it in the copy's record. Called from a worker; `cancelled` is
/// asked before anything is copied (the copy itself, one call of the backup,
/// has no cancel point; a cancel then takes effect after it, and the copy is
/// still not started). Any `Err`: the copy does not start and nothing of
/// yours was changed. Already made: the recorded one is returned.
pub fn back_up_shared_copy(
    data_root: &Path,
    emulator_id: &str,
    install_id: &str,
    profile_root: &Path,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    validate_component(install_id).map_err(|e| e.to_string())?;
    let installs =
        install_base(&managed_install_root(data_root, emulator_id).map_err(|e| e.to_string())?);
    check_tree(data_root, &installs).map_err(|e| e.to_string())?;
    let mut journal = load(&journal_path(&installs, install_id)).map_err(|e| e.to_string())?;
    if journal.emulator_id != emulator_id
        || journal.install_id != install_id
        || journal.state != BesideState::Registered
        || journal.profile != BesideProfile::Shared
    {
        return Err("This is not a finished shared copy EmuWiz installed beside yours.".into());
    }
    if let Some(id) = &journal.shared_backup_id {
        return Ok(id.clone());
    }
    if cancelled() {
        return Err("Cancelled. Nothing was backed up and the version was not started.".into());
    }
    let emulator = shared_state_emulator(emulator_id).ok_or_else(|| {
        "EmuWiz does not know where this emulator keeps its settings and saves.".to_string()
    })?;
    let backup = back_up_emulator_for_shared(&EmulatorBackupRequest {
        emulator,
        profile_root: profile_root.to_path_buf(),
        storage_root: storage_root.to_path_buf(),
        emulator_use,
        now_unix_seconds: None,
        for_version: Some(journal.version.clone()),
    })
    .map_err(|error| error.to_string())?;
    journal.shared_backup_id = Some(backup.backup_id.clone());
    save(&installs, &journal).map_err(|_| {
        "The backup was made, but EmuWiz could not record it, so the version was not started. Try again.".to_string()
    })?;
    if cancelled() {
        return Err("Cancelled. The backup was made and kept; the version was not started.".into());
    }
    Ok(backup.backup_id)
}

/// What the page shows for the shared folders of one emulator when it opens.
#[derive(Clone, Debug)]
pub struct SharedPageFacts {
    /// What a stopped restore left (S4); `report.message()` says it in words.
    pub report: RecoveryReport,
    /// The sentence to show, if anything was found or needs the person.
    pub message: Option<String>,
    /// Backups of this emulator, newest first.
    pub backups: Vec<EmulatorBackup>,
}

/// S4: first ask for an interrupted restore, then list the backups. No backup
/// or restore is offered while leftovers need the person (the sentence says
/// so); a `Busy` answer (another operation is running) is shown as it is.
pub fn shared_page_facts(
    emulator_id: &str,
    profile_root: &Path,
    storage_root: &Path,
) -> Result<SharedPageFacts, String> {
    let emulator = shared_state_emulator(emulator_id)
        .ok_or_else(|| "EmuWiz does not know this emulator's folders.".to_string())?;
    let report = recover_interrupted_restores(emulator, profile_root, storage_root)
        .map_err(|error| error.to_string())?;
    let message = report.message();
    let mut backups: Vec<EmulatorBackup> = list_emulator_backups(storage_root)
        .into_iter()
        .filter(|b| b.emulator == emulator.as_str())
        .collect();
    backups.sort_by_key(|b| std::cmp::Reverse(b.made_unix_seconds));
    Ok(SharedPageFacts {
        report,
        message,
        backups,
    })
}

/// "Put back the settings from before" (S1, S2): settings only, never saves.
pub fn put_back_settings(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    restore_emulator_backup(
        backup,
        storage_root,
        emulator_use,
        RestoreScope::SettingsOnly,
    )
}

/// How many save files are newer than the backup: said on the card before
/// the second press, with "they are kept in a Before restore backup".
pub fn newer_saves_than(backup: &EmulatorBackup) -> Result<usize, EmulatorBackupError> {
    newer_save_files(backup)
}

/// "Put back the saves from before": its own press, after
/// [`newer_saves_than`] was shown. `newer_files_said` is the number the card
/// showed; the restore is refused, with nothing changed, when it is no
/// longer true.
pub fn put_back_saves(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
    newer_files_said: usize,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    restore_emulator_backup(
        backup,
        storage_root,
        emulator_use,
        RestoreScope::SavesOnly { newer_files_said },
    )
}

/// How a refusal ends: the way out only when it is true.
fn separate_way_out(emulator_id: &str) -> &'static str {
    if beside_offer(emulator_id, BesideProfile::Separate).is_ok() {
        "You can install one with separate settings and saves."
    } else {
        "EmuWiz cannot install a second version of it yet."
    }
}

fn flatpak_id(emulator_id: &str) -> Option<&'static str> {
    match emulator_id.to_ascii_lowercase().as_str() {
        "ppsspp" => Some("org.ppsspp.PPSSPP"),
        "cemu" => Some("info.cemu.Cemu"),
        "pcsx2" => Some("net.pcsx2.PCSX2"),
        "duckstation" => Some("org.duckstation.DuckStation"),
        "rpcs3" => Some("net.rpcs3.RPCS3"),
        _ => None,
    }
}

/// "Shared" is only shared when the version Play uses now keeps its settings
/// and saves in the ordinary folder, the one a second version will use too.
/// A Flatpak keeps them in its own folder and a portable program beside
/// itself; the person's choice decides, and when nothing is chosen a Flatpak
/// of the emulator that exists makes it unclear. Never links or copies
/// folders to make it so.
pub fn shared_version_check_in(
    emulator_id: &str,
    home: &Path,
    choice: Option<&crate::emulator_install_choice::Choice>,
) -> Result<(), String> {
    use crate::emulator_install_choice::Choice;
    let name = shared_state_emulator(emulator_id)
        .map(|e| e.as_str().to_string())
        .unwrap_or_else(|| emulator_id.to_string());
    match choice {
        Some(Choice::Flatpak { .. }) => Err(format!(
            "Your {name} is a Flatpak and keeps its settings and saves in its own folder, which a second version cannot use. {}",
            separate_way_out(emulator_id)
        )),
        Some(Choice::Path { path }) => judge_program(emulator_id, &name, path, 0),
        None => {
            let flatpak = flatpak_id(emulator_id)
                .is_some_and(|id| fs::symlink_metadata(home.join(".var/app").join(id)).is_ok());
            if flatpak {
                Err(format!(
                    "EmuWiz cannot tell which {name} you use: a Flatpak of it is installed, and it keeps its settings and saves in its own folder. Choose your version first. {}",
                    separate_way_out(emulator_id)
                ))
            } else {
                Ok(())
            }
        }
    }
}

/// What a chosen program path is: a Flatpak behind a launcher script or
/// Flatpak's own exports link (never ordinary), a portable program that keeps
/// its folders beside itself (never ordinary), or an ordinary program.
fn judge_program(emulator_id: &str, name: &str, path: &Path, depth: u8) -> Result<(), String> {
    use crate::emulator_resolve::{WrapperTarget, wrapper_target};
    let flatpak = || {
        Err(format!(
            "Your {name} is a Flatpak and keeps its settings and saves in its own folder, which a second version cannot use. {}",
            separate_way_out(emulator_id)
        ))
    };
    if path.to_string_lossy().contains("/flatpak/exports/bin/") {
        return flatpak();
    }
    match wrapper_target(path) {
        Some(WrapperTarget::Flatpak(_)) => return flatpak(),
        Some(WrapperTarget::Executable(target)) if depth < 3 && target != path => {
            return judge_program(emulator_id, name, &target, depth + 1);
        }
        _ => {}
    }
    let portable = path.parent().is_some_and(|dir| {
        let file = path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        [
            format!("{file}.home"),
            format!("{file}.config"),
            "portable".to_string(),
            "portable.txt".to_string(),
            "portable.ini".to_string(),
        ]
        .iter()
        .any(|n| fs::symlink_metadata(dir.join(n)).is_ok())
    });
    if portable {
        Err(format!(
            "Your {name} keeps its settings and saves beside the program, not in the ordinary folder, so a second version cannot share them. {}",
            separate_way_out(emulator_id)
        ))
    } else {
        Ok(())
    }
}

/// [`shared_version_check_in`] for this person's home and saved choice.
pub fn shared_version_check(emulator_id: &str) -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| "EmuWiz could not find your home folder.".to_string())?;
    if crate::emulator_install_choice::choices_unreadable().is_some() {
        return Err("EmuWiz cannot read which version you chose, so it cannot say whether a second version would share its settings.".into());
    }
    shared_version_check_in(
        emulator_id,
        &home,
        crate::emulator_install_choice::old_layer_choice(emulator_id).as_ref(),
    )
}

/// A program under a copy's own folder whose record cannot be read, is not
/// finished, or whose tree is unsafe never starts: the one start must not
/// take "no record found" for "an ordinary program".
pub(super) fn record_check(data_root: &Path, executable: &Path) -> Result<(), String> {
    let refuse = |version: Option<&str>, emulator: &str, id: &str| {
        let name = crate::emulator_download::emulator_download_spec(emulator)
            .map_or(emulator.to_string(), |spec| spec.display_name.to_string());
        let which = match version {
            Some(v) => format!("{name} {v}"),
            None => format!("{name} (the copy {id})"),
        };
        format!(
            "{which}, installed by EmuWiz beside yours, cannot be started: its record cannot be read, is not finished, or its folder is not safe. Nothing was started and nothing was changed. Choose another version to play; your ordinary settings are never used instead."
        )
    };
    let Ok(rest) = executable.strip_prefix(data_root.join("emulators")) else {
        return Ok(());
    };
    let parts: Vec<_> = rest.components().collect();
    if parts.len() < 4 || parts[1].as_os_str() != "installs" {
        return Ok(());
    }
    let installs = data_root
        .join("emulators")
        .join(parts[0].as_os_str())
        .join("installs");
    let id = parts[2].as_os_str().to_string_lossy().into_owned();
    if validate_component(&id).is_err() {
        return Ok(());
    }
    let record = journal_path(&installs, &id);
    let emulator = parts[0].as_os_str().to_string_lossy().into_owned();
    let version = load(&record).ok().map(|journal| journal.version);
    let refused = || Err(refuse(version.as_deref(), &emulator, &id));
    match fs::symlink_metadata(&record) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // No record: an ordinary program, unless the copy's own folder
            // exists or the separate choice points here (a lost record).
            let lost = fs::symlink_metadata(profile_dir(data_root, &emulator, &id)).is_ok()
                || crate::emulator_install_choice::separate_choice(&emulator)
                    .and_then(|c| c.path().map(Path::to_path_buf))
                    .is_some_and(|chosen| {
                        crate::emulator_install_choice::same_program(&chosen, executable)
                    });
            return if lost { refused() } else { Ok(()) };
        }
        Err(_) => return refused(),
    }
    if check_tree(data_root, &installs).is_err() {
        return refused();
    }
    match load(&record) {
        Ok(journal) if journal.state == BesideState::Registered && journal.install_id == id => {
            Ok(())
        }
        _ => refused(),
    }
}
