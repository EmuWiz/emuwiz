//! "Same game, different format": equivalent-content review (CUE/BIN ↔ CHD and
//! N64 byte-order variants). Equivalence is decided entirely by the core scan;
//! this file schedules it on the worker, presents the groups, and relays the
//! reviewed group to the journalled quarantine apply.
use super::{
    App, Route, Section,
    backend::{Command, DuplicateRepairRecord},
};
use crate::exact_duplicate_review_page::{DISC_MOVES_NOT_YET, DISC_MOVES_OFFERED};
use crate::ui::theme;
use archivefs_core::optical_fingerprint::{OpticalExclusionKind, OpticalRepresentation};
use archivefs_core::repair::{
    N64EquivalentGroup, N64EquivalentScanReport, OpticalEquivalentGroup,
    OpticalEquivalentScanReport, OpticalExcludedCandidate, apply_n64_equivalent_group,
    apply_optical_equivalent_group, scan_n64_equivalent_duplicates,
    scan_optical_equivalent_duplicates,
};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EquivalentKind {
    Optical,
    N64,
}

impl EquivalentKind {
    fn label(self) -> &'static str {
        match self {
            Self::Optical => "discs (CUE/BIN and CHD)",
            Self::N64 => "N64 games (z64 / v64 / n64)",
        }
    }
    fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Optical => &["cue", "chd"],
            Self::N64 => &["z64", "v64", "n64"],
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum EquivalentGroup {
    Optical(Box<OpticalEquivalentGroup>),
    N64(Box<N64EquivalentGroup>),
}

#[derive(Debug)]
pub(super) enum EquivalentScan {
    Optical(OpticalEquivalentScanReport),
    N64(N64EquivalentScanReport),
}

#[derive(Default)]
pub(super) struct EquivalentState {
    pub optical: Option<OpticalEquivalentScanReport>,
    pub n64: Option<N64EquivalentScanReport>,
    pub zips: super::zip_loose_duplicates::State,
    pub job: Option<u64>,
    pub selected: Option<(EquivalentKind, usize)>,
    pub confirm: bool,
    pub error: Option<String>,
    /// Plain result line and the transaction id of the journalled record.
    /// An id, not a list position: History reloads re-order `repair_history`,
    /// and Undo must only ever act on the record this move created.
    pub result: Option<(String, String)>,
}

/// What one group looks like to a person; pure so it is testable without egui.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct GroupView {
    pub title: String,
    pub identity: String,
    pub preference_reason: &'static str,
    pub keep: Vec<String>,
    pub quarantine: Vec<String>,
    pub saves_bytes: u64,
    pub detail: Vec<String>,
    /// Nothing proves the copy that stays better than the other, so it is
    /// not called recommended and the person may keep the other instead.
    pub either: bool,
    /// Shown as likely the same and no more: nothing is recommended or moved.
    pub likely: bool,
}

/// What a match of two discs rests on.
const DISCS_COMPARED: &str = "Compares the tracks: their number, order, length and contents. Error-correction data, sessions, the kind of disc (CD or GD-ROM) and notes in the CUE sheet are not always compared, so look at both before you remove one yourself.";

