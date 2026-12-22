//! The files side of keeping a PlayStation 3 cheat (CALIBURN 2026-12-22):
//! reads the two files, asks [`super::rpcs3_keep`] what to write, backs up,
//! writes each file whole through a temporary file and a rename, and keeps a
//! small record so Undo can take back exactly what was added.
//!
//! Nothing here runs unless the emulator is confirmed closed, and nothing is
//! written for a hash that did not come from a session EmuWiz started.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::rpcs3_keep::{
    EmulatorState, KeepRecord, KeptCheat, ProgramHash, kept_patch_file, plan_keep, plan_undo,
};

const CONFIG: &str = "patch_config.yml";

fn record_file(config_dir: &Path, title_id: &str) -> PathBuf {
    config_dir
        .join("patches")
        .join(format!(".emuwiz-kept-{title_id}.json"))
}

/// Whether any RPCS3 is running (any process whose program name is `rpcs3`).
/// A list that cannot be read is "unknown", never "closed".
pub fn rpcs3_state() -> EmulatorState {
    state_in(Path::new("/proc"))
}

pub(crate) fn state_in(proc_root: &Path) -> EmulatorState {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return EmulatorState::Unknown;
    };
    let mut seen = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        seen += 1;
        // A process that went away between the listing and the read is fine;
        // one that cannot be read is not known to be something else.
        match std::fs::read_to_string(entry.path().join("comm")) {
            Ok(comm) if comm.trim().eq_ignore_ascii_case("rpcs3") => return EmulatorState::Running,
            _ => {}
        }
    }
    if seen == 0 {
        EmulatorState::Unknown
    } else {
        EmulatorState::Closed
    }
}

/// The program hash in RPCS3's own log text: `PPU-` and 40 hex digits on a
/// line that names the executable hash. The first one is the game's.
pub fn hash_in_log(text: &str) -> Option<String> {
    text.lines()
        .filter(|line| line.to_ascii_lowercase().contains("hash"))
        .find_map(|line| {
            let at = line.find("PPU-")?;
            let hash: String = line[at..].chars().take(44).collect();
            ProgramHash::from_own_session(&hash, true)
                .ok()
                .map(|h| h.as_str().to_string())
        })
}

