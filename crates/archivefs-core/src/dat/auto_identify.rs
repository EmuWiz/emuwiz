//! Automatic background identification against the installed catalogues.
//!
//! One bounded *pass* is the ordinary DAT re-check ([`super::reaudit`]) run
//! without a person pressing a button: first the saved results that are not
//! current evidence any more (issue #279: saved before proof was recorded,
//! the file or the catalogue changed), then first-time matching of games
//! that have no saved result yet. Nothing new is decided here:
//!
//! - every result comes from reading the game now, through
//!   [`super::reaudit::run_reaudit`], which saves bounded sets in one
//!   transaction each, so a stop or a closed EmuWiz never leaves part of a
//!   set behind;
//! - several catalogues for one system are matched together and only an
//!   identity they all agree on is saved; anything uncertain stays unverified;
//! - games on network or archive-mounted storage are never read (they stay
//!   for a person to include from Check Games);
//! - games already tried against the same catalogue bytes, and current
//!   results, are not read again.
//!
//! A pass yields to other work: it does not start while the journal-writer
//! gate is closed or while the caller reports other library work
//! (`busy`), it re-checks both between its two halves, and the caller stops it
//! at the next set through `cancel` when other work begins. The worker thread
//! lowers its own CPU and disk priority first, so games and the interface keep
//! theirs.
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use super::catalogue_selection::{CatalogueResolveError, ResolvedCatalogue};
use super::configured_catalogues::{ConfiguredCatalogue, same_catalogues};
use super::reaudit::{
    FirstMatchPlan, FirstMatchScope, ReauditBlock, ReauditLimits, ReauditPlan, ReauditProgress,
    ReauditReport, background_yield_requested, plan_first_matching_in, plan_reaudit_unless_stopped,
    run_reaudit_in_background,
};
use crate::safe_read::TrustedRoots;

/// How much one pass may read before it hands back to the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoPassLimits {
    /// Games read in one pass, re-checks and first-time matches together.
    pub games_per_pass: usize,
    pub sets: ReauditLimits,
}

/// The most games one automatic set reads and saves together. A set stopped
/// by the person's own work is given up whole, so this is the most finished
/// reading one stop can discard (a game larger than [`BYTES_PER_SET`] is a
/// set of its own, and is then the most it discards).
pub const GAMES_PER_SET: usize = 25;
/// The most bytes one automatic set reads: about three seconds of reading on
/// an ordinary disk, so the work lost to a stop is seconds, not minutes.
pub const BYTES_PER_SET: u64 = 256 * 1024 * 1024;

impl Default for AutoPassLimits {
    fn default() -> Self {
        Self {
            games_per_pass: 4000,
            sets: ReauditLimits {
                max_games_per_set: GAMES_PER_SET,
                max_bytes_per_set: BYTES_PER_SET,
            },
        }
    }
}

/// What a pass needs from the catalogue stores and the environment.
pub struct AutoPassInputs<'a> {
    pub configured: &'a HashMap<String, ConfiguredCatalogue>,
    pub for_platform: &'a dyn Fn(&str) -> Result<ResolvedCatalogue, CatalogueResolveError>,
    pub resolve: &'a dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    pub trusted: &'a TrustedRoots,
    /// The journal-writer gate ([`super::rename_apply::writer_gate::check`]
    /// in the application). `Err` means "not now": nothing is read.
    pub gate: &'a dyn Fn() -> Result<(), String>,
    /// Makes the one verified library backup taken before the first pass
    /// that would save anything ([`crate::create_verified_library_backup`]
    /// with [`FIRST_RUN_BACKUP_PURPOSE`] in the application).
    pub make_backup: &'a dyn Fn(&Path) -> crate::Result<crate::VerifiedLibraryBackup>,
    /// Other library work is running (a scan, a rename, an Undo, ...).
    /// Also asked from a watcher thread while a set is read, so a set stops
    /// as soon as other work begins.
    pub busy: &'a (dyn Fn() -> bool + Sync),
    /// The person's standing opt-in to also read games on network storage
    /// and on archive mounts whose archives are not on local storage. Off
    /// unless they switched it on; the same bounded, low-priority,
    /// cancellable pass reads them, and nothing already current is read.
    pub include_remote: bool,
    /// The person's standing setting (on unless switched off) to read games
    /// in local archive collections: archive mounts proven to serve archives
    /// on local storage, and answering. Off, they wait like remote games.
    pub include_local_archives: bool,
    /// What stops PLANNING, when not `cancel`: the person's own stop. Other
    /// work beginning raises `cancel` only; planning (reading the library
    /// database and file details, at low priority) then finishes, the pass
    /// reads nothing, and the plan is kept for the next pass, so the next
    /// pass does not plan the whole library again.
    pub planning_stop: Option<&'a AtomicBool>,
}

/// Which half of a pass is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoPhase {
    /// Saved results that need checking again.
    Recheck,
    /// Games with no saved result yet.
    FirstMatch,
}

#[derive(Clone, Debug)]
pub enum AutoPassProgress {
    Phase { phase: AutoPhase, games: usize },
    Run(ReauditProgress),
}

/// Why a pass did not start, or stopped before reading everything planned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoPassHeld {
    /// The journal-writer gate is closed (why).
    Gate(String),
    /// Other library work is running, or a check someone asked for is
    /// waiting for this one.
    Busy,
    /// The caller asked it to stop.
    Cancelled,
    /// The one verified library backup needed before the first pass could
    /// not be made (why). Nothing was read or saved; the pass waits.
    Backup(String),
}

#[derive(Clone, Debug, Default)]
pub struct AutoPassReport {
    pub recheck: Option<ReauditReport>,
    pub first_match: Option<ReauditReport>,
    /// Games left for a later pass by the pass limit.
    pub left_for_later: usize,
    /// Games an earlier check answered definitively (catalogues disagree,
    /// say) against the same catalogue bytes, file unchanged: not read again.
    pub settled_before: usize,
    /// Games whose last check failed for a reason that can pass, less than
    /// a day ago: tried again by a later pass.
    pub retry_later: usize,
    /// The verified library backup this pass took before its first save
    /// (only ever the first pass that had work).
    pub backup_taken: Option<crate::VerifiedLibraryBackup>,
    pub held: Option<AutoPassHeld>,
    /// What is still to read was kept for the next pass
    /// ([`run_background_pass_reusing`]): it reads other games, so it follows
    /// even when this pass saved nothing.
    pub plan_kept: bool,
    /// An update of the catalogues arrived during the pass: what it planned
    /// is out of date, so the next pass plans afresh (set by the caller).
    pub catalogues_changed: bool,
    /// The line logged when the pass ended: why, what it read and settled,
    /// and whether its plan was kept.
    pub end_line: String,
    /// What the pass really cost, once it has ended.
    pub measured: Option<PassMeasure>,
}

