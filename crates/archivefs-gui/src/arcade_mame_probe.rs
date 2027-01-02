//! Blue-side wiring for per-set MAME routing of extracted Arcade set folders.
//!
//! The probe (two short MAME start-ups) never runs on the UI thread. Rendering
//! asks [`lookup`], which answers from an in-memory cache or starts ONE
//! background probe per key and answers [`Lookup::Checking`] until it
//! finishes; a registered repaint hook wakes the UI when a result arrives.
//! Background-readiness workers (already off the UI thread) use
//! [`with_blocking`] to wait for the same cached answer instead.
//!
//! Safety rails: a global cap on concurrent MAME processes, cancellation when
//! the selection moves on, failures/timeouts are never cached as answers
//! (retried with back-off), and nothing is persisted or written.
//!
//! Cache freshness (documented limits): a result is keyed on the executable,
//! the set folder and the extra rompaths, and is re-validated at most every
//! [`REVALIDATE_EVERY`] against a fingerprint of the set folder's mtime, the
//! newest mtime among its immediate entries, the collection (parent) folder's
//! mtime, each extra rompath's mtime and the mtimes of the dependency folders
//! MAME named. Edits deep inside a dependency folder that change none of these
//! are not seen until the user rechecks.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use archivefs_core::arcade_mame_routing::{
    ArcadeBlockReason, ArcadeMameVerdict, ArcadeReadiness, is_probe_safe_set_name, machine_rom_of,
    probe_arcade_set, read_extra_rompath_file, validate_extra_rompath,
};
use archivefs_core::arcade_set_correction::ArcadeSetCondition;
use archivefs_core::dat::dependency::{DependencyState, SetDependencyReport};
use archivefs_core::dat::set::{SetIdentity, SetResolution, SetState};
use archivefs_core::launch::{
    LaunchBlocker, LaunchBlockerKind, LaunchPlan, LaunchReadiness, LaunchTarget, LaunchWarning,
    LaunchWarningKind,
};

/// File (read only, optional) listing extra read-only MAME ROM search paths,
/// one absolute folder per line. Absent means none. This app never writes it.
pub(crate) const EXTRA_ROMPATHS_FILE: &str = "mame_extra_rompaths.txt";
const PROBE_TIMEOUT: Duration = Duration::from_secs(25);
/// Most MAME processes at once, across the whole app.
const MAX_CONCURRENT: usize = 2;
const REVALIDATE_EVERY: Duration = Duration::from_secs(2);
const BACKOFF_BASE: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// The least time between two asks of a program, even a changed one.
const CHANGED_PROGRAM_MIN_GAP: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(crate) struct ArcadeSetProbe {
    pub(crate) set: String,
    /// What MAME said about the set's files. `None` is "not known": the check
    /// gave no answer (timed out, stopped, MAME could not run), which says
    /// nothing about the set and must never make a complete set look
    /// incomplete. Readers fall back to the catalogue's own state.
    pub(crate) resolution: Option<SetResolution>,
    pub(crate) verdict: ArcadeMameVerdict,
    /// Playable, or which kind of problem it is.
    pub(crate) condition: ArcadeSetCondition,
    /// The configured folders, and the one EmuWiz prepared for this set.
    pub(crate) extra_rompaths: Vec<PathBuf>,
    /// Lines of the extra-rompath list that were ignored, with the reason.
    pub(crate) extra_diagnostics: Vec<String>,
    /// BIOS settings the verdict depends on (default-BIOS exemption, kept or
    /// withdrawn); a change makes the cached verdict be checked again.
    pub(crate) bios_evidence: Option<archivefs_core::arcade_mame_routing::BiosSettingsEvidence>,
}

#[derive(Debug, Clone)]
pub(crate) enum Lookup {
    /// A background probe is running; ask again after the repaint.
    Checking,
    Done(Arc<ArcadeSetProbe>),
}

type Id = (PathBuf, PathBuf, Vec<PathBuf>);

mod correction;
mod saved;

/// Size, modification and status-change time: a replacement that keeps the
/// old modification time is still seen.
type Stamp = Option<(u64, i64, i64, i64, i64)>;

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Fingerprint {
    /// The MAME program, so an upgrade discards what the old one said.
    emulator: Vec<Stamp>,
    /// The deployed commit of a Flatpak MAME, which changes on every update
    /// while its launcher stays the same.
    flatpak: Vec<PathBuf>,
    set: Stamp,
    newest_entry: Stamp,
    parent: Stamp,
    extras: Vec<Stamp>,
    deps: Vec<(PathBuf, Stamp)>,
}

struct Entry {
    fingerprint: Fingerprint,
    dep_names: Vec<String>,
    validated: Instant,
    probe: Arc<ArcadeSetProbe>,
}

