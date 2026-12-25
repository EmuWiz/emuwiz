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
        "duckstation" => "duckstation",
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
    backups.sort_by(|a, b| b.made_unix_seconds.cmp(&a.made_unix_seconds));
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
/// [`newer_saves_than`] was shown.
pub fn put_back_saves(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    restore_emulator_backup(backup, storage_root, emulator_use, RestoreScope::SavesOnly)
}
