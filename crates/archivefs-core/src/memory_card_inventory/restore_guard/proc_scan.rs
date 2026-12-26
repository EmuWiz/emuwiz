//! Process observations never waive an unresolved live holder.
//!
//! The scan answers "is this binding's emulator running, or is anything
//! visibly holding the file?" from the processes it can read: executable, command line,
//! Flatpak/AppImage launch routes, Flatpak app scope, and descriptor tables.
//! Any such evidence reports `Running`. Names are only ever used to refuse,
//! never to clear a process.
//!
//! A process whose descriptor table cannot be read (another user, root, a
//! container, a non-dumpable process) makes the result `Unknown`. The one
//! exception is a scan made while the caller holds a kernel lease on the card
//! (`observe_under_card_lease`): the lease was granted only while no other
//! descriptor at all was open on the card (readers included), and it breaks
//! on any later open for writing. So the question that process's descriptors
//! would answer is answered by the kernel for every process instead, and the
//! process is reported as covered by the lease. A read-only open made after
//! the lease was granted is not seen; it cannot change the card, and a later
//! open for writing breaks the lease. That says nothing about what
//! the process is. It is only sound because the card operations hold the
//! lease across their whole publication window and reverse the exchange if
//! it breaks (see `card_lease` and `restore_guard`). A broken lease reports
//! `Running`. A process whose identity cannot be read stays `Unknown` even
//! under a lease, because the emulator check cannot be run on it.
use super::*;

#[derive(Clone, Debug)]
pub struct ProcScanReport {
    pub state: EmulatorQuiescence,
    pub card_holders: Vec<u32>,
    pub emulator_processes: Vec<u32>,
    /// Processes that could not be inspected and block (`Unknown`).
    pub unreadable_processes: Vec<u32>,
    pub listing_unavailable: bool,
    /// The caller's card lease broke during the scan: some process (possibly
    /// one we cannot inspect) opened the card for writing.
    pub card_open_for_writing: bool,
    /// Processes whose descriptors could not be read, whose part of the
    /// question was answered by the caller's intact card lease instead. Not
    /// a statement about what they are.
    pub covered_by_lease: Vec<u32>,
}

/// The shared running check's answer, for now only: callers check again
/// immediately before writing. Only `Closed` may let a write through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningCheck {
    pub state: EmulatorQuiescence,
    /// For `Running`: which program. For `Unknown`: what could not be read.
    /// `None` for `Closed`.
    pub message: Option<String>,
}
impl RunningCheck {
    /// Nothing was looked at, because another scan had not ended yet: worth
    /// asking again after a moment. Until then it is as unknown as any other.
    pub(crate) fn another_scan_was_running(&self) -> bool {
        self.state == EmulatorQuiescence::Unknown
            && self
                .message
                .as_ref()
                .is_some_and(|message| message.starts_with(EARLIER_CHECK))
    }
}

const EARLIER_CHECK: &str = "An earlier check is still waiting for a program";

/// The longest the running check waits for its scan (see
/// [`ProcScanQuiescence::running_check`]).
pub const RUNNING_CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

thread_local! {
    static WINDOW_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the calling thread as the window (GUI) thread, where the running
/// check must never run: it reads every process and can wait seconds.
pub fn mark_window_thread() {
    WINDOW_THREAD.with(|flag| flag.set(true));
}

fn on_window_thread() -> bool {
    WINDOW_THREAD.with(std::cell::Cell::get)
}

/// The process lists with a running-check scan in progress (one each).
static SCANS_IN_PROGRESS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Held by the one running-check scan of a process list; freed when that
/// scan ends, however late.
struct ScanSlot(PathBuf);
impl ScanSlot {
    fn take(root: &Path) -> Option<Self> {
        let mut busy = SCANS_IN_PROGRESS.lock().unwrap_or_else(|p| p.into_inner());
        if busy.iter().any(|r| r == root) {
            return None;
        }
        busy.push(root.to_path_buf());
        Some(Self(root.to_path_buf()))
    }
}
impl Drop for ScanSlot {
    fn drop(&mut self) {
        SCANS_IN_PROGRESS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|r| r != &self.0);
    }
}

/// As if a scan of `root` were in progress, until the answer is dropped.
#[cfg(test)]
pub(crate) fn scan_in_progress(root: &Path) -> impl Send + use<> {
    ScanSlot::take(root).expect("no scan is in progress")
}

/// A binding naming only the emulator: no file, no game.
fn emulator_binding(emulator: &str) -> DirectorySaveBinding {
    DirectorySaveBinding {
        game: ResolvedSaveGame::Unique(String::new()),
        emulator: emulator.to_string(),
        profile: String::new(),
        artifact_type: SaveArtifactType::Other,
    }
}