fn read_optional(file: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(file) {
        Ok(m) if m.is_file() => std::fs::read(file)
            .map(Some)
            .map_err(|e| format!("{}: {e}", file.display())),
        Ok(_) => Err(format!("{} is not a plain file", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// Writes `bytes` as `file` whole: a temporary file beside it, then a rename.
fn write_whole(file: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let told = |e: std::io::Error| format!("{}: {e}", file.display());
    let parent = file.parent().ok_or("no folder")?;
    std::fs::create_dir_all(parent).map_err(told)?;
    let temp = parent.join(format!(
        ".{}.emuwiz-new",
        file.file_name().and_then(|n| n.to_str()).unwrap_or("file")
    ));
    let _ = std::fs::remove_file(&temp);
    let mut new = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(told)?;
    new.write_all(bytes)
        .and_then(|()| new.sync_all())
        .map_err(told)?;
    std::fs::rename(&temp, file).map_err(told)
}

/// A copy of `file` as it is, once, beside it (never over an older copy).
fn backup(file: &Path, label: &str) -> Result<(), String> {
    if !file.exists() {
        return Ok(());
    }
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let copy = file.with_file_name(format!("{name}.emuwiz-backup-{label}"));
    if copy.exists() {
        return Ok(());
    }
    std::fs::copy(file, &copy)
        .map(|_| ())
        .map_err(|e| format!("{}: {e}", copy.display()))
}

fn load_record(config_dir: &Path, title_id: &str) -> Result<Option<KeepRecord>, String> {
    let Some(bytes) = read_optional(&record_file(config_dir, title_id))? else {
        return Ok(None);
    };
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("EmuWiz's record: {e}"))?;
    let text = |k: &str| v[k].as_str().map(str::to_string);
    Ok(Some(KeepRecord {
        title_id: text("title_id").ok_or("EmuWiz's record is incomplete")?,
        hash: text("hash").ok_or("EmuWiz's record is incomplete")?,
        app_version: text("app_version").ok_or("EmuWiz's record is incomplete")?,
        patch_file: text("patch_file").ok_or("EmuWiz's record is incomplete")?,
        patch_sha256: text("patch_sha256").ok_or("EmuWiz's record is incomplete")?,
        config_block: text("config_block"),
        config_created: v["config_created"].as_bool().unwrap_or(false),
        addresses: v["addresses"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_u64().map(|n| n as u32))
                    .collect()
            })
            .unwrap_or_default(),
    }))
}

fn save_record(config_dir: &Path, record: &KeepRecord) -> Result<(), String> {
    let v = json!({
        "title_id": record.title_id, "hash": record.hash, "app_version": record.app_version,
        "patch_file": record.patch_file, "patch_sha256": record.patch_sha256,
        "config_block": record.config_block, "config_created": record.config_created,
        "addresses": record.addresses,
    });
    write_whole(
        &record_file(config_dir, &record.title_id),
        &serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?,
    )
}

/// Keeps `cheats` (`address, width, value`) for the game in the RPCS3 profile
/// at `config_dir`. One line per cheat says what happened.
pub fn keep_all(
    config_dir: &Path,
    state: EmulatorState,
    hash: &ProgramHash,
    title_id: &str,
    app_version: &str,
    cheats: &[(u32, u8, u32)],
) -> Vec<String> {
    let mut said = Vec::new();
    let label = format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    for (address, width, value) in cheats {
        let result = (|| -> Result<(), String> {
            let patch_path = config_dir.join(kept_patch_file(title_id));
            let config_path = config_dir.join(CONFIG);
            let ours = read_optional(&patch_path)?;
            let config = read_optional(&config_path)?;
            let previous = load_record(config_dir, title_id)?;
            let plan = plan_keep(
                state,
                &KeptCheat {
                    hash: hash.clone(),
                    title_id: title_id.to_string(),
                    app_version: app_version.to_string(),
                    address: *address,
                    width: *width,
                    value: *value,
                },
                ours.as_deref(),
                config.as_deref(),
                previous.as_ref(),
            )
            .map_err(|e| e.to_string())?;
            backup(&patch_path, &label)?;
            backup(&config_path, &label)?;
            write_whole(&patch_path, &plan.patch_bytes)?;
            write_whole(&config_path, &plan.config_bytes)?;
            save_record(config_dir, &plan.record)
        })();
        said.push(match result {
            Ok(()) => format!(
                "Kept the cheat at {address:#010x}: RPCS3 applies it each time the game starts \
                 (it is the patch \"{}\" in RPCS3's Patch Manager)",
                super::rpcs3_keep::KEPT_DESCRIPTION
            ),
            Err(why) => format!("The cheat at {address:#010x} was not kept: {why}"),
        });
    }
    said
}

/// The places EmuWiz has written for the game (`address`, width, value).
pub fn kept_places(config_dir: &Path, title_id: &str) -> Vec<(u32, u8, u32)> {
    let Ok(Some(bytes)) = read_optional(&config_dir.join(kept_patch_file(title_id))) else {
        return Vec::new();
    };
    let Ok(parsed) = super::rpcs3_patch::parse_rpcs3_patch_yaml(&bytes) else {
        return Vec::new();
    };
    parsed
        .groups
        .iter()
        .flat_map(|g| g.entries.iter())
        .flat_map(|e| e.operations.iter())
        .filter_map(|o| {
            let width = match o.kind.as_str() {
                "byte" => 1u8,
                "be16" => 2,
                "be32" => 4,
                _ => return None,
            };
            let number = |t: &str| u32::from_str_radix(t.trim_start_matches("0x"), 16).ok();
            Some((number(&o.offset)?, width, number(&o.value)?))
        })
        .collect()
}

/// What a start of the game found of the cheats kept for it: for each place,
/// the bytes the running game holds. `read` gets the address and width and
/// returns the bytes. A cheat counts as kept only once it was seen in a
/// running game that was started after it was written.
pub fn restart_report(
    config_dir: &Path,
    title_id: &str,
    mut read: impl FnMut(u32, u8) -> Option<Vec<u8>>,
) -> Vec<String> {
    let mut lines = Vec::new();
    for (address, width, value) in kept_places(config_dir, title_id) {
        let want = &value.to_be_bytes()[4 - usize::from(width)..];
        lines.push(match read(address, width) {
            Some(now) if now == want => format!(
                "The cheat kept at {address:#010x} is in place after the restart (checked in \
                 the running game)."
            ),
            Some(_) => format!(
                "The cheat kept at {address:#010x} is NOT in place in this game: either the game \
                 is another version, RPCS3 did not load the patch, or the game set the value \
                 itself. Check Patch Manager in RPCS3."
            ),
            None => format!("The cheat kept at {address:#010x} could not be checked."),
        });
    }
    lines
}

/// Takes back the kept cheat at `address`, only if both files are as EmuWiz
/// left them and RPCS3 is closed.
pub fn undo_keep(
    config_dir: &Path,
    state: EmulatorState,
    title_id: &str,
    address: u32,
) -> Result<String, String> {
    let record =
        load_record(config_dir, title_id)?.ok_or("EmuWiz has kept nothing for this game")?;
    let patch_path = config_dir.join(&record.patch_file);
    let config_path = config_dir.join(CONFIG);
    let patch = read_optional(&patch_path)?.ok_or("EmuWiz's patch file is gone")?;
    let config = read_optional(&config_path)?.unwrap_or_default();
    let plan = plan_undo(state, &record, address, &patch, &config).map_err(|e| e.to_string())?;
    let label = format!(
        "undo-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    backup(&patch_path, &label)?;
    backup(&config_path, &label)?;
    match plan.patch_bytes {
        Some(bytes) => write_whole(&patch_path, &bytes)?,
        None => std::fs::remove_file(&patch_path).map_err(|e| e.to_string())?,
    }
    match plan.config_bytes {
        Some(bytes) => write_whole(&config_path, &bytes)?,
        None => std::fs::remove_file(&config_path).map_err(|e| e.to_string())?,
    }
    match plan.record {
        Some(next) => save_record(config_dir, &next)?,
        None => {
            let _ = std::fs::remove_file(record_file(config_dir, title_id));
        }
    }
    Ok(format!("Took back the kept cheat at {address:#010x}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "PPU-0123456789abcdef0123456789abcdef01234567";

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rpcs3-keepfiles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn hash() -> ProgramHash {
        ProgramHash::from_own_session(HASH, true).unwrap()
    }

    #[test]
    fn the_hash_is_read_from_a_log_line_that_names_it() {
        let log = format!(
            "noise\n·W LDR: PPU executable hash: {HASH}\nlater PPU-ffffffffffffffffffffffffffffffffffffffff hash"
        );
        assert_eq!(hash_in_log(&log).as_deref(), Some(HASH));
        assert_eq!(hash_in_log("PPU-123 hash"), None);
        assert_eq!(hash_in_log(&format!("no word here {HASH}")), None);
    }

    #[test]
    fn a_kept_cheat_is_written_whole_backed_up_and_taken_back() {
        let d = dir("roundtrip");
        std::fs::write(d.join("patch_config.yml"), "# the player's own\n").unwrap();
        let said = keep_all(
            &d,
            EmulatorState::Closed,
            &hash(),
            "NPEB00526",
            "01.00",
            &[(0x0010_0000, 4, 0x63)],
        );
        assert!(said[0].starts_with("Kept"), "{said:?}");
        let patch = std::fs::read_to_string(d.join("patches/EmuWiz-NPEB00526.yml")).unwrap();
        assert!(
            patch.contains(HASH) && patch.contains("0x00100000") && patch.contains("0x00000063"),
            "{patch}"
        );
        let config = std::fs::read_to_string(d.join("patch_config.yml")).unwrap();
        assert!(config.starts_with("# the player's own\n") && config.contains(HASH));
        assert!(
            std::fs::read_dir(&d)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains("emuwiz-backup"))
        );
        undo_keep(&d, EmulatorState::Closed, "NPEB00526", 0x0010_0000).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("patch_config.yml")).unwrap(),
            "# the player's own\n"
        );
        assert!(!d.join("patches/EmuWiz-NPEB00526.yml").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nothing_is_written_while_rpcs3_runs_or_is_not_known_closed() {
        for state in [EmulatorState::Running, EmulatorState::Unknown] {
            let d = dir("open");
            let said = keep_all(
                &d,
                state,
                &hash(),
                "NPEB00526",
                "01.00",
                &[(0x0010_0000, 4, 1)],
            );
            assert!(said[0].contains("not kept"), "{said:?}");
            assert!(!d.join("patches").exists() && !d.join("patch_config.yml").exists());
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn the_places_written_are_read_back_and_checked_against_a_running_game() {
        let d = dir("report");
        keep_all(
            &d,
            EmulatorState::Closed,
            &hash(),
            "NPEB00526",
            "01.00",
            &[(0x0010_0000, 4, 0x63), (0x0010_0010, 1, 7)],
        );
        let mut places = kept_places(&d, "NPEB00526");
        places.sort();
        assert_eq!(places, [(0x0010_0000, 4, 0x63), (0x0010_0010, 1, 7)]);
        let said = restart_report(&d, "NPEB00526", |a, w| match (a, w) {
            (0x0010_0000, 4) => Some(vec![0, 0, 0, 0x63]),
            (0x0010_0010, 1) => Some(vec![9]),
            _ => None,
        });
        assert!(
            said.iter()
                .any(|l| l.contains("0x00100000") && l.contains("in place after"))
        );
        assert!(
            said.iter()
                .any(|l| l.contains("0x00100010") && l.contains("NOT in place"))
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_value_in_the_heap_is_never_written() {
        let d = dir("heap");
        let said = keep_all(
            &d,
            EmulatorState::Closed,
            &hash(),
            "NPEB00526",
            "01.00",
            &[(0x3000_0010, 4, 1)],
        );
        assert!(
            said[0].contains("only be used while the game is running"),
            "{said:?}"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_unreadable_process_list_is_unknown_not_closed() {
        assert_eq!(
            state_in(Path::new("/nonexistent-proc")),
            EmulatorState::Unknown
        );
    }
}
