//! DuckStation picture styles, written into the game's own settings file.
//!
//! DuckStation has no per-start setting override on its command line (only
//! boot options), so a style has to live in `gamesettings/<SERIAL>.ini` in
//! DuckStation's data folder. DuckStation layers that file over `settings.ini`
//! for that game only, so the player's global settings and every other game
//! stay as they are.
//!
//! What this module promises:
//! * Only three keys are ever written, all in `[GPU]` ([`TUNING_KEYS`]); the
//!   names and value spellings were read in DuckStation's `settings.cpp`.
//! * A key the player's own file already sets is left alone unless the caller
//!   says the person agreed to replace it (see [`preview`] and [`apply`]).
//! * DuckStation must be closed, asked again just before the write.
//! * Every Apply is journaled key by key (the value before, the value
//!   written); the whole file is backed up first without its `[Cheevos]`
//!   section (that section can hold an account login and is never copied,
//!   shown or logged). Undo puts back each key that still holds what Apply
//!   wrote and leaves a key the player changed since exactly as they set it.
//! * Only the lines of the changed keys are rewritten; every other byte,
//!   `[Cheevos]` included, stays.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::pcsx2::controller::RunState;
use super::super::pcsx2::{IniText, current_text, now, read_text, write_atomic};
use super::super::presets::VisualPreset;

const GPU: &str = "GPU";
const JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_ENTRIES: usize = 32;

/// The only settings a style may write.
pub const TUNING_KEYS: &[(&str, &str)] = &[
    (GPU, "ResolutionScale"),
    (GPU, "TextureFilter"),
    (GPU, "PGXPEnable"),
];

/// One setting a style writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChange {
    pub section: &'static str,
    pub key: &'static str,
    pub value: &'static str,
    /// The words the page uses.
    pub label: &'static str,
}

const fn change(key: &'static str, value: &'static str, label: &'static str) -> KeyChange {
    KeyChange {
        section: GPU,
        key,
        value,
        label,
    }
}

/// What `preset` writes, or `None` when DuckStation cannot show it with these
/// keys (the screen-shader styles).
#[must_use]
pub fn plan(preset: VisualPreset) -> Option<Vec<KeyChange>> {
    let (scale, filter, pgxp) = match preset {
        VisualPreset::Original => ("1", "Nearest", "false"),
        VisualPreset::Balanced => ("3", "Nearest", "false"),
        VisualPreset::SmoothHd => ("4", "JINC2", "true"),
        VisualPreset::CartoonHd | VisualPreset::ClassicCrt | VisualPreset::ModernRetro => {
            return None;
        }
    };
    Some(vec![
        change("ResolutionScale", scale, "resolution"),
        change("TextureFilter", filter, "texture smoothing"),
        change("PGXPEnable", pgxp, "geometry correction"),
    ])
}

/// The game's PlayStation serial, only when the disc itself says it for
/// certain (SYSTEM.CNF through the shared identity inspector, the same fact
/// DuckStation derives its file name from). Never from the file name. A
/// playlist (`.m3u`, a disc set) and a disc DuckStation would name by hash
/// get none. Reads the disc: call off the window thread.
pub fn disc_serial(path: &Path) -> Result<String, String> {
    let is_playlist = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u") || e.eq_ignore_ascii_case("m3u8"));
    if is_playlist {
        return Err("This is a set of discs. Each disc has its own settings file in DuckStation, so styles are not offered for sets yet. The set plays with DuckStation's own settings.".into());
    }
    let key = crate::cheat_finder::disc_key::identify(path, "ps1").map_err(|_| {
        "EmuWiz could not read this disc's own PlayStation serial, so it cannot pick DuckStation's settings file for it. The disc plays with DuckStation's own settings.".to_string()
    })?;
    key.canonical
        .strip_prefix("disc:ps1|")
        .filter(|serial| game_ini_path(Path::new("/"), serial).is_ok())
        .map(str::to_string)
        .ok_or_else(|| "This disc has no normal PlayStation serial (DuckStation names its settings by a checksum instead), so styles are not offered for it.".to_string())
}