pub struct ProcScanQuiescence {
    proc_root: PathBuf,
    /// The emulator executables the person configured (a chosen AppImage
    /// under any file name). Matched only by the scan for a save that does
    /// not exist yet, so every present-save scan is exactly as before.
    executables: Vec<PathBuf>,
}
impl ProcScanQuiescence {
    pub fn new() -> Self {
        Self::with_root(PathBuf::from("/proc"))
    }
    pub fn with_root(proc_root: PathBuf) -> Self {
        Self {
            proc_root,
            executables: Vec::new(),
        }
    }
    /// Also count a process running one of `executables` (as given and as
    /// resolved) as the emulator, in [`Self::report_for_missing_target`].
    ///
    /// Only stored here: each path is resolved when a scan runs (for the
    /// running check, on its worker, within its time limit), never on the
    /// caller's thread, where a program on a stalled mount could hang it.
    pub fn with_executables(mut self, executables: impl IntoIterator<Item = PathBuf>) -> Self {
        for executable in executables {
            if !self.executables.contains(&executable) {
                self.executables.push(executable);
            }
        }
        self
    }
    /// The configured programs as given and as resolved.
    fn resolved_executables(&self) -> Vec<PathBuf> {
        let mut all = self.executables.clone();
        for executable in &self.executables {
            if let Ok(real) = fs::canonicalize(executable)
                && !all.contains(&real)
            {
                all.push(real);
            }
        }
        all
    }
    /// Strict scan: every uninspectable process is `Unknown`.
    pub fn report(&self, binding: &DirectorySaveBinding) -> ProcScanReport {
        self.scan(binding, None, false, false)
    }
    /// [`Self::report`] for a save that may not exist yet: if the file
    /// itself is absent ("not found", in a real folder reached without
    /// following a link), the same strict scan runs with no file to check
    /// for holders. Used only by a restore that publishes without replacing
    /// (#774); every other caller keeps "missing" as `Unknown`.
    pub fn report_for_missing_target(&self, binding: &DirectorySaveBinding) -> ProcScanReport {
        self.scan(binding, None, true, false)
    }
    /// Scan while the caller holds `lease` on the card (see module docs).
    pub fn report_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        lease: &CardWriteLease,
    ) -> ProcScanReport {
        self.scan(binding, Some(lease), false, false)
    }
    /// Is `emulator` running at all, whichever files it has open? For
    /// settings an emulator reads at start and rewrites on exit (cheat
    /// lists, controller setups), where no file proves anything.
    ///
    /// The same identity checks as every other scan (name, program file,
    /// launch route, Flatpak scope, markers, and [`Self::with_executables`]
    /// for a renamed program), but no file and no descriptor evidence:
    /// `Running` on an emulator identity; `Unknown` when the process list
    /// cannot be read, the emulator has no identity here, or a process's
    /// name, command line or cgroup cannot be read (it could be the
    /// emulator); otherwise `Closed`. Unreadable descriptors alone never
    /// make it `Unknown` (root processes whose names are readable); a
    /// hidden program file gets the wider word match instead.
    ///
    /// RetroArch is always asked about as a whole: the PlayStation-cores
    /// exception belongs to the card scan and is never applied here.
    ///
    /// `ignore` drops processes the caller has proved its own (Cheat
    /// Finder's session RetroArch); they count neither way.
    pub(super) fn report_emulator(
        &self,
        emulator: &str,
        ignore: &dyn Fn(u32) -> bool,
    ) -> ProcScanReport {
        let emulator = if emulator.eq_ignore_ascii_case(RETROARCH_FOR_PLAYSTATION_CARDS) {
            "retroarch"
        } else {
            emulator
        };
        let mut report = self.scan(&emulator_binding(emulator), None, false, true);
        report.emulator_processes.retain(|pid| !ignore(*pid));
        report.unreadable_processes.retain(|pid| !ignore(*pid));
        report.state = if !report.emulator_processes.is_empty() {
            EmulatorQuiescence::Running
        } else if report.listing_unavailable || !report.unreadable_processes.is_empty() {
            EmulatorQuiescence::Unknown
        } else {
            EmulatorQuiescence::Closed
        };
        report
    }
    /// [`Self::report_emulator`] with a plain sentence saying what to do,
    /// for `Running` (which program) and `Unknown` (why it cannot be told).
    ///
    /// Never on the window thread (refused as `Unknown`, and a panic in a
    /// debug build), and never longer than [`RUNNING_CHECK_LIMIT`]: the
    /// scan runs on its own worker, because reading a stuck process's
    /// command line can hang, and a worker that does not answer in time is
    /// abandoned with the answer `Unknown`.
    pub fn running_check(&self, emulator: &str, ignore: &dyn Fn(u32) -> bool) -> RunningCheck {
        self.running_check_within(emulator, ignore, RUNNING_CHECK_LIMIT)
    }
    pub(super) fn running_check_within(
        &self,
        emulator: &str,
        ignore: &dyn Fn(u32) -> bool,
        limit: std::time::Duration,
    ) -> RunningCheck {
        let unknown = |message: String| RunningCheck {
            state: EmulatorQuiescence::Unknown,
            message: Some(message),
        };
        if on_window_thread() {
            debug_assert!(false, "the running check was asked on the window thread");
            return unknown(format!(
                "EmuWiz could not check whether {emulator} is running (it was asked at the wrong moment). Try again; if this keeps happening, please report it."
            ));
        }
        // One scan at a time: a scan stuck on a read that never returns
        // keeps its worker; while it is stuck no other is started (so they
        // never pile up), and the answer is Unknown.
        let Some(slot) = ScanSlot::take(&self.proc_root) else {
            return unknown(format!(
                "{EARLIER_CHECK} on this computer that is not responding, so EmuWiz cannot tell whether {emulator} is running. Try again in a moment."
            ));
        };
        let scanner = Self {
            proc_root: self.proc_root.clone(),
            executables: self.executables.clone(),
        };
        let asked = emulator.to_string();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("running-check".into())
            .spawn(move || {
                let report = scanner.report_emulator(&asked, &|_| false);
                // Freed before the answer is sent, so a check made straight
                // after this one (as callers do before writing) never finds
                // the slot still taken.
                drop(slot);
                let _ = sender.send(report);
            });
        let report = match spawned.map(|_| receiver.recv_timeout(limit)) {
            Ok(Ok(report)) => report,
            _ => {
                return unknown(format!(
                    "Checking whether {emulator} is running took too long, because a program on this computer is not responding. Try again in a moment."
                ));
            }
        };
        // `ignore` is applied here, on the caller's side, exactly as in
        // `report_emulator`.
        let mut report = report;
        report.emulator_processes.retain(|pid| !ignore(*pid));
        report.unreadable_processes.retain(|pid| !ignore(*pid));
        let state = if !report.emulator_processes.is_empty() {
            EmulatorQuiescence::Running
        } else if report.listing_unavailable || !report.unreadable_processes.is_empty() {
            EmulatorQuiescence::Unknown
        } else {
            EmulatorQuiescence::Closed
        };
        let message = match state {
            EmulatorQuiescence::Running => report.emulator_processes.first().map(|pid| {
                // The short name only: it never blocks on a stuck process.
                let program = fs::read(self.proc_root.join(pid.to_string()).join("comm"))
                    .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
                    .unwrap_or_default();
                format!(
                    "{emulator} is running (program \"{program}\", process {pid}). Close it and try again."
                )
            }),
            EmulatorQuiescence::Unknown => Some(match report.unreadable_processes.first() {
                Some(pid) => format!(
                    "EmuWiz could not see which program process {pid} is, so it cannot tell whether {emulator} is running. Try again in a moment; if this keeps happening, close {emulator} and anything that started it, then try again."
                ),
                None if EmulatorIdentity::for_binding(&emulator_binding(emulator)).is_none()
                    && EmulatorIdentity::running_check_only(emulator).is_none() =>
                {
                    format!(
                        "EmuWiz does not know how to recognise {emulator} while it runs, so it cannot make this change safely. Please report this so {emulator} can be added."
                    )
                }
                None => format!(
                    "EmuWiz could not read the list of running programs, so it cannot tell whether {emulator} is running. Try again in a moment."
                ),
            }),
            _ => None,
        };
        RunningCheck { state, message }
    }
    fn scan(
        &self,
        binding: &DirectorySaveBinding,
        lease: Option<&CardWriteLease>,
        missing_ok: bool,
        identity_only: bool,
    ) -> ProcScanReport {
        let executables = if self.executables.is_empty() {
            Vec::new()
        } else {
            self.resolved_executables()
        };
        let configured_executable = |value: &str| {
            let value = Path::new(value.trim().trim_end_matches(" (deleted)"));
            !value.as_os_str().is_empty() && executables.iter().any(|known| known == value)
        };
        let known = EmulatorIdentity::for_binding(binding).or_else(|| {
            identity_only
                .then(|| EmulatorIdentity::running_check_only(&binding.emulator))
                .flatten()
        });
        let mut report = ProcScanReport {
            state: EmulatorQuiescence::Unknown,
            card_holders: Vec::new(),
            emulator_processes: Vec::new(),
            unreadable_processes: Vec::new(),
            listing_unavailable: false,
            card_open_for_writing: false,
            covered_by_lease: Vec::new(),
        };
        // An emulator this scan has no identity for cannot be looked for,
        // so it can never be called closed (found by MERCURY 2026-12-05:
        // such a label used to be scanned as PCSX2 and could read Closed
        // while that emulator ran with the file loaded and shut).
        let Some(who) = known else {
            report.listing_unavailable = true;
            return report;
        };
        // A save that does not exist yet (only when the caller asked, see
        // `report_for_missing_target`) still gets the full process scan:
        // only the check for programs holding it open has nothing to look
        // at. Only "not found" for the file itself, in a real folder reached
        // without following a link; any other error stays Unknown.
        let card = match fs::metadata(&binding.profile) {
            // No file at all: only the emulator's identity is asked for.
            _ if identity_only => None,
            Ok(card) => Some(card),
            Err(error)
                if missing_ok
                    && error.kind() == std::io::ErrorKind::NotFound
                    && missing_in_real_folder(Path::new(&binding.profile)) =>
            {
                None
            }
            Err(_) => {
                report.listing_unavailable = true;
                return report;
            }
        };
        // A lease on some other inode proves nothing about this card.
        let lease = lease.filter(|lease| {
            card.as_ref()
                .is_some_and(|card| lease.inode() == Some((card.dev(), card.ino())))
        });
        let Ok(entries) = fs::read_dir(&self.proc_root) else {
            report.listing_unavailable = true;
            return report;
        };
        // Uninspectable processes whose identity is readable.
        let mut uninspectable = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                report.listing_unavailable = true;
                continue;
            };
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == std::process::id() {
                continue;
            } // own read-only pins are not emulator holders
            let dir = entry.path();
            // Zombie processes have already closed their descriptor table. Exited
            // processes and these readable terminal states do not poison scans.
            if fs::read_to_string(dir.join("status")).is_ok_and(|status| {
                status.lines().any(|line| {
                    line.starts_with("State:") && line.split_whitespace().nth(1) == Some("Z")
                })
            }) {
                continue;
            }
            let seen_before = report.emulator_processes.len();
            let mut identity_unreadable = false;
            let mut cgroup_unreadable = false;
            let mut descriptors_unreadable = false;
            let mut tokens_seen: Vec<String> = Vec::new();
            let mut cgroup_text = String::new();
            for leaf in ["comm", "cmdline"] {
                match fs::read(dir.join(leaf)) {
                    Ok(bytes) => {
                        // Lossy, never dropped: a non-UTF-8 byte in a path must
                        // not hide the emulator's name from the match.
                        let tokens: Vec<String> = bytes
                            .split(|byte| *byte == 0)
                            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                            .collect();
                        let executable = tokens.first().map(String::as_str).unwrap_or("");
                        let launcher = Path::new(executable.trim())
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("");
                        // `flatpak run <id>`, never `flatpak update <id>`;
                        // options (`--filesystem=/roms/mame`) name nothing.
                        let launches = match launcher {
                            "flatpak" => tokens.iter().any(|token| token == "run"),
                            "bwrap" => true,
                            _ => false,
                        };
                        if who.name(executable)
                            || (launches
                                && tokens.iter().skip(1).any(|token| {
                                    !token.starts_with('-')
                                        && (token.contains(who.flatpak_id) || who.name(token))
                                }))
                        {
                            report.emulator_processes.push(pid);
                        }
                        // Structured launch forms, read from where they sit in
                        // the command line, never from a word somewhere in it.
                        if leaf == "cmdline" && who.launch_arguments(&tokens) {
                            report.emulator_processes.push(pid);
                        }
                        // The configured executable, by path (missing-save
                        // scan only, see `executables`).
                        if card.is_none() && leaf == "cmdline" && configured_executable(executable)
                        {
                            report.emulator_processes.push(pid);
                        }
                        tokens_seen.extend(tokens.iter().map(|token| token.to_string()));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound && !dir.exists() => {
                    }
                    Err(_) => identity_unreadable = true,
                }
            }
            // A Flatpak app scope is set by Flatpak/systemd for the app and
            // every process it starts, whatever their names. It is required
            // evidence only for waiving a process we cannot inspect.
            match fs::read_to_string(dir.join("cgroup")) {
                Ok(cgroup) => {
                    if who.scope(&cgroup) {
                        report.emulator_processes.push(pid);
                    }
                    cgroup_text = cgroup;
                }
                Err(_) => cgroup_unreadable = true,
            }
            // A marker in the cgroup refuses: the cgroup is set by the system
            // (RetroDECK's app scope), not typed by anyone.
            if who.marker(&cgroup_text) {
                report.emulator_processes.push(pid);
            }
            // A process is the emulator by what it *is*: its name, the file
            // it runs, how it was launched. A word in its command line is
            // not identity: `cargo test retroarch_journey_tests`, an editor
            // open on `retroarch.cfg` or a script given `--only retroarch`
            // are not RetroArch (found 2026-11-20: three such processes of
            // other sessions made every RetroArch save read "in use").
            //
            // The word match is kept only for a process whose executable
            // cannot be read (another user's, a container's): it cannot be
            // classified, so anything naming the emulator still refuses.
            // A process that has simply gone is not such a process.
            let executable = fs::read_link(dir.join("exe"));
            let executable_hidden = matches!(
                &executable,
                Err(error) if error.kind() != std::io::ErrorKind::NotFound
            ) && tokens_seen
                .iter()
                .skip(1)
                .any(|token| !token.trim().is_empty());
            if executable_hidden && tokens_seen.iter().any(|token| who.marker_argument(token)) {
                report.emulator_processes.push(pid);
            }
            // After an update or a replaced AppImage the kernel shows the
            // running file as "<path> (deleted)": still the same program.
            if card.is_none()
                && executable
                    .as_ref()
                    .is_ok_and(|executable| configured_executable(&executable.to_string_lossy()))
            {
                report.emulator_processes.push(pid);
            }
            if let Ok(executable) = executable
                && who.name(executable.to_string_lossy().trim_end_matches(" (deleted)"))
            {
                report.emulator_processes.push(pid);
            }
            // A descriptor can point into a stalled network or archive mount,
            // and following it (stat) then never returns. The scan of one
            // process's descriptors runs on a worker with a time limit; a
            // process that does not answer in time counts as unreadable
            // (fails closed), never as not holding the card.
            // An identity-only scan never reads descriptors (nothing there
            // answers its question).
            let descriptors = if identity_only {
                DescriptorScan::Clear
            } else {
                scan_descriptors(
                    dir.join("fd"),
                    card.as_ref().map(|card| (card.dev(), card.ino())),
                    DESCRIPTOR_SCAN_LIMIT,
                )
            };
            match descriptors {
                DescriptorScan::Holds => report.card_holders.push(pid),
                DescriptorScan::Clear => {}
                DescriptorScan::Gone if !dir.exists() => {}
                DescriptorScan::Gone | DescriptorScan::Unreadable => descriptors_unreadable = true,
                DescriptorScan::HoldsButUnreadable => {
                    report.card_holders.push(pid);
                    descriptors_unreadable = true;
                }
            }
            if !dir.exists() {
                continue;
            }
            // For a PlayStation card: a RetroArch seen in full (identity,
            // program file, cgroup, descriptors, memory map) that has only
            // cores loaded which cannot open such a card is not counted.
            // Anything less than that proof leaves it counted.
            if who.playstation_cores_only
                && report.emulator_processes.len() > seen_before
                && !identity_unreadable
                && !cgroup_unreadable
                && !descriptors_unreadable
                && fs::read_link(dir.join("exe")).is_ok()
                && loaded_cores_cannot_use_playstation_cards(&dir)
            {
                report.emulator_processes.truncate(seen_before);
            }
            // The running check reads no descriptors, so a process whose
            // program file is hidden gets the strict scan's wider match in
            // their place: any emulator name or Flatpak id among its
            // arguments (PCSX2 has no markers), or a marker. It is not made
            // Unknown for that alone: other users' processes all hide it.
            if identity_only
                && executable_hidden
                && tokens_seen.iter().any(|token| {
                    !token.starts_with('-')
                        && (who.name(token)
                            || token.contains(who.flatpak_id)
                            || who.marker_argument(token))
                })
            {
                report.emulator_processes.push(pid);
            }
            if identity_unreadable
                || (descriptors_unreadable && cgroup_unreadable)
                || (identity_only && cgroup_unreadable)
            {
                report.unreadable_processes.push(pid);
            } else if descriptors_unreadable {
                // Without readable descriptors, any emulator marker at all in
                // the command line counts, not only the executable.
                if tokens_seen.iter().any(|token| {
                    !token.starts_with('-') && (who.name(token) || token.contains(who.flatpak_id))
                }) || who.marker(&cgroup_text)
                    || tokens_seen.iter().any(|token| who.marker_argument(token))
                {
                    report.emulator_processes.push(pid);
                }
                uninspectable.push(pid);
            }
        }
        report.card_holders.sort_unstable();
        report.card_holders.dedup();
        report.emulator_processes.sort_unstable();
        report.emulator_processes.dedup();
        // Checked after the scan: a writer arriving during it breaks the lease.
        let covered = match lease {
            Some(lease) if lease.intact() => who.lease_waives_uninspectable,
            Some(_) => {
                report.card_open_for_writing = true;
                false
            }
            None => false,
        };
        for pid in uninspectable {
            if report.emulator_processes.contains(&pid) {
                continue;
            }
            if covered {
                report.covered_by_lease.push(pid);
            } else {
                report.unreadable_processes.push(pid);
            }
        }
        report.unreadable_processes.sort_unstable();
        report.covered_by_lease.sort_unstable();
        // "Running" only on emulator identity; holders and lease breaks say
        // that some program has the card, not which.
        report.state = if !report.emulator_processes.is_empty() {
            EmulatorQuiescence::Running
        } else if !report.card_holders.is_empty() || report.card_open_for_writing {
            EmulatorQuiescence::CardInUse
        } else if report.listing_unavailable || !report.unreadable_processes.is_empty() {
            EmulatorQuiescence::Unknown
        } else {
            EmulatorQuiescence::Closed
        };
        report
    }
}
impl Default for ProcScanQuiescence {
    fn default() -> Self {
        Self::new()
    }
}
impl QuiescenceProvider for ProcScanQuiescence {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.report(binding).state
    }
    fn observe_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        lease: &CardWriteLease,
    ) -> EmulatorQuiescence {
        self.report_under_card_lease(binding, lease).state
    }
    fn observe_missing_target(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.report_for_missing_target(binding).state
    }
}