/// What a pass really cost (owner, r15: "Measure actual disk reads, CPU usage
/// and identification throughput, rather than game file sizes alone"): the
/// kernel's counters for the whole program between the pass's start and its
/// end, so whatever else the program did in that time is in them too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassMeasure {
    pub elapsed: std::time::Duration,
    /// Bytes fetched from storage, not from memory (`read_bytes` of
    /// `/proc/self/io`). `None` where the counters cannot be read.
    pub read_bytes: Option<u64>,
    /// Processor time, all threads.
    pub cpu: Option<std::time::Duration>,
}

impl PassMeasure {
    /// Names found per minute of the pass.
    pub fn names_per_minute(&self, verified: usize) -> f64 {
        verified as f64 * 60.0 / self.elapsed.as_secs_f64().max(1.0)
    }

    fn words(&self, verified: usize) -> String {
        let seconds = self.elapsed.as_secs();
        let mut words = format!("took {} min {} s", seconds / 60, seconds % 60);
        if let (Some(bytes), Some(cpu)) = (self.read_bytes, self.cpu) {
            words.push_str(&format!(
                ", {:.2} GB fetched from the drives, {} s of processor time",
                bytes as f64 / 1e9,
                cpu.as_secs()
            ));
        }
        words.push_str(&format!(
            ", {:.1} names a minute",
            self.names_per_minute(verified)
        ));
        words
    }
}

/// The program's counters when a pass began.
struct PassStart {
    at: std::time::Instant,
    used: Option<(u64, std::time::Duration)>,
}

impl PassStart {
    fn now() -> Self {
        Self {
            at: std::time::Instant::now(),
            used: used_now(),
        }
    }

    fn until_now(&self) -> PassMeasure {
        let used = self.used.zip(used_now());
        PassMeasure {
            elapsed: self.at.elapsed(),
            read_bytes: used.map(|(then, now)| now.0.saturating_sub(then.0)),
            cpu: used.map(|(then, now)| now.1.saturating_sub(then.1)),
        }
    }
}

/// Bytes fetched from storage and processor time of this program so far.
fn used_now() -> Option<(u64, std::time::Duration)> {
    // SAFETY: sysconf only reads a constant of the running system.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    used_in(
        &std::fs::read_to_string("/proc/self/io").ok()?,
        &std::fs::read_to_string("/proc/self/stat").ok()?,
        ticks,
    )
}

/// [`used_now`] from the text of `/proc/self/io` and `/proc/self/stat`.
fn used_in(io: &str, stat: &str, ticks: u64) -> Option<(u64, std::time::Duration)> {
    let read_bytes = io
        .lines()
        .find_map(|line| line.strip_prefix("read_bytes:"))?
        .trim()
        .parse()
        .ok()?;
    // The program's name may hold spaces and brackets: count from its end.
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
    let user: u64 = fields.nth(11)?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    let millis = (user + system).saturating_mul(1000) / ticks.max(1);
    Some((read_bytes, std::time::Duration::from_millis(millis)))
}

impl AutoPassReport {
    fn reports(&self) -> impl Iterator<Item = &ReauditReport> {
        self.recheck.iter().chain(self.first_match.iter())
    }
    pub fn read(&self) -> usize {
        self.reports()
            .map(|r| r.verified + r.no_match + r.ambiguous + r.not_checked.len())
            .sum()
    }
    pub fn verified(&self) -> usize {
        self.reports().map(|r| r.verified).sum()
    }
    pub fn no_match(&self) -> usize {
        self.reports().map(|r| r.no_match).sum()
    }
    pub fn need_choice(&self) -> usize {
        self.reports().map(|r| r.ambiguous).sum()
    }
    /// Games whose read did not answer in time in this pass (a slow or
    /// sleeping drive, a collection that stopped answering). Never proof
    /// that anything is missing or damaged; they are tried again later.
    pub fn storage_slow(&self) -> usize {
        self.reports()
            .flat_map(|r| r.not_checked.iter())
            .filter(|note| {
                note.reason
                    .starts_with(super::library_verification::TOOK_TOO_LONG)
            })
            .count()
    }
    /// Rows written to the library: the caller reloads it when non-zero.
    pub fn saved(&self) -> usize {
        self.reports().map(|r| r.saved).sum()
    }
    /// Whether another pass straight away would find more to read. Only
    /// after a pass that saved something, or that kept the rest of its plan:
    /// a pass that saved nothing and planned afresh would only be followed by
    /// the same reads with the same answer. Also after an update of the
    /// catalogues, which can answer what the earlier ones could not.
    pub fn more_to_do(&self) -> bool {
        self.held.is_none()
            && (self.catalogues_changed
                || (self.left_for_later > 0 && (self.saved() > 0 || self.plan_kept)))
            && self.reports().all(|r| r.stopped.is_none())
    }
}

fn left_out(plan: &ReauditPlan) -> usize {
    plan.blocked
        .iter()
        .filter(|blocked| blocked.block == ReauditBlock::LeftOutOfThisRun)
        .count()
}

fn held(
    database_path: &Path,
    inputs: &AutoPassInputs<'_>,
    cancel: &AtomicBool,
) -> Option<AutoPassHeld> {
    must_stop(database_path, inputs.busy, cancel)
        .or_else(|| (inputs.gate)().err().map(AutoPassHeld::Gate))
}

/// The plans of one automatic run, kept between its passes so that a run of
/// many passes plans once (planning a large library takes a while). Only
/// what is still to read is kept: the games of a pass that finished its sets
/// are taken out. A pass that is held or stopped keeps what it did not
/// finish; the caller drops it whenever the library changes under it (a
/// scan, a person's own edit), and a pass never reads a plan made with other
/// catalogues than the ones configured now (a list added since would be
/// missing from the set, which could settle what the full set would not).
#[derive(Clone, Debug, Default)]
pub struct AutoPassPlans {
    recheck: ReauditPlan,
    first: FirstMatchPlan,
    settled_before: usize,
    retry_later: usize,
    /// The catalogues it was planned with.
    catalogues: HashMap<String, ConfiguredCatalogue>,
}

/// The games without a result that a count of the collection planned for, on
/// local storage and local archive mounts, and the catalogues it used.
#[derive(Clone, Debug, Default)]
pub struct PlannedGames {
    first: FirstMatchPlan,
    catalogues: HashMap<String, ConfiguredCatalogue>,
}

impl PlannedGames {
    pub(super) fn new(
        first: FirstMatchPlan,
        catalogues: HashMap<String, ConfiguredCatalogue>,
    ) -> Self {
        Self { first, catalogues }
    }
}