/// DuckStation must have been started once: its own settings file exists.
/// EmuWiz never makes an emulator's first folder, which could make it skip its
/// first-time set-up or take another folder (portable or user).
pub fn require_started(settings_file: &Path) -> Result<(), String> {
    if fs::metadata(settings_file).is_ok_and(|m| m.is_file()) {
        Ok(())
    } else {
        Err("Start DuckStation once, then choose a style. EmuWiz does not create DuckStation's first folders itself.".into())
    }
}

/// A game's settings file is named by its serial (`SLUS-00123`). Anything
/// that is not a plain serial is refused, so a name can never leave the folder.
pub fn game_ini_path(game_settings_dir: &Path, serial: &str) -> Result<PathBuf, String> {
    let plain = !serial.is_empty()
        && serial.len() <= 24
        && serial
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !plain {
        return Err("EmuWiz could not verify this disc's PlayStation serial, so it cannot pick DuckStation's settings file for it. The disc plays with DuckStation's own settings.".into());
    }
    Ok(game_settings_dir.join(format!("{serial}.ini")))
}

fn require_closed(state: RunState) -> Result<(), String> {
    match state {
        RunState::Stopped => Ok(()),
        RunState::Running => Err("DuckStation is running. Close it and try again.".into()),
        RunState::Unknown => Err("EmuWiz couldn't check whether DuckStation is running, so it won't change its settings. Make sure DuckStation is closed, then try again.".into()),
    }
}

/// One row of the Preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    pub label: &'static str,
    pub key: &'static str,
    pub current: Option<String>,
    pub new: &'static str,
    /// The player's own file already sets a different value for this game.
    pub overrides_yours: bool,
    pub unchanged: bool,
}

/// Compares `plan` with the game's file. Read-only; only the three keys are
/// looked at.
pub fn preview(game_ini: &Path, plan: &[KeyChange]) -> Result<Vec<PreviewRow>, String> {
    let ini = IniText::parse(&current_text(game_ini)?.unwrap_or_default());
    plan.iter()
        .map(|c| {
            let current = ini.get(c.section, c.key)?;
            let unchanged = current.as_deref() == Some(c.value);
            Ok(PreviewRow {
                label: c.label,
                key: c.key,
                overrides_yours: current.is_some() && !unchanged,
                unchanged,
                current,
                new: c.value,
            })
        })
        .collect()
}

/// The plain sentence for the page when the player's own file for this game
/// already sets some of the style's settings, or `None`.
#[must_use]
pub fn kept_note(rows: &[PreviewRow]) -> Option<String> {
    let own: Vec<&str> = rows
        .iter()
        .filter(|r| r.overrides_yours)
        .map(|r| r.label)
        .collect();
    if own.is_empty() {
        return None;
    }
    Some(format!(
        "Your own settings for this game in DuckStation already set the {}. EmuWiz leaves those as you set them unless you choose to replace them.",
        own.join(" and the ")
    ))
}

// ---------------------------------------------------------------- journal

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct KeyRecord {
    section: String,
    key: String,
    /// The value before Apply (`None`: the key was not in the file).
    previous: Option<String>,
    written: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct JournalEntry {
    ini_path: PathBuf,
    created_file: bool,
    /// The file before Apply, without any `[Cheevos]` section.
    backup: Option<PathBuf>,
    preset: VisualPreset,
    keys: Vec<KeyRecord>,
    at_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<JournalEntry>,
}

/// Where EmuWiz keeps the journal and backups.
#[derive(Debug, Clone)]
pub struct DuckStationStores {
    pub journal: PathBuf,
    pub backups: PathBuf,
}

fn load_journal(path: &Path) -> Result<Journal, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let journal: Journal = serde_json::from_str(&read_text(path)?)
                .map_err(|e| format!("DuckStation style journal: {e}"))?;
            if journal.version != JOURNAL_VERSION {
                return Err("DuckStation style journal is from a different EmuWiz version".into());
            }
            Ok(journal)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal {
            version: JOURNAL_VERSION,
            entries: Vec::new(),
        }),
        Err(e) => Err(e.to_string()),
    }
}

fn save_journal(path: &Path, journal: &Journal) -> Result<(), String> {
    write_atomic(
        path,
        &serde_json::to_string_pretty(journal).map_err(|e| e.to_string())?,
    )
}

/// What Apply did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    pub written: usize,
    pub already_set: usize,
    /// Settings left as the player set them (not replaced).
    pub kept_yours: usize,
    pub backup: Option<PathBuf>,
}