/// `path` itself is absent (not even a dangling link) and its folder is a
/// real directory reached from `/` without following any link.
/// How long one process's descriptors may take to examine.
const DESCRIPTOR_SCAN_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

enum DescriptorScan {
    Clear,
    Holds,
    HoldsButUnreadable,
    /// The descriptor folder is not there (the process ended).
    Gone,
    Unreadable,
}

/// Examines `fd_dir` on a worker thread and waits at most `limit`. A worker
/// stuck in a stalled mount is abandoned; the answer is then `Unreadable`.
fn scan_descriptors(
    fd_dir: PathBuf,
    card: Option<(u64, u64)>,
    limit: std::time::Duration,
) -> DescriptorScan {
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("proc-fd-scan".into())
        .spawn(move || {
            let _ = sender.send(scan_descriptors_now(&fd_dir, card));
        });
    if spawned.is_err() {
        return DescriptorScan::Unreadable;
    }
    receiver
        .recv_timeout(limit)
        .unwrap_or(DescriptorScan::Unreadable)
}

fn scan_descriptors_now(fd_dir: &Path, card: Option<(u64, u64)>) -> DescriptorScan {
    let fds = match fs::read_dir(fd_dir) {
        Ok(fds) => fds,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return DescriptorScan::Gone,
        Err(_) => return DescriptorScan::Unreadable,
    };
    let (mut holds, mut unreadable) = (false, false);
    for fd in fds {
        match fd.and_then(|fd| fs::metadata(fd.path())) {
            Ok(metadata)
                if card
                    .is_some_and(|(dev, ino)| metadata.dev() == dev && metadata.ino() == ino) =>
            {
                holds = true
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => unreadable = true,
        }
    }
    match (holds, unreadable) {
        (true, true) => DescriptorScan::HoldsButUnreadable,
        (true, false) => DescriptorScan::Holds,
        (false, true) => DescriptorScan::Unreadable,
        (false, false) => DescriptorScan::Clear,
    }
}

fn missing_in_real_folder(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        && path.is_absolute()
        && path
            .parent()
            .is_some_and(|parent| crate::safe_read::open_directory_no_symlinks(parent).is_ok())
}

/// What counts as "the emulator is running" for one binding. Names are only
/// ever used to refuse. A binding gets the identity of the emulator it names
/// (RetroArch, PCSX2 and those in [`EmulatorIdentity::other_emulator`]); a
/// binding naming any other emulator has none, and its scan answers
/// `Unknown`.
struct EmulatorIdentity {
    names: &'static [&'static str],
    flatpak_id: &'static str,
    /// An intact card lease may stand in for the descriptors of a process we
    /// cannot inspect, but only when its name, command line and cgroup were
    /// all readable and carry no emulator marker. The lease answers exactly
    /// the question the unreadable descriptors would (does any process have
    /// the save open, or open it for writing), for every uid. Without an
    /// intact lease the process stays `Unknown`. For RetroArch, which opens
    /// its SRAM only briefly, an idle emulator is found by identity (inspected
    /// processes: name and `exe`; uninspectable ones: `markers`), not by the
    /// lease.
    lease_waives_uninspectable: bool,
    /// Substrings (lowercase) that mark a process we cannot inspect as the
    /// emulator or a launcher of it, wherever they appear in its name,
    /// command line or cgroup. Used only for uninspectable processes, where
    /// the alternative is `Unknown`; refusal only, never a clearance.
    markers: &'static [&'static str],
    /// Also match names like `retroarch_vulkan` / `retroarch32` (refusal only).
    loose_suffix: bool,
    /// A program started with `-L <something>_libretro.so` is a libretro
    /// front end running a core, whatever the program is called.
    libretro_core_argument: bool,
    /// Asked for a PlayStation memory card: a RetroArch that provably has
    /// only cores loaded that cannot open such a card is not this emulator.
    /// See [`loaded_cores_cannot_use_playstation_cards`].
    playstation_cores_only: bool,
}