impl AutoPassPlans {
    /// The plans of a run whose games without a result a count just planned.
    /// `None` when they do not hold any more because the catalogues are not
    /// `configured` now, or when that cannot be finished: the pass then plans
    /// by itself. Only for a run without [`AutoPassInputs::include_remote`].
    pub fn from_count(
        database_path: &Path,
        configured: &HashMap<String, ConfiguredCatalogue>,
        planned: PlannedGames,
        cancel: &AtomicBool,
    ) -> Option<Self> {
        if !same_catalogues(&planned.catalogues, configured) {
            return None;
        }
        Self::with_first(database_path, configured, cancel, || Ok(planned.first)).ok()
    }

    fn with_first(
        database_path: &Path,
        configured: &HashMap<String, ConfiguredCatalogue>,
        cancel: &AtomicBool,
        first: impl FnOnce() -> Result<FirstMatchPlan, String>,
    ) -> Result<Self, String> {
        let mut recheck = plan_reaudit_unless_stopped(database_path, configured, cancel)?;
        let (settled, later) = recheck.for_automatic_run(database_path, configured)?;
        let mut first = first()?;
        let (first_settled, first_later) = first.for_automatic_run();
        Ok(Self {
            recheck,
            first,
            settled_before: settled + first_settled,
            retry_later: later + first_later,
            catalogues: configured.clone(),
        })
    }

    /// Takes out the games whose sets a stopped pass saved.
    fn without_finished(mut self, finished: &std::collections::HashSet<(String, i64)>) -> Self {
        for group in &mut self.recheck.groups {
            let source = group.source_id.clone();
            group
                .items
                .retain(|item| !finished.contains(&(source.clone(), item.archive_id)));
        }
        self.recheck.groups.retain(|group| !group.items.is_empty());
        let matched: std::collections::HashSet<i64> = finished.iter().map(|(_, id)| *id).collect();
        for group in &mut self.first.plan.groups {
            group
                .items
                .retain(|item| !matched.contains(&item.archive_id));
        }
        self.first
            .plan
            .groups
            .retain(|group| !group.items.is_empty());
        self.first.retry.retain(|id| !matched.contains(id));
        self
    }

    /// Takes out kept games whose file is not where the plan says any more
    /// (renamed, moved, or its storage away): one bounded look each, nothing
    /// read. Such a game is never read at a dead path or called missing
    /// here; the next fresh plan finds it where it is now.
    fn without_moved(mut self) -> Self {
        let gate = crate::bounded_paths::PathGate::new();
        let there = |path: &Path| {
            let owned = path.to_path_buf();
            matches!(
                gate.ask(path, move || std::fs::symlink_metadata(&owned).is_ok()),
                Some(true)
            )
        };
        for group in &mut self.recheck.groups {
            group.items.retain(|item| there(&item.path));
        }
        self.recheck.groups.retain(|group| !group.items.is_empty());
        let mut gone = std::collections::HashSet::new();
        for group in &mut self.first.plan.groups {
            group.items.retain(|item| {
                let keep = there(&item.path);
                if !keep {
                    gone.insert(item.archive_id);
                }
                keep
            });
        }
        self.first
            .plan
            .groups
            .retain(|group| !group.items.is_empty());
        self.first.retry.retain(|id| !gone.contains(id));
        self
    }

    /// Games still to read.
    pub fn games(&self) -> usize {
        self.recheck.games() + self.first.plan.games()
    }

    /// Takes out the games `recheck` and `first` (one pass's sets) planned.
    fn without(mut self, recheck: &ReauditPlan, first: &ReauditPlan) -> Self {
        let read_again: std::collections::HashSet<(&str, i64)> = recheck
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|i| (g.source_id.as_str(), i.archive_id)))
            .collect();
        for group in &mut self.recheck.groups {
            let source = group.source_id.clone();
            group
                .items
                .retain(|item| !read_again.contains(&(source.as_str(), item.archive_id)));
        }
        self.recheck.groups.retain(|group| !group.items.is_empty());
        let matched: std::collections::HashSet<i64> = first
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|i| i.archive_id))
            .collect();
        for group in &mut self.first.plan.groups {
            group
                .items
                .retain(|item| !matched.contains(&item.archive_id));
        }
        self.first
            .plan
            .groups
            .retain(|group| !group.items.is_empty());
        self.first.retry.retain(|id| !matched.contains(id));
        self
    }
}

fn plan_run(
    database_path: &Path,
    inputs: &AutoPassInputs<'_>,
    cancel: &AtomicBool,
) -> Result<AutoPassPlans, String> {
    let cancel = inputs.planning_stop.unwrap_or(cancel);
    AutoPassPlans::with_first(database_path, inputs.configured, cancel, || {
        plan_first_matching_in(
            database_path,
            inputs.configured,
            inputs.for_platform,
            inputs.resolve,
            FirstMatchScope {
                archive_mounts: inputs.include_local_archives,
                include_remote: inputs.include_remote,
                stop: Some(cancel),
                ..Default::default()
            },
        )
    })
}

/// Runs one bounded background pass over `database_path`.
///
/// Returns `Err` only when planning failed and nothing was read. A pass that
/// is held or stopped says so in [`AutoPassReport::held`]; sets saved before
/// that stay saved.
pub fn run_background_pass(
    database_path: &Path,
    inputs: &AutoPassInputs<'_>,
    limits: AutoPassLimits,
    cancel: &AtomicBool,
    progress: &dyn Fn(AutoPassProgress),
) -> Result<AutoPassReport, String> {
    run_background_pass_reusing(database_path, inputs, limits, cancel, progress, &mut None)
}