fn name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn stem(path: &Path) -> String {
    path.file_stem().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

pub(super) fn optical_view(group: &OpticalEquivalentGroup) -> GroupView {
    let chd_bytes: u64 = group.chd.files.iter().map(|f| f.size_bytes).sum();
    let other_bytes: u64 = group.cue_bin.files.iter().map(|f| f.size_bytes).sum();
    // "cue_bin" is the copy proposed to set aside; it may be a second CHD.
    let two_chds = group.cue_bin.kind == OpticalRepresentation::Chd;
    // Two CHDs often have the same name in different folders.
    let shown = |path: &Path| {
        if two_chds {
            path.display().to_string()
        } else {
            name(path)
        }
    };
    let kept = shown(&group.preferred);
    GroupView {
        title: stem(&group.preferred),
        identity: group.canonical_sha256.clone(),
        preference_reason: if two_chds {
            "Both are CHD files of the same disc and neither is better. Choose the one you want to keep."
        } else {
            "The existing disc review prefers CHD after proving it matches the CUE/BIN contents."
        },
        keep: vec![if two_chds {
            kept
        } else {
            format!("{kept} (recommended)")
        }],
        quarantine: group
            .quarantine_candidates
            .iter()
            .map(|p| shown(p))
            .collect(),
        saves_bytes: group.projected_savings,
        detail: vec![
            format!(
                "{}: {} file(s), {}",
                if two_chds { "Other CHD" } else { "CUE/BIN set" },
                group.cue_bin.files.len(),
                bytes(other_bytes)
            ),
            format!(
                "{}: {} file(s), {}",
                if two_chds { "This CHD" } else { "CHD" },
                group.chd.files.len(),
                bytes(chd_bytes)
            ),
            format!("Matching disc fingerprint: {}", group.canonical_sha256),
        ],
        either: two_chds,
        likely: !DISC_MOVES_OFFERED,
    }
}

pub(super) fn n64_view(group: &N64EquivalentGroup) -> GroupView {
    GroupView {
        title: stem(&group.preferred),
        identity: group.canonical_sha256.clone(),
        preference_reason: "The existing N64 review prefers z64, then v64, then n64; equal formats use source-path order after content verification.",
        keep: vec![format!("{} (recommended)", name(&group.preferred))],
        quarantine: group
            .quarantine_candidates
            .iter()
            .map(|p| name(p))
            .collect(),
        saves_bytes: group.projected_savings,
        detail: group
            .members
            .iter()
            .map(|m| {
                format!(
                    "{} · {:?} byte order · {}",
                    m.path.display(),
                    m.byte_order,
                    bytes(m.size_bytes)
                )
            })
            .chain([format!(
                "Matching canonical content: {}",
                group.canonical_sha256
            )])
            .collect(),
        either: false,
        likely: false,
    }
}

pub(super) fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GroupAction {
    Preview,
    Confirm,
    Cancel,
    KeepOther,
}

/// Rendering emits an intent only on a click; the existing controller handles it.
fn show_group(ui: &mut egui::Ui, view: &GroupView, selected: bool) -> Option<GroupAction> {
    if view.likely {
        show_likely(ui, view);
        return None;
    }
    let mut action = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(&view.title).strong());
                    ui.label("Verified matching contents. Review which copy stays before any move; nothing is deleted automatically.");
                    for line in &view.keep { ui.colored_label(theme::success(ui), format!("{}: {line}", if view.either { "Copy that stays" } else { "Preferred copy" })); }
                    ui.label(view.preference_reason);
                    ui.label(format!("Other copies: {}", view.quarantine.iter().take(super::library_reconciliation::PAGE_SIZE).cloned().collect::<Vec<_>>().join(", ")));
                    if view.either && ui.button("Keep the other one instead").clicked() {
                        action = Some(GroupAction::KeepOther);
                    }
                    ui.collapsing("Details", |ui| {
                        for line in view.detail.iter().take(super::library_reconciliation::PAGE_SIZE) {
                            ui.small(line);
                        }
                    });
                    if selected {
                        ui.label("Preview reads only. Apply moves the reviewed redundant files into recoverable quarantine; the copy that stays is not changed. History offers Undo afterwards when its record proves it is safe.");
                        for line in &view.keep {
                            ui.colored_label(theme::success(ui), format!("Keep: {line}"));
                        }
                        for line in view.quarantine.iter().take(super::library_reconciliation::PAGE_SIZE) {
                            ui.colored_label(theme::warning(ui), format!("Move to quarantine: {line}"));
                        }
                        ui.label(format!("Redundant copies contain {}. Quarantine is recoverable; nothing is deleted and disk space is not freed.", bytes(view.saves_bytes)));
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(egui::Button::new(RichText::new(format!("Move {} file(s) to quarantine…", view.quarantine.len())).strong()).fill(theme::primary_action_fill(ui)))
                                .clicked()
                            {
                                action = Some(GroupAction::Confirm);
                            }
                            if ui.button("Cancel").clicked() {
                                action = Some(GroupAction::Cancel);
                            }
                        });
                    } else if ui.button("Preview").clicked() {
                        action = Some(GroupAction::Preview);
                    }
                });
    action
}

/// Two copies that are likely the same disc: shown, with nothing to press.
fn show_likely(ui: &mut egui::Ui, view: &GroupView) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(RichText::new(&view.title).strong());
        ui.label("Likely the same disc.");
        for line in view.keep.iter().chain(&view.quarantine) {
            ui.label(line.trim_end_matches(" (recommended)"));
        }
        ui.label(DISCS_COMPARED);
        ui.label(DISC_MOVES_NOT_YET);
        ui.collapsing("Details", |ui| {
            for line in view
                .detail
                .iter()
                .take(super::library_reconciliation::PAGE_SIZE)
            {
                ui.small(line);
            }
        });
    });
}

// ---- worker side ---------------------------------------------------------

fn source_roots() -> Result<Vec<PathBuf>, String> {
    archivefs_core::Config::load_default()
        .map(|config| config.source_folders)
        .map_err(|error| error.to_string())
}

fn collect_files(root: &Path, extensions: &[&str], cancel: &AtomicBool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    // Mounted archives and remote folders are never walked: reading them may
    // download, and their files are not local copies.
    let storage = archivefs_core::repair::StorageMap::load();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !storage.class_of(&dir).is_comparable() {
            continue;
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if entry.file_name() != archivefs_core::repair::QUARANTINE_DIRECTORY_NAME {
                    stack.push(path);
                }
            } else if kind.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

pub(super) fn scan(kind: EquivalentKind, cancel: &AtomicBool) -> Result<EquivalentScan, String> {
    scan_in(source_roots()?, kind, cancel)
}

fn scan_in(
    roots: Vec<PathBuf>,
    kind: EquivalentKind,
    cancel: &AtomicBool,
) -> Result<EquivalentScan, String> {
    if roots.is_empty() {
        return Err("No game folders are set up yet, so there is nothing to check.".into());
    }
    let candidates: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| collect_files(root, kind.extensions(), cancel))
        .collect();
    let trusted = TrustedRoots::from_paths(roots);
    Ok(match kind {
        EquivalentKind::Optical => EquivalentScan::Optical(scan_optical_equivalent_duplicates(
            &candidates,
            &trusted,
            Some(cancel),
        )),
        EquivalentKind::N64 => EquivalentScan::N64(scan_n64_equivalent_duplicates(
            &candidates,
            &trusted,
            Some(cancel),
        )),
    })
}

pub(super) fn apply(group: &EquivalentGroup) -> Result<DuplicateRepairRecord, String> {
    // Whatever asked for it: nothing of a disc is moved yet.
    if matches!(group, EquivalentGroup::Optical(_)) && !DISC_MOVES_OFFERED {
        return Err(DISC_MOVES_NOT_YET.into());
    }
    let journal_dir = archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        .map_err(|error| error.to_string())?;
    apply_in(source_roots()?, journal_dir, group)
}