/// Whether the libretro cores this process has loaded now (its memory map,
/// not how it was started: a core can be changed from the menu) are known
/// and none of them can open a PlayStation memory card. `false` whenever
/// that is not proven: the map cannot be read, no core is loaded, or a
/// loaded core is not one of the cores known to be for other machines (a
/// PlayStation core, or any core this list does not name).
///
/// This is the state at one moment: the person can load another core from
/// the menu afterwards. That is no different from an emulator started
/// after any "closed" answer, and is covered the same way: the card lease
/// and the open-card check hold for the whole write.
fn loaded_cores_cannot_use_playstation_cards(process: &Path) -> bool {
    let Ok(maps) = fs::read_to_string(process.join("maps")) else {
        return false;
    };
    let mut cores = 0usize;
    for line in maps.lines() {
        // The mapped file is the last field; a path may hold spaces.
        let Some(path) = line.splitn(6, char::is_whitespace).nth(5) else {
            continue;
        };
        let path = path.trim().trim_end_matches(" (deleted)");
        let name = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Some(core) = name.strip_suffix("_libretro.so") else {
            continue;
        };
        cores += 1;
        if !CORES_FOR_OTHER_MACHINES.contains(&core) {
            return false;
        }
    }
    cores > 0
}

/// Libretro cores (the file name before `_libretro.so`) that emulate
/// machines without PlayStation memory cards. Only a core named here can
/// clear a RetroArch for a PlayStation card; a PlayStation core, a new core
/// or a renamed one is not here and keeps refusing.
const CORES_FOR_OTHER_MACHINES: &[&str] = &[
    "gambatte",
    "sameboy",
    "tgbdual",
    "gearboy",
    "mgba",
    "gpsp",
    "vba_next",
    "vbam",
    "snes9x",
    "snes9x2002",
    "snes9x2005",
    "snes9x2010",
    "bsnes",
    "bsnes_hd_beta",
    "bsnes_mercury_accuracy",
    "bsnes_mercury_balanced",
    "bsnes_mercury_performance",
    "mesen",
    "mesen-s",
    "nestopia",
    "fceumm",
    "quicknes",
    "genesis_plus_gx",
    "genesis_plus_gx_wide",
    "picodrive",
    "blastem",
    "mupen64plus_next",
    "parallel_n64",
    "melonds",
    "melondsds",
    "desmume",
    "desmume2015",
    "stella",
    "stella2014",
    "atari800",
    "a5200",
    "prosystem",
    "handy",
    "virtualjaguar",
    "hatari",
    "fuse",
    "cap32",
    "crocods",
    "puae",
    "puae2021",
    "vice_x64",
    "vice_x64sc",
    "vice_x128",
    "vice_xvic",
    "vice_xplus4",
    "vice_xpet",
    "bluemsx",
    "fmsx",
    "o2em",
    "vecx",
    "mednafen_pce",
    "mednafen_pce_fast",
    "mednafen_supergrafx",
    "mednafen_lynx",
    "mednafen_ngp",
    "mednafen_wswan",
    "mednafen_vb",
    "mednafen_saturn",
    "mednafen_snes",
    "mednafen_gba",
    "yabause",
    "yabasanshiro",
    "kronos",
    "flycast",
    "dolphin",
    "citra",
    "ppsspp",
    "opera",
    "fbneo",
    "fbalpha2012",
    "mame",
    "mame2000",
    "mame2003",
    "mame2003_plus",
    "mame2010",
    "dosbox_pure",
    "dosbox_core",
    "scummvm",
];