/// Writes `plan` into the game's own settings file. `replace_existing` is
/// true only when the person agreed to replace what their own file sets;
/// otherwise such keys are left alone. Refused unless DuckStation is closed.
pub fn apply(
    stores: &DuckStationStores,
    game_ini: &Path,
    preset: VisualPreset,
    plan: &[KeyChange],
    replace_existing: bool,
    run_state: &dyn Fn() -> RunState,
) -> Result<ApplyReport, String> {
    if let Some(bad) = plan
        .iter()
        .find(|c| !TUNING_KEYS.contains(&(c.section, c.key)))
    {
        return Err(format!("{} is not a setting APOLLO may change", bad.key));
    }
    require_closed(run_state())?;
    let original = current_text(game_ini)?;
    let mut ini = IniText::parse(original.as_deref().unwrap_or_default());
    let mut records = Vec::new();
    let (mut already, mut kept) = (0, 0);
    for c in plan {
        let previous = ini.get(c.section, c.key)?;
        if previous.as_deref() == Some(c.value) {
            already += 1;
            continue;
        }
        if previous.is_some() && !replace_existing {
            kept += 1;
            continue;
        }
        ini.set(c.section, c.key, c.value)?;
        records.push(KeyRecord {
            section: c.section.into(),
            key: c.key.into(),
            previous,
            written: c.value.into(),
        });
    }
    if records.is_empty() {
        return Ok(ApplyReport {
            written: 0,
            already_set: already,
            kept_yours: kept,
            backup: None,
        });
    }
    let mut journal = load_journal(&stores.journal)?;
    let backup = match &original {
        Some(text) => {
            let (without_private, _) =
                super::super::private_section::split_private("DuckStation", "Cheevos", text)?;
            fs::create_dir_all(&stores.backups).map_err(|e| e.to_string())?;
            let name = game_ini
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("bad file name")?;
            // A name never used before: two Applies in one second must not
            // overwrite each other's backup.
            // (Nanoseconds, so a name freed when an old record is dropped is
            // not handed to a later backup.)
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let stamp = format!("{name}.{nanos}.{}", std::process::id());
            let path = (0u32..1000)
                .map(|n| stores.backups.join(format!("{stamp}.{n}")))
                .find(|p| fs::symlink_metadata(p).is_err())
                .ok_or("EmuWiz couldn't make a new backup name, so it changed nothing.")?;
            write_atomic(&path, &without_private)?;
            Some(path)
        }
        None => None,
    };
    // Ask again just before the write, and read the file again: DuckStation
    // may have started and saved in between.
    let recheck = require_closed(run_state()).and_then(|()| {
        if current_text(game_ini)? == original {
            Ok(())
        } else {
            Err("DuckStation's settings for this game changed while EmuWiz was preparing. Try again."
                .to_string())
        }
    });
    if let Err(e) = recheck {
        if let Some(b) = &backup {
            let _ = fs::remove_file(b);
        }
        return Err(e);
    }
    write_atomic(game_ini, &ini.text())?;
    journal.entries.push(JournalEntry {
        ini_path: game_ini.to_path_buf(),
        created_file: original.is_none(),
        backup: backup.clone(),
        preset,
        keys: records.clone(),
        at_unix: now(),
    });
    let excess = journal.entries.len().saturating_sub(MAX_JOURNAL_ENTRIES);
    // The oldest records leave the journal; their backups go after the
    // journal was saved, and only files inside EmuWiz's own backup folder.
    let dropped: Vec<PathBuf> = journal
        .entries
        .drain(..excess)
        .filter_map(|e| e.backup)
        .collect();
    if let Err(error) = save_journal(&stores.journal, &journal) {
        // Never leave a change that cannot be undone: put the file back.
        match &original {
            Some(text) => {
                let _ = write_atomic(game_ini, text);
            }
            None => {
                let _ = fs::remove_file(game_ini);
            }
        }
        return Err(error);
    }
    for old in dropped {
        if old.starts_with(&stores.backups) {
            let _ = fs::remove_file(old);
        }
    }
    Ok(ApplyReport {
        written: records.len(),
        already_set: already,
        kept_yours: kept,
        backup,
    })
}