fn apply_in(
    roots: Vec<PathBuf>,
    journal_dir: PathBuf,
    group: &EquivalentGroup,
) -> Result<DuplicateRepairRecord, String> {
    let first = match group {
        EquivalentGroup::Optical(g) => g.quarantine_candidates.first(),
        EquivalentGroup::N64(g) => g.quarantine_candidates.first(),
    }
    .ok_or("This group has nothing to move.")?;
    let trusted_root = super::backend::trusted_root_for(first, &roots)?;
    std::fs::create_dir_all(&journal_dir)
        .map_err(|error| format!("Could not prepare repair history: {error}"))?;
    let trusted = TrustedRoots::from_paths(roots);
    let cancel = AtomicBool::new(false);
    let result = match group {
        EquivalentGroup::Optical(g) => {
            apply_optical_equivalent_group(g, &trusted_root, trusted, &journal_dir, &cancel)
        }
        EquivalentGroup::N64(g) => {
            apply_n64_equivalent_group(g, &trusted_root, trusted, &journal_dir, &cancel)
        }
    }
    .map_err(|error| format!("Nothing was moved: {error}"))?;
    Ok(DuplicateRepairRecord {
        transaction: result.transaction,
        trusted_root,
        journal_dir,
    })
}

// ---- UI side -------------------------------------------------------------

impl App {
    fn start_equivalent_scan(&mut self, kind: EquivalentKind) {
        if self.equiv.job.is_some() {
            return;
        }
        let id = self.activity.queue(
            match kind {
                EquivalentKind::Optical => "Checking for the same disc stored twice",
                EquivalentKind::N64 => "Checking for the same N64 game stored twice",
            },
            Route::Section(Section::Duplicates),
            true,
        );
        let cancel = self
            .activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_default();
        self.equiv.job = Some(id);
        self.equiv.error = None;
        self.equiv.result = None;
        self.equiv.selected = None;
        self.send(id, Command::EquivalentScan { kind, cancel });
    }

    fn start_equivalent_apply(&mut self, kind: EquivalentKind, index: usize) {
        if self.equiv.job.is_some() {
            return;
        }
        let group = match kind {
            EquivalentKind::Optical => self
                .equiv
                .optical
                .as_ref()
                .and_then(|r| r.groups.get(index))
                .map(|g| EquivalentGroup::Optical(Box::new(g.clone()))),
            EquivalentKind::N64 => self
                .equiv
                .n64
                .as_ref()
                .and_then(|r| r.groups.get(index))
                .map(|g| EquivalentGroup::N64(Box::new(g.clone()))),
        };
        let Some(group) = group else {
            self.equiv.error = Some("That group is no longer available. Check again.".into());
            return;
        };
        let id = self.activity.queue(
            "Moving the redundant copy to quarantine",
            Route::Section(Section::History),
            false,
        );
        self.equiv.job = Some(id);
        self.equiv.confirm = false;
        self.send(
            id,
            Command::EquivalentApply {
                group: Box::new(group),
            },
        );
    }

    pub(super) fn equivalent_scan_done(&mut self, scan: EquivalentScan) {
        self.equiv.job = None;
        self.equiv.selected = None;
        match scan {
            EquivalentScan::Optical(report) => self.equiv.optical = Some(report),
            EquivalentScan::N64(report) => self.equiv.n64 = Some(report),
        }
    }

    pub(super) fn equivalent_applied(&mut self, record: DuplicateRepairRecord) {
        self.equiv.job = None;
        // The shared engine returns a receipt in `ApplyFailed` when it stopped
        // part way (a CUE/BIN set can be split); read the receipt, never assume
        // every entry moved (Night Watch S04-03).
        let outcome = super::quarantine_outcome::classify(&record.transaction, false);
        let transaction_id = record.transaction.transaction_id.clone();
        self.repair_history.push(record);
        if outcome.is_complete() {
            self.equiv.result = Some((outcome.message(), transaction_id));
        } else {
            self.equiv.result = None;
            self.equiv.error = Some(outcome.message());
        }
        // Both reports are now out of date; the user must check again.
        self.equiv.optical = None;
        self.equiv.n64 = None;
        self.equiv.selected = None;
        self.forget_duplicate_results();
    }

    pub(super) fn equivalent_failed(&mut self, error: &str) {
        self.equiv.job = None;
        self.equiv.confirm = false;
        self.equiv.error = Some(
            if error.contains("StaleSource") || error.contains("changed") {
                format!(
                    "A file changed since the check, so nothing was moved. Check again. ({error})"
                )
            } else {
                error.to_string()
            },
        );
        self.equiv.optical = None;
        self.equiv.n64 = None;
        self.equiv.selected = None;
    }

