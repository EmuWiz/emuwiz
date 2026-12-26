//! What the last BIOS Setup check found, remembered for the game cards.
//!
//! The BIOS page inspects the player's BIOS folder on a worker and records
//! here, per kind of file (for example "PS2 BIOS"), whether a file by an
//! expected name was found, and when. A card only reads this memory: it never
//! scans because a card is shown, and never looks at a disk on the window's
//! thread (the file is read once, on a worker). Found means a file with an
//! expected name was there at that check; the table has no hashes, so it is not
//! proof the file is the right one.

use crate::bios_projection::BiosProjectionPlan;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE_NAME: &str = "bios-last-check.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindResult {
    pub kind: String,
    pub found: bool,
    /// Seconds since the Unix epoch.
    pub checked_at: u64,
}

/// What the last check said about one kind of file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastCheck {
    Found,
    NotFound,
    NeverChecked,
}

#[derive(Default)]
struct Memory {
    loading_started: bool,
    /// A check of this session has been recorded: it is newer than the file.
    recorded: bool,
    results: Vec<KindResult>,
}

static MEMORY: Mutex<Memory> = Mutex::new(Memory {
    loading_started: false,
    recorded: false,
    results: Vec::new(),
});

fn memory() -> std::sync::MutexGuard<'static, Memory> {
    MEMORY.lock().unwrap_or_else(|held| held.into_inner())
}

/// One result per kind of file the plans name by file name; found if any plan
/// found it.
#[must_use]
pub fn results_from_plans(plans: &[BiosProjectionPlan], checked_at: u64) -> Vec<KindResult> {
    let mut results: Vec<KindResult> = Vec::new();
    for plan in plans {
        for (requirement, found) in plan.requirements.iter().zip(&plan.matches) {
            if requirement.expected_filenames.is_empty() {
                continue;
            }
            // A plan holds the one file found by an expected name; when two
            // of the names were there it holds none, but says so in a warning.
            let ambiguous = format!(
                "{} has ambiguous or conflicting source evidence.",
                requirement.name
            );
            let found = found.is_some() || plan.warnings.contains(&ambiguous);
            match results.iter_mut().find(|r| r.kind == requirement.name) {
                Some(known) => known.found |= found,
                None => results.push(KindResult {
                    kind: requirement.name.clone(),
                    found,
                    checked_at,
                }),
            }
        }
    }
    results
}

fn file() -> Option<PathBuf> {
    crate::app_dirs::data_dir()
        .ok()
        .map(|dir| dir.join(FILE_NAME))
}

fn write_at(file: &Path, results: &[KindResult]) {
    if let Some(dir) = file.parent()
        && std::fs::create_dir_all(dir).is_ok()
        && let Ok(mut tmp) = tempfile::NamedTempFile::new_in(dir)
        && let Ok(bytes) = serde_json::to_vec(results)
    {
        use std::io::Write;
        if tmp.write_all(&bytes).is_ok() {
            let _ = tmp.persist(file);
        }
    }
}

fn read_at(file: &Path) -> Vec<KindResult> {
    std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Remembers a finished check in memory only.
pub fn record(plans: &[BiosProjectionPlan], checked_at: u64) -> Vec<KindResult> {
    let results = results_from_plans(plans, checked_at);
    let mut held = memory();
    held.loading_started = true;
    held.recorded = true;
    held.results = results.clone();
    results
}

/// [`record`], and keeps it in the data folder for the next session. Call it
/// from a worker, never from the window's thread.
pub fn record_and_save(plans: &[BiosProjectionPlan], checked_at: u64) {
    let results = record(plans, checked_at);
    if let Some(file) = file() {
        write_at(&file, &results);
    }
}

/// What the last check said about `kind`. Only memory is read; the first call
/// starts one worker that loads the remembered file.
#[must_use]
pub fn last_check(kind: &str) -> LastCheck {
    let start_loading = {
        let mut held = memory();
        let start = !held.loading_started;
        held.loading_started = true;
        start
    };
    if start_loading && let Some(file) = file() {
        let _ = std::thread::Builder::new()
            .name("bios-last-check".into())
            .spawn(move || {
                let results = read_at(&file);
                let mut held = memory();
                // A check that finished meanwhile is newer than the file.
                if !held.recorded {
                    held.results = results;
                }
            });
    }
    match memory().results.iter().find(|r| r.kind == kind) {
        Some(result) if result.found => LastCheck::Found,
        Some(_) => LastCheck::NotFound,
        None => LastCheck::NeverChecked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bios_projection::{inspect_master_root, plan_projections};

    #[test]
    fn a_check_is_remembered_per_kind_and_read_from_memory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("SCPH-10000.BIN"), b"not a real bios").unwrap();
        let inventory = inspect_master_root(dir.path()).unwrap();
        let plans = plan_projections(&inventory).plans;
        let results = results_from_plans(&plans, 42);
        let ps2 = results.iter().find(|r| r.kind == "PS2 BIOS").unwrap();
        assert!(ps2.found && ps2.checked_at == 42);
        assert!(!results.iter().find(|r| r.kind == "PS1 BIOS").unwrap().found);
        // Kinds the table does not name by file are not reported at all.
        assert!(
            results
                .iter()
                .all(|r| r.kind != "BIOS/device ROM dependencies")
        );

        // Two of the expected names in the folder: a file by name is there.
        let both = tempfile::tempdir().unwrap();
        std::fs::write(both.path().join("SCPH-10000.BIN"), b"x").unwrap();
        std::fs::write(both.path().join("SCPH-30004R.BIN"), b"y").unwrap();
        let both = plan_projections(&inspect_master_root(both.path()).unwrap()).plans;
        let both = results_from_plans(&both, 7);
        assert!(both.iter().find(|r| r.kind == "PS2 BIOS").unwrap().found);

        // Persisted and read back unchanged.
        let file = dir.path().join(FILE_NAME);
        write_at(&file, &results);
        assert_eq!(read_at(&file), results);
        assert!(read_at(&dir.path().join("missing.json")).is_empty());

        // The card's read: three states.
        record(&[], 1);
        assert_eq!(last_check("PS2 BIOS"), LastCheck::NeverChecked);
        record(&plans, 2);
        assert_eq!(last_check("PS2 BIOS"), LastCheck::Found);
        assert_eq!(last_check("PS1 BIOS"), LastCheck::NotFound);
        record(&[], 3);
    }
}