/// [`run_background_pass`] reusing the plans an earlier pass of the same run
/// left in `plans` (planning afresh when there are none), and leaving there
/// what is still to read when this pass finished its sets with games left
/// for later.
pub fn run_background_pass_reusing(
    database_path: &Path,
    inputs: &AutoPassInputs<'_>,
    limits: AutoPassLimits,
    cancel: &AtomicBool,
    progress: &dyn Fn(AutoPassProgress),
    plans: &mut Option<AutoPassPlans>,
) -> Result<AutoPassReport, String> {
    let mut report = AutoPassReport::default();
    let began = PassStart::now();
    if let Some(why) = held(database_path, inputs, cancel) {
        // Nothing planned or read: a kept plan stays kept.
        report.held = Some(why);
        report.plan_kept = plans.is_some();
        log_end(&mut report, "before planning", &began);
        return Ok(report);
    }
    // A plan made with other catalogues is not read: planned again.
    let kept = plans
        .take()
        .filter(|kept| same_catalogues(&kept.catalogues, inputs.configured));
    let reused = kept.is_some();
    let mut all = match kept {
        Some(kept) => kept.without_moved(),
        None => match plan_run(database_path, inputs, cancel) {
            Ok(planned) => planned,
            // Stopped by the person while getting ready: nothing was read or
            // saved, and the next pass plans afresh.
            Err(_)
                if inputs
                    .planning_stop
                    .unwrap_or(cancel)
                    .load(Ordering::Relaxed) =>
            {
                report.held = Some(AutoPassHeld::Cancelled);
                log_end(&mut report, "while planning", &began);
                return Ok(report);
            }
            Err(error) => return Err(error),
        },
    };
    crate::phase_log::mark(if reused {
        "pass: plans kept from the last pass, games moved since taken out"
    } else {
        "pass: plans ready (the games to read are chosen)"
    });
    // Most names for the least reading first (owner, r14), from what the
    // library records now: each pass orders again, so a system that names
    // fewer games than expected moves down by itself.
    let yields = crate::Database::open_read_only(database_path)
        .and_then(|db| db.identification_yield_by_system())
        .map(|rows| {
            rows.into_iter()
                .map(|(system, verified, checked)| (system, (verified, checked)))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let checked_before: std::collections::BTreeSet<i64> = all
        .first
        .retry
        .union(&all.first.checked_before_catalogues_changed)
        .copied()
        .collect();
    order_by_yield(
        &mut all.first.plan,
        &yields,
        &all.first.retry,
        &all.first.checked_before_catalogues_changed,
    );
    give_every_system_a_share(&mut all.first.plan, &checked_before, limits.games_per_pass);
    log::info!(
        "pass: systems in order of expected names per GB read: {}",
        all.first
            .plan
            .groups
            .iter()
            .map(|group| group.platform.as_str())
            .fold(Vec::<&str>::new(), |mut seen, system| {
                if seen.last() != Some(&system) {
                    seen.push(system);
                }
                seen
            })
            .join(", ")
    );
    report.settled_before = all.settled_before;
    report.retry_later = all.retry_later;
    log::info!(
        "pass: {} games tried before and settled, {} tried before and waiting to be tried again (neither is read again now)",
        all.settled_before,
        all.retry_later
    );
    let recheck = all.recheck.clone().truncated(limits.games_per_pass);
    let first = all
        .first
        .clone()
        .truncated(limits.games_per_pass.saturating_sub(recheck.games()));
    report.left_for_later = left_out(&recheck) + first.left_out();
    if recheck.games() + first.plan.games() == 0 {
        log_end(&mut report, "nothing to read", &began);
        return Ok(report);
    }
    'reading: {
        // Other work began while planning: read nothing now, keep the plan.
        if let Some(why) = held(database_path, inputs, cancel) {
            report.held = Some(why);
            break 'reading;
        }
        match ensure_first_run_backup(database_path, inputs.make_backup) {
            Ok(taken) => report.backup_taken = taken,
            Err(why) => {
                report.held = Some(if cancel.load(Ordering::Relaxed) {
                    // Stopped during the copy, which is removed and not recorded.
                    AutoPassHeld::Cancelled
                } else {
                    why
                });
                break 'reading;
            }
        }
        if recheck.games() > 0 {
            progress(AutoPassProgress::Phase {
                phase: AutoPhase::Recheck,
                games: recheck.games(),
            });
            let (run, why) = guarded(database_path, &recheck, inputs, limits, cancel, progress);
            report.recheck = Some(run?);
            if why.is_some() {
                report.held = why;
                break 'reading;
            }
        }
        if first.plan.games() > 0 {
            if let Some(why) = held(database_path, inputs, cancel) {
                report.held = Some(why);
                break 'reading;
            }
            progress(AutoPassProgress::Phase {
                phase: AutoPhase::FirstMatch,
                games: first.plan.games(),
            });
            let (run, why) = guarded(database_path, &first.plan, inputs, limits, cancel, progress);
            report.first_match = Some(run?);
            report.held = why;
        }
    }
    // What is left is kept for the next pass, held or not: a pass stopped by
    // other work resumes where it stopped instead of planning again. Sets
    // already saved are taken out; when the pass finished its sets, every
    // game it planned is.
    let finished_all = report.held.is_none() && report.reports().all(|r| r.stopped.is_none());
    let rest = if finished_all {
        all.without(&recheck, &first.plan)
    } else {
        let finished: std::collections::HashSet<(String, i64)> = report
            .reports()
            .flat_map(|r| r.finished.iter().cloned())
            .collect();
        all.without_finished(&finished)
    };
    if rest.games() > 0 {
        report.plan_kept = true;
        *plans = Some(rest);
    }
    log_end(&mut report, "after reading", &began);
    Ok(report)
}

/// The share of a system's checked games that its installed lists named,
/// from the library's own results, `(verified, checked)`; a system nothing
/// was checked for yet starts at one in two. Never zero, so a system whose
/// checks found nothing so far is read last rather than never (a list
/// installed since can name its games).
pub fn expected_rate((verified, checked): (u64, u64)) -> f64 {
    (verified as f64 + 1.0) / (checked as f64 + 2.0)
}

/// Orders the systems of a plan by the names they are expected to give per
/// gigabyte read (their own [`expected_rate`] times their games, over the
/// size the library recorded), and within a system the small files first.
/// Before them all come the groups of games in `from_saved`: checked
/// before, unchanged since, and asked again only because their catalogues
/// changed, so the checksum saved with the earlier answer screens them
/// without a read (owner, 2027-01-01: "Process existing valid checksum
/// matches requiring no file reads first."). After them all come the groups
/// of games in `tried_before`, whose last read did not finish. Measured on
/// a copy of a real library: with the unchanged games last, ten minutes
/// gave an eighth of the names for nearly five times the reading. Nothing
/// is added or left out.
pub fn order_by_yield(
    plan: &mut ReauditPlan,
    yields: &HashMap<String, (u64, u64)>,
    tried_before: &std::collections::BTreeSet<i64>,
    from_saved: &std::collections::BTreeSet<i64>,
) {
    /// A file smaller than this costs about as much to open as to read.
    const SMALLEST: u64 = 64 * 1024;
    let mut scored: Vec<(f64, super::reaudit::ReauditGroup)> = std::mem::take(&mut plan.groups)
        .into_iter()
        .map(|mut group| {
            group
                .items
                .sort_by_key(|item| item.size_bytes.unwrap_or(u64::MAX));
            let bytes: u64 = group
                .items
                .iter()
                .map(|item| item.size_bytes.unwrap_or(1 << 30).max(SMALLEST))
                .sum();
            let rate = expected_rate(yields.get(&group.platform).copied().unwrap_or((0, 0)));
            let per_gigabyte = rate * group.items.len() as f64 / (bytes.max(1) as f64 / 1e9);
            (per_gigabyte, group)
        })
        .collect();
    // 0: answered from what is saved; 1: never read; 2: a read that failed.
    let again = |group: &super::reaudit::ReauditGroup| match group.items.first() {
        Some(item) if from_saved.contains(&item.archive_id) => 0_u8,
        Some(item) if tried_before.contains(&item.archive_id) => 2,
        _ => 1,
    };
    scored.sort_by(|(a, first), (b, second)| {
        again(first)
            .cmp(&again(second))
            .then_with(|| b.total_cmp(a))
            .then_with(|| first.platform.cmp(&second.platform))
            .then_with(|| first.source_id.cmp(&second.source_id))
    });
    plan.groups = scored.into_iter().map(|(_, group)| group).collect();
}

/// The most one postponed system reads as its share of a pass.
const SHARE_BYTES: u64 = 2 << 30;

/// Gives every system a pass of `limit` games would not reach a bounded
/// share of it, so that a system with large files (discs) or a low rate is
/// never put off for as long as cheaper systems have games left: a few of
/// its smallest games never checked, at most [`SHARE_BYTES`] but always one,
/// read after the first fifth of the pass. The shares together are at most a
/// fifth of the pass. Call it on a plan [`order_by_yield`] ordered; nothing
/// is added or left out.
pub fn give_every_system_a_share(
    plan: &mut ReauditPlan,
    checked_before: &std::collections::BTreeSet<i64>,
    limit: usize,
) {
    let never_checked = |group: &super::reaudit::ReauditGroup| {
        group
            .items
            .first()
            .is_some_and(|item| !checked_before.contains(&item.archive_id))
    };
    // Where the shares go, and which systems the pass reaches by itself.
    let (mut games, mut after) = (0, plan.groups.len());
    let mut reached = std::collections::BTreeSet::new();
    let mut postponed = Vec::new();
    for (index, group) in plan.groups.iter().enumerate() {
        if games < limit {
            reached.insert(group.platform.clone());
        } else if never_checked(group)
            && !reached.contains(&group.platform)
            && !postponed
                .iter()
                .any(|(_, system)| *system == group.platform)
        {
            postponed.push((index, group.platform.clone()));
        }
        games += group.items.len();
        if after == plan.groups.len() && games >= limit / 5 {
            after = index + 1;
        }
    }
    if postponed.is_empty() {
        return;
    }
    let each = (limit / 5 / postponed.len()).max(1);
    let mut shares = Vec::new();
    for (index, _) in &postponed {
        let group = &mut plan.groups[*index];
        let mut bytes = 0u64;
        let mut take = 0;
        for item in &group.items {
            bytes = bytes.saturating_add(item.size_bytes.unwrap_or(1 << 30));
            if take == each || (take > 0 && bytes > SHARE_BYTES) {
                break;
            }
            take += 1;
        }
        let rest = group.items.split_off(take);
        shares.push(super::reaudit::ReauditGroup {
            items: std::mem::replace(&mut group.items, rest),
            ..group.clone()
        });
    }
    plan.groups.splice(after..after, shares);
    plan.groups.retain(|group| !group.items.is_empty());
}

/// One line for how a pass ended: why it stopped, what it read and
/// settled, and whether its plan was kept.
fn log_end(report: &mut AutoPassReport, when: &str, began: &PassStart) {
    let measured = began.until_now();
    let ended = match &report.held {
        None => "finished".to_string(),
        Some(AutoPassHeld::Gate(why)) => format!("held by the journal writer ({why})"),
        Some(AutoPassHeld::Busy) => "held: other library work".to_string(),
        Some(AutoPassHeld::Cancelled) => "stopped".to_string(),
        Some(AutoPassHeld::Backup(why)) => format!("held: library backup ({why})"),
    };
    report.end_line = format!(
        "pass: ended {when}: {ended}; read {}, verified {}, settled before {}, plan kept {}; {}",
        report.read(),
        report.verified(),
        report.settled_before,
        report.plan_kept,
        measured.words(report.verified())
    );
    report.measured = Some(measured);
    log::info!("{}", report.end_line);
}

/// The `purpose` of the backup taken before the first automatic pass.
pub const FIRST_RUN_BACKUP_PURPOSE: &str = "before-auto-identify";

fn backup_record_path(database_path: &Path) -> std::path::PathBuf {
    let mut name = database_path.as_os_str().to_os_string();
    name.push(".auto-identify-backup.json");
    std::path::PathBuf::from(name)
}

/// The recorded first-run backup, when its file is still there at its
/// recorded size. `None` means a pass that would save takes one first.
pub fn recorded_first_run_backup(database_path: &Path) -> Option<crate::VerifiedLibraryBackup> {
    let text = std::fs::read(backup_record_path(database_path)).ok()?;
    let backup: crate::VerifiedLibraryBackup = serde_json::from_slice(&text).ok()?;
    let on_disk = std::fs::symlink_metadata(&backup.backup_path).ok()?;
    (on_disk.is_file() && on_disk.len() == backup.size_bytes).then_some(backup)
}

/// Makes sure one verified backup exists before anything is saved; takes it
/// (and records it beside the library) only when none is recorded.
///
/// Restarts and interruptions: the record is written only after the copy is
/// verified, so a pass interrupted before then saves nothing and the next one
/// backs up first (a copy left by a crash at that moment is kept, never
/// deleted, and counts as at most one extra copy). Once recorded, no later
/// pass, restart or batch takes another while that copy is still there. The
/// record's file is claimed before the copy is made, so a record that cannot
/// be written never leaves a new copy behind on every retry, and an exclusive
/// lock stops two EmuWiz processes each taking one at the same time.
fn ensure_first_run_backup(
    database_path: &Path,
    make: &dyn Fn(&Path) -> crate::Result<crate::VerifiedLibraryBackup>,
) -> Result<Option<crate::VerifiedLibraryBackup>, AutoPassHeld> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::io::AsRawFd as _;
    let refuse = |why: String| AutoPassHeld::Backup(why);
    let mut lock_path = database_path.as_os_str().to_os_string();
    lock_path.push(".auto-identify-backup.lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(std::path::PathBuf::from(lock_path))
        .map_err(|error| refuse(format!("could not open the backup lock: {error}")))?;
    // SAFETY: flock on a descriptor this function owns; released on close.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        // Another EmuWiz is taking (or checking) the backup right now.
        return Err(AutoPassHeld::Busy);
    }
    if recorded_first_run_backup(database_path).is_some() {
        return Ok(None);
    }
    let record = backup_record_path(database_path);
    let mut temporary = record.as_os_str().to_os_string();
    temporary.push(".new");
    let temporary = std::path::PathBuf::from(temporary);
    // Claim the record before the copy exists (only this process, under the
    // lock, ever writes it).
    let _ = std::fs::remove_file(&temporary);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .map_err(|error| {
            refuse(format!(
                "the backup could not be recorded beside the library ({error}), so none was made"
            ))
        })?;
    let backup = match make(database_path) {
        Ok(backup) => backup,
        Err(error) => {
            drop(file);
            let _ = std::fs::remove_file(&temporary);
            return Err(refuse(error.to_string()));
        }
    };
    let written = (|| -> std::io::Result<()> {
        file.write_all(&serde_json::to_vec_pretty(&backup).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &record)?;
        if let Some(parent) = record.parent()
            && let Ok(directory) = std::fs::File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    written.map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        refuse(format!(
            "the backup {} was made and verified, but could not be recorded ({error}); nothing was read or saved",
            backup.backup_path.display()
        ))
    })?;
    drop(lock);
    Ok(Some(backup))
}