    pub(super) fn equivalent_duplicates_section(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.heading("Same game, different format");
            ui.label("Finds the same game stored two ways, such as a CUE/BIN set and a CHD, N64 files with different byte order, or a ZIP and a loose file (report only). EmuWiz only offers a group when the contents are proven to match; nothing is deleted, and History offers Undo when its record proves it is safe.");
            ui.horizontal_wrapped(|ui| {
                let idle = self.equiv.job.is_none();
                for kind in [EquivalentKind::Optical, EquivalentKind::N64] {
                    if ui
                        .add_enabled(idle, egui::Button::new(format!("Check {}", kind.label())))
                        .clicked()
                    {
                        self.start_equivalent_scan(kind);
                    }
                }
                self.zip_loose_button(ui);
                if !idle {
                    ui.spinner();
                    ui.label("Checking… you can keep browsing.");
                }
            });
            if let Some(error) = self.equiv.error.clone() {
                ui.colored_label(theme::warning(ui), "The duplicate check or move could not finish. Review History before retrying a move; run a fresh check if the source files changed.");
                // A receipt-based outcome ("moved 1 of 3…") is the fact the
                // person needs; keep it visible, not only under details.
                if error.starts_with("Stopped part way") || error.starts_with("Nothing was moved") {
                    ui.label(error.clone());
                }
                crate::ui::components::technical_details(ui, "equivalent_error", |ui| { ui.label(error); });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Review source folders").clicked() { self.go(Route::Section(Section::Sources)); }
                    if ui.button("Review History & Undo").clicked() { self.go(Route::Section(Section::History)); }
                });
            }
            if let Some((message, transaction_id)) = self.equiv.result.clone() {
                ui.strong(message);
                let record = self.repair_history.iter().find(|record|
                    record.transaction.transaction_id == transaction_id);
                let (status, retry) = undo_presentation(record);
                ui.label(status);
                ui.horizontal_wrapped(|ui| {
                    // Offered only while files still need restoring; the
                    // rollback re-checks every file before restoring.
                    if retry
                        && crate::ui::components::action_button(
                            ui,
                            "Undo — put the remaining files back",
                            crate::ui::components::ActionStyle::Undo,
                            self.undo_job.is_none(),
                        )
                        .clicked()
                    {
                        self.undo_history_entry(&transaction_id);
                    }
                    if ui.button("Open History & Undo").clicked() {
                        self.go(Route::Section(Section::History));
                    }
                });
            }
            let optical = self.equiv.optical.as_ref().map(|r| {
                (
                    r.files_examined,
                    r.groups.iter().map(optical_view).collect::<Vec<_>>(),
                )
            });
            let n64 = self.equiv.n64.as_ref().map(|r| {
                (
                    r.files_examined,
                    r.groups.iter().map(n64_view).collect::<Vec<_>>(),
                )
            });
            if let Some((examined, views)) = optical {
                self.equivalent_results(ui, EquivalentKind::Optical, examined, &views);
                if let Some(report) = &self.equiv.optical {
                    discs_left_out(ui, &report.excluded);
                }
            }
            if let Some((examined, views)) = n64 {
                self.equivalent_results(ui, EquivalentKind::N64, examined, &views);
                if let Some(report) = &self.equiv.n64 {
                    let left: Vec<_> = report
                        .excluded
                        .iter()
                        .map(|left| (left.path.as_path(), left.reason.as_str()))
                        .collect();
                    left_out(ui, "Couldn't decide", "EmuWiz could not prove these match, so no action is offered.", &left);
                }
            }
            self.zip_loose_section(ui);
        });
        self.equivalent_confirm_window(ui);
    }

    fn equivalent_results(
        &mut self,
        ui: &mut egui::Ui,
        kind: EquivalentKind,
        examined: usize,
        views: &[GroupView],
    ) {
        ui.separator();
        ui.strong(format!("Results: {}", kind.label()));
        if views.is_empty() {
            ui.label(format!(
                "No equivalent copies found ({examined} file(s) examined)."
            ));
        } else if views.iter().all(|view| view.likely) {
            ui.label(format!(
                "{examined} file(s) examined · {} pair(s) that are likely the same disc.",
                views.len()
            ));
        } else {
            let total: u64 = views.iter().map(|v| v.saves_bytes).sum();
            ui.label(format!(
                "{examined} file(s) examined · {} group(s) · {} in redundant copies. Quarantine preserves these bytes; it does not free disk space.",
                views.len(),
                bytes(total)
            ));
        }
        for (index, view) in views
            .iter()
            .enumerate()
            .take(super::library_reconciliation::PAGE_SIZE)
        {
            let selected = self.equiv.selected == Some((kind, index));
            ui.push_id(
                ("equivalent-group", kind as u8, &view.identity),
                |ui| match show_group(ui, view, selected) {
                    Some(GroupAction::Preview) => {
                        self.equiv.selected = Some((kind, index));
                        self.equiv.confirm = false;
                    }
                    Some(GroupAction::Confirm) => self.equiv.confirm = true,
                    Some(GroupAction::Cancel) => self.equiv.selected = None,
                    Some(GroupAction::KeepOther) => self.keep_the_other_disc(index),
                    None => {}
                },
            );
        }
        if views.len() > super::library_reconciliation::PAGE_SIZE {
            ui.label(format!(
                "Showing the first {} groups; totals include all groups.",
                super::library_reconciliation::PAGE_SIZE
            ));
        }
    }

    /// The same two CHDs with the other one kept. What was being confirmed
    /// named the first choice, so it is asked again.
    fn keep_the_other_disc(&mut self, index: usize) {
        if self.equiv.job.is_some() {
            return;
        }
        self.equiv.confirm = false;
        if let Some(group) =
            (self.equiv.optical.as_mut()).and_then(|report| report.groups.get_mut(index))
            && let Some(other) = group.keeping_the_other_chd()
        {
            *group = other;
        }
    }

    fn equivalent_confirm_window(&mut self, ui: &mut egui::Ui) {
        if !self.equiv.confirm {
            return;
        }
        let Some((kind, index)) = self.equiv.selected else {
            self.equiv.confirm = false;
            return;
        };
        // The same final confirmation as exact duplicates: the real paths of
        // the kept and moved files, and no Undo promise.
        let (preferred, candidates) = match kind {
            EquivalentKind::Optical => self
                .equiv
                .optical
                .as_ref()
                .and_then(|report| report.groups.get(index))
                .map(|group| (group.preferred.clone(), group.quarantine_candidates.clone())),
            EquivalentKind::N64 => self
                .equiv
                .n64
                .as_ref()
                .and_then(|report| report.groups.get(index))
                .map(|group| (group.preferred.clone(), group.quarantine_candidates.clone())),
        }
        .unzip();
        let plan = super::quarantine_confirm::QuarantinePlan {
            note: None,
            kept: preferred.map(|path| path.display().to_string()),
            moved: candidates
                .unwrap_or_default()
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            destination: format!(
                "the {} folder in the game folder that holds them",
                archivefs_core::repair::QUARANTINE_DIRECTORY_NAME
            ),
        };
        match super::quarantine_confirm::show(
            ui.ctx(),
            egui::Id::new("v2_equivalent_quarantine_confirm"),
            &plan,
        ) {
            Some(true) => self.start_equivalent_apply(kind, index),
            Some(false) => self.equiv.confirm = false,
            None => {}
        }
    }
}

