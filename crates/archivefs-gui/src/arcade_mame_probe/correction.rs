//! Hands a set MAME refused to [`archivefs_core::arcade_set_correction`] and
//! keeps the collection's file index for it. Runs inside the probe job, in
//! the place the job already holds among the MAME processes.

use super::{ArcadeReadiness, Job, PROBE_TIMEOUT, manager, wake_ui};
use archivefs_core::arcade_mame_routing::ArcadeProbe;
use archivefs_core::arcade_set_correction::{
    ArcadeSetCondition, Corrected, CorrectionRequest, MameSlot, correct_arcade_set, rom_index,
};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Where correction keeps its own files. Absent: the set is only judged.
#[derive(Clone, Default)]
pub(super) struct Places {
    pub(super) folder: Option<PathBuf>,
    pub(super) library: Option<PathBuf>,
}

/// Paths only; the folder itself is made by the job, not here.
#[cfg(not(test))]
pub(super) fn places() -> Places {
    Places {
        folder: Some(PathBuf::new()),
        library: archivefs_core::default_database_path().ok(),
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_PLACES: std::cell::RefCell<Places> = std::cell::RefCell::default();
}

/// Tests never touch the real cache or library.
#[cfg(test)]
pub(super) fn places() -> Places {
    TEST_PLACES.with(|places| places.borrow().clone())
}

fn folder(places: &Places) -> Option<PathBuf> {
    let folder = places.folder.clone()?;
    if folder.as_os_str().is_empty() {
        return archivefs_core::arcade_set_correction::play_folder().ok();
    }
    Some(folder)
}

pub(super) fn correct(
    job: &Job,
    first: ArcadeProbe,
    cancel: &AtomicBool,
    slot: &dyn MameSlot,
) -> Corrected {
    let (_, set_path, extras) = &job.id;
    let folder = (first.verdict.readiness == ArcadeReadiness::Blocked)
        .then(|| folder(&job.places))
        .flatten();
    let mut corrected = correct_arcade_set(
        &CorrectionRequest {
            executable: &job.executable,
            set: &job.set,
            set_path,
            extra_rompaths: extras,
            library: job.places.library.as_deref().filter(|path| path.is_file()),
            folder: folder.as_deref(),
            timeout: PROBE_TIMEOUT,
            cancel,
            slot,
        },
        first,
    );
    if let (true, Some(folder)) = (corrected.look_further, folder)
        && look_through(folder, set_path, extras, job.places.library.clone())
        && let Some(said) = corrected.probe.verdict.blockers.first_mut()
    {
        said.push_str(". EmuWiz is still looking through the rest of your arcade folders");
    }
    corrected
}

/// Folders whose listing was started since EmuWiz was. One try each: a
/// folder that cannot be listed must not be asked for ever.
static STARTED: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());
static RUNNING: Mutex<usize> = Mutex::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// How many listings have ended.
pub(super) fn listings() -> u64 {
    FINISHED.load(Ordering::Acquire)
}

/// Whether an answer about missing files began before a listing ended.
pub(super) fn outdated(since: u64, condition: ArcadeSetCondition) -> bool {
    since != listings() && wants_files(condition)
}

/// Lists the arcade folders once, in the background, and has the games that
/// miss files checked again when that is done. `true` while it is running.
fn look_through(
    folder: PathBuf,
    set_path: &Path,
    extras: &[PathBuf],
    library: Option<PathBuf>,
) -> bool {
    let mut roots: Vec<PathBuf> = set_path
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(extras.iter().cloned())
        .collect();
    let (Ok(mut started), Ok(mut running)) = (STARTED.lock(), RUNNING.lock()) else {
        return false;
    };
    roots.retain(|root| !started.contains(&(folder.clone(), root.clone())));
    if roots.is_empty() {
        return *running > 0;
    }
    started.extend(roots.iter().map(|root| (folder.clone(), root.clone())));
    *running += 1;
    drop((started, running));
    std::thread::spawn(move || {
        // The other drives' arcade folders too: a file may be in any of them.
        for other in library
            .filter(|library| library.is_file())
            .map(|library| rom_index::arcade_folders(&library))
            .unwrap_or_default()
        {
            if !roots.contains(&other) {
                roots.push(other);
            }
        }
        rom_index::refresh(&folder, &roots, &AtomicBool::new(false));
        if let Ok(mut running) = RUNNING.lock() {
            *running -= 1;
        }
        if let Ok(mut state) = manager().state.lock() {
            FINISHED.fetch_add(1, Ordering::AcqRel);
            state
                .done
                .retain(|_, entry| !wants_files(entry.probe.condition));
        }
        wake_ui();
    });
    true
}

fn wants_files(condition: ArcadeSetCondition) -> bool {
    use ArcadeSetCondition as C;
    matches!(
        condition,
        C::SharedBiosMissing
            | C::ParentOrDeviceMissing
            | C::WrongRevision
            | C::ChdMissing
            | C::Incomplete
    )
}

#[cfg(test)]
mod tests;