/// Why a running set must stop now, if it must.
fn must_stop(
    database_path: &Path,
    busy: &(dyn Fn() -> bool + Sync),
    cancel: &AtomicBool,
) -> Option<AutoPassHeld> {
    if cancel.load(Ordering::Relaxed) {
        Some(AutoPassHeld::Cancelled)
    } else if background_yield_requested(database_path) || busy() {
        Some(AutoPassHeld::Busy)
    } else {
        None
    }
}

/// Runs `plan` in the background, stopping its set as soon as the caller
/// cancels, other work begins or a check someone asked for is waiting: both
/// at every progress step (on this thread) and from a watcher thread (for one
/// long file). A stopped set is given up whole by the engine.
fn guarded(
    database_path: &Path,
    plan: &ReauditPlan,
    inputs: &AutoPassInputs<'_>,
    limits: AutoPassLimits,
    cancel: &AtomicBool,
    progress: &dyn Fn(AutoPassProgress),
) -> (Result<ReauditReport, String>, Option<AutoPassHeld>) {
    let stop = AtomicBool::new(false);
    let why: Mutex<Option<AutoPassHeld>> = Mutex::new(None);
    let finished = AtomicBool::new(false);
    let busy = inputs.busy;
    let step_began = Mutex::new(std::time::Instant::now());
    let check = || {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let Some(reason) = must_stop(database_path, busy, cancel) else {
            return false;
        };
        if let Ok(mut why) = why.lock() {
            why.get_or_insert(reason);
        }
        stop.store(true, Ordering::Relaxed);
        true
    };
    let run = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Relaxed) && !check() {
                std::thread::sleep(WATCH_INTERVAL);
            }
        });
        let run = run_reaudit_in_background(
            database_path,
            plan,
            inputs.resolve,
            inputs.trusted,
            &stop,
            limits.sets,
            &|p| {
                progress(AutoPassProgress::Run(p));
                check();
                give_way_to_a_person(&mut step_began.lock().unwrap(), &stop, cancel);
            },
        );
        finished.store(true, Ordering::Relaxed);
        run
    });
    let why = why.into_inner().ok().flatten();
    // A run that finished before the stop was seen keeps everything it saved
    // and is not held. One the engine itself stopped because the library kept
    // changing waits like one held by other work.
    let held = match run.as_ref().map(|r| r.stopped.is_some()) {
        Ok(true) => Some(why.unwrap_or(AutoPassHeld::Busy)),
        _ => None,
    };
    (run, held)
}