/// Receipt status is presentation evidence, not an independent filesystem verification.
fn undo_presentation(record: Option<&DuplicateRepairRecord>) -> (&'static str, bool) {
    use archivefs_core::dat::rename_apply::model::{EntryState, TransactionState};
    let Some(record) = record else {
        return ("Recovery record unavailable — review History.", false);
    };
    let tx = &record.transaction;
    let remaining = tx.entries.iter().any(super::duplicate_undo::needs_restore);
    match tx.state {
        TransactionState::Applied => ("Files remain in quarantine.", remaining),
        TransactionState::RolledBack if tx.is_fully_rolled_back() => {
            ("Undone — the files are back where they were.", false)
        }
        TransactionState::RollbackFailed | TransactionState::RollingBack => {
            if tx.entries.iter().all(|entry| !entry.blocks_full_rollback()) {
                (
                    "Undo completion is unconfirmed — review History and the recovery journal.",
                    false,
                )
            } else if tx
                .entries
                .iter()
                .any(|entry| matches!(entry.state, EntryState::Applying | EntryState::RollingBack))
            {
                (
                    "Undo remains uncertain — review History before retrying.",
                    remaining,
                )
            } else if tx.entries.iter().any(|entry| {
                entry.failure_reason.as_deref()
                    == Some("rollback cancelled while entries were still applied")
            }) {
                (
                    "Undo stopped — restoration is incomplete. Review History to retry.",
                    remaining,
                )
            } else if remaining
                && tx.entries.iter().all(|entry| {
                    entry.failure_reason.is_none() && entry.state != EntryState::RollbackFailed
                })
            {
                (
                    "Undo stopped or remains incomplete. Review History to retry.",
                    remaining,
                )
            } else if tx
                .entries
                .iter()
                .any(|entry| entry.state == EntryState::RolledBack)
            {
                (
                    "Undo incomplete — some files still need restoration. Review History to retry.",
                    remaining,
                )
            } else {
                (
                    "Undo failed or remains unresolved. Review History to retry.",
                    remaining,
                )
            }
        }
        _ => ("Restoration needs review in History.", false),
    }
}

/// The groups of discs that took no part, in the order they are shown, and
/// what each group means for the person.
const LEFT_OUT: [(OpticalExclusionKind, &str, &str); 3] = [
    (
        OpticalExclusionKind::NotSupportedForComparison,
        "Not supported for comparison yet",
        "Nothing is wrong with these discs. EmuWiz cannot compare this form of disc yet, so it does not say whether there is a second copy.",
    ),
    (
        OpticalExclusionKind::CouldNotBeRead,
        "Could not be read",
        "EmuWiz could not read these discs, or a file that belongs to one, to the end. Nothing was changed.",
    ),
    (
        OpticalExclusionKind::NotAChdFile,
        "Not a CHD file",
        "These are named .chd, but what is inside is not a CHD disc image. An unfinished download can look like this.",
    ),
];

fn discs_left_out(ui: &mut egui::Ui, excluded: &[OpticalExcludedCandidate]) {
    for (kind, title, meaning) in LEFT_OUT {
        let discs: Vec<_> = excluded
            .iter()
            .filter(|disc| disc.kind == kind)
            .map(|disc| (disc.path.as_path(), disc.plain_reason.as_str()))
            .collect();
        left_out(ui, title, meaning, &discs);
    }
}