/// Programs that run a script named in their first argument.
const SCRIPT_RUNNERS: &[&str] = &[
    "sh", "bash", "dash", "zsh", "ksh", "env", "python", "python3", "perl",
];

const RETROARCH_PROCESS_NAMES: &[&str] = &["retroarch"];

/// The Flatpak id of an emulator that has no Flatpak: no command-line token
/// and no cgroup line can contain a NUL, so it matches nothing.
const NO_FLATPAK: &str = "\0no Flatpak of this emulator exists";
/// The binding name for "RetroArch, as far as it could have a PlayStation
/// memory card": asked for card changes in place of plain `retroarch`, so a
/// RetroArch playing something else does not stop them.
pub const RETROARCH_FOR_PLAYSTATION_CARDS: &str = "retroarch playstation";

impl EmulatorIdentity {
    /// The identity to look for, or `None` for an emulator this scan does
    /// not know: never another emulator's identity in its place.
    fn for_binding(binding: &DirectorySaveBinding) -> Option<Self> {
        let playstation_cores_only = binding
            .emulator
            .eq_ignore_ascii_case(RETROARCH_FOR_PLAYSTATION_CARDS);
        if binding.emulator.eq_ignore_ascii_case("retroarch") || playstation_cores_only {
            Some(Self {
                names: RETROARCH_PROCESS_NAMES,
                flatpak_id: "org.libretro.RetroArch",
                lease_waives_uninspectable: true,
                loose_suffix: true,
                libretro_core_argument: true,
                markers: &["retroarch", "libretro", "retrodeck"],
                playstation_cores_only,
            })
        } else if let Some(identity) = Self::other_emulator(&binding.emulator) {
            Some(identity)
        } else if binding.emulator.eq_ignore_ascii_case("pcsx2") {
            Some(Self {
                names: PS2_EMULATOR_PROCESS_NAMES,
                flatpak_id: "net.pcsx2.PCSX2",
                lease_waives_uninspectable: true,
                loose_suffix: false,
                libretro_core_argument: false,
                markers: &[],
                playstation_cores_only: false,
            })
        } else {
            None
        }
    }