const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

static PERSON_PRESENT: AtomicBool = AtomicBool::new(false);

/// Told by the window every frame: someone is at it (input in the last
/// moments, a page or a system being loaded, a job they started). While true
/// a pass works at a quarter of its pace, in the gaps between its steps, so
/// the window's own reads of the drive and library are not starved. It
/// carries on at full pace by itself as soon as this is false again.
pub fn set_person_present(present: bool) {
    PERSON_PRESENT.store(present, Ordering::Relaxed);
}

/// Whether a person is at the window now (see [`set_person_present`]).
pub fn person_present() -> bool {
    PERSON_PRESENT.load(Ordering::Relaxed)
}

/// For any other background job, between its steps (a page, a file): while a
/// person is present, waits three times as long as the step since `since`
/// took (at most 10 s), leaving at once when the person goes or `cancel` is
/// set; then resets `since`. A job that calls it after every step works at a
/// quarter of its pace while someone is at the window and at full pace by
/// itself otherwise. Put `since = Instant::now()` before the first step.
pub fn pace_for_a_person(since: &mut std::time::Instant, cancel: &AtomicBool) {
    give_way_to_a_person(since, &AtomicBool::new(false), cancel);
}

/// While a person is present: waits three times as long as the step just
/// taken needed (at most 10 s), in slices, leaving at once when the person
/// goes, the pass is cancelled or it is stopped. `since` is when the last
/// step finished; it is reset on return.
fn give_way_to_a_person(since: &mut std::time::Instant, stop: &AtomicBool, cancel: &AtomicBool) {
    give_way(
        since,
        &|| PERSON_PRESENT.load(Ordering::Relaxed),
        stop,
        cancel,
    );
}

fn give_way(
    since: &mut std::time::Instant,
    present: &dyn Fn() -> bool,
    stop: &AtomicBool,
    cancel: &AtomicBool,
) {
    give_way_scaled(
        since,
        present,
        stop,
        cancel,
        3,
        std::time::Duration::from_secs(10),
    );
}

/// [`pace_for_a_person`] for a job whose steps are a request to a server: waits
/// only as long as the step took (at most 2 s) instead of three times as long
/// (at most 10 s), so a long read of a remote list is slowed by half, not to a
/// quarter. Returns how long it waited, so the job can say so in its log.
pub fn pace_for_a_person_lightly(
    since: &mut std::time::Instant,
    cancel: &AtomicBool,
) -> std::time::Duration {
    give_way_scaled(
        since,
        &|| PERSON_PRESENT.load(Ordering::Relaxed),
        &AtomicBool::new(false),
        cancel,
        1,
        std::time::Duration::from_secs(2),
    )
}

fn give_way_scaled(
    since: &mut std::time::Instant,
    present: &dyn Fn() -> bool,
    stop: &AtomicBool,
    cancel: &AtomicBool,
    times_the_step: u32,
    longest: std::time::Duration,
) -> std::time::Duration {
    let began = std::time::Instant::now();
    if present() {
        let wait = (since.elapsed() * times_the_step).min(longest);
        let until = began + wait;
        while std::time::Instant::now() < until
            && present()
            && !stop.load(Ordering::Relaxed)
            && !cancel.load(Ordering::Relaxed)
        {
            std::thread::sleep(WATCH_INTERVAL);
        }
    }
    let waited = began.elapsed();
    *since = std::time::Instant::now();
    waited
}

/// Lowers the calling thread's CPU priority (nice 19) and disk priority
/// (idle class) for the rest of its life. Only for a thread made for
/// background work: an unprivileged thread cannot raise them again. Best
/// effort; returns whether both were lowered.
pub fn lower_this_thread_priority() -> bool {
    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    const IOPRIO_CLASS_IDLE: libc::c_long = 3;
    const IOPRIO_CLASS_SHIFT: libc::c_long = 13;
    // SAFETY: plain integer syscalls naming the calling thread (its tid, or
    // 0 for ioprio); no memory is passed.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        let nice = libc::setpriority(libc::PRIO_PROCESS, tid, 19) == 0;
        let io = libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            0,
            IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
        ) == 0;
        nice && io
    }
}