/// What Undo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    pub restored: usize,
    /// Keys the person changed after Apply: left exactly as they set them.
    pub kept_as_you_set: Vec<String>,
    pub removed_file: bool,
    /// The file was no longer there (deleted since): nothing to put back,
    /// the record is dropped.
    pub file_missing: bool,
}

/// Whether this game has an Apply that can be undone.
pub fn can_undo(stores: &DuckStationStores, game_ini: &Path) -> bool {
    load_journal(&stores.journal)
        .map(|j| j.entries.iter().any(|e| e.ini_path == game_ini))
        .unwrap_or(false)
}

/// Undoes the latest Apply for this game, key by key. Refused unless
/// DuckStation is closed.
pub fn undo(
    stores: &DuckStationStores,
    game_ini: &Path,
    run_state: &dyn Fn() -> RunState,
) -> Result<Option<UndoReport>, String> {
    let mut journal = load_journal(&stores.journal)?;
    let Some(index) = journal.entries.iter().rposition(|e| e.ini_path == game_ini) else {
        return Ok(None);
    };
    require_closed(run_state())?;
    let entry = journal.entries[index].clone();
    let text = current_text(game_ini)?;
    if text.is_none() {
        // Deleted since (by the player or DuckStation): nothing to put back.
        journal.entries.remove(index);
        save_journal(&stores.journal, &journal)?;
        return Ok(Some(UndoReport {
            restored: 0,
            kept_as_you_set: Vec::new(),
            removed_file: false,
            file_missing: true,
        }));
    }
    let mut ini = IniText::parse(text.as_deref().unwrap_or_default());
    let mut restored = 0;
    let mut kept = Vec::new();
    for record in &entry.keys {
        let now_value = ini.get(&record.section, &record.key)?;
        if now_value.as_deref() != Some(record.written.as_str()) {
            kept.push(record.key.clone());
            continue;
        }
        match &record.previous {
            Some(previous) => ini.set(&record.section, &record.key, previous)?,
            None => ini.remove(&record.section, &record.key)?,
        }
        restored += 1;
    }
    if entry.created_file {
        // The [GPU] header was ours; leave no empty one behind.
        ini.drop_section_if_empty(GPU)?;
    }
    let remove_file = entry.created_file && ini.is_effectively_empty();
    require_closed(run_state())?;
    if remove_file {
        fs::remove_file(game_ini).map_err(|e| e.to_string())?;
    } else if text.is_some() {
        write_atomic(game_ini, &ini.text())?;
    }
    journal.entries.remove(index);
    save_journal(&stores.journal, &journal)?;
    Ok(Some(UndoReport {
        restored,
        kept_as_you_set: kept,
        removed_file: remove_file,
        file_missing: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stores(dir: &Path) -> DuckStationStores {
        DuckStationStores {
            journal: dir.join("journal.json"),
            backups: dir.join("backups"),
        }
    }

    fn closed() -> RunState {
        RunState::Stopped
    }

    #[test]
    fn an_emulator_that_was_never_started_gets_no_style_and_no_folder() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("DuckStation").join("settings.ini");
        let why = require_started(&settings).unwrap_err();
        assert!(why.starts_with("Start DuckStation once, then choose a style."));
        assert!(!dir.path().join("DuckStation").exists());
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(&settings, "[Main]\n").unwrap();
        assert!(require_started(&settings).is_ok());
    }

    #[test]
    fn a_style_writes_only_the_three_gpu_keys_and_refuses_anything_else() {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("SLUS-00123.ini");
        let p = plan(VisualPreset::Balanced).unwrap();
        assert!(p.iter().all(|c| TUNING_KEYS.contains(&(c.section, c.key))));
        let bad = vec![KeyChange {
            section: "Cheevos",
            key: "Username",
            value: "x",
            label: "x",
        }];
        let err = apply(
            &stores(dir.path()),
            &ini,
            VisualPreset::Balanced,
            &bad,
            true,
            &closed,
        )
        .unwrap_err();
        assert!(err.contains("not a setting APOLLO may change"), "{err}");
        assert!(!ini.exists());
        assert!(plan(VisualPreset::ClassicCrt).is_none());
    }

    #[test]
    fn a_game_file_is_created_and_undo_removes_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = game_ini_path(dir.path(), "SLUS-00123").unwrap();
        let p = plan(VisualPreset::SmoothHd).unwrap();
        let report = apply(&s, &ini, VisualPreset::SmoothHd, &p, false, &closed).unwrap();
        assert_eq!((report.written, report.kept_yours), (3, 0));
        let text = fs::read_to_string(&ini).unwrap();
        assert!(text.contains("ResolutionScale = 4"), "{text}");
        assert!(text.contains("TextureFilter = JINC2"), "{text}");
        assert!(can_undo(&s, &ini));
        let undone = undo(&s, &ini, &closed).unwrap().unwrap();
        assert_eq!(undone.restored, 3);
        assert!(undone.removed_file);
        assert!(!ini.exists());
        assert!(!can_undo(&s, &ini));
    }

    #[test]
    fn a_value_the_player_set_is_kept_unless_they_agree_and_undo_gives_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = dir.path().join("SLUS-00123.ini");
        let own = "[GPU]\nResolutionScale = 8\n\n[Main]\nApplyGameSettings = true\n";
        fs::write(&ini, own).unwrap();
        let p = plan(VisualPreset::Balanced).unwrap();
        let rows = preview(&ini, &p).unwrap();
        assert!(rows[0].overrides_yours && !rows[1].overrides_yours);
        assert!(kept_note(&rows).unwrap().contains("resolution"));
        let kept = apply(&s, &ini, VisualPreset::Balanced, &p, false, &closed).unwrap();
        assert_eq!((kept.written, kept.kept_yours), (2, 1));
        let text = fs::read_to_string(&ini).unwrap();
        assert!(text.contains("ResolutionScale = 8"), "{text}");
        assert!(text.contains("[Main]\nApplyGameSettings = true"), "{text}");
        undo(&s, &ini, &closed).unwrap().unwrap();
        assert_eq!(fs::read_to_string(&ini).unwrap(), own);
        // Agreed to replace: the old value comes back on Undo.
        let replaced = apply(&s, &ini, VisualPreset::Balanced, &p, true, &closed).unwrap();
        assert_eq!(replaced.written, 3);
        assert!(
            fs::read_to_string(&ini)
                .unwrap()
                .contains("ResolutionScale = 3")
        );
        undo(&s, &ini, &closed).unwrap().unwrap();
        assert_eq!(fs::read_to_string(&ini).unwrap(), own);
    }

    #[test]
    fn undo_leaves_a_key_the_player_changed_since_and_the_login_is_never_copied() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = dir.path().join("SLUS-00123.ini");
        let original = "[Main]\nApplyGameSettings = true\n\n[Cheevos]\nToken = made-up-value-1\n";
        fs::write(&ini, original).unwrap();
        let p = plan(VisualPreset::Balanced).unwrap();
        let report = apply(&s, &ini, VisualPreset::Balanced, &p, false, &closed).unwrap();
        let backup = fs::read_to_string(report.backup.unwrap()).unwrap();
        assert!(!backup.contains("made-up-value-1"), "{backup}");
        assert!(!backup.contains("Cheevos"), "{backup}");
        let now = fs::read_to_string(&ini).unwrap();
        assert!(now.contains("Token = made-up-value-1"), "{now}");
        // The player raises the resolution in DuckStation afterwards.
        fs::write(
            &ini,
            now.replace("ResolutionScale = 3", "ResolutionScale = 6"),
        )
        .unwrap();
        let undone = undo(&s, &ini, &closed).unwrap().unwrap();
        assert_eq!(undone.kept_as_you_set, ["ResolutionScale"]);
        assert_eq!(undone.restored, 2);
        let after = fs::read_to_string(&ini).unwrap();
        assert!(after.contains("ResolutionScale = 6"), "{after}");
        assert!(after.contains("Token = made-up-value-1"), "{after}");
    }

    #[test]
    fn undo_removes_only_our_keys_when_something_else_was_added_to_a_file_we_created() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = dir.path().join("SLUS-00123.ini");
        let p = plan(VisualPreset::Balanced).unwrap();
        apply(&s, &ini, VisualPreset::Balanced, &p, false, &closed).unwrap();
        // DuckStation (or the player) adds settings of its own afterwards.
        let mut text = fs::read_to_string(&ini).unwrap();
        text.push_str("\n[Display]\nAspectRatio = 4:3\n");
        fs::write(&ini, &text).unwrap();
        let undone = undo(&s, &ini, &closed).unwrap().unwrap();
        assert!(!undone.removed_file);
        assert_eq!(undone.restored, 3);
        let after = fs::read_to_string(&ini).unwrap();
        assert!(after.contains("AspectRatio = 4:3"), "{after}");
        for key in ["ResolutionScale", "TextureFilter", "PGXPEnable", "[GPU]"] {
            assert!(!after.contains(key), "{key} left in {after}");
        }
    }

    #[test]
    fn undo_of_a_file_the_player_deleted_drops_the_record_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = dir.path().join("SLUS-00123.ini");
        let p = plan(VisualPreset::Balanced).unwrap();
        apply(&s, &ini, VisualPreset::Balanced, &p, false, &closed).unwrap();
        fs::remove_file(&ini).unwrap();
        let undone = undo(&s, &ini, &closed).unwrap().unwrap();
        assert!(undone.file_missing && undone.restored == 0);
        assert!(!can_undo(&s, &ini));
        assert!(undo(&s, &ini, &closed).unwrap().is_none());
    }

    #[test]
    fn the_oldest_record_and_its_backup_go_together_after_32_entries() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = dir.path().join("SLUS-00123.ini");
        let looks = [VisualPreset::Original, VisualPreset::SmoothHd];
        let mut first_backup = None;
        for n in 0..(MAX_JOURNAL_ENTRIES + 3) {
            let look = looks[n % 2];
            let p = plan(look).unwrap();
            let r = apply(&s, &ini, look, &p, true, &closed).unwrap();
            if n == 0 {
                // The first Apply made the file: it has no backup.
                assert!(r.backup.is_none());
            } else if n == 1 {
                first_backup = r.backup;
            }
        }
        let journal = load_journal(&s.journal).unwrap();
        assert_eq!(journal.entries.len(), MAX_JOURNAL_ENTRIES);
        let first = first_backup.unwrap();
        assert!(!first.exists(), "backup of a dropped record is removed");
        let left = fs::read_dir(&s.backups).unwrap().count();
        assert_eq!(left, MAX_JOURNAL_ENTRIES);
    }

    #[test]
    fn a_set_of_discs_and_an_unreadable_disc_get_no_serial() {
        let dir = tempfile::tempdir().unwrap();
        let playlist = dir.path().join("game.m3u");
        fs::write(&playlist, "disc1.cue\ndisc2.cue\n").unwrap();
        assert!(disc_serial(&playlist).unwrap_err().contains("set of discs"));
        let not_a_disc = dir.path().join("SLUS-00123.cue");
        fs::write(&not_a_disc, "FILE \"x.bin\" BINARY\n").unwrap();
        // The file name is never the serial.
        assert!(
            disc_serial(&not_a_disc)
                .unwrap_err()
                .contains("could not read")
        );
    }

    #[test]
    fn nothing_is_written_while_duckstation_runs_or_cannot_be_checked() {
        let dir = tempfile::tempdir().unwrap();
        let s = stores(dir.path());
        let ini = dir.path().join("SLUS-00123.ini");
        let p = plan(VisualPreset::Original).unwrap();
        for state in [RunState::Running, RunState::Unknown] {
            let run = move || state;
            assert!(apply(&s, &ini, VisualPreset::Original, &p, true, &run).is_err());
            assert!(!ini.exists());
        }
        apply(&s, &ini, VisualPreset::Original, &p, true, &closed).unwrap();
        let before = fs::read_to_string(&ini).unwrap();
        assert!(undo(&s, &ini, &|| RunState::Running).is_err());
        assert_eq!(fs::read_to_string(&ini).unwrap(), before);
        assert!(can_undo(&s, &ini));
    }

    #[test]
    fn only_a_plain_serial_names_a_game_file() {
        let dir = Path::new("/home/user/duckstation/gamesettings");
        assert!(game_ini_path(dir, "SLUS-00123").is_ok());
        for bad in ["", "../settings", "a/b", "SLUS 00123", "x.ini"] {
            assert!(game_ini_path(dir, bad).is_err(), "{bad}");
        }
    }
}