struct Failure {
    /// The MAME program that failed: a new or replaced one is tried at once
    /// rather than after the back-off.
    emulator: Vec<Stamp>,
    at: Instant,
    attempts: u32,
    probe: Arc<ArcadeSetProbe>,
}

struct Inflight {
    cancel: Arc<AtomicBool>,
    foreground: bool,
    /// Tests share one process: a test standing in for the window stops only
    /// the checks its own thread asked for.
    #[cfg(test)]
    asked_by: std::thread::ThreadId,
}

#[derive(Default)]
struct State {
    done: HashMap<Id, Entry>,
    failed: HashMap<Id, Failure>,
    inflight: HashMap<Id, Inflight>,
    /// Answers being re-validated on a worker (never on the window thread).
    revalidating: std::collections::HashSet<Id>,
    /// Answers dropped because the folder changed: until MAME is asked again,
    /// a start that relied on the old answer is refused.
    dropped: std::collections::HashSet<Id>,
    running: usize,
}

struct Manager {
    state: Mutex<State>,
    changed: Condvar,
    repaint: Mutex<Option<eframe::egui::Context>>,
}

fn manager() -> &'static Manager {
    static MANAGER: OnceLock<Manager> = OnceLock::new();
    MANAGER.get_or_init(|| Manager {
        state: Mutex::new(State::default()),
        changed: Condvar::new(),
        repaint: Mutex::new(None),
    })
}

/// Lets a finished probe wake the UI. Safe to call every frame.
pub(crate) fn register_repaint(context: &eframe::egui::Context) {
    if let Ok(mut slot) = manager().repaint.lock()
        && slot.is_none()
    {
        *slot = Some(context.clone());
    }
}

fn wake_ui() {
    if let Ok(slot) = manager().repaint.lock()
        && let Some(context) = slot.as_ref()
    {
        // A probe has finished: its answer is collected by the next build.
        crate::emulator_setup::answers::arrived(context);
        context.request_repaint();
    }
}

thread_local! {
    /// Set only inside [`with_blocking`]: the cancel flag of a worker thread
    /// that may wait for a probe.
    static BLOCKING: Cell<Option<*const AtomicBool>> = const { Cell::new(None) };
}

/// Runs `f` with probes waited for (not started in the background). ONLY for
/// threads that are not the UI thread.
pub(crate) fn with_blocking<R>(cancel: &AtomicBool, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            BLOCKING.with(|b| b.set(None));
        }
    }
    BLOCKING.with(|b| b.set(Some(cancel as *const AtomicBool)));
    let _reset = Reset;
    f()
}

/// The validated extra rompaths and a diagnostic per ignored line.
pub(crate) fn configured_extra_rompaths() -> (Vec<PathBuf>, Vec<String>) {
    split_extra_rompaths(&extra_rompath_lines())
}

/// The extra rompaths as written: none of them is looked at.
pub(crate) fn extra_rompath_lines() -> Vec<PathBuf> {
    archivefs_core::app_dirs::config_path(EXTRA_ROMPATHS_FILE)
        .map(|file| read_extra_rompath_file(&file))
        .unwrap_or_default()
}

pub(crate) fn split_extra_rompaths(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
    let mut good = Vec::new();
    let mut diagnostics = Vec::new();
    for path in paths {
        match validate_extra_rompath(path) {
            Ok(canonical) if !good.contains(&canonical) => good.push(canonical),
            Ok(_) => {}
            Err(error) => diagnostics.push(format!("ignored extra ROM path: {error}")),
        }
    }
    (good, diagnostics)
}

fn stamp(path: &Path) -> Stamp {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

/// The text of a small launcher script, or nothing for any other program.
fn launcher_script(executable: &Path) -> Option<String> {
    std::fs::metadata(executable)
        .is_ok_and(|m| m.is_file() && m.len() <= 4096)
        .then(|| std::fs::read_to_string(executable).ok())
        .flatten()
        .filter(|text| text.starts_with("#!"))
}

/// Where a launcher running `flatpak run <app>` currently points, in the
/// system and the user installation.
fn flatpak_deployments(executable: &Path, installations: &[PathBuf]) -> Vec<PathBuf> {
    let Some(script) = launcher_script(executable) else {
        return Vec::new();
    };
    let words: Vec<&str> = script
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'']))
        .collect();
    if !words
        .iter()
        .any(|w| Path::new(w).file_name().is_some_and(|n| n == "flatpak"))
    {
        return Vec::new();
    }
    let apps = words
        .iter()
        .filter(|w| !w.starts_with('-') && !w.contains(['/', '=']) && w.matches('.').count() >= 2);
    apps.flat_map(|app| {
        installations.iter().filter_map(move |root| {
            std::fs::canonicalize(root.join("app").join(app).join("current/active")).ok()
        })
    })
    .collect()
}

fn flatpak_installations() -> Vec<PathBuf> {
    let user = std::env::var_os("FLATPAK_USER_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/flatpak"))
        });
    std::iter::once(PathBuf::from("/var/lib/flatpak"))
        .chain(user)
        .collect()
}