#[cfg(test)]
mod give_way_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_pass_slows_while_a_person_is_present_and_carries_on_by_itself_after() {
        let (stop, cancel) = (AtomicBool::new(false), AtomicBool::new(false));
        let here = AtomicBool::new(true);
        // A step that took 100 ms: 300 ms of giving way while someone is here.
        let mut since = Instant::now() - Duration::from_millis(100);
        let began = Instant::now();
        give_way(&mut since, &|| here.load(Ordering::Relaxed), &stop, &cancel);
        assert!(began.elapsed() >= Duration::from_millis(250), "it gave way");
        // The person goes while it waits: it leaves at once, with nobody
        // touching the pass.
        let mut since = Instant::now() - Duration::from_secs(5);
        let began = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                here.store(false, Ordering::Relaxed);
            });
            give_way(&mut since, &|| here.load(Ordering::Relaxed), &stop, &cancel);
        });
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "carried on by itself"
        );
        // Nobody here: no wait at all.
        let began = Instant::now();
        give_way(&mut since, &|| false, &stop, &cancel);
        assert!(began.elapsed() < Duration::from_millis(100));
        // A stop is never made to wait for a person.
        here.store(true, Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
        let mut since = Instant::now() - Duration::from_secs(5);
        let began = Instant::now();
        give_way(&mut since, &|| true, &stop, &cancel);
        assert!(began.elapsed() < Duration::from_millis(200));
    }

    /// A request-bound job waits as long as its step took, never three times
    /// that, and says how long it waited.
    #[test]
    fn the_light_pace_waits_one_step_not_three_and_reports_it() {
        let (stop, cancel) = (AtomicBool::new(false), AtomicBool::new(false));
        // A 200 ms step: 200 ms of giving way (the full pace would be 600 ms).
        let mut since = Instant::now() - Duration::from_millis(200);
        let waited = give_way_scaled(
            &mut since,
            &|| true,
            &stop,
            &cancel,
            1,
            Duration::from_secs(2),
        );
        assert!(
            waited >= Duration::from_millis(150),
            "it gave way: {waited:?}"
        );
        assert!(
            waited < Duration::from_millis(450),
            "once, not thrice: {waited:?}"
        );
        // A long step is held to the 2 s ceiling, here with the person leaving.
        let mut since = Instant::now() - Duration::from_secs(30);
        let waited = give_way_scaled(
            &mut since,
            &|| false,
            &stop,
            &cancel,
            1,
            Duration::from_secs(2),
        );
        assert!(waited < Duration::from_millis(100), "nobody here, no wait");
    }
}

#[cfg(test)]
mod order_by_yield_tests {
    use super::*;
    use crate::dat::reaudit::{ReauditGroup, ReauditItem};

    fn group(system: &str, sizes: &[u64]) -> ReauditGroup {
        ReauditGroup {
            source_id: format!("list-{system}"),
            catalogue_name: system.to_string(),
            platform: system.to_string(),
            items: sizes
                .iter()
                .enumerate()
                .map(|(i, size)| ReauditItem {
                    archive_id: i as i64,
                    path: format!("/games/{system}/{i}").into(),
                    size_bytes: Some(*size),
                    saved_verdict: String::new(),
                    status: None,
                    remote: false,
                })
                .collect(),
            pool: Vec::new(),
            chosen_only: false,
        }
    }

    fn order(plan: &ReauditPlan) -> Vec<&str> {
        plan.groups.iter().map(|g| g.platform.as_str()).collect()
    }

    /// r14 (owner: "according to achievable coverage, not simply the largest
    /// unchecked count"): most expected names per GB read first, small files
    /// first within a system, nothing left out; and the order follows what
    /// the library records, so a system that names far fewer than expected
    /// moves down by itself.
    #[test]
    fn systems_are_read_by_expected_names_per_gigabyte_and_adapt() {
        const MB: u64 = 1_000_000;
        let plan = || ReauditPlan {
            groups: vec![
                group("GameCube", &[1_400 * MB, 1_300 * MB]),
                group("NES", &[40_000, 200_000, 30_000]),
                group("PC-8801", &[100_000, 100_000]),
                group("GBA", &[4 * MB, 8 * MB, 2 * MB]),
            ],
            blocked: Vec::new(),
            current: 0,
            saved_rows: 0,
        };
        let mut yields: HashMap<String, (u64, u64)> = [
            ("NES".to_string(), (2600, 2600)),
            ("GBA".to_string(), (950, 1000)),
            ("PC-8801".to_string(), (800, 3900)),
            ("GameCube".to_string(), (1, 1)),
        ]
        .into();
        let mut first = plan();
        order_by_yield(
            &mut first,
            &yields,
            &Default::default(),
            &Default::default(),
        );
        assert_eq!(order(&first), ["NES", "PC-8801", "GBA", "GameCube"]);
        let sizes: Vec<_> = first.groups[0].items.iter().map(|i| i.size_bytes).collect();
        assert_eq!(sizes, [Some(30_000), Some(40_000), Some(200_000)]);
        assert_eq!(first.games(), plan().games(), "nothing is left out");
        // PC-8801 reads find nothing for a while: it drops below GBA.
        yields.insert("PC-8801".to_string(), (800, 60_000));
        let mut later = plan();
        order_by_yield(
            &mut later,
            &yields,
            &Default::default(),
            &Default::default(),
        );
        assert_eq!(order(&later), ["NES", "GBA", "PC-8801", "GameCube"]);
        // A system whose checks found nothing at all is read last, never dropped.
        assert!(expected_rate((0, 300)) > 0.0);
        yields.insert("GBA".to_string(), (0, 3000));
        let mut none = plan();
        order_by_yield(&mut none, &yields, &Default::default(), &Default::default());
        assert_eq!(order(&none).last(), Some(&"GBA"));
    }

