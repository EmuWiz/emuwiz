//! Successful answers kept between runs, so a restart does not re-check every
//! game. An entry is used only while the fingerprint it was made with still
//! matches: the MAME program (and the Flatpak deployment behind it), the set,
//! the parent and BIOS/device sets it relied on, the collection folder, the
//! extra ROM paths and this EmuWiz build. Refusals, failures and answers that
//! depend on MAME's BIOS settings are never kept. Read and written only by the
//! background probe job.

use super::{Fingerprint, Stamp};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE: &str = "arcade_readiness.json";
const LIMIT: usize = 4000;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Saved {
    pub(super) executable: PathBuf,
    pub(super) set_path: PathBuf,
    pub(super) extras: Vec<PathBuf>,
    pub(super) build: Stamp,
    pub(super) fingerprint: Fingerprint,
    pub(super) dep_names: Vec<String>,
    pub(super) condition: archivefs_core::arcade_set_correction::ArcadeSetCondition,
    /// The ROM paths EmuWiz prepared for this set, searched before its own.
    pub(super) prepared: Vec<PathBuf>,
    pub(super) warnings: Vec<String>,
    pub(super) notes: Vec<String>,
}

impl Saved {
    fn is_for(&self, executable: &Path, set_path: &Path, extras: &[PathBuf]) -> bool {
        self.executable == executable && self.set_path == set_path && self.extras == extras
    }
}

static LOCK: Mutex<()> = Mutex::new(());

/// Where answers are kept; `None` keeps nothing.
#[cfg(not(test))]
pub(super) fn file() -> Option<PathBuf> {
    archivefs_core::app_dirs::data_path(FILE).ok()
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FILE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests never touch a real data folder.
#[cfg(test)]
pub(super) fn file() -> Option<PathBuf> {
    let _ = FILE;
    TEST_FILE.with(|f| f.borrow().clone())
}

/// This build of EmuWiz: its verdict rules may differ from another's.
pub(super) fn build() -> Stamp {
    super::stamp(&std::env::current_exe().ok()?)
}

fn read(file: &Path) -> Vec<Saved> {
    std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write(file: &Path, entries: &[Saved]) {
    let Ok(bytes) = serde_json::to_vec(entries) else {
        return;
    };
    let tmp = file.with_extension("json.tmp");
    // A cache: a failed write only means the game is checked again.
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

pub(super) fn find(
    file: &Path,
    executable: &Path,
    set_path: &Path,
    extras: &[PathBuf],
) -> Option<Saved> {
    let _guard = LOCK.lock().ok()?;
    read(file)
        .into_iter()
        .find(|s| s.is_for(executable, set_path, extras))
}

/// Forgets every answer kept for `set_path`: an explicit recheck.
pub(super) fn forget(file: &Path, set_path: &Path) {
    let Ok(_guard) = LOCK.lock() else {
        return;
    };
    let mut entries = read(file);
    let before = entries.len();
    entries.retain(|s| s.set_path != set_path);
    if entries.len() != before {
        write(file, &entries);
    }
}

/// Replaces the answer for this set; `None` only forgets it.
pub(super) fn put(
    file: &Path,
    (executable, set_path, extras): (&Path, &Path, &[PathBuf]),
    entry: Option<Saved>,
) {
    let Ok(_guard) = LOCK.lock() else {
        return;
    };
    let mut entries = read(file);
    let before = entries.len();
    entries.retain(|s| !s.is_for(executable, set_path, extras));
    if entry.is_none() && entries.len() == before {
        return;
    }
    entries.extend(entry);
    let excess = entries.len().saturating_sub(LIMIT);
    entries.drain(..excess);
    write(file, &entries);
}