/// The configured program and, when it is a small launcher script, the programs it names by absolute path (`exec /usr/games/mame "$@"`). A launcher that
/// finds MAME through a `PATH` lookup is not followed.
fn emulator_stamps(executable: &Path) -> Vec<Stamp> {
    let mut stamps = vec![stamp(executable)];
    let script = launcher_script(executable);
    for word in script.iter().flat_map(|text| text.split_whitespace()) {
        let path = Path::new(word.trim_matches(['"', '\'']));
        // Programs only: a launcher's log or settings file changing is not a
        // new MAME.
        use std::os::unix::fs::PermissionsExt;
        if path.is_absolute()
            && std::fs::metadata(path)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            stamps.push(stamp(path));
        }
    }
    stamps
}

fn fingerprint(
    executable: &Path,
    set_path: &Path,
    extras: &[PathBuf],
    dep_names: &[String],
) -> Fingerprint {
    let newest_entry = std::fs::read_dir(set_path).ok().and_then(|entries| {
        entries
            .flatten()
            .filter_map(|e| stamp(&e.path()))
            .max_by_key(|s| (s.3, s.4))
    });
    let parent = set_path.parent();
    Fingerprint {
        emulator: emulator_stamps(executable),
        flatpak: flatpak_deployments(executable, &flatpak_installations()),
        set: stamp(set_path),
        newest_entry: newest_entry.map(Some).unwrap_or_default(),
        parent: parent.and_then(stamp),
        extras: extras.iter().map(|p| stamp(p)).collect(),
        deps: dependency_stamps(parent, extras, dep_names),
    }
}

/// A parent or BIOS set may be a folder or an archive, beside the set or in
/// an extra ROM path. A file rewritten in place changes neither folder's
/// stamp, so each is stamped itself.
fn dependency_stamps(
    parent: Option<&Path>,
    extras: &[PathBuf],
    dep_names: &[String],
) -> Vec<(PathBuf, Stamp)> {
    let mut stamps = Vec::new();
    // The links of a prepared folder are named by their whole path: each is
    // stamped as the file it leads to.
    let (links, dep_names): (Vec<&String>, Vec<&String>) =
        dep_names.iter().partition(|name| name.starts_with('/'));
    stamps.extend(
        links
            .into_iter()
            .map(|link| (PathBuf::from(link), stamp(Path::new(link)))),
    );
    for root in parent
        .into_iter()
        .chain(extras.iter().map(PathBuf::as_path))
    {
        for name in &dep_names {
            for suffix in ["", ".zip", ".7z"] {
                let path = root.join(format!("{name}{suffix}"));
                if suffix.is_empty()
                    && let Ok(entries) = std::fs::read_dir(&path)
                {
                    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    files.sort();
                    stamps.extend(files.into_iter().map(|file| {
                        let stamp = stamp(&file);
                        (file, stamp)
                    }));
                }
                let stamp = stamp(&path);
                stamps.push((path, stamp));
            }
        }
    }
    stamps
}

/// The set name when `path` is a safely named set folder or ZIP set, which
/// MAME reads from the folder holding it.
fn plain_set(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let name = if metadata.is_dir() {
        path.file_name()?
    } else if metadata.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        path.file_stem()?
    } else {
        return None;
    };
    let set = name.to_str()?.to_string();
    is_probe_safe_set_name(&set).then_some(set)
}

/// Non-blocking (on the UI thread) answer for `set_dir`. `None` when the path
/// is not a plain set folder.
pub(crate) fn lookup(executable: &Path, set_dir: &Path) -> Option<Lookup> {
    let (extras, diagnostics) = configured_extra_rompaths();
    lookup_with(executable, set_dir, &extras, &diagnostics)
}

/// How many times a held answer was dropped (its folder, parent, BIOS set or
/// MAME program changed, or a recheck was asked for). The drawn launch input
/// is rebuilt when this moves, so the card asks MAME again by itself instead of
/// staying on an answer that is gone.
static ANSWERS_DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn note_answer_dropped() {
    ANSWERS_DROPPED.fetch_add(1, Ordering::Relaxed);
}

/// Counts one dropped answer, as the probe does when a set changes.
#[cfg(test)]
pub(crate) fn note_answer_dropped_for_test() {
    note_answer_dropped();
}

pub(crate) fn answers_dropped() -> u64 {
    ANSWERS_DROPPED.load(Ordering::Relaxed)
}

/// As [`lookup`] but NEVER starts a probe: only reports an answer or a probe
/// that the catalogue-gated readiness build already started. Click-time code
/// uses this so it cannot probe an uncatalogued folder.
pub(crate) fn peek(executable: &Path, set_dir: &Path) -> Option<Lookup> {
    let (extras, diagnostics) = configured_extra_rompaths();
    lookup_inner(executable, set_dir, &extras, &diagnostics, false)
}