/// One closed group of files that took no part, listed in full. Only the rows
/// in view are drawn; a name or reason too long for its line is complete when
/// pointed at.
fn left_out(ui: &mut egui::Ui, title: &str, meaning: &str, files: &[(&Path, &str)]) {
    if files.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("{title} ({})", files.len()))
        .id_salt(("left-out", title))
        .show(ui, |ui| {
            ui.label(meaning);
            let line = ui.text_style_height(&egui::TextStyle::Body);
            let row = line * 2.0 + ui.spacing().item_spacing.y;
            egui::ScrollArea::vertical()
                .id_salt(("left-out-list", title))
                .min_scrolled_height(120.0)
                .max_height(320.0)
                .auto_shrink([false, true])
                .show_rows(ui, row, files.len(), |ui, shown| {
                    for (path, reason) in &files[shown] {
                        let name = path.file_name().unwrap_or(path.as_os_str());
                        ui.add(egui::Label::new(name.to_string_lossy()).truncate())
                            .on_hover_text(path.display().to_string());
                        ui.add(egui::Label::new(egui::RichText::new(*reason).weak()).truncate())
                            .on_hover_text(*reason);
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A tiny valid-looking N64 image: Z64 magic then deterministic filler.
    fn z64() -> Vec<u8> {
        let mut data = vec![0x80, 0x37, 0x12, 0x40];
        data.extend((0..8192u32).map(|i| (i % 251) as u8));
        data
    }
    fn v64(z: &[u8]) -> Vec<u8> {
        z.chunks(2).flat_map(|p| [p[1], p[0]]).collect()
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("n64");
        fs::create_dir_all(&root).unwrap();
        let z = z64();
        fs::write(root.join("Game.z64"), &z).unwrap();
        fs::write(root.join("Game (swapped).v64"), v64(&z)).unwrap();
        fs::write(root.join("Other.z64"), [&z[..4], &[9u8; 4096]].concat()).unwrap();
        let journal = temp.path().join("journal");
        (temp, root, journal)
    }

    fn scan_n64(root: &Path) -> N64EquivalentScanReport {
        match scan_in(
            vec![root.to_path_buf()],
            EquivalentKind::N64,
            &AtomicBool::new(false),
        )
        .unwrap()
        {
            EquivalentScan::N64(report) => report,
            EquivalentScan::Optical(_) => unreachable!(),
        }
    }

    #[test]
    fn n64_variants_group_and_view_keeps_one_and_quarantines_one() {
        let (_t, root, _j) = fixture();
        let report = scan_n64(&root);
        assert_eq!(report.groups.len(), 1);
        let view = n64_view(&report.groups[0]);
        assert_eq!(view.keep.len(), 1);
        assert_eq!(view.quarantine.len(), 1);
        assert!(view.saves_bytes > 0);
        assert!(
            view.detail
                .iter()
                .any(|l| l.contains("Matching canonical content"))
        );
    }

    #[test]
    fn discs_that_took_no_part_are_sorted_into_plain_groups_and_all_listed() {
        let disc = |name: String, kind, why: &str| OpticalExcludedCandidate {
            path: PathBuf::from("/games").join(name),
            reason: "developer wording".into(),
            kind,
            plain_reason: why.into(),
        };
        let mut discs: Vec<_> = (0..150)
            .map(|n| {
                disc(
                    format!("Disc {n:03}.chd"),
                    OpticalExclusionKind::NotSupportedForComparison,
                    "An older form of CHD.",
                )
            })
            .collect();
        discs.push(disc(
            "Download.chd".into(),
            OpticalExclusionKind::NotAChdFile,
            "The file does not begin like a CHD.",
        ));
        let ctx = egui::Context::default();
        let mut time = 0.0;
        // What is on the page, and where, after `events`.
        let mut page = |events: Vec<egui::Event>| {
            fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
                match shape {
                    egui::Shape::Text(t) => out.push((t.galley.text().into(), t.pos)),
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                    _ => {}
                }
            }
            let mut events = Some(events);
            let mut seen = Vec::new();
            for _ in 0..20 {
                time += 0.1;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 500.0),
                    )),
                    time: Some(time),
                    events: events.take().unwrap_or_default(),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| discs_left_out(ui, &discs));
                });
                seen.clear();
                for shape in &output.shapes {
                    collect(&shape.shape, &mut seen);
                }
            }
            seen
        };
        let at = |seen: &[(String, egui::Pos2)], text: &str| {
            let found = seen.iter().find(|(one, _)| one == text);
            found
                .unwrap_or_else(|| panic!("{text} is not in {seen:?}"))
                .1
                + egui::vec2(4.0, 4.0)
        };
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };
        let closed = page(Vec::new());
        assert!(!closed.iter().any(|(t, _)| t.contains("Could not be read")));
        assert!(!closed.iter().any(|(t, _)| t == "Download.chd"));
        let chd = at(&closed, "Not a CHD file (1)");
        let open = page(click(chd));
        at(&open, "Download.chd");
        at(&open, "The file does not begin like a CHD.");
        page(click(chd));
        let long = at(&closed, "Not supported for comparison yet (150)");
        let open = page(click(long));
        assert!(
            open.iter()
                .any(|(t, _)| t.starts_with("Nothing is wrong with these discs."))
        );
        let first = at(&open, "Disc 000.chd");
        // Scrolled to the end, the last of them is there.
        let mut end = Vec::new();
        for _ in 0..40 {
            end = page(vec![
                egui::Event::PointerMoved(first),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -400.0),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                },
            ]);
        }
        at(&end, "Disc 149.chd");
        assert!(!end.iter().any(|(t, _)| t.contains("developer")));
    }

    #[test]
    fn apply_quarantines_then_history_rollback_restores() {
        let (_t, root, journal) = fixture();
        let report = scan_n64(&root);
        let group = EquivalentGroup::N64(Box::new(report.groups[0].clone()));
        let before = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .count() as u64;
        let record = apply_in(vec![root.clone()], journal.clone(), &group).unwrap();
        let moved = report.groups[0].quarantine_candidates[0].clone();
        assert!(!moved.exists());
        assert!(report.groups[0].preferred.exists());
        assert!(root.join(".emuwiz-quarantine").exists());
        // The existing History/Undo path (rollback_quarantine_transaction) restores it.
        let mut tx = record.transaction;
        archivefs_core::repair::rollback_quarantine_transaction(
            &mut tx,
            &journal,
            &AtomicBool::new(false),
            &record.trusted_root,
        )
        .unwrap();
        assert!(moved.exists());
        // The core apply creates (and does not journal) its quarantine folder, so an
        // empty one can remain after undo; every game file is back.
        let games = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .count();
        assert_eq!(games as u64, before);
    }

    #[test]
    fn changed_file_after_scan_moves_nothing() {
        let (_t, root, journal) = fixture();
        let report = scan_n64(&root);
        let group = EquivalentGroup::N64(Box::new(report.groups[0].clone()));
        fs::write(
            &report.groups[0].quarantine_candidates[0],
            b"changed since the scan",
        )
        .unwrap();
        assert!(apply_in(vec![root.clone()], journal, &group).is_err());
        assert!(report.groups[0].quarantine_candidates[0].exists());
        assert!(!root.join(".emuwiz-quarantine").join("x").exists());
    }

    #[test]
    fn no_source_folders_is_an_explained_refusal() {
        let error = scan_in(vec![], EquivalentKind::Optical, &AtomicBool::new(false)).unwrap_err();
        assert!(error.contains("No game folders"));
    }

    #[test]
    fn quarantined_files_are_not_rescanned() {
        let (_t, root, journal) = fixture();
        let report = scan_n64(&root);
        let group = EquivalentGroup::N64(Box::new(report.groups[0].clone()));
        apply_in(vec![root.clone()], journal, &group).unwrap();
        assert!(scan_n64(&root).groups.is_empty());
    }

    #[test]
    fn byte_sizes_read_plainly() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(5 * 1024 * 1024), "5.0 MB");
    }

    // ---- synthetic optical fixtures (no real media) ------------------------
    const RAW: usize = 2352;

    fn raw_sector(value: u8) -> Vec<u8> {
        let mut bytes = vec![0u8; RAW];
        bytes[..12].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0]);
        bytes[15] = 1;
        bytes[16..16 + 2048].fill(value);
        bytes
    }

    /// Minimal MODE1_RAW CHD, same layout the core optical tests build.
    fn chd_for(sectors: &[Vec<u8>]) -> Vec<u8> {
        let unit = RAW as u32;
        let hunk = unit * sectors.len() as u32;
        let payload = format!(
            "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:{} PREGAP:0 PGTYPE:NONE PGSUB:NONE POSTGAP:0",
            sectors.len()
        );
        let meta_offset = 124u64;
        let map_offset = meta_offset + 16 + payload.len() as u64;
        let data_offset = (map_offset + 4).div_ceil(hunk as u64) * hunk as u64;
        let mut chd = vec![0u8; data_offset as usize];
        chd[..8].copy_from_slice(b"MComprHD");
        chd[8..12].copy_from_slice(&124u32.to_be_bytes());
        chd[12..16].copy_from_slice(&5u32.to_be_bytes());
        chd[32..40].copy_from_slice(&(hunk as u64).to_be_bytes());
        chd[40..48].copy_from_slice(&map_offset.to_be_bytes());
        chd[48..56].copy_from_slice(&meta_offset.to_be_bytes());
        chd[56..60].copy_from_slice(&hunk.to_be_bytes());
        chd[60..64].copy_from_slice(&unit.to_be_bytes());
        let p = meta_offset as usize;
        chd[p..p + 4].copy_from_slice(b"CHT2");
        chd[p + 5..p + 8].copy_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
        chd[p + 16..p + 16 + payload.len()].copy_from_slice(payload.as_bytes());
        chd[map_offset as usize..map_offset as usize + 4]
            .copy_from_slice(&(data_offset / hunk as u64).to_be_bytes()[4..]);
        for raw in sectors {
            chd.extend_from_slice(raw);
        }
        chd
    }

    fn write_disc(root: &Path, title: &str, bin_value: u8, chd_value: u8) {
        fs::write(root.join(format!("{title}.bin")), [bin_value; 2048 * 2]).unwrap();
        fs::write(
            root.join(format!("{title}.cue")),
            format!("FILE \"{title}.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n"),
        )
        .unwrap();
        fs::write(
            root.join(format!("{title}.chd")),
            chd_for(&[raw_sector(chd_value), raw_sector(chd_value)]),
        )
        .unwrap();
    }

    fn scan_optical(root: &Path) -> OpticalEquivalentScanReport {
        match scan_in(
            vec![root.to_path_buf()],
            EquivalentKind::Optical,
            &AtomicBool::new(false),
        )
        .unwrap()
        {
            EquivalentScan::Optical(report) => report,
            EquivalentScan::N64(_) => unreachable!(),
        }
    }

    #[test]
    fn matching_cue_bin_and_chd_apply_and_restore_while_a_mismatch_gets_no_group() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("psx");
        fs::create_dir_all(&root).unwrap();
        write_disc(&root, "Synthetic Match", 0x11, 0x11);
        write_disc(&root, "Synthetic Control", 0x22, 0x33); // different content
        let report = scan_optical(&root);
        assert_eq!(report.groups.len(), 1, "only the matching pair is a group");
        let group = &report.groups[0];
        let view = optical_view(group);
        assert_eq!(view.title, "Synthetic Match");
        assert_eq!(
            view.quarantine,
            ["Synthetic Match.cue", "Synthetic Match.bin"]
        );
        assert!(view.keep[0].starts_with("Synthetic Match.chd"));
        assert!(
            view.detail
                .iter()
                .any(|l| l.contains("CUE/BIN set: 2 file(s)"))
        );
        let journal = temp.path().join("journal");
        let reviewed = EquivalentGroup::Optical(Box::new(group.clone()));
        // The page itself moves no disc yet.
        assert_eq!(apply(&reviewed).unwrap_err(), DISC_MOVES_NOT_YET);
        let record = apply_in(vec![root.clone()], journal.clone(), &reviewed).unwrap();
        // CUE+BIN of the match moved together; keeper and the control untouched.
        for gone in ["Synthetic Match.cue", "Synthetic Match.bin"] {
            assert!(!root.join(gone).exists(), "{gone} should be quarantined");
        }
        for kept in [
            "Synthetic Match.chd",
            "Synthetic Control.cue",
            "Synthetic Control.bin",
            "Synthetic Control.chd",
        ] {
            assert!(root.join(kept).exists(), "{kept} must stay");
        }
        let mut tx = record.transaction;
        archivefs_core::repair::rollback_quarantine_transaction(
            &mut tx,
            &journal,
            &AtomicBool::new(false),
            &record.trusted_root,
        )
        .unwrap();
        for back in ["Synthetic Match.cue", "Synthetic Match.bin"] {
            assert!(root.join(back).exists());
        }
        assert_eq!(
            fs::read(root.join("Synthetic Match.bin")).unwrap(),
            [0x11u8; 4096]
        );
    }

    #[test]
    fn two_chds_of_one_disc_recommend_neither_and_either_can_stay() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cdtv");
        for folder in ["a", "b"] {
            fs::create_dir_all(root.join(folder)).unwrap();
            let disc = chd_for(&[raw_sector(0x11), raw_sector(0x11)]);
            fs::write(root.join(folder).join("Disc.chd"), disc).unwrap();
        }
        let report = scan_optical(&root);
        assert_eq!(report.groups.len(), 1);
        let first = optical_view(&report.groups[0]);
        let other = optical_view(&report.groups[0].keeping_the_other_chd().unwrap());
        for view in [&first, &other] {
            assert!(view.either);
            let words = format!("{view:?}");
            assert!(!words.contains("recommended") && !words.contains("CUE/BIN"));
        }
        assert_eq!(first.keep, other.quarantine);
        assert_eq!(first.quarantine, other.keep);
        assert_ne!(first.keep, first.quarantine, "the folders tell them apart");
    }

    #[test]
    fn stale_optical_group_moves_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("psx");
        fs::create_dir_all(&root).unwrap();
        write_disc(&root, "Synthetic Match", 0x11, 0x11);
        let report = scan_optical(&root);
        let group = EquivalentGroup::Optical(Box::new(report.groups[0].clone()));
        fs::write(root.join("Synthetic Match.bin"), [0x99u8; 4096]).unwrap();
        assert!(apply_in(vec![root.clone()], temp.path().join("j"), &group).is_err());
        assert!(root.join("Synthetic Match.cue").exists());
        assert!(root.join("Synthetic Match.chd").exists());
    }
}