    /// r15 (owner: "Measure actual disk reads, CPU usage and identification
    /// throughput"): the kernel's own counters, read with a program name
    /// that holds spaces and brackets; and a pass says what it cost.
    #[test]
    fn a_pass_is_measured_by_what_the_program_really_read_and_used() {
        use std::time::Duration;
        let io = "rchar: 999\nwchar: 5\nread_bytes: 1840000000\nwrite_bytes: 7\n";
        let stat = "4242 (emu wiz (gui)) S 1 4242 4242 0 -1 4194304 100 0 0 0 31000 200 0 0 20 0 9 0 1000 1 1";
        assert_eq!(
            used_in(io, stat, 100),
            Some((1_840_000_000, Duration::from_secs(312)))
        );
        assert_eq!(used_in("rchar: 1\n", stat, 100), None);
        assert_eq!(used_in(io, "4242 (x) S 1", 100), None);
        let measured = PassMeasure {
            elapsed: Duration::from_secs(602),
            read_bytes: Some(1_840_000_000),
            cpu: Some(Duration::from_secs(312)),
        };
        assert_eq!(
            measured.words(498),
            "took 10 min 2 s, 1.84 GB fetched from the drives, 312 s of processor time, 49.6 names a minute"
        );
        // Where the counters cannot be read, nothing is made up.
        let unread = PassMeasure {
            read_bytes: None,
            cpu: None,
            ..measured
        };
        assert_eq!(unread.words(0), "took 10 min 2 s, 0.0 names a minute");
        // The real counters of this test program can be read.
        assert!(used_now().is_some());
    }

    /// r15 (owner: "Prevent larger disc-based systems from being
    /// indefinitely postponed"): a system a pass would not reach gets a
    /// bounded share of it, early in the pass; the cheap systems still come
    /// first and nothing is left out.
    #[test]
    fn a_system_the_pass_would_not_reach_gets_a_bounded_share_of_it() {
        const GB: u64 = 1 << 30;
        let mut plan = ReauditPlan {
            groups: vec![
                group("NES", &[40_000; 30]),
                group("GBA", &[4_000_000; 30]),
                group("GameCube", &[GB, GB, GB, GB]),
                group("PS2", &[4 * GB, 4 * GB]),
            ],
            blocked: Vec::new(),
            current: 0,
            saved_rows: 0,
        };
        // A pass of 40 games: NES and ten GBA games, no disc system.
        give_every_system_a_share(&mut plan, &Default::default(), 40);
        let shape: Vec<(&str, usize)> = plan
            .groups
            .iter()
            .map(|g| (g.platform.as_str(), g.items.len()))
            .collect();
        assert_eq!(
            shape,
            [
                ("NES", 30),
                // Two games fit in the share's bytes; one too large still goes.
                ("GameCube", 2),
                ("PS2", 1),
                ("GBA", 30),
                ("GameCube", 2),
                ("PS2", 1)
            ]
        );
        assert_eq!(plan.games(), 66, "nothing is left out");
        // A pass that reaches every system changes nothing.
        let mut all = ReauditPlan {
            groups: vec![group("NES", &[40_000; 3]), group("GameCube", &[GB])],
            blocked: Vec::new(),
            current: 0,
            saved_rows: 0,
        };
        give_every_system_a_share(&mut all, &Default::default(), 40);
        assert_eq!(order(&all), ["NES", "GameCube"]);
    }

    /// r15 (owner: "Prioritise games that have never been checked above
    /// previously unsuccessful catalogue matches"): a group of games checked
    /// before comes after every group nobody has looked at, however many
    /// names its system usually gives.
    #[test]
    fn games_never_checked_are_read_before_games_checked_without_a_match() {
        let mut plan = ReauditPlan {
            groups: vec![
                group("NES", &[40_000, 30_000]),
                group("GameCube", &[1_400_000_000]),
                group("GBA", &[4_000_000]),
            ],
            blocked: Vec::new(),
            current: 0,
            saved_rows: 0,
        };
        // Ids are per group in this fixture: give the NES games their own.
        for (id, item) in plan.groups[0].items.iter_mut().enumerate() {
            item.archive_id = 100 + id as i64;
        }
        let yields: HashMap<String, (u64, u64)> = [
            ("NES".to_string(), (2600, 2600)),
            ("GBA".to_string(), (950, 1000)),
            ("GameCube".to_string(), (1, 1)),
        ]
        .into();
        // A read of them that did not finish: after the games never read.
        let tried = [100, 101].into();
        order_by_yield(&mut plan, &yields, &tried, &Default::default());
        assert_eq!(order(&plan), ["GBA", "GameCube", "NES"]);
        assert_eq!(plan.games(), 4, "nothing is left out");
        // Checked, unchanged, and only their catalogues changed: the saved
        // checksum answers, so they come before anything is read.
        for (id, item) in plan.groups[1].items.iter_mut().enumerate() {
            item.archive_id = 200 + id as i64;
        }
        assert_eq!(plan.groups[1].platform, "GameCube");
        order_by_yield(&mut plan, &yields, &tried, &[200].into());
        assert_eq!(order(&plan), ["GameCube", "GBA", "NES"]);
        assert_eq!(plan.games(), 4, "nothing is left out");
    }
}

#[cfg(test)]
mod yield_by_system_tests {
    /// r14: per system, games with a verified result and games checked. A
    /// re-check note that said nothing about the catalogue (a read that took
    /// too long) is not a check; one that did (no catalogue could decide) is.
    #[test]
    fn the_library_says_how_often_each_systems_checks_named_a_game() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.sqlite3");
        crate::Database::open_or_create(&db).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,?1,'now','now')",
            [dir.path().as_os_str().as_bytes()],
        )
        .unwrap();
        let game = |id: i64, system: &str| {
            let name = format!("g{id}.bin");
            conn.execute(
                "INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) \
                 VALUES(?1,1,?2,?2,?2,'direct_game_image',?2,?2,'now','now','now','now')",
                rusqlite::params![id, name.as_bytes()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(?1,?2,'test',1,'now')",
                rusqlite::params![id, system],
            )
            .unwrap();
        };
        let result = |id: i64, list: &str, state: &str| {
            conn.execute(
                "INSERT INTO library_dat_identities \
                 (archive_id, dat_source_id, verification_state, completeness, audited_at, facts_json, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 'exhaustive', 'then', CAST('{}' AS BLOB), 'then', 'then')",
                rusqlite::params![id, list, state],
            )
            .unwrap();
        };
        let note = |id: i64, reason: &str| {
            conn.execute(
                "INSERT INTO dat_recheck_attempts(archive_id,dat_source_id,archive_path,attempted_at,reason,catalogue_sha256) \
                 VALUES(?1,'list','p','now',?2,'sha')",
                rusqlite::params![id, reason],
            )
            .unwrap();
        };
        for id in 1..=6 {
            game(id, if id <= 3 { "NES" } else { "GameCube" });
        }
        game(7, "NES");
        result(1, "nes-a", "verified_single_match");
        result(1, "nes-b", "no_match");
        result(2, "nes-a", "no_match");
        note(
            4,
            "No catalogue of the system could give a definitive result for it",
        );
        note(5, "Could not read content: opening it took too long");
        let mut rows = crate::Database::open_read_only(&db)
            .unwrap()
            .identification_yield_by_system()
            .unwrap();
        rows.sort();
        assert_eq!(
            rows,
            [("GameCube".to_string(), 0, 1), ("NES".to_string(), 1, 2)]
        );
    }
}