pub(crate) fn lookup_with(
    executable: &Path,
    set_dir: &Path,
    extras: &[PathBuf],
    diagnostics: &[String],
) -> Option<Lookup> {
    lookup_inner(executable, set_dir, extras, diagnostics, true)
}

fn lookup_inner(
    executable: &Path,
    set_dir: &Path,
    extras: &[PathBuf],
    diagnostics: &[String],
    may_start: bool,
) -> Option<Lookup> {
    let set = plain_set(set_dir)?;
    let id: Id = (
        executable.to_path_buf(),
        set_dir.to_path_buf(),
        extras.to_vec(),
    );
    let blocking = BLOCKING.with(Cell::get);
    loop {
        let mut state = manager().state.lock().ok()?;
        if let Some(entry) = state.done.get_mut(&id) {
            if entry.validated.elapsed() < REVALIDATE_EVERY {
                return Some(Lookup::Done(entry.probe.clone()));
            }
            if blocking.is_none() {
                // The window thread never lists or stats the set folder: the
                // answer already held is returned now, and a worker checks
                // that it is still current (a changed folder drops it, so the
                // next lookup asks MAME again).
                let held = entry.probe.clone();
                let known = entry.fingerprint.clone();
                let dep_names = entry.dep_names.clone();
                if state.revalidating.insert(id.clone()) {
                    let held = held.clone();
                    let (executable, set_dir, extras) = (
                        executable.to_path_buf(),
                        set_dir.to_path_buf(),
                        extras.to_vec(),
                    );
                    let id = id.clone();
                    std::thread::spawn(move || {
                        let now = fingerprint(&executable, &set_dir, &extras, &dep_names);
                        let bios_current = held
                            .bios_evidence
                            .as_ref()
                            .is_none_or(|evidence| evidence.is_current());
                        if let Ok(mut state) = manager().state.lock() {
                            state.revalidating.remove(&id);
                            if now == known && bios_current {
                                if let Some(entry) = state.done.get_mut(&id) {
                                    entry.validated = Instant::now();
                                }
                            } else {
                                state.done.remove(&id);
                                state.dropped.insert(id.clone());
                                note_answer_dropped();
                            }
                        }
                        wake_ui();
                    });
                }
                return Some(Lookup::Done(held));
            }
            let now = fingerprint(executable, set_dir, extras, &entry.dep_names);
            // Throttled to REVALIDATE_EVERY; re-lists and re-hashes only the
            // recorded ini folders and files, and only for a verdict that
            // depends on them.
            let bios_current = entry
                .probe
                .bios_evidence
                .as_ref()
                .is_none_or(|evidence| evidence.is_current());
            if now == entry.fingerprint && bios_current {
                entry.validated = Instant::now();
                return Some(Lookup::Done(entry.probe.clone()));
            }
            state.done.remove(&id);
        }
        // A program that changed since it failed is tried at once, but never
        // faster than the minimum gap: a launcher that rewrites itself on
        // every run would otherwise be asked again on every look.
        if state.failed.get(&id).is_some_and(|failure| {
            failure.at.elapsed() >= CHANGED_PROGRAM_MIN_GAP
                && failure.emulator != emulator_stamps(executable)
        }) {
            state.failed.remove(&id);
        }
        if let Some(failure) = state.failed.get(&id) {
            let wait = (BACKOFF_BASE * 2u32.saturating_pow(failure.attempts.saturating_sub(1)))
                .min(BACKOFF_MAX);
            if failure.at.elapsed() < wait {
                return Some(Lookup::Done(failure.probe.clone()));
            }
        }
        if state.inflight.contains_key(&id) {
            match blocking {
                None => return Some(Lookup::Checking),
                Some(cancel) => {
                    // SAFETY: the pointer is live for the whole `with_blocking` scope.
                    if unsafe { &*cancel }.load(Ordering::Relaxed) {
                        return Some(Lookup::Checking);
                    }
                    let _ = manager()
                        .changed
                        .wait_timeout(state, Duration::from_millis(100));
                    continue;
                }
            }
        }
        if !may_start {
            return None;
        }
        // Nothing cached or running: start it. A dropped answer is replaced.
        state.dropped.remove(&id);
        let cancel = Arc::new(AtomicBool::new(false));
        state.inflight.insert(
            id.clone(),
            Inflight {
                cancel: cancel.clone(),
                foreground: blocking.is_none(),
                #[cfg(test)]
                asked_by: std::thread::current().id(),
            },
        );
        drop(state);
        let job = Job {
            id,
            set,
            executable: executable.to_path_buf(),
            diagnostics: diagnostics.to_vec(),
            saved: saved::file(),
            places: correction::places(),
        };
        match blocking {
            None => {
                std::thread::spawn(move || {
                    run_job(&job, &cancel);
                    wake_ui();
                });
                return Some(Lookup::Checking);
            }
            Some(outer) => {
                // SAFETY: as above.
                let outer = unsafe { &*outer };
                let flag = AtomicBool::new(false);
                let result = std::thread::scope(|scope| {
                    let watcher = scope.spawn(|| {
                        while !flag.load(Ordering::Relaxed) {
                            if outer.load(Ordering::Relaxed) {
                                cancel.store(true, Ordering::Relaxed);
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    });
                    let result = run_job(&job, &cancel);
                    flag.store(true, Ordering::Relaxed);
                    let _ = watcher.join();
                    result
                });
                return Some(result.map_or(Lookup::Checking, Lookup::Done));
            }
        }
    }
}

struct Job {
    id: Id,
    set: String,
    executable: PathBuf,
    diagnostics: Vec<String>,
    saved: Option<PathBuf>,
    places: correction::Places,
}

fn answer(job: &Job, verdict: ArcadeMameVerdict) -> ArcadeSetProbe {
    let (_, set_dir, extras) = &job.id;
    let blocked = verdict.readiness == ArcadeReadiness::Blocked;
    // No answer from MAME says nothing about the set: its state is not known.
    let unknown = verdict
        .block_reason
        .is_some_and(ArcadeBlockReason::is_no_answer);
    let resolution = SetResolution {
        identity: SetIdentity {
            source_id: "mame-installed".to_string(),
            game_name: job.set.clone(),
        },
        archive_path: set_dir.clone(),
        state: if blocked {
            SetState::Incomplete
        } else {
            SetState::Complete
        },
        members_required: Vec::new(),
        members_verified: Vec::new(),
        members_bad: Vec::new(),
        members_optional: Vec::new(),
        members_borrowed: Vec::new(),
        disks_required: Vec::new(),
        disks_identity_matched: Vec::new(),
        disks_parent_required: Vec::new(),
        dependencies: SetDependencyReport {
            state: DependencyState::NotApplicable,
            requirements: Vec::new(),
        },
    };
    ArcadeSetProbe {
        resolution: (!unknown).then_some(resolution),
        set: job.set.clone(),
        verdict,
        condition: ArcadeSetCondition::Ready,
        extra_rompaths: extras.clone(),
        extra_diagnostics: job.diagnostics.clone(),
        bios_evidence: None,
    }
}

/// An answer kept from an earlier run, if nothing it rested on has changed.
fn remembered(job: &Job) -> Option<(Fingerprint, Vec<String>, Arc<ArcadeSetProbe>)> {
    let (executable, set_dir, extras) = &job.id;
    let saved = saved::find(job.saved.as_deref()?, executable, set_dir, extras)?;
    let now = fingerprint(executable, set_dir, extras, &saved.dep_names);
    if saved.build != saved::build() || saved.fingerprint != now {
        return None;
    }
    let verdict = ArcadeMameVerdict {
        readiness: if saved.warnings.is_empty() {
            ArcadeReadiness::Ready
        } else {
            ArcadeReadiness::ReadyWithWarning
        },
        block_reason: None,
        blockers: Vec::new(),
        warnings: saved.warnings,
        notes: saved.notes,
    };
    let mut probe = answer(job, verdict);
    probe.condition = saved.condition;
    probe.extra_rompaths.extend(saved.prepared);
    Some((now, saved.dep_names, Arc::new(probe)))
}

fn acquire_slot(cancel: &AtomicBool) -> bool {
    let manager = manager();
    let Ok(mut state) = manager.state.lock() else {
        return false;
    };
    while state.running >= MAX_CONCURRENT {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        state = match manager
            .changed
            .wait_timeout(state, Duration::from_millis(100))
        {
            Ok((guard, _)) => guard,
            Err(_) => return false,
        };
    }
    state.running += 1;
    true
}

/// One of the [`MAX_CONCURRENT`] places, given back when it goes.
struct Slot<'a> {
    cancel: &'a AtomicBool,
    held: Cell<bool>,
}

impl archivefs_core::arcade_set_correction::MameSlot for Slot<'_> {
    fn release(&self) {
        if self.held.replace(false) {
            if let Ok(mut state) = manager().state.lock() {
                state.running = state.running.saturating_sub(1);
            }
            manager().changed.notify_all();
        }
    }

    fn take(&self) -> bool {
        if !self.held.get() {
            self.held.set(acquire_slot(self.cancel));
        }
        self.held.get()
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        use archivefs_core::arcade_set_correction::MameSlot as _;
        self.release();
    }
}