#[cfg(test)]
mod organisation_usability {
    use super::*;

    fn texts(shape: &egui::Shape, output: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                output.push_str(text.galley.text());
                output.push('\n');
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    texts(shape, output);
                }
            }
            _ => {}
        }
    }
    fn render_group(view: &GroupView, selected: bool) -> (String, Option<GroupAction>) {
        let ctx = egui::Context::default();
        let mut action = None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 600.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.push_id(
                        (
                            "equivalent-group",
                            EquivalentKind::N64 as u8,
                            &view.identity,
                        ),
                        |ui| {
                            action = show_group(ui, view, selected);
                        },
                    );
                });
            },
        );
        let mut text = String::new();
        for shape in output.shapes {
            texts(&shape.shape, &mut text);
        }
        (text, action)
    }
    fn view() -> GroupView {
        GroupView {
            title: "Game".into(),
            identity: "canonical-fingerprint".into(),
            preference_reason: "Existing review prefers the verified z64 representation.",
            keep: vec!["Game.z64".into()],
            quarantine: vec!["Game.v64".into()],
            saves_bytes: 1234,
            detail: vec!["fingerprint evidence".into()],
            either: false,
            likely: false,
        }
    }

    #[test]
    fn preferred_copy_and_existing_reason_visible_before_preview() {
        let (text, action) = render_group(&view(), false);
        assert!(text.contains("Preferred copy: Game.z64"));
        assert!(text.contains("prefers the verified z64"));
        assert!(text.contains("Other copies: Game.v64"));
        assert!(text.contains("Preview"));
        assert!(!text.contains("Move 1 file(s) to quarantine"));
        assert!(action.is_none());
    }
    /// Until the disc comparison is reviewed: shown, and nothing to press.
    #[test]
    fn a_disc_that_is_likely_the_same_offers_no_move() {
        let mut disc = view();
        disc.likely = true;
        disc.keep = vec!["Disc.chd (recommended)".into()];
        disc.quarantine = vec!["Disc.cue".into(), "Disc.bin".into()];
        for selected in [false, true] {
            let (text, action) = render_group(&disc, selected);
            assert!(action.is_none());
            for said in [
                "Likely the same disc.",
                "Disc.chd",
                "Disc.cue",
                "are not always compared",
                DISC_MOVES_NOT_YET,
            ] {
                assert!(text.contains(said), "{said} is not in {text}");
            }
            for never in ["Preview", "recommended", "Preferred", "Move ", "Verified"] {
                assert!(!text.contains(never), "{never} is in {text}");
            }
        }
    }
    #[test]
    fn quarantine_bytes_are_not_claimed_as_freed_disk_space() {
        let (text, _) = render_group(&view(), true);
        assert!(text.contains("disk space is not freed"));
        assert!(!text.contains("Frees about"));
        assert!(!text.contains("could be freed"));
    }
    #[test]
    fn painting_review_never_requests_a_destructive_action() {
        for selected in [false, true] {
            let (_, action) = render_group(&view(), selected);
            assert!(action.is_none());
        }
    }
    #[test]
    fn repeated_labels_use_content_identity_independent_of_position() {
        let view = view();
        let id = egui::Id::new((
            "equivalent-group",
            EquivalentKind::N64 as u8,
            &view.identity,
        ));
        let mut renamed = view;
        renamed.title = "Other display label".into();
        assert_eq!(
            id,
            egui::Id::new((
                "equivalent-group",
                EquivalentKind::N64 as u8,
                &renamed.identity
            ))
        );
        renamed.identity = "different-content".into();
        assert_ne!(
            id,
            egui::Id::new((
                "equivalent-group",
                EquivalentKind::N64 as u8,
                &renamed.identity
            ))
        );
    }
}