    /// Emulators added for save-continuity snapshots. Each is matched by its
    /// own executable names (native, AppImage and the binary an AppImage
    /// mounts), its Flatpak app id and scope, and, for processes that cannot
    /// be inspected, a marker anywhere in the name, command line or cgroup.
    ///
    /// The names are deliberately the emulator's own: plain `dolphin` is
    /// KDE's file manager and is not listed. A name that is missing here
    /// cannot clear anything: an unlisted emulator build that keeps the save
    /// open is still caught by the kernel lease, and without a lease an
    /// uninspectable process keeps the answer `Unknown`. The running check
    /// has no lease: there a missing name reads `Closed`, so every program
    /// an emulator ships must be listed (or passed as the chosen program).
    fn other_emulator(emulator: &str) -> Option<Self> {
        const VICE_PROGRAMS: &[&str] = &[
            "x64", "x64sc", "xscpu64", "x64dtv", "x128", "xvic", "xplus4", "xpet", "xcbm2",
            "xcbm5x0", "vsid",
        ];
        let (names, flatpak_id, markers): (&'static [&'static str], _, &'static [&'static str]) =
            match emulator.to_ascii_lowercase().as_str() {
                "duckstation" => (
                    &["duckstation"],
                    "org.duckstation.DuckStation",
                    &["duckstation"],
                ),
                "dolphin" => (
                    &[
                        "dolphin-emu",
                        "dolphin-emu-nogui",
                        "dolphin-emu-qt",
                        "primehack",
                    ],
                    "org.DolphinEmu.dolphin-emu",
                    &["dolphin-emu", "dolphinemu", "dolphin_emu"],
                ),
                "rpcs3" => (&["rpcs3"], "net.rpcs3.RPCS3", &["rpcs3"]),
                // Flycast keeps its VMU cards open and writes them back.
                "flycast" => (&["flycast"], "org.flycast.Flycast", &["flycast"]),
                // FS-UAE writes its save states itself while it runs; the
                // launcher only starts it, but is refused as well.
                "fs-uae" => (
                    &["fs-uae", "fs-uae-launcher"],
                    "net.fsuae.FS-UAE",
                    &["fs-uae", "fsuae"],
                ),
                // PlayStation emulators EmuWiz does not configure, but which
                // can keep a PS1 card in memory and write it back later.
                "other playstation" => (
                    &["mednafen", "mednaffe", "epsxe", "pcsxr", "pcsx-redux"],
                    "com.github.AmatCoder.mednaffe",
                    &["mednafen", "mednaffe", "epsxe", "pcsxr", "pcsx-redux"],
                ),
                // Every VICE machine: one emulator, one program per machine.
                // Markers are matched inside any text, so only the names
                // too long to appear by chance (not "x64", "xpet", "vsid").
                "vice" => (
                    VICE_PROGRAMS,
                    "net.sf.VICE",
                    &[
                        "x64sc", "xscpu64", "x64dtv", "x128", "xplus4", "xcbm2", "xcbm5x0",
                    ],
                ),
                "snes9x" => (
                    &["snes9x", "snes9x-gtk", "snes9x-qt"],
                    "com.snes9x.Snes9x",
                    &["snes9x"],
                ),
                "ppsspp" => (
                    &["ppsspp", "ppssppsdl", "ppssppqt", "ppssppheadless"],
                    "org.ppsspp.PPSSPP",
                    &["ppsspp"],
                ),
                // xemu keeps its virtual hard drive open and writes it while
                // it runs: the drive is never read for saves meanwhile.
                // `xemu-kvm` is the owner's preferred build.
                "xemu" => (&["xemu", "xemu-kvm"], "app.xemu.xemu", &["xemu"]),
                // Computer emulators that write a kept disk in place. Names
                // as measured on a running instance of each (2026-12-05,
                // owner instruction on process identity): native packages of
                // all four, the Flathub build and the official AppImage of
                // Amiberry, the official AppImage of Atari800. An AppImage's
                // emulator process is called `AppRun`, which is never listed:
                // it is recognised by its executable (`…/usr/bin/amiberry`)
                // and its runtime parent (`Amiberry-<version>-…`).
                "amiberry" => (&["amiberry"], "com.blitterstudio.amiberry", &["amiberry"]),
                // No Flatpak of Atari800 or Caprice32 exists (Flathub,
                // upstream): nothing can match this id.
                "atari800" => (&["atari800"], NO_FLATPAK, &["atari800"]),
                "caprice32" => (&["cap32"], NO_FLATPAK, &["cap32"]),
                // Built from source; nobody packages it. `setarch -R`, which
                // EmuWiz starts it through, becomes beebjit itself.
                "beebjit" => (&["beebjit"], NO_FLATPAK, &["beebjit"]),
                // Measured: Ubuntu's `dosbox` 0.74-3. The Flathub id exists
                // but that build was not installed or measured here.
                "dosbox" => (&["dosbox"], "com.dosbox.DOSBox", &["dosbox"]),
                _ => return None,
            };
        Some(Self {
            names,
            flatpak_id,
            lease_waives_uninspectable: true,
            loose_suffix: true,
            libretro_core_argument: false,
            markers,
            playstation_cores_only: false,
        })
    }

    /// Emulators asked about only by the running check (no save of theirs
    /// is scanned with a file yet, so every save scan is unchanged). Names
    /// are the programs each project ships: native, AppImage and Flatpak.
    fn running_check_only(emulator: &str) -> Option<Self> {
        let (names, flatpak_id, markers): (&'static [&'static str], _, &'static [&'static str]) =
            match emulator.to_ascii_lowercase().as_str() {
                // xemu-kvm is the owner's build of xemu (hardware
                // acceleration); both are xemu.
                "xemu" => (&["xemu", "xemu-kvm"], "app.xemu.xemu", &["xemu"]),
                "cemu" => (&["cemu"], "info.cemu.Cemu", &["cemu"]),
                "melonds" => (&["melonds"], "net.kuribo64.melonDS", &["melonds"]),
                "mame" => (
                    &["mame", "mame64", "groovymame"],
                    "org.mamedev.MAME",
                    &["mame"],
                ),
                "stella" => (&["stella"], "io.github.stella_emu.Stella", &["stella"]),
                "hatari" => (&["hatari"], "org.tuxfamily.Hatari", &["hatari"]),
                "azahar" => (
                    &["azahar", "azahar-qt", "azahar-room"],
                    "org.azahar_emu.Azahar",
                    &["azahar"],
                ),
                "scummvm" => (&["scummvm"], "org.scummvm.ScummVM", &["scummvm"]),
                "shadps4" => (&["shadps4"], "net.shadps4.shadPS4", &["shadps4"]),
                "vita3k" => (&["vita3k"], "app.vita3k.Vita3K", &["vita3k"]),
                // Added so a distribution package of each can be updated or
                // put back: every program the project ships. The markers are
                // matched inside any text, so "eden" alone (hidden, Sweden)
                // is not one.
                "mgba" => (&["mgba", "mgba-qt", "mgba-sdl"], "io.mgba.mGBA", &["mgba"]),
                "mesen" => (
                    &["mesen", "mesen2"],
                    "io.github.SourMesen.Mesen2",
                    &["mesen"],
                ),
                "xenia" => (
                    &["xenia", "xenia_canary", "xenia-canary"],
                    NO_FLATPAK,
                    &["xenia"],
                ),
                "eden" => (
                    &["eden", "eden-cli"],
                    "dev.eden_emu.eden",
                    &["eden-emu", "eden_emu"],
                ),
                "rmg" => (
                    &["rmg"],
                    "com.github.Rosalie241.RMG",
                    &["rosalie241.rmg", "rmg-"],
                ),
                _ => return None,
            };
        Some(Self {
            names,
            flatpak_id,
            lease_waives_uninspectable: false,
            loose_suffix: true,
            libretro_core_argument: false,
            markers,
            playstation_cores_only: false,
        })
    }

    /// The emulator, recognised from the *shape* of a command line:
    ///
    /// - a script runner whose script (its first argument that is not an
    ///   option) is named like the emulator: `bash ~/bin/retroarch`,
    ///   `python3 /opt/pcsx2-qt-wrapper`;
    /// - for RetroArch, a core handed over with `-L x_libretro.so` or
    ///   `--libretro=x_libretro.so`.
    ///
    /// A word elsewhere (a test filter, a file being edited, a folder name,
    /// text given to `-c`) is not looked at.
    fn launch_arguments(&self, tokens: &[String]) -> bool {
        let program = tokens
            .first()
            .and_then(|token| Path::new(token.trim()).file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if SCRIPT_RUNNERS.contains(&program) {
            // The script is the first argument that is not an option, a
            // `NAME=value` setting, or another runner (`env bash script`).
            let script = tokens.iter().skip(1).find(|token| {
                let runner = Path::new(token.as_str())
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| SCRIPT_RUNNERS.contains(&name));
                !token.starts_with('-') && !token.contains('=') && !runner
            });
            // `sh -c "<text>"`: what follows -c is text to run, not a script.
            let inline = tokens.iter().skip(1).any(|token| token == "-c");
            if !inline && script.is_some_and(|script| self.name(script)) {
                return true;
            }
        }
        // A program that runs another program named in its arguments: the
        // dynamic loader (`/lib64/ld-linux-x86-64.so.2 /path/retroarch`, how
        // some bundled builds start), or a tool that runs a binary under it.
        // Its own name and executable say nothing, so each argument is
        // tested as a program name.
        let runs_a_program = program.starts_with("ld-")
            || program.starts_with("ld.so")
            || program.starts_with("qemu-")
            || matches!(
                program,
                "valgrind" | "box64" | "box86" | "strace" | "gdb" | "gamemoderun" | "mangohud"
            );
        if runs_a_program {
            // The program it runs is its first argument that is not one of
            // its own options (nor the value of an option that takes one).
            // Only that argument is tested: anything after it belongs to the
            // program being run (`ld.so python3 notes.py retroarch` runs
            // python, not RetroArch).
            // Options of the loader and of qemu's user-mode runner that take
            // a value in the next argument: the value is not the program.
            let takes_a_value = |option: &str| {
                matches!(
                    option,
                    "--argv0"
                        | "--library-path"
                        | "--preload"
                        | "--inhibit-rpath"
                        | "--audit"
                        | "--glibc-hwcaps-prepend"
                        | "--glibc-hwcaps-mask"
                ) || (program.starts_with("qemu-")
                    && matches!(
                        option,
                        "-L" | "-E"
                            | "-U"
                            | "-cpu"
                            | "-g"
                            | "-s"
                            | "-B"
                            | "-R"
                            | "-0"
                            | "-d"
                            | "-D"
                    ))
            };
            let mut arguments = tokens.iter().skip(1);
            while let Some(token) = arguments.next() {
                if takes_a_value(token) {
                    arguments.next();
                    continue;
                }
                if token.starts_with('-') {
                    continue;
                }
                if self.name(token) {
                    return true;
                }
                // Not named like the emulator. Stop looking for a program
                // name, but do not stop here: the rules below still apply
                // (`valgrind renamed-frontend -L x_libretro.so`).
                break;
            }
        }
        if self.libretro_core_argument {
            let is_core = |token: &str| token.to_ascii_lowercase().ends_with("_libretro.so");
            // `-L core`, `--libretro core`, and bundled short options (`-fL core`).
            let paired = tokens.windows(2).any(|pair| {
                let option = pair[0].as_str();
                let short_bundle =
                    option.starts_with('-') && !option.starts_with("--") && option.ends_with('L');
                (short_bundle || option == "--libretro") && is_core(&pair[1])
            });
            // `-L/path/core`, `--libretro=core`, and getopt's shortened
            // `--libr=core`.
            let joined = tokens.iter().any(|token| {
                // `-L/path/core` and bundled `-fL/path/core`: a short-option
                // group containing L with the core path attached.
                let attached_short = token.starts_with('-')
                    && !token.starts_with("--")
                    && token
                        .split_once('L')
                        .is_some_and(|(flags, _)| flags.len() <= 6 && !flags.contains('/'));
                let attached_long = token.starts_with("--libr");
                (attached_short || attached_long) && is_core(token)
            });
            return paired || joined;
        }
        false
    }

    /// A marker as whole parts of `text`: the text is cut at every
    /// character that is not a letter or digit, and the marker's own parts
    /// (`fs-uae` is `fs`, `uae`) must appear there one after another. So
    /// `app-gnome-retroarch-123.scope` and `net.retrodeck.retrodeck-1234`
    /// name theirs, and `x128` is not in `1024x1280`, nor `stella` in
    /// `constellation`. An AppImage's mount folder (`/tmp/.mount_<first
    /// letters of its name><random>`) names it when it starts with the
    /// marker's first six letters.
    fn marker(&self, text: &str) -> bool {
        let text = text.to_ascii_lowercase();
        let parts: Vec<&str> = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect();
        let mounts: Vec<&str> = text
            .split(".mount_")
            .skip(1)
            .map(|rest| rest.split('/').next().unwrap_or(""))
            .collect();
        self.markers.iter().any(|marker| {
            let wanted: Vec<&str> = marker
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|part| !part.is_empty())
                .collect();
            let joined: String = wanted.concat();
            let head = &joined[..joined.len().min(6)];
            (!wanted.is_empty() && parts.windows(wanted.len()).any(|window| window == wanted))
                || (!head.is_empty() && mounts.iter().any(|mount| mount.starts_with(head)))
        })
    }

    /// [`Self::marker`] in one command-line argument: options
    /// (`--filesystem=/roms/mame`) name nothing.
    fn marker_argument(&self, token: &str) -> bool {
        !token.starts_with('-') && self.marker(token)
    }

    fn scope(&self, cgroup: &str) -> bool {
        cgroup.contains(&format!("app-flatpak-{}", self.flatpak_id))
    }

    fn name(&self, value: &str) -> bool {
        // Scripts, settings and logs are not the emulator, whatever they
        // are called (`retroarch-backup.sh`, `pcsx2.ini`).
        const NOT_A_PROGRAM: &[&str] = &[
            ".sh", ".bash", ".zsh", ".fish", ".py", ".pl", ".rb", ".js", ".lua", ".cfg", ".conf",
            ".ini", ".json", ".toml", ".yaml", ".yml", ".txt", ".log", ".bak", ".desktop", ".md",
        ];
        let name = Path::new(value.trim())
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if NOT_A_PROGRAM
            .iter()
            .any(|extension| name.ends_with(extension))
        {
            return false;
        }
        self.names.iter().any(|expected| {
            name == *expected
                || name.strip_prefix(expected).is_some_and(|suffix| {
                    suffix.starts_with('-')
                        || suffix == ".appimage"
                        || suffix == ".exe"
                        || (self.loose_suffix
                            && suffix
                                .chars()
                                .next()
                                .is_some_and(|c| c == '_' || c == '.' || c.is_ascii_digit()))
                })
        })
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::emulator_inventory::InventoryEmulator;

    /// Emulators the running check has no identity for. Each one can never
    /// be called closed, so an update or put-back of its package is refused
    /// with "can't tell whether". The list is empty today; a new
    /// `InventoryEmulator` must be known to the check or be named here.
    const CANNOT_BE_KNOWN: &[&str] = &[];

    #[test]
    fn every_inventory_emulator_is_known_to_the_running_check_or_named_as_unknowable() {
        use InventoryEmulator::*;
        for e in [
            Mame,
            Dolphin,
            Rpcs3,
            Pcsx2,
            Ppsspp,
            DuckStation,
            Xemu,
            ShadPs4,
            Flycast,
            Stella,
            Hatari,
            FsUae,
            Azahar,
            Vice,
            Atari800,
            ScummVm,
            DosBox,
            Caprice32,
            Beebjit,
            Cemu,
            Amiberry,
            Mesen,
            Mgba,
            Vita3k,
            Xenia,
            Eden,
            Rmg,
            MelonDs,
        ] {
            // Exhaustive: a new variant fails to compile until listed above.
            match e {
                Mame | Dolphin | Rpcs3 | Pcsx2 | Ppsspp | DuckStation | Xemu | ShadPs4
                | Flycast | Stella | Hatari | FsUae | Azahar | Vice | Atari800 | ScummVm
                | DosBox | Caprice32 | Beebjit | Cemu | Amiberry | Mesen | Mgba | Vita3k
                | Xenia | Eden | Rmg | MelonDs => {}
            }
            let label = e.label();
            let known = EmulatorIdentity::other_emulator(label).is_some()
                || EmulatorIdentity::running_check_only(label).is_some()
                || label.eq_ignore_ascii_case("pcsx2");
            assert!(
                known || CANNOT_BE_KNOWN.contains(&label),
                "{label} is neither known to the running check nor on the named list"
            );
            assert!(
                !(known && CANNOT_BE_KNOWN.contains(&label)),
                "{label} is known; take it off the list"
            );
        }
    }
}