/// Runs one probe and records the outcome. `None` when cancelled.
fn run_job(job: &Job, cancel: &AtomicBool) -> Option<Arc<ArcadeSetProbe>> {
    let (_, set_dir, extras) = (&job.id.0, &job.id.1, &job.id.2);
    // A cancelled probe leaves no trace in the caches.
    let finish = |_cancelled: bool| {
        if let Ok(mut state) = manager().state.lock() {
            state.inflight.remove(&job.id);
        }
        manager().changed.notify_all();
    };
    if let Some((fingerprint, dep_names, probe)) = remembered(job) {
        if let Ok(mut state) = manager().state.lock() {
            state.inflight.remove(&job.id);
            state.failed.remove(&job.id);
            state.done.insert(
                job.id.clone(),
                Entry {
                    fingerprint,
                    dep_names,
                    validated: Instant::now(),
                    probe: probe.clone(),
                },
            );
        }
        manager().changed.notify_all();
        return Some(probe);
    }
    use archivefs_core::arcade_set_correction::MameSlot as _;
    let slot = Slot {
        cancel,
        held: Cell::new(false),
    };
    if !slot.take() {
        finish(true);
        return None;
    }
    // Taken before the probe so a change during it is seen next time.
    let before = fingerprint(&job.executable, set_dir, extras, &[]);
    let probe = probe_arcade_set(
        &job.executable,
        &job.set,
        set_dir,
        extras,
        PROBE_TIMEOUT,
        cancel,
    );
    let listings = correction::listings();
    let corrected = correction::correct(job, probe, cancel, &slot);
    let probe = corrected.probe;
    let failed = corrected.unfinished
        || probe
            .verdict
            .block_reason
            .is_some_and(ArcadeBlockReason::is_no_answer);
    let blocked = probe.verdict.readiness == ArcadeReadiness::Blocked;
    let dep_names = {
        use archivefs_core::arcade_mame_routing::VerifyProblemKind;
        let mut names: Vec<String> = probe
            .verify
            .problems
            .iter()
            .filter_map(|p| match &p.kind {
                VerifyProblemKind::NotFound {
                    dependency: Some(d),
                } => Some(d.clone()),
                _ => None,
            })
            .collect();
        // The parent and BIOS/device sets a successful answer relied on.
        if let Some(facts) = &probe.facts {
            names.extend(facts.rom_of.clone());
            names.extend(facts.device_refs.iter().cloned());
            // A clone's BIOS set is named by its parent, not by the clone.
            if let Some(parent) = &facts.clone_of {
                names.extend(machine_rom_of(
                    &job.executable,
                    parent,
                    PROBE_TIMEOUT,
                    cancel,
                ));
            }
        }
        // The set's own other forms: a folder beside a ZIP, or the reverse.
        names.push(job.set.clone());
        names.extend(
            corrected
                .relied_on
                .iter()
                .filter_map(|link| link.to_str().map(str::to_owned)),
        );
        names.sort();
        names.dedup();
        names
    };
    // Held until the parent query above, a MAME process too, has ended.
    drop(slot);
    if cancel.load(Ordering::Relaxed) {
        finish(true);
        return None;
    }
    let mut fp = before;
    fp.deps = fingerprint(&job.executable, set_dir, extras, &dep_names).deps;
    let mut built = answer(job, probe.verdict);
    built.bios_evidence = probe.bios_evidence;
    built.condition = corrected.condition;
    built
        .extra_rompaths
        .extend(corrected.rompaths.iter().cloned());
    let result = Arc::new(built);
    if let Some(file) = &job.saved {
        let (executable, set_dir, extras) = &job.id;
        let keep = (!blocked && !failed && result.bios_evidence.is_none()).then(|| saved::Saved {
            executable: executable.clone(),
            set_path: set_dir.clone(),
            extras: extras.clone(),
            build: saved::build(),
            fingerprint: fp.clone(),
            dep_names: dep_names.clone(),
            condition: corrected.condition,
            prepared: corrected.rompaths.clone(),
            warnings: result.verdict.warnings.clone(),
            notes: result.verdict.notes.clone(),
        });
        saved::put(file, (executable, set_dir, extras), keep);
    }
    if let Ok(mut state) = manager().state.lock() {
        state.inflight.remove(&job.id);
        if failed {
            let attempts = state.failed.get(&job.id).map_or(0, |f| f.attempts) + 1;
            state.failed.insert(
                job.id.clone(),
                Failure {
                    emulator: fp.emulator.clone(),
                    at: Instant::now(),
                    attempts,
                    probe: result.clone(),
                },
            );
        } else if correction::outdated(listings, result.condition) {
            // The collection's listing ended meanwhile: ask again with it.
            state.done.remove(&job.id);
        } else {
            state.failed.remove(&job.id);
            if state.done.len() > 512 {
                state.done.clear();
            }
            state.done.insert(
                job.id.clone(),
                Entry {
                    fingerprint: fp,
                    dep_names,
                    validated: Instant::now(),
                    probe: result.clone(),
                },
            );
        }
    }
    manager().changed.notify_all();
    Some(result)
}

/// Forget every cached answer (and back-off) for `set_dir`, for any
/// executable or extra paths: the explicit "Recheck readiness" path.
pub(crate) fn invalidate_path(set_dir: &Path) {
    if let Ok(mut state) = manager().state.lock() {
        if let Some(file) = saved::file() {
            saved::forget(&file, set_dir);
        }
        state.done.retain(|id, _| id.1 != set_dir);
        state.failed.retain(|id, _| id.1 != set_dir);
        note_answer_dropped();
        // Asking again replaces a dropped answer: a start that relied on the
        // old one is no longer refused for ever.
        state.dropped.retain(|id| id.1 != set_dir);
    }
}

/// Closing EmuWiz: stops every running MAME check and gives each a moment
/// (its process group is killed within ~10 ms of the flag) so none is left
/// behind. A cancelled check leaves no trace in the caches.
pub(crate) fn cancel_all() {
    cancel_where(|_| true);
}

/// Stops the running checks `chosen` names, and waits (up to 300 ms) for those
/// to be gone. [`cancel_all`] chooses every one; a test chooses its own so it
/// does not stop another test's check running beside it.
fn cancel_where(chosen: impl Fn(&Id) -> bool) {
    let named: Vec<Id> = manager().state.lock().map_or_else(
        |_| Vec::new(),
        |state| {
            state
                .inflight
                .iter()
                .filter(|(id, _)| chosen(id))
                .map(|(id, flight)| {
                    flight.cancel.store(true, Ordering::Relaxed);
                    id.clone()
                })
                .collect()
        },
    );
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline
        && manager()
            .state
            .lock()
            .is_ok_and(|state| named.iter().any(|id| state.inflight.contains_key(id)))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Right before MAME starts, on the worker: whether the answer held for this
/// set folder still describes it. The window may have returned a held answer
/// while a worker was still re-validating it; a folder that changed since is
/// refused here with a reason, and its answer is dropped so the next Play asks
/// MAME again. A ZIP set is held the same way (its size and time are in the
/// fingerprint), so an exchanged ZIP is refused too. A set judged without the
/// probe holds no answer and is not refused here.
pub(crate) fn still_holds(executable: &Path, set_dir: &Path) -> Result<(), String> {
    let (extras, _) = configured_extra_rompaths();
    let id: Id = (
        executable.to_path_buf(),
        set_dir.to_path_buf(),
        extras.clone(),
    );
    let (held, was_dropped) = manager().state.lock().map_or((None, false), |state| {
        (
            state
                .done
                .get(&id)
                .map(|entry| (entry.fingerprint.clone(), entry.dep_names.clone())),
            state.dropped.contains(&id),
        )
    });
    let changed = "The game's files or MAME changed since EmuWiz checked it with MAME. Press Play again and it will be checked again.";
    let Some((known, dep_names)) = held else {
        // No answer is held. A folder that was never probed (judged another
        // way) is not this check's to refuse; one whose answer was dropped is.
        return if was_dropped {
            Err(changed.into())
        } else {
            Ok(())
        };
    };
    if fingerprint(executable, set_dir, &extras, &dep_names) == known {
        return Ok(());
    }
    if let Ok(mut state) = manager().state.lock() {
        state.done.remove(&id);
        state.dropped.insert(id);
        note_answer_dropped();
    }
    Err(changed.into())
}

/// Stops foreground probes for any folder other than `keep`: the window has
/// moved on to another game. A background worker looking at some other game
/// says nothing about what is open, so it stops nothing (the library's
/// readiness pass otherwise stopped the open game's check at every game).
pub(crate) fn cancel_foreground_except(keep: Option<&Path>) {
    if BLOCKING.with(Cell::get).is_some() {
        return;
    }
    if let Ok(state) = manager().state.lock() {
        for (id, flight) in state.inflight.iter() {
            #[cfg(test)]
            if flight.asked_by != std::thread::current().id() {
                continue;
            }
            if flight.foreground && Some(id.1.as_path()) != keep {
                flight.cancel.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// The launch blocker for a Blocked verdict, with MAME's exact reason.
pub(crate) fn blocker_for(probe: &ArcadeSetProbe) -> LaunchBlocker {
    let verdict = &probe.verdict;
    let kind = match verdict.block_reason {
        Some(ArcadeBlockReason::RomsIncomplete | ArcadeBlockReason::RomsWrongVersion) => {
            LaunchBlockerKind::MameSetIncomplete
        }
        Some(ArcadeBlockReason::UnknownSet) => LaunchBlockerKind::MameSetUnknown,
        Some(ArcadeBlockReason::BiosOrDeviceMissing) => LaunchBlockerKind::MameDependencyBlocked,
        // No answer from MAME (timed out, cancelled, could not run): not a
        // refusal, so it must not read as one.
        Some(ArcadeBlockReason::CheckFailed) => LaunchBlockerKind::MameCheckDidNotFinish,
        Some(ArcadeBlockReason::MameCouldNotRun) => LaunchBlockerKind::MameCouldNotRun,
        Some(ArcadeBlockReason::SetFolderNotUsable) => LaunchBlockerKind::MameSetFolderNotUsable,
        _ => LaunchBlockerKind::MameSetVerdictUnavailable,
    };
    let mut detail = verdict.blockers.join("; ");
    for line in &probe.extra_diagnostics {
        detail.push_str(&format!(" ({line})"));
    }
    LaunchBlocker::new(kind, detail)
}

pub(crate) fn checking_blocker() -> LaunchBlocker {
    LaunchBlocker::new(
        LaunchBlockerKind::MameSetVerdictUnavailable,
        "Checking this machine with MAME…",
    )
}

/// Why MAME cannot be asked about a set the catalogue knows by another name:
/// it finds a set by its file name, so the file's name would be answering for
/// a different game.
pub(crate) fn renamed_set(path: &Path, catalogued: Option<&str>) -> Option<LaunchBlocker> {
    let catalogued = catalogued?;
    let file = plain_set(path)?;
    (!file.eq_ignore_ascii_case(catalogued)).then(|| {
        LaunchBlocker::new(
            LaunchBlockerKind::MameSetVerdictUnavailable,
            format!(
                "this set is named {file}, but your DAT catalogue identifies it as {catalogued}. MAME finds a set by its file name, so it cannot start it as {catalogued} until it has that name"
            ),
        )
    })
}

/// Refuses MAME for a set [`renamed_set`] explains.
pub(crate) fn refuse(plan: &mut LaunchPlan, blocker: LaunchBlocker) {
    for candidate in &mut plan.candidates {
        if matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "mame",
                ..
            }
        ) {
            candidate.blockers.insert(0, blocker.clone());
            candidate.readiness = LaunchReadiness::Blocked;
        }
    }
    recount(plan);
}

fn recount(plan: &mut LaunchPlan) {
    let count = |r: LaunchReadiness| plan.candidates.iter().filter(|c| c.readiness == r).count();
    plan.summary.ready = count(LaunchReadiness::Ready);
    plan.summary.ready_with_warnings = count(LaunchReadiness::ReadyWithWarnings);
    plan.summary.blocked = count(LaunchReadiness::Blocked);
}

/// Puts the installed MAME's answer on the MAME candidate: its own words
/// replace the set blockers of a refused set, and its warnings are added to a
/// startable one. Where it disagrees with what the catalogue said
/// (`catalogue`), that is stated; identification is unaffected either way.
pub(crate) fn apply_verdict(
    plan: &mut LaunchPlan,
    probe: &ArcadeSetProbe,
    catalogue: Option<SetState>,
) {
    let blocked = probe.verdict.readiness == ArcadeReadiness::Blocked;
    let mut lines: Vec<String> = probe
        .verdict
        .warnings
        .iter()
        .chain(probe.extra_diagnostics.iter())
        .cloned()
        .collect();
    if !blocked && catalogue == Some(SetState::Incomplete) {
        lines.push(
            "Your DAT catalogue lists this set as incomplete, but the installed MAME accepts it"
                .to_string(),
        );
    }
    for candidate in &mut plan.candidates {
        if !matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "mame",
                ..
            }
        ) {
            continue;
        }
        // The installed MAME judged this set, not the persisted DAT join.
        candidate.content.provenance = "this set, as judged by the installed MAME".into();
        if blocked {
            let mut blocker = blocker_for(probe);
            // Only a real answer from MAME may say it cannot start the set.
            if catalogue == Some(SetState::Complete)
                && !probe
                    .verdict
                    .block_reason
                    .is_some_and(ArcadeBlockReason::is_no_answer)
            {
                blocker.detail.push_str(
                    ". Your DAT catalogue identifies this set as complete, but the installed MAME cannot start it as it is",
                );
            }
            candidate.blockers.retain(|b| {
                !matches!(
                    b.kind,
                    LaunchBlockerKind::MameSetIncomplete
                        | LaunchBlockerKind::MameSetUnknown
                        | LaunchBlockerKind::MameDependencyBlocked
                        | LaunchBlockerKind::MameSetVerdictUnavailable
                        | LaunchBlockerKind::MameCheckDidNotFinish
                        | LaunchBlockerKind::MameCouldNotRun
                        | LaunchBlockerKind::MameSetFolderNotUsable
                )
            });
            candidate.blockers.insert(0, blocker);
            candidate.readiness = LaunchReadiness::Blocked;
        } else if candidate.readiness != LaunchReadiness::Blocked && !lines.is_empty() {
            for line in &lines {
                candidate.warnings.push(LaunchWarning::new(
                    LaunchWarningKind::MameMachineFlagged,
                    line.clone(),
                ));
            }
            candidate.readiness = LaunchReadiness::ReadyWithWarnings;
        }
    }
    recount(plan);
}

#[cfg(test)]
pub(crate) mod tests;
