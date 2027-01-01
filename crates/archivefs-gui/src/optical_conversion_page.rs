//! Focused UI for verified single-track CUE/BIN to CHD conversion.
//!
//! This is deliberately separate from equivalent-content review: conversion
//! creates a new representation, whereas duplicate review quarantines one.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

// The page adapter moved here from `main.rs` still spells this page's own
// items by module name; keeping that name in scope leaves the moved body
// byte-for-byte identical to what `main.rs` ran.
use crate::ArchiveFsApp;
use crate::optical_conversion_page;
use crate::selected_evidence_page;
use crate::ui::{components as widgets, theme};
use crate::zip_converter_page::ZipConverterPageState;
use archivefs_core::conversion_queue::{ConversionPlanningInput, ConversionQueue, SpaceEstimate};
use archivefs_core::dat::rename_apply::{
    RenameTransaction, RollbackOutcome, RollbackResult, rollback_transaction,
};
use archivefs_core::psp_reversible_shrink::{
    DiagnosticsPlacement, EmulatorCompatibility, IndependentCsoValidator, PspShrinkError,
    PspShrinkInspection, PspShrinkResult, convert_psp_iso_to_cso, inspect_psp_iso,
};
use archivefs_core::repair::{
    ChdConversionError, ChdConversionPlan, ChdConversionResult, ChdConversionSourceMode,
    ChdConversionTransaction, ChdSourceCleanup, build_chd_conversion_plan, execute_chd_conversion,
    rollback_chd_conversion,
};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui;

/// Both journal-based GUI Undo routes must preserve conversion ordering after
/// restart. Ordinary rename journals still use their existing executor.
pub(crate) fn rollback_journal_transaction(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<RollbackOutcome, String> {
    use archivefs_core::repair::optical_conversion::{
        is_chd_conversion_output, load_chd_conversion_transaction,
    };
    if archivefs_core::lossless_recompress::is_lossless_recompress_output(transaction) {
        // The original is restored and proven before the compressed copy is
        // withdrawn; a plain journal rollback could leave neither in place.
        let outcome = archivefs_core::lossless_recompress::rollback_output_journal(
            journal_dir,
            &transaction.transaction_id,
            cancel,
        )?;
        *transaction = outcome.transaction.clone();
        return Ok(outcome);
    }
    if let Some(outcome) = crate::gui_v2::undo_quarantine_journal(transaction, journal_dir, cancel)
    {
        return outcome;
    }
    if !is_chd_conversion_output(transaction) {
        return rollback_transaction(transaction, journal_dir, cancel);
    }
    let mut conversion = load_chd_conversion_transaction(journal_dir, &transaction.transaction_id)?;
    let result = rollback_chd_conversion(&mut conversion, journal_dir, cancel);
    *transaction = conversion.output.transaction;
    result.map(|result| RollbackOutcome {
        result,
        transaction: transaction.clone(),
    })
}

struct Candidate {
    path: PathBuf,
    plan: Option<ChdConversionPlan>,
    /// Kept typed, not just the error's `Display` string, so the render
    /// layer can show a short beginner category (see
    /// [`conversion_blocker_label`]) while the exact core-authored message
    /// still reaches Technical details unchanged.
    error: Option<ChdConversionError>,
}

/// Which of the beginner-facing detection buckets (Section 4 of the CC GUI
/// PASS: DISC CONVERSION FRONT-LINE PRESENTATION task) a candidate falls
/// into. Purely a projection of the exact [`ChdConversionError`] core's own
/// plan builder already returned - never a new eligibility judgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateBucket {
    ReadyToConvert,
    NeedsReview,
    Unsupported,
    Blocked,
}

fn candidate_bucket(candidate: &Candidate) -> CandidateBucket {
    let Some(error) = &candidate.error else {
        return CandidateBucket::ReadyToConvert;
    };
    match error {
        // A real conflict at a specific destination path - something in
        // the way, not a property of the source itself.
        ChdConversionError::InvalidTarget(_) => CandidateBucket::Blocked,
        // The conversion/verification tool itself is not available - worth
        // reviewing, not a statement about this particular disc set.
        ChdConversionError::ChdmanUnavailable(_) => CandidateBucket::NeedsReview,
        ChdConversionError::InvalidSource(reason)
            if reason.contains("multiple data tracks")
                || reason.contains("data file is missing")
                || reason.contains("BIN: ") =>
        {
            CandidateBucket::Blocked
        }
        // Unsupported layouts are understood as inputs but this build has no
        // valid target workflow for them.
        ChdConversionError::InvalidSource(_) => CandidateBucket::Unsupported,
        // These variants are only ever produced by `convert()` itself
        // (post-plan, mid-transaction), never by the plan builder `scan`/
        // `preview_selected` call - listed for exhaustiveness, not because
        // a candidate row can carry them.
        ChdConversionError::ProcessFailed(_)
        | ChdConversionError::VerificationFailed(_)
        | ChdConversionError::StaleSource(_)
        | ChdConversionError::StaleOutput(_)
        | ChdConversionError::Transaction(_) => CandidateBucket::NeedsReview,
    }
}

/// A short, beginner-facing category for a [`ChdConversionError`] - see
/// Section 8 of the task. Derived only from the exact, already-reviewed
/// `Display` wording core produces (`ChdConversionError`/`CueError`'s own
/// `impl Display`, both in `archivefs-core`) - never a re-implementation of
/// core's own classification, and never a guess at a message this build
/// does not recognise (falls back to "Unsupported format", the safest
/// generic reading of "the plan builder refused this source").
fn conversion_blocker_label(error: &ChdConversionError) -> &'static str {
    let message = error.to_string();
    match error {
        ChdConversionError::InvalidTarget(reason) if reason.contains("already exists") => {
            "Destination exists"
        }
        ChdConversionError::InvalidTarget(_) => "Destination blocked",
        ChdConversionError::ChdmanUnavailable(_) => "Conversion tool unavailable",
        ChdConversionError::InvalidSource(_) => {
            if message.contains("multiple data tracks") {
                "Unsupported multi-track layout"
            } else if message.contains("data file is missing") || message.contains("BIN: ") {
                "Missing CUE partner"
            } else {
                "Unsupported format"
            }
        }
        ChdConversionError::ProcessFailed(_) => "Conversion failed",
        ChdConversionError::VerificationFailed(_) => "Verification failed",
        ChdConversionError::StaleSource(_) => "Source changed during conversion",
        ChdConversionError::StaleOutput(_) => "Staged output changed",
        ChdConversionError::Transaction(_) => "Conversion transaction failed",
    }
}

fn conversion_blocker_reason(error: &ChdConversionError) -> &'static str {
    match error {
        ChdConversionError::InvalidTarget(reason) if reason.contains("already exists") => {
            "A file already exists at the planned output destination. EmuWiz will not replace it; move that file or rename the source before trying again."
        }
        ChdConversionError::InvalidTarget(_) => {
            "The output destination is not safe or available. The source will not be changed."
        }
        ChdConversionError::ChdmanUnavailable(_) => {
            "The required CHD conversion tool is unavailable, so EmuWiz cannot apply this conversion."
        }
        ChdConversionError::InvalidSource(reason) if reason.contains("multiple data tracks") => {
            "This disc has a multi-track or unsupported track layout. The current verifier cannot establish a safe conversion, so conversion is blocked."
        }
        ChdConversionError::InvalidSource(reason)
            if reason.contains("data file is missing") || reason.contains("BIN: ") =>
        {
            "The CUE sheet references a missing track file. Restore that file before preview; no output will be created."
        }
        ChdConversionError::InvalidSource(reason) if reason.contains("audio") => {
            "This disc includes audio-track evidence the current workflow cannot verify. It will not be flattened to a single ISO."
        }
        ChdConversionError::InvalidSource(_) => {
            "This source does not match the CUE/BIN layout that the current verifier supports. No conversion is available for it."
        }
        ChdConversionError::ProcessFailed(_) => {
            "The conversion process failed. Review the technical reason below; the staged output was not accepted."
        }
        ChdConversionError::VerificationFailed(_) => {
            "The output did not pass verification and was not accepted."
        }
        ChdConversionError::StaleSource(_) => {
            "The source changed after preview. Review it again before converting."
        }
        ChdConversionError::StaleOutput(_) => {
            "The staged output changed before publication and was refused."
        }
        ChdConversionError::Transaction(_) => {
            "The conversion transaction could not be completed safely. Review the technical reason below."
        }
    }
}

/// Purely a projection over the existing `candidates`/plan-builder results
/// already held in memory - never a second filesystem scan (Section 4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DetectionCounts {
    pub(crate) files_scanned: usize,
    pub(crate) supported_disc_sets: usize,
    pub(crate) ready_to_convert: usize,
    pub(crate) needs_review: usize,
    pub(crate) unsupported: usize,
    pub(crate) blocked: usize,
}

fn detection_counts(candidates: &[Candidate]) -> DetectionCounts {
    let mut counts = DetectionCounts {
        files_scanned: candidates.len(),
        ..Default::default()
    };
    for candidate in candidates {
        match candidate_bucket(candidate) {
            CandidateBucket::ReadyToConvert => counts.ready_to_convert += 1,
            CandidateBucket::NeedsReview => counts.needs_review += 1,
            CandidateBucket::Unsupported => counts.unsupported += 1,
            CandidateBucket::Blocked => counts.blocked += 1,
        }
    }
    counts.supported_disc_sets = counts.files_scanned - counts.unsupported;
    counts
}

/// Read-only GUI projection of the conversion authority.  This contains no
/// conversion logic: eligibility still comes from the core plan builder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConversionCapabilityView {
    pub(crate) source_format: &'static str,
    pub(crate) target_format: &'static str,
    pub(crate) preview: bool,
    pub(crate) apply: bool,
    pub(crate) verify: bool,
}

pub(crate) fn supported_capability_for_extension(
    extension: Option<&str>,
) -> Option<ConversionCapabilityView> {
    if let Some(extension) = extension
        && extension.eq_ignore_ascii_case("cue")
    {
        return Some(ConversionCapabilityView {
            source_format: "CUE/BIN",
            target_format: "CHD",
            preview: true,
            apply: true,
            verify: true,
        });
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedConversionContext {
    pub(crate) path: PathBuf,
    pub(crate) platform: Option<String>,
}

pub(crate) struct OpticalConversionPageState {
    pub(crate) source_root_draft: String,
    candidates: Vec<Candidate>,
    selected: Option<usize>,
    source_mode: ChdConversionSourceMode,
    confirm: bool,
    previewed: bool,
    /// Whether a scan (or a selected-game preview) has ever run - drives
    /// the empty-state intro card (Section 2): a folder with genuinely no
    /// supported files still gets the plain "0 files scanned" detection
    /// summary, not the first-run intro card again.
    scanned: bool,
    selected_context: Option<SelectedConversionContext>,
    result: Option<ChdConversionResult>,
    transaction: Option<ChdConversionTransaction>,
    error: Option<String>,
    /// The exact typed failure from the most recent `convert()` attempt, if
    /// it failed - kept alongside `error`'s string so the Result section
    /// can show a short beginner category (Section 11) with the untouched
    /// message still available under Technical details.
    conversion_failure: Option<ChdConversionError>,
    /// An incomplete Undo keeps its result, transaction and recovery controls.
    /// Forward success wording is no longer evidence of the current state.
    undo_incomplete: Option<String>,
    hero_texture: Option<egui::TextureHandle>,
    hero_load_attempted: bool,
    hero_preview_scroll: bool,
    /// One-line outcome of the last hero action, shown directly under the hero
    /// so a click always has a visible result.
    hero_hint: Option<String>,
    psp_shrink: PspShrinkPageState,
    zip_converter: ZipConverterPageState,
    conversion_queue: ConversionQueue,
}

#[derive(Default)]
struct PspShrinkPageState {
    source_draft: String,
    output_draft: String,
    inspection: Option<PspShrinkInspection>,
    result: Option<PspShrinkResult>,
    error: Option<String>,
}

impl PspShrinkPageState {
    fn choose_source(&mut self, context: &egui::Context, clicked: bool) {
        if let Some(path) = crate::ui::picker::Dialog::new()
            .add_filter("PSP ISO", &["iso"])
            .pick_file_if(context, clicked)
        {
            self.source_draft = path.display().to_string();
            self.output_draft = path.with_extension("cso").display().to_string();
            self.inspection = None;
            self.result = None;
            self.error = None;
        }
    }

    fn inspect(&mut self) {
        self.result = None;
        self.error = None;
        let source = PathBuf::from(self.source_draft.trim());
        if self.source_draft.trim().is_empty() {
            self.error = Some("Choose a PSP ISO first.".into());
            return;
        }
        match inspect_psp_iso(&source) {
            Ok(inspection) => {
                if self.output_draft.trim().is_empty() {
                    self.output_draft = source.with_extension("cso").display().to_string();
                }
                self.inspection = Some(inspection);
            }
            Err(error) => {
                self.inspection = None;
                self.error = Some(format!(
                    "The selected file could not be verified as a usable PSP ISO. {error}"
                ));
            }
        }
    }

    fn choose_output(&mut self, context: &egui::Context, clicked: bool) {
        // For this source only: another one chosen meanwhile gets its own.
        if let Some(path) = crate::ui::picker::Dialog::new()
            .of(&self.source_draft)
            .add_filter("Compressed ISO", &["cso"])
            .save_file_if(context, clicked)
        {
            self.output_draft = path.display().to_string();
            self.result = None;
            self.error = None;
        }
    }

    fn convert(&mut self) {
        self.convert_with(IndependentCsoValidator::locate(), diagnostics_placement());
    }

    /// The conversion with its two environment inputs resolved by the
    /// caller, so tests never read the real configuration or tool paths.
    fn convert_with(
        &mut self,
        validator: Result<IndependentCsoValidator, PspShrinkError>,
        placement: Result<DiagnosticsPlacement, String>,
    ) {
        self.error = None;
        self.result = None;
        let source = PathBuf::from(self.source_draft.trim());
        let output = PathBuf::from(self.output_draft.trim());
        if self.inspection.is_none() {
            self.error = Some("Inspect the PSP ISO before converting it.".into());
            return;
        }
        if self.output_draft.trim().is_empty() {
            self.error = Some("Choose an output destination first.".into());
            return;
        }
        if std::fs::symlink_metadata(&output).is_ok() {
            self.error = Some(overwrite_refusal(&output));
            return;
        }
        // The configuration is checked before the validator so each refusal
        // has its own reachable branch (both refuse before anything is written).
        let placement = match placement {
            Ok(placement) => placement,
            Err(error) => {
                self.error = Some(format!(
                    "EmuWiz could not read the configured game folders, so it cannot choose a safe place for conversion evidence. Nothing was written. {error}"
                ));
                return;
            }
        };
        let validator = match validator {
            Ok(validator) => validator,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        match convert_psp_iso_to_cso(&source, &output, &validator, &placement) {
            Ok(result) => self.result = Some(result),
            Err(PspShrinkError::OutputExists(path)) => self.error = Some(overwrite_refusal(&path)),
            Err(other) => self.error = Some(other.to_string()),
        }
    }
}

fn overwrite_refusal(path: &Path) -> String {
    format!(
        "EmuWiz will not overwrite the existing file: {}. Choose another destination or remove it yourself.",
        path.display()
    )
}

/// One absolute path per line (blank lines and `#` comments ignored) in the
/// EmuWiz configuration folder: the user's own diagnostics folders, tried
/// first. A scratch profile's configuration folder holds its own copy.
pub(crate) const CSO_DIAGNOSTICS_DIRS_FILE: &str = "cso-diagnostics-dirs.txt";

/// The diagnostics preferences in the owner-approved order: configured
/// folders, then the EmuWiz data folder, then the disk's top folder where
/// that is already safely writable. Fails closed when the full list of game
/// source folders (enabled and disabled) is not known.
fn diagnostics_placement() -> Result<DiagnosticsPlacement, String> {
    let config = crate::Config::load_default().map_err(|error| error.to_string())?;
    let source_folders = config
        .configured_source_roots
        .clone()
        .ok_or("the complete list of game folders is not known")?;
    let config_dir = archivefs_core::app_dirs::config_dir().map_err(|error| error.to_string())?;
    let configured_dirs = match std::fs::read_to_string(config_dir.join(CSO_DIAGNOSTICS_DIRS_FILE))
    {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(PathBuf::from)
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("{CSO_DIAGNOSTICS_DIRS_FILE}: {error}")),
    };
    Ok(DiagnosticsPlacement {
        source_folders,
        configured_dirs,
        data_dir: archivefs_core::app_dirs::data_dir().ok(),
        allow_mount_root: true,
    })
}

impl Default for OpticalConversionPageState {
    fn default() -> Self {
        Self {
            source_root_draft: String::new(),
            candidates: Vec::new(),
            selected: None,
            source_mode: ChdConversionSourceMode::KeepSource,
            confirm: false,
            previewed: false,
            scanned: false,
            selected_context: None,
            result: None,
            transaction: None,
            error: None,
            conversion_failure: None,
            undo_incomplete: None,
            hero_texture: None,
            hero_load_attempted: false,
            hero_preview_scroll: false,
            hero_hint: None,
            psp_shrink: PspShrinkPageState::default(),
            zip_converter: ZipConverterPageState::default(),
            conversion_queue: ConversionQueue::default(),
        }
    }
}

fn collect_cues(root: &Path, output: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_cues(&path, output);
        } else if metadata.is_file()
            && path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("cue"))
        {
            output.push(path);
        }
    }
}

impl OpticalConversionPageState {
    fn recovery_pending(&self) -> bool {
        self.undo_incomplete.is_some()
            || self.result.as_ref().is_some_and(|result| {
                matches!(
                    result.source_cleanup,
                    ChdSourceCleanup::QuarantineFailed {
                        sources_restored: false,
                        ..
                    }
                )
            })
    }

    fn preserve_pending_recovery(&mut self) -> bool {
        if !self.recovery_pending() {
            return false;
        }
        self.error = Some("This conversion still needs recovery. Use Undo conversion or Repair History before starting another conversion.".into());
        true
    }

    pub(crate) fn set_selected_context(&mut self, context: Option<SelectedConversionContext>) {
        if self.selected_context == context || self.preserve_pending_recovery() {
            return;
        }
        self.selected_context = context;
        self.candidates.clear();
        self.selected = None;
        self.confirm = false;
        self.previewed = false;
        self.result = None;
        self.transaction = None;
        self.error = None;
        self.conversion_failure = None;
        if let Some(context) = &self.selected_context
            && let Some(parent) = context.path.parent()
        {
            self.source_root_draft = parent.display().to_string();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_scanned(&self) -> bool {
        self.scanned
    }

    #[cfg(test)]
    pub(crate) fn has_candidates_or_result(&self) -> bool {
        !self.candidates.is_empty() || self.result.is_some() || self.transaction.is_some()
    }

    fn scan(&mut self) {
        if self.preserve_pending_recovery() {
            return;
        }
        self.candidates.clear();
        self.selected = None;
        self.confirm = false;
        self.previewed = false;
        self.result = None;
        self.transaction = None;
        self.error = None;
        self.conversion_failure = None;
        self.scanned = true;
        let root = PathBuf::from(self.source_root_draft.trim());
        if !root.is_dir() {
            self.error = Some("choose an existing source folder first".into());
            return;
        }
        let mut cues = Vec::new();
        collect_cues(&root, &mut cues);
        cues.sort();
        for cue in cues {
            let target = cue.with_extension("chd");
            match build_chd_conversion_plan(&cue, &target, self.source_mode, None) {
                Ok(plan) => self.candidates.push(Candidate {
                    path: cue,
                    plan: Some(plan),
                    error: None,
                }),
                Err(error) => self.candidates.push(Candidate {
                    path: cue,
                    plan: None,
                    error: Some(error),
                }),
            }
        }
    }

    fn convert(&mut self) {
        if self.preserve_pending_recovery() {
            return;
        }
        let Some(index) = self.selected else { return };
        let Some(mut plan) = self
            .candidates
            .get(index)
            .and_then(|candidate| candidate.plan.clone())
        else {
            self.error = Some("the selected source is not eligible for conversion".into());
            return;
        };
        plan.source_mode = self.source_mode;
        let root = PathBuf::from(self.source_root_draft.trim());
        let journal =
            match archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir() {
                Ok(path) => path,
                Err(error) => {
                    self.error = Some(error.to_string());
                    return;
                }
            };
        let mut trusted_paths = vec![root.clone()];
        if let Some(parent) = plan.target_path.parent() {
            trusted_paths.push(parent.to_path_buf());
        }
        let trusted = TrustedRoots::from_paths(trusted_paths);
        match execute_chd_conversion(&plan, trusted, &journal, &root, &AtomicBool::new(false)) {
            Ok((result, transaction)) => {
                self.result = Some(result);
                self.transaction = Some(transaction);
                self.error = None;
                self.conversion_failure = None;
                self.undo_incomplete = None;
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.conversion_failure = Some(error);
            }
        }
    }

    fn preview_selected(&mut self) {
        if self.preserve_pending_recovery() {
            return;
        }
        self.scanned = true;
        let Some(context) = self.selected_context.clone() else {
            self.error = Some("select a supported game or disc image first".into());
            return;
        };
        let Some(extension) = context.path.extension().and_then(|value| value.to_str()) else {
            self.error = Some("no safe conversion is currently available for this format".into());
            return;
        };
        if supported_capability_for_extension(Some(extension)).is_none() {
            self.error = Some("no safe conversion is currently available for this format".into());
            return;
        }
        let target = context.path.with_extension("chd");
        match build_chd_conversion_plan(&context.path, &target, self.source_mode, None) {
            Ok(plan) => {
                self.candidates = vec![Candidate {
                    path: context.path,
                    plan: Some(plan),
                    error: None,
                }];
                self.selected = Some(0);
                self.previewed = true;
                self.confirm = false;
                self.error = None;
            }
            Err(error) => {
                self.candidates = vec![Candidate {
                    path: context.path,
                    plan: None,
                    error: Some(error),
                }];
                self.selected = None;
                self.previewed = false;
                self.error = None;
            }
        }
    }

    fn rollback(&mut self) {
        let Some(transaction) = self.transaction.as_mut() else {
            self.error = Some("nothing is available to undo".into());
            return;
        };
        let Ok(journal) =
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        else {
            self.error = Some("could not locate the repair journal".into());
            return;
        };
        let outcome = rollback_chd_conversion(transaction, &journal, &AtomicBool::new(false));
        self.record_undo_outcome(outcome);
    }

    fn record_undo_outcome(&mut self, outcome: Result<RollbackResult, String>) {
        match outcome {
            Ok(RollbackResult::FullyRolledBack) => {
                self.result = None;
                self.transaction = None;
                self.error = None;
                self.undo_incomplete = None;
            }
            Ok(other) => {
                let detail = format!("Undo is incomplete: {other:?}");
                self.error = Some(detail.clone());
                self.undo_incomplete = Some(detail);
            }
            Err(error) => {
                let detail = format!("Undo could not finish: {error}");
                self.error = Some(detail.clone());
                self.undo_incomplete = Some(detail);
            }
        }
    }
}

/// Disc/DSK Conversion's page-hero motif: a small floppy-disc silhouette
/// with a static transfer meter. A lightweight placeholder drawn directly
/// with the painter (fixed-size rects/lines, no heap allocation, no image
/// decode) - not real box/media artwork. The meter fill reflects the
/// already-computed `ready_fraction` (ready-to-convert candidates out of
/// files scanned) rather than animating, so this never needs its own
/// repaint request and costs nothing extra per frame.
fn draw_dsk_motif(ui: &mut egui::Ui, size: egui::Vec2, ready_fraction: f32) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    let body = rect.shrink(6.0);
    painter.rect_filled(body, 2.0, theme::deep_fill(ui));
    painter.rect_stroke(body, 2.0, theme::border(ui), egui::StrokeKind::Inside);
    // The disc's metal shutter, a classic 3.5" floppy silhouette cue.
    let shutter = egui::Rect::from_min_size(
        egui::pos2(body.left() + body.width() * 0.22, body.top()),
        egui::vec2(body.width() * 0.56, body.height() * 0.32),
    );
    painter.rect_filled(shutter, 1.0, theme::BORDER_FOCUS);
    // A small transfer meter beneath it: filled proportionally to how much
    // of the current scan is ready to convert.
    let meter = egui::Rect::from_min_size(
        egui::pos2(body.left() + 4.0, body.bottom() - body.height() * 0.22),
        egui::vec2(body.width() - 8.0, 6.0),
    );
    painter.rect_filled(meter, 2.0, theme::border_color(ui));
    let filled = meter.with_max_x(meter.left() + meter.width() * ready_fraction.clamp(0.0, 1.0));
    painter.rect_filled(filled, 2.0, theme::accent(ui));
}

/// The disc formats Disc Conversion can actually preview/convert/verify
/// today - the one real supported pair the plan builder recognises
/// ([`supported_capability_for_extension`]), presented as a compact chip
/// row for the source and target format. Deliberately not the mockup's
/// broader IMG/IMA/D64/HFE/A2R chip set: this build only supports CUE/BIN
/// as a source and CHD as a target, so only those two are shown.
const SUPPORTED_DISC_FORMAT_CHIPS: [(&str, egui::Color32); 2] = [
    ("CUE/BIN", egui::Color32::from_rgb(59, 130, 246)),
    ("CHD", theme::TEAL),
];

/// The Disc Conversion "signal panel" status lines (see
/// [`widgets::signal_panel`]) - derived only from the same page state
/// `show_optical_conversion_page` already holds, never a fabricated
/// reading. `ready_fraction` is the already-computed ready-to-convert share
/// of the current scan (see [`draw_dsk_motif`]'s own use of the same
/// value); it is only shown once a scan has actually produced candidates.
fn dsk_signal_lines(state: &OpticalConversionPageState, ready_fraction: f32) -> [String; 2] {
    let percent = (ready_fraction * 100.0).round() as i32;
    let status = if state.undo_incomplete.is_some() {
        "NEEDS RECOVERY".to_string()
    } else if state.result.is_some() {
        "CONVERTED".to_string()
    } else if state.conversion_failure.is_some() {
        "FAILED".to_string()
    } else if state.confirm {
        "READY TO CONVERT".to_string()
    } else if state.previewed {
        "PREVIEWING".to_string()
    } else if !state.candidates.is_empty() {
        format!("SCANNED {percent}%")
    } else {
        "IDLE".to_string()
    };
    ["FLOPPY POWER".to_string(), status]
}

/// The signal panel's readout for Disc Conversion: a horizontal meter filled
/// to the same real `ready_fraction` the hero motif already reflects (never
/// an animated/fabricated progress, since `convert()` itself runs to
/// completion synchronously - there is no observable partial-conversion
/// state to animate here).
fn draw_dsk_signal_reading(painter: &egui::Painter, rect: egui::Rect, ready_fraction: f32) {
    let bar_height = 6.0_f32.min(rect.height());
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - bar_height / 2.0),
        egui::vec2(rect.width(), bar_height),
    );
    painter.rect_filled(bar, 3.0, theme::BORDER_SUBTLE);
    let filled = bar.with_max_x(bar.left() + bar.width() * ready_fraction.clamp(0.0, 1.0));
    painter.rect_filled(filled, 3.0, theme::TEAL);
}

/// The beginner-facing "what is this / what will happen" card shown before
/// anything has ever been scanned (Sections 2-3 of the task). Disappears
/// permanently for this page-state's lifetime once a scan or a selected-
/// game preview has run at least once - including a scan that finds
/// nothing, which gets the plain "0 files scanned" detection summary
/// instead of this intro repeating.
fn show_intro_card(ui: &mut egui::Ui, state: &mut OpticalConversionPageState) {
    widgets::card(ui, |ui| {
        ui.label(
            egui::RichText::new(
                "Create a CHD copy of a supported disc image while keeping \
                 the original source untouched until you explicitly apply the plan.",
            )
            .size(15.0),
        );
        ui.add_space(theme::SPACE_SM);
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Supported today:").strong());
            widgets::status_badge(ui, "CUE/BIN -> CHD", widgets::StatusTone::Info);
        });
        ui.add_space(theme::SPACE_SM);
        ui.label(egui::RichText::new("Why convert to CHD?").strong());
        ui.label("• Store the supported disc data in one CHD file; actual size savings vary");
        ui.label("• One file instead of a CUE sheet plus its BIN track(s)");
        ui.label("• The original source stays exactly as it is until you confirm and apply");
        ui.label(
            "• The new CHD is fingerprint-verified against the source before it counts as done",
        );
        ui.label("This workflow accepts only layouts the current verifier supports. Multi-track or audio discs that do not fit that evidence are blocked; EmuWiz will not flatten them to a generic ISO.");
        ui.add(
            egui::Label::new(
                egui::RichText::new(
                    "Not every emulator or frontend reads CHD - check yours supports it before \
                     relying on the converted copy.",
                )
                .small()
                .color(theme::muted(ui)),
            )
            .wrap(),
        );
        ui.add_space(theme::SPACE_SM);
        ui.horizontal_wrapped(|ui| {
            for (index, step) in [
                "CUE + BIN",
                "Validate",
                "Convert to CHD",
                "Verify",
                "Keep original source",
            ]
            .into_iter()
            .enumerate()
            {
                if index > 0 {
                    ui.label(egui::RichText::new("›").color(theme::muted(ui)));
                }
                ui.label(egui::RichText::new(step).small());
            }
        });
        ui.add_space(theme::SPACE_SM);
        ui.horizontal_wrapped(|ui| {
            let clicked = widgets::action_button(
                ui,
                "Choose source folder",
                widgets::ActionStyle::Primary,
                true,
            )
            .clicked();
            choose_source_folder(state, ui.ctx(), clicked);
            if state.selected_context.is_some()
                && widgets::action_button(
                    ui,
                    "Use selected game",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
            {
                state.preview_selected();
            }
        });
    });
}

/// Outcome line for the scan-type hero actions, from state the scan already set.
fn hero_scan_hint(state: &OpticalConversionPageState, empty: &str) -> String {
    if state.source_root_draft.trim().is_empty() {
        return empty.into();
    }
    if state.error.is_some() {
        return "That folder could not be scanned. Choose an existing folder.".into();
    }
    let found = state.candidates.len();
    if found == 0 {
        "No CUE/BIN disc sets were found in that folder.".into()
    } else {
        format!("Found {found} CUE/BIN disc set(s). Pick one below to review it.")
    }
}

/// Whether a folder was chosen (on a later frame than the click).
#[track_caller]
fn choose_source_folder(
    state: &mut OpticalConversionPageState,
    context: &egui::Context,
    clicked: bool,
) -> bool {
    if let Some(path) = crate::ui::picker::Dialog::new().pick_folder_if(context, clicked) {
        state.source_root_draft = path.display().to_string();
        state.scan();
        return true;
    }
    false
}

/// Section 4: FILES SCANNED / SUPPORTED DISC SETS / READY TO CONVERT /
/// NEEDS REVIEW / UNSUPPORTED / BLOCKED, purely projected from the
/// `candidates` this page already holds - never a new filesystem scan.
fn show_detection_summary(ui: &mut egui::Ui, candidates: &[Candidate]) {
    let counts = detection_counts(candidates);
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("What EmuWiz found").strong());
        ui.horizontal_wrapped(|ui| {
            widgets::status_badge(
                ui,
                format!("{} files scanned", counts.files_scanned),
                widgets::StatusTone::Info,
            );
            widgets::status_badge(
                ui,
                format!("{} supported disc sets", counts.supported_disc_sets),
                widgets::StatusTone::Info,
            );
            widgets::status_badge(
                ui,
                format!("{} ready to preview", counts.ready_to_convert),
                widgets::StatusTone::Info,
            );
            if counts.needs_review > 0 {
                widgets::status_badge(
                    ui,
                    format!("{} need review", counts.needs_review),
                    widgets::StatusTone::Warning,
                );
            }
            if counts.unsupported > 0 {
                widgets::status_badge(
                    ui,
                    format!("{} unsupported", counts.unsupported),
                    widgets::StatusTone::Pending,
                );
            }
            if counts.blocked > 0 {
                widgets::status_badge(
                    ui,
                    format!("{} blocked", counts.blocked),
                    widgets::StatusTone::Blocked,
                );
            }
        });
    });
}

/// Section 9: the page's single obvious next action, derived from state -
/// never five equally-weighted buttons at once. Purely a label; the real
/// action button for the current step remains the one already rendered
/// beside each state (Source discovery's "Find supported files", a
/// candidate row's Preview/Confirm/Convert button, ...).
fn next_step_hint(state: &OpticalConversionPageState) -> &'static str {
    if state.undo_incomplete.is_some() {
        return "Undo needs recovery - see Result below.";
    }
    if state.result.is_some() {
        return "Verified result ready below.";
    }
    if state.conversion_failure.is_some() {
        return "Conversion did not complete - see Result below.";
    }
    if state.confirm {
        return "Next: press Convert to apply this plan.";
    }
    if state.previewed {
        return "Next: review the preview, then confirm and convert.";
    }
    if state.selected.is_some() {
        return "Next: press Preview conversion below.";
    }
    if !state.candidates.is_empty() {
        return "Next: select a disc set below to preview its conversion.";
    }
    if state.scanned {
        return "Next: choose a different source folder, or select a supported game.";
    }
    "Next: choose a source folder or a selected game to begin."
}

/// Disc/DSK Conversion's real, ordered workflow. Never fabricated: each
/// step corresponds to an actual state `show_optical_conversion_page`
/// already renders differently for.
const WORKFLOW_STEPS: [&str; 5] = ["Choose", "Review", "Preview", "Convert", "Verify"];

/// Which step of [`WORKFLOW_STEPS`] the page is currently on. `execute_chd_
/// conversion` verifies the staged output before it ever becomes a result
/// (there is no separate observable "verifying" state to point at), so a
/// completed `result` is presented as the final step - the earlier "Verify"
/// step reads as already complete (checkmarked), which is accurate: by the
/// time a result exists, verification has already happened.
fn workflow_step(state: &OpticalConversionPageState) -> usize {
    if state.result.is_some() {
        return 4;
    }
    if state.confirm || state.conversion_failure.is_some() {
        return 3;
    }
    if state.previewed {
        return 2;
    }
    if !state.candidates.is_empty() || state.selected_context.is_some() {
        return 1;
    }
    0
}

const DISC_CONVERSION_HERO_PNG: &[u8] = include_bytes!("../assets/emuwiz_hero_disc_conversion.png");

mod header;

fn show_disc_conversion_hero(ui: &mut egui::Ui, state: &mut OpticalConversionPageState) -> bool {
    if !state.hero_load_attempted {
        state.hero_load_attempted = true;
        if let Ok(decoded) = image::load_from_memory(DISC_CONVERSION_HERO_PNG) {
            let rgba = decoded.to_rgba8();
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize],
                rgba.as_raw(),
            );
            state.hero_texture = Some(ui.ctx().load_texture(
                "emuwiz-disc-conversion-hero",
                image,
                egui::TextureOptions::LINEAR,
            ));
        }
    }
    let Some(texture_id) = state.hero_texture.as_ref().map(|texture| texture.id()) else {
        return false;
    };
    header::show(ui, state, texture_id);
    true
}

pub(crate) fn show_optical_conversion_page(
    ui: &mut egui::Ui,
    state: &mut OpticalConversionPageState,
) {
    let counts = detection_counts(&state.candidates);
    let ready_fraction = if counts.files_scanned == 0 {
        0.0
    } else {
        counts.ready_to_convert as f32 / counts.files_scanned as f32
    };
    let signal_lines = dsk_signal_lines(state, ready_fraction);
    if !show_disc_conversion_hero(ui, state) {
        show_disc_conversion_native_hero(ui, ready_fraction, &signal_lines);
    }
    // Keep the route's text identity available to accessibility/search
    // output even when the approved hero asset supplies the visual title.
    if let Some(hint) = &state.hero_hint {
        widgets::card(ui, |ui| {
            ui.label(hint);
        });
    }
    ui.label(egui::RichText::new("Disc Conversion · CUE/BIN -> CHD").heading());
    egui::CollapsingHeader::new("Conversion plan list · preview only")
        .id_salt("conversion-plan-list")
        .default_open(false)
        .show(ui, |ui| {
            widgets::card(ui, |ui| {
                crate::conversion_queue_page::show(ui, &mut state.conversion_queue);
            });
        });
    if let Some(context) = state.selected_context.clone() {
        widgets::card(ui, |ui| {
            ui.heading("Selected media");
            let file_name = context
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Selected media");
            ui.strong(file_name);
            let extension = context
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("");
            let format = match extension.to_ascii_lowercase().as_str() {
                "cue" => "CUE/BIN".to_string(),
                "chd" => "CHD".to_string(),
                "iso" => "ISO".to_string(),
                "cso" => "CSO".to_string(),
                "zip" => "ZIP".to_string(),
                "" => "Unknown format".to_string(),
                other => other.to_ascii_uppercase(),
            };
            ui.label(format!("Current format: {format}"));
            if let Some(size) = std::fs::metadata(&context.path)
                .ok()
                .map(|metadata| metadata.len())
            {
                ui.label(format!(
                    "Selected file size: {}",
                    widgets::format_size(Some(size))
                ));
            }
            if let Some(platform) = &context.platform {
                ui.label(format!("Platform: {platform}"));
            }
            let selected_extension = context.path.extension().and_then(|value| value.to_str());
            if selected_extension.is_some_and(|extension| extension.eq_ignore_ascii_case("chd")) {
                ui.label("This file is already CHD; no conversion is required in this workflow.");
            } else if supported_capability_for_extension(selected_extension).is_some() {
                ui.label(
                    "This file type can be reviewed for the existing CUE/BIN -> CHD workflow.",
                );
                if ui.button("Review conversion").clicked() {
                    state.preview_selected();
                }
            } else {
                ui.label("No supported conversion is available for this selected format.");
            }
            widgets::technical_details(ui, ("selected-conversion-source", &context.path), |ui| {
                ui.label(format!("Source path: {}", context.path.display()));
            });
        });
        ui.add_space(theme::SECTION_GAP);
    } else if state.candidates.is_empty() && !state.scanned {
        ui.label("No media selected. Choose a source folder below or select a game to review a supported conversion.");
    }
    ui.add_space(theme::SECTION_GAP);
    widgets::workflow_strip(ui, &WORKFLOW_STEPS, workflow_step(state));
    ui.add_space(theme::SPACE_SM);
    widgets::card(ui, |ui| {
        widgets::section_header(
            ui,
            "Supported disc conversion",
            Some(
                "CUE/BIN with a verifier-supported data track -> CHD. Other layouts remain unsupported or blocked.",
            ),
        );
        widgets::format_chip_row(ui, &SUPPORTED_DISC_FORMAT_CHIPS);
    });
    ui.add_space(theme::SPACE_SM);
    egui::CollapsingHeader::new("Other supported conversions")
        .id_salt("other-conversion-workflows")
        .default_open(false)
        .show(ui, |ui| {
            show_psp_shrink_card(ui, &mut state.psp_shrink);
            ui.label("No PS2 disc-image conversion is available in this build. Existing PS2 save export is a separate workflow.");
            ui.add_space(theme::SECTION_GAP);
            widgets::card(ui, |ui| {
                crate::zip_converter_page::show(ui, &mut state.zip_converter);
            });
        });

    if state.candidates.is_empty() && !state.scanned && state.selected_context.is_none() {
        show_intro_card(ui, state);
        ui.add_space(theme::SECTION_GAP);
    }

    // Always shown so a fresh entry has an explicit, visible source selector.
    widgets::card(ui, |ui| {
        ui.heading("Source discovery");
        ui.horizontal_wrapped(|ui| {
            let source_folder = PathBuf::from(state.source_root_draft.trim());
            let folder_label = source_folder
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("No folder selected");
            ui.label(format!("Source folder: {folder_label}"));
            let pick_clicked = ui.button("Choose folder").clicked();
            if let Some(path) =
                crate::ui::picker::Dialog::new().pick_folder_if(ui.ctx(), pick_clicked)
            {
                state.source_root_draft = path.display().to_string();
            }
            // Never scans on its own: needs a chosen folder and an explicit click.
            if ui
                .add_enabled(
                    !state.source_root_draft.trim().is_empty(),
                    egui::Button::new("Find supported files"),
                )
                .clicked()
            {
                state.scan();
            }
        });
        widgets::technical_details(ui, ("conversion-source-folder",), |ui| {
            ui.label("Source folder path:");
            ui.add_sized(
                [ui.available_width().clamp(220.0, 520.0), 24.0],
                egui::TextEdit::singleline(&mut state.source_root_draft),
            );
        });
        ui.add(
            egui::Label::new(
                egui::RichText::new("Scanning and previewing never modifies your files.")
                    .small()
                    .color(theme::muted(ui)),
            )
            .wrap(),
        );
    });
    ui.add_space(theme::SECTION_GAP);
    widgets::card(ui, |ui| {
        ui.heading("Conversion safety");
        let mut quarantine = state.source_mode == ChdConversionSourceMode::QuarantineSource;
        if ui
            .checkbox(
                &mut quarantine,
                "Quarantine originals after verified conversion",
            )
            .changed()
        {
            state.source_mode = if quarantine {
                ChdConversionSourceMode::QuarantineSource
            } else {
                ChdConversionSourceMode::KeepSource
            };
        }
        ui.label(
            if state.source_mode == ChdConversionSourceMode::KeepSource {
                "Source files will not be modified (default)."
            } else {
                "Originals move only after verified conversion."
            },
        );
        ui.add(
            egui::Label::new(
                egui::RichText::new(
                    "Original source files are preserved unless the quarantine option above is \
                     explicitly chosen.",
                )
                .small()
                .color(theme::muted(ui)),
            )
            .wrap(),
        );
    });
    ui.add_space(theme::SECTION_GAP);
    widgets::card(ui, |ui| {
        widgets::section_header(ui, "Safety first", None);
        for line in [
            "Scanning and previewing never modify your files",
            "Conversion creates a new file; your original stays unless you choose quarantine",
            "Every converted file is fingerprint-verified before it counts as done",
            "Nothing is applied until you confirm and press Convert",
        ] {
            ui.label(format!("• {line}"));
        }
    });
    ui.add_space(theme::SECTION_GAP);

    if let Some(error) = &state.error {
        widgets::banner(
            ui,
            "Could not continue",
            error,
            widgets::StatusTone::Warning,
        );
        ui.add_space(theme::SPACE_SM);
    }

    if !state.candidates.is_empty() {
        show_detection_summary(ui, &state.candidates);
        ui.add_space(theme::SPACE_SM);
    } else if state.scanned && state.error.is_none() {
        ui.label("No supported CUE/BIN disc sets were found in this folder.");
        ui.add_space(theme::SPACE_SM);
    }

    ui.label(egui::RichText::new(next_step_hint(state)).strong());
    ui.add_space(theme::SPACE_SM);

    if state.hero_preview_scroll {
        state.hero_preview_scroll = false;
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }

    for index in 0..state.candidates.len() {
        let candidate_path = state.candidates[index].path.clone();
        let plan = state.candidates[index].plan.clone();
        let error = state.candidates[index].error.clone();
        let eligible = plan.is_some();
        let display_name = candidate_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Disc image");
        ui.push_id(("conversion-candidate", &candidate_path), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(state.selected == Some(index), display_name)
                    .clicked()
                    && eligible
                    && !state.preserve_pending_recovery()
                {
                    state.selected = Some(index);
                    state.confirm = false;
                    state.previewed = false;
                    state.result = None;
                    state.transaction = None;
                    state.error = None;
                    state.conversion_failure = None;
                }
                if eligible {
                    let (label, tone) = match candidate_bucket(&state.candidates[index]) {
                        CandidateBucket::ReadyToConvert
                            if state.selected == Some(index) && state.previewed =>
                        {
                            ("Ready to convert", widgets::StatusTone::Success)
                        }
                        CandidateBucket::ReadyToConvert => {
                            ("Ready to preview", widgets::StatusTone::Info)
                        }
                        CandidateBucket::NeedsReview => {
                            ("Needs attention", widgets::StatusTone::Warning)
                        }
                        CandidateBucket::Unsupported => {
                            ("Unsupported", widgets::StatusTone::Pending)
                        }
                        CandidateBucket::Blocked => ("Blocked", widgets::StatusTone::Blocked),
                    };
                    widgets::status_badge(ui, label, tone);
                } else if let Some(error) = &error {
                    let tone =
                        if candidate_bucket(&state.candidates[index]) == CandidateBucket::Blocked {
                            widgets::StatusTone::Blocked
                        } else {
                            widgets::StatusTone::Warning
                        };
                    widgets::status_badge(ui, conversion_blocker_label(error), tone);
                }
            });
            if !eligible && let Some(error) = &error {
                ui.label(conversion_blocker_reason(error));
                if let ChdConversionError::InvalidSource(reason) = error
                    && let Some(detail) =
                        archivefs_core::repair::optical_conversion::layout_preservation_detail(
                            reason,
                        )
                {
                    ui.label(format!(
                        "Not preserved exactly: {detail} Conversion is blocked; nothing was changed."
                    ));
                }
                if matches!(error, ChdConversionError::InvalidTarget(_)) {
                    ui.label(format!(
                        "Planned output: {}",
                        candidate_path.with_extension("chd").display()
                    ));
                }
                widgets::technical_details(
                    ui,
                    ("conversion-candidate-blocker", &candidate_path),
                    |ui| {
                        ui.label(format!("Source: {}", candidate_path.display()));
                        ui.monospace(error.to_string());
                    },
                );
            }
        });
        if state.selected == Some(index)
            && let Some(plan) = &plan
        {
            widgets::card(ui, |ui| {
                ui.heading(if state.previewed {
                    "Conversion preview"
                } else {
                    "Plan summary"
                });
                ui.label(format!(
                    "Source: {}",
                    plan.cue_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("Disc image")
                ));
                ui.label("Current format: CUE/BIN · target format: CHD");
                let source_set_size = std::fs::metadata(&plan.cue_path)
                    .ok()
                    .map(|metadata| metadata.len())
                    .zip(
                        std::fs::metadata(&plan.bin_path)
                            .ok()
                            .map(|metadata| metadata.len()),
                    )
                    .map(|(cue, bin)| cue.saturating_add(bin));
                if let Some(size) = source_set_size {
                    ui.label(format!(
                        "Source set size: {}",
                        widgets::format_size(Some(size))
                    ));
                }
                ui.label(format!("Destination: {}", plan.target_path.display()));
                ui.label("Expected output: one new CHD file, verified against the source's supported data sectors.");
                widgets::status_badge(
                    ui,
                    if state.previewed {
                        "Ready to convert"
                    } else {
                        "Ready to preview"
                    },
                    if state.previewed {
                        widgets::StatusTone::Success
                    } else {
                        widgets::StatusTone::Info
                    },
                );
                ui.add_space(theme::SPACE_SM);
                ui.label(if state.source_mode == ChdConversionSourceMode::KeepSource {
                    "Your original CUE/BIN files will remain unchanged."
                } else {
                    "After verification, the original files will be moved to quarantine; Undo is available."
                });
                ui.label("Verification checks the supported data-sector fingerprint; unsupported audio or track layouts are refused, not converted as a generic ISO.");
                ui.add(
                    egui::Label::new(
                        egui::RichText::new("Preview does not modify your files.")
                            .small()
                            .color(theme::muted(ui)),
                    )
                    .wrap(),
                );
                widgets::technical_details(
                    ui,
                    ("optical-conversion-plan", &candidate_path),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "Source CUE: {}",
                                    plan.cue_path.display()
                                ))
                                .monospace(),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "Source track: {}",
                                    plan.bin_path.display()
                                ))
                                .monospace(),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "Target: {}",
                                    plan.target_path.display()
                                ))
                                .monospace(),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "{} sectors · canonical SHA-256 {}",
                                    plan.source_fingerprint.structure.logical_sector_count,
                                    plan.source_fingerprint.canonical_sha256
                                ))
                                .monospace(),
                            )
                            .wrap(),
                        );
                    },
                );
                if ui
                    .button("Add this preview to the conversion queue")
                    .clicked()
                {
                    let source_size = std::fs::metadata(&plan.cue_path)
                        .ok()
                        .map(|metadata| metadata.len())
                        .unwrap_or(0)
                        .saturating_add(
                            std::fs::metadata(&plan.bin_path)
                                .ok()
                                .map(|metadata| metadata.len())
                                .unwrap_or(0),
                        );
                    let platform = state
                        .selected_context
                        .as_ref()
                        .and_then(|context| context.platform.clone());
                    state.conversion_queue.add(ConversionPlanningInput {
                        source_path: plan.cue_path.clone(),
                        source_format: "CUE/BIN".into(),
                        destination_path: plan.target_path.clone(),
                        destination_format: "CHD".into(),
                        platform,
                        source_size,
                        destination_size: SpaceEstimate::Unknown,
                        temporary_space: SpaceEstimate::Exact(source_size),
                        reclaimable_space: SpaceEstimate::Exact(source_size),
                        converter: "existing verified CHD backend".into(),
                        verification_plan: "canonical optical fingerprint".into(),
                        provenance: "existing ChdConversionPlan".into(),
                        readiness_reason: None,
                        available_space_override: None,
                    });
                }
            });
            if !state.previewed {
                if widgets::action_button(
                    ui,
                    "Preview conversion",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    state.previewed = true;
                }
            } else if !state.confirm {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Original source files are preserved unless quarantine was chosen \
                             above.",
                        )
                        .small()
                        .color(theme::muted(ui)),
                    )
                    .wrap(),
                );
                if widgets::action_button(
                    ui,
                    "Confirm and convert",
                    widgets::ActionStyle::Primary,
                    true,
                )
                .clicked()
                {
                    state.confirm = true;
                }
            } else if widgets::action_button(ui, "Convert", widgets::ActionStyle::Primary, true)
                .clicked()
            {
                state.convert();
            }
        }
    }

    if let Some(result) = &state.result {
        let target_path = result.target_path.display().to_string();
        let transaction_id = result.transaction_id.clone();
        let source_cleanup = result.source_cleanup.clone();
        let undo_incomplete = state.undo_incomplete.clone();
        ui.separator();
        widgets::card(ui, |ui| {
            ui.heading("Result");
            ui.horizontal_wrapped(|ui| {
                if undo_incomplete.is_none() {
                    widgets::status_badge(ui, "Converted", widgets::StatusTone::Success);
                    widgets::status_badge(ui, "Verified", widgets::StatusTone::Success);
                }
                if undo_incomplete.is_some()
                    || matches!(source_cleanup, ChdSourceCleanup::QuarantineFailed { .. })
                {
                    widgets::status_badge(ui, "Needs attention", widgets::StatusTone::Warning);
                }
            });
            ui.add(
                egui::Label::new(
                    egui::RichText::new(if undo_incomplete.is_some() {
                        format!("CHD destination: {target_path}")
                    } else {
                        format!("Verified CHD created: {target_path}")
                    })
                    .monospace(),
                )
                .wrap(),
            );
            if undo_incomplete.is_some() {
                ui.label("Undo did not finish. The transaction journals and recovery controls have been kept. Check the recovery details before changing these files.");
            } else {
                ui.label(match &source_cleanup {
                    ChdSourceCleanup::Quarantined => "Originals quarantined after verification.",
                    ChdSourceCleanup::NotRequested => "Originals kept.",
                    ChdSourceCleanup::QuarantineFailed {
                        sources_restored: true,
                        ..
                    } => {
                        "The conversion succeeded, but the originals could not be moved to \
                     quarantine. They are still in their original place and no space was \
                     reclaimed."
                    }
                    ChdSourceCleanup::QuarantineFailed {
                        sources_restored: false,
                        ..
                    } => {
                        "The conversion succeeded, but moving the originals to quarantine failed \
                     part-way and could not be fully reversed. Nothing was deleted; check \
                     the details before changing these files."
                    }
                });
            }
            widgets::technical_details(ui, ("optical-conversion-result",), |ui| {
                ui.label(format!("Transaction: {transaction_id}"));
                if let Some(source) = state
                    .transaction
                    .as_ref()
                    .and_then(|transaction| transaction.source_quarantine.as_ref())
                {
                    ui.label(format!(
                        "Source transaction: {}",
                        source.transaction.transaction_id
                    ));
                }
                if let Some(detail) = &undo_incomplete {
                    ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap());
                }
                if let ChdSourceCleanup::QuarantineFailed { detail, .. } = &source_cleanup {
                    ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap());
                }
            });
            if widgets::action_button(ui, "Undo conversion", widgets::ActionStyle::Secondary, true)
                .clicked()
            {
                state.rollback();
            }
        });
    } else if let Some(failure) = &state.conversion_failure {
        let category = conversion_blocker_label(failure);
        let detail = failure.to_string();
        ui.separator();
        widgets::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                widgets::status_badge(ui, "Failed", widgets::StatusTone::Blocked);
                ui.label(egui::RichText::new(category).strong());
            });
            widgets::technical_details(ui, ("optical-conversion-failure",), |ui| {
                ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap());
            });
        });
    }
}

fn show_disc_conversion_native_hero(
    ui: &mut egui::Ui,
    ready_fraction: f32,
    signal_lines: &[String; 2],
) {
    widgets::page_hero(
        ui,
        |ui, size| draw_dsk_motif(ui, size, ready_fraction),
        "Disc Conversion",
        "Review a safe conversion for a supported disc image. EmuWiz keeps the source files \
         and verifies the new result.",
        Some((
            "Originals kept unless you choose otherwise",
            widgets::StatusTone::Info,
        )),
        Some("Preserve the past. Play anywhere."),
        |ui| {
            widgets::signal_panel(
                ui,
                egui::vec2(176.0, 66.0),
                signal_lines,
                |painter, rect| draw_dsk_signal_reading(painter, rect, ready_fraction),
            );
        },
        |_ui| {},
    );
}

fn show_psp_shrink_card(ui: &mut egui::Ui, state: &mut PspShrinkPageState) {
    widgets::card(ui, |ui| {
        widgets::section_header(
            ui,
            "PSP ISO -> CSO",
            Some(
                "Create a CSO copy for PSP software that supports this format; verify it by restoring it to the original ISO.",
            ),
        );
        ui.label("Supported operation: PSP ISO -> CSO");
        ui.label("The original ISO is never deleted, replaced, or modified.");
        ui.horizontal_wrapped(|ui| {
            let clicked =
                widgets::action_button(ui, "Choose PSP ISO", widgets::ActionStyle::Primary, true)
                    .clicked();
            state.choose_source(ui.ctx(), clicked);
            let clicked =
                widgets::action_button(ui, "Choose output", widgets::ActionStyle::Secondary, true)
                    .clicked();
            state.choose_output(ui.ctx(), clicked);
        });
        ui.add(
            egui::TextEdit::singleline(&mut state.source_draft)
                .hint_text("Source PSP ISO path")
                .desired_width(ui.available_width()),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.output_draft)
                .hint_text("Output CSO path")
                .desired_width(ui.available_width()),
        );
        ui.horizontal_wrapped(|ui| {
            if widgets::action_button(
                ui,
                "Preview and verify source",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked()
            {
                state.inspect();
            }
            let output = PathBuf::from(state.output_draft.trim());
            let output_missing = state.output_draft.trim().is_empty();
            let output_conflict = !output_missing && output.exists();
            let can_convert = state.inspection.is_some() && !output_missing && !output_conflict;
            if widgets::action_button(
                ui,
                "Convert to CSO",
                widgets::ActionStyle::Primary,
                can_convert,
            )
            .clicked()
            {
                state.convert();
            }
        });

        if let Some(inspection) = &state.inspection {
            ui.label(format!(
                "Original ISO · {}",
                widgets::format_size(Some(inspection.source_size))
            ));
            ui.label(format!("Output destination: {}", state.output_draft));
            ui.label("Ready to create a new CSO copy. Inspecting made no changes; the original ISO remains unchanged.");
            if !state.output_draft.trim().is_empty()
                && PathBuf::from(state.output_draft.trim()).exists()
            {
                ui.label("Blocked: this output file already exists. Choose another destination; EmuWiz will not replace it.");
            }
        } else if state.output_draft.trim().is_empty() {
            ui.label("Choose an output destination. Inspect the ISO before converting.");
        } else {
            ui.label("Inspect the ISO first. Convert is unavailable until EmuWiz verifies that it is a usable PSP ISO.");
        }
        if let Some(result) = &state.result {
            let compressed_size = result.compressed_size.unwrap_or_default();
            let saved = result
                .inspection
                .source_size
                .saturating_sub(compressed_size);
            // A result exists only when every publication check passed; the
            // four results are still shown separately.
            widgets::status_badge(ui, "Verified reversible", widgets::StatusTone::Success);
            ui.label(format!(
                "CSO · {} · saved {}",
                widgets::format_size(Some(compressed_size)),
                widgets::format_size(Some(saved))
            ));
            let checks = &result.checks;
            ui.label(if checks.format_valid {
                "Format: standard CSO v1."
            } else {
                "Format: not confirmed."
            });
            ui.label("Content: EmuWiz restored the original byte-for-byte. Original unchanged.");
            ui.label(format!(
                "Independent check: {} restored the original byte-for-byte.",
                checks.independent_validator
            ));
            ui.label(match checks.emulator_compatibility {
                EmulatorCompatibility::NotTested => {
                    "Emulator compatibility: not tested yet. Try the game before relying on this copy."
                }
            });
            widgets::technical_details(ui, ("psp-reversible-shrink-result",), |ui| {
                ui.label(format!("Original: {}", result.inspection.source.display()));
                ui.label(format!("Output: {}", result.provenance.output.display()));
                ui.label(format!(
                    "Original SHA-256: {}",
                    result.provenance.source_sha256
                ));
                ui.label(format!(
                    "Restored SHA-256 (EmuWiz): {}",
                    result.checks.emuwiz_restored_sha256
                ));
                ui.label(format!(
                    "Restored SHA-256 (independent): {}",
                    result.checks.independent_restored_sha256
                ));
                ui.label(format!("Format: {}", result.provenance.format));
            });
        }
        if let Some(error) = &state.error {
            widgets::banner(
                ui,
                "Conversion unavailable",
                error,
                widgets::StatusTone::Warning,
            );
        }
    });
}

impl ArchiveFsApp {
    pub(crate) fn show_optical_conversion_page(&mut self, ui: &mut egui::Ui) {
        let selected_context = self.archive_context.focused.as_ref().map(|path| {
            let platform = match &self.selected_evidence_ui.selected_evidence {
                selected_evidence_page::SelectedEvidenceState::Ready { report, .. }
                    if report.path == *path =>
                {
                    report.identity.platform.map(str::to_string)
                }
                _ => None,
            };
            optical_conversion_page::SelectedConversionContext {
                path: path.clone(),
                platform,
            }
        });
        let page = self
            .optical_conversion_page
            .get_or_insert_with(optical_conversion_page::OpticalConversionPageState::default);
        page.set_selected_context(selected_context);
        optical_conversion_page::show_optical_conversion_page(ui, page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn source(root: &Path) -> PathBuf {
        let bin = root.join("Track space ü.bin");
        let cue = root.join("Game space ü.cue");
        std::fs::write(&bin, vec![0x42u8; 2048 * 16]).unwrap();
        std::fs::write(
            &cue,
            "FILE \"Track space ü.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
        )
        .unwrap();
        cue
    }

    #[test]
    fn scan_exposes_eligible_source_without_mutating_it() {
        let directory = tempfile::tempdir().unwrap();
        let cue = source(directory.path());
        let before = std::fs::read(&cue).unwrap();
        let mut state = OpticalConversionPageState {
            source_root_draft: directory.path().display().to_string(),
            ..Default::default()
        };
        state.scan();
        assert_eq!(state.candidates.len(), 1);
        assert!(state.candidates[0].plan.is_some());
        assert_eq!(state.source_mode, ChdConversionSourceMode::KeepSource);
        assert_eq!(std::fs::read(&cue).unwrap(), before);
    }

    #[test]
    fn scan_surfaces_target_collision_as_blocked() {
        let directory = tempfile::tempdir().unwrap();
        let cue = source(directory.path());
        std::fs::write(cue.with_extension("chd"), b"existing").unwrap();
        let mut state = OpticalConversionPageState {
            source_root_draft: directory.path().display().to_string(),
            ..Default::default()
        };
        state.scan();
        assert_eq!(state.candidates.len(), 1);
        assert!(state.candidates[0].plan.is_none());
        assert!(
            state.candidates[0]
                .error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("target already exists"))
        );
        assert_eq!(
            conversion_blocker_label(state.candidates[0].error.as_ref().unwrap()),
            "Destination exists"
        );
    }

    #[test]
    fn capability_matrix_is_conservative_and_deterministic() {
        let capability = supported_capability_for_extension(Some("CUE")).unwrap();
        assert_eq!(capability.source_format, "CUE/BIN");
        assert_eq!(capability.target_format, "CHD");
        assert!(capability.preview);
        assert!(capability.apply);
        assert!(capability.verify);
        assert!(supported_capability_for_extension(Some("bin")).is_none());
        assert!(supported_capability_for_extension(Some("iso")).is_none());
        assert!(supported_capability_for_extension(None).is_none());
    }

    #[test]
    fn selected_context_is_invalidated_when_selection_changes() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.cue");
        let second = directory.path().join("second.iso");
        let mut state = OpticalConversionPageState::default();
        state.candidates.push(Candidate {
            path: first.clone(),
            plan: None,
            error: Some(ChdConversionError::InvalidTarget("synthetic".into())),
        });
        state.result = None;
        state.set_selected_context(Some(SelectedConversionContext {
            path: first,
            platform: Some("PlayStation".into()),
        }));
        state.set_selected_context(Some(SelectedConversionContext {
            path: second.clone(),
            platform: None,
        }));
        assert_eq!(state.selected_context.as_ref().unwrap().path, second);
        assert!(state.candidates.is_empty());
        assert!(!state.previewed);
        assert!(!state.confirm);
    }

    // --- CC GUI PASS: DISC CONVERSION FRONT-LINE PRESENTATION V1 ---------

    fn render_at(state: &mut OpticalConversionPageState, screen: egui::Vec2) -> egui::FullOutput {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_optical_conversion_page(ui, state);
            });
        })
    }

    fn render(state: &mut OpticalConversionPageState) -> egui::FullOutput {
        // The production page uses the shared outer scroll. Keep this
        // general renderer tall enough to inspect lower live sections while
        // dedicated small-viewport tests continue to exercise clipping.
        render_at(state, egui::vec2(1600.0, 3_000.0))
    }

    /// Real mouse-wheel scroll around the page's own `ScrollArea`, matching
    /// the technique the rest of the app's small-viewport reachability
    /// tests use - this page participates in the shared page-scroll
    /// wrapper in production (`main.rs`'s `main_view_uses_page_scroll`),
    /// but a self-contained `ScrollArea` here is enough to prove nothing
    /// in this page's own layout strands content below the fold.
    fn render_scrolled_to_bottom(
        state: &mut OpticalConversionPageState,
        screen: egui::Vec2,
    ) -> egui::FullOutput {
        let ctx = egui::Context::default();
        let base_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
            ..Default::default()
        };
        let mut output = None;
        let mut frame = |ctx: &egui::Context, input: egui::RawInput| {
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("optical-conversion-test-scroll")
                        .show(ui, |ui| {
                            show_optical_conversion_page(ui, state);
                        });
                });
            })
        };
        for _ in 0..3 {
            output = Some(frame(&ctx, base_input.clone()));
        }
        for _ in 0..60 {
            let scroll_input = egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(egui::pos2(screen.x / 2.0, screen.y / 2.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(0.0, -20.0),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::default(),
                    },
                ],
                ..base_input.clone()
            };
            output = Some(frame(&ctx, scroll_input));
        }
        output.unwrap()
    }

    fn rendered_text_contains(output: &egui::FullOutput, needle: &str) -> bool {
        fn shape_contains(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text_shape) => text_shape.galley.text().contains(needle),
                egui::Shape::Vec(nested) => nested.iter().any(|s| shape_contains(s, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|c| shape_contains(&c.shape, needle))
    }

    fn ready_candidate_state(root: &Path) -> OpticalConversionPageState {
        let cue = source(root);
        let mut state = OpticalConversionPageState {
            source_root_draft: root.display().to_string(),
            ..Default::default()
        };
        state.scan();
        assert_eq!(
            state.candidates.len(),
            1,
            "fixture must produce one ready candidate"
        );
        assert!(state.candidates[0].plan.is_some());
        let _ = &cue;
        state
    }

    /// 1. Empty state has a useful explanation, not a blank page.
    #[test]
    fn empty_state_has_useful_explanation() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "Create a CHD copy of a supported disc image"
        ));
        assert!(rendered_text_contains(&output, "Why convert to CHD?"));
        assert!(rendered_text_contains(&output, "Choose source folder"));
    }

    /// First entry: the source selector is visible with no prior state, and
    /// rendering never scans, infers a folder, or starts a conversion.
    #[test]
    fn fresh_entry_shows_empty_source_selector_without_scanning() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "Source folder: No folder selected"
        ));
        assert!(rendered_text_contains(&output, "Choose folder"));
        assert!(rendered_text_contains(&output, "Find supported files"));
        assert!(state.source_root_draft.is_empty());
        assert!(!state.scanned);
        assert!(state.candidates.is_empty());
        assert!(state.result.is_none() && state.transaction.is_none());
    }

    /// A remembered source is shown by name, and rendering it does not scan.
    #[test]
    fn remembered_source_is_shown_without_rescanning() {
        let directory = tempfile::tempdir().unwrap();
        source(directory.path());
        let mut state = OpticalConversionPageState {
            source_root_draft: directory.path().display().to_string(),
            ..Default::default()
        };
        let name = directory.path().file_name().unwrap().to_str().unwrap();
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            &format!("Source folder: {name}")
        ));
        assert!(!state.scanned);
        assert!(state.candidates.is_empty());
    }

    /// A selected game fills the source folder from its parent, previews
    /// nothing until asked, and never scans.
    #[test]
    fn selected_context_shows_its_parent_folder_without_scanning() {
        let directory = tempfile::tempdir().unwrap();
        let cue = source(directory.path());
        let mut state = OpticalConversionPageState::default();
        state.set_selected_context(Some(SelectedConversionContext {
            path: cue,
            platform: None,
        }));
        let name = directory.path().file_name().unwrap().to_str().unwrap();
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            &format!("Source folder: {name}")
        ));
        assert!(!state.scanned);
        assert!(state.candidates.is_empty());
        assert!(!state.previewed);
    }

    /// Returning to the page after a scan keeps the source and results.
    #[test]
    fn source_selector_persists_after_scanning() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        let name = directory.path().file_name().unwrap().to_str().unwrap();
        let first = render(&mut state);
        let second = render(&mut state);
        for output in [&first, &second] {
            assert!(rendered_text_contains(
                output,
                &format!("Source folder: {name}")
            ));
        }
        assert_eq!(state.candidates.len(), 1);
        assert!(state.result.is_none() && state.transaction.is_none());
    }

    /// 2. CUE/BIN is listed as supported today.
    #[test]
    fn cue_bin_listed_as_supported() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "CUE/BIN -> CHD"));
    }

    /// 3. A format with no safe conversion is never presented as supported.
    #[test]
    fn unsupported_formats_are_not_falsely_presented_as_supported() {
        assert!(supported_capability_for_extension(Some("iso")).is_none());
        assert!(supported_capability_for_extension(Some("chd")).is_none());
        assert!(supported_capability_for_extension(Some("gdi")).is_none());
        assert!(supported_capability_for_extension(Some("cdi")).is_none());
        assert!(supported_capability_for_extension(Some("nrg")).is_none());
        assert!(supported_capability_for_extension(Some("img")).is_none());

        let mut state = OpticalConversionPageState::default();
        state.set_selected_context(Some(SelectedConversionContext {
            path: PathBuf::from("/library/game.iso"),
            platform: None,
        }));
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "No supported conversion is available for this selected format."
        ));
        assert!(rendered_text_contains(&output, "game.iso"));
        assert!(!rendered_text_contains(&output, "/library/game.iso"));
        assert!(!rendered_text_contains(
            &output,
            "preview, conversion, and verification supported"
        ));
    }

    #[test]
    fn already_chd_selection_says_no_conversion_is_required() {
        let mut state = OpticalConversionPageState::default();
        state.set_selected_context(Some(SelectedConversionContext {
            path: PathBuf::from("/library/Game.chd"),
            platform: Some("PlayStation".into()),
        }));
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "This file is already CHD; no conversion is required"
        ));
        assert!(!rendered_text_contains(&output, "Review conversion"));
    }

    /// 4. Detection counts are shown after a scan, from the existing
    ///
    ///   planner results only - no extra filesystem scan during render.
    #[test]
    fn detection_counts_are_shown_after_scan() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "1 files scanned"));
        assert!(rendered_text_contains(&output, "1 supported disc sets"));
        assert!(rendered_text_contains(&output, "1 ready to preview"));
    }

    /// 5. A supported item's preview (source/format/destination/status) is
    ///
    ///   visible once selected.
    #[test]
    fn supported_item_preview_is_visible() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.selected = Some(0);
        state.previewed = true;
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Conversion preview"));
        assert!(rendered_text_contains(&output, "Source:"));
        assert!(rendered_text_contains(
            &output,
            "Current format: CUE/BIN · target format: CHD"
        ));
        assert!(rendered_text_contains(&output, "Destination:"));
        assert!(rendered_text_contains(&output, "Expected output:"));
        assert!(rendered_text_contains(
            &output,
            "unsupported audio or track layouts are refused"
        ));
        assert!(!rendered_text_contains(&output, "Lossless"));
        assert!(rendered_text_contains(&output, "Ready to convert"));
    }

    /// 6. A blocked item's reason is visible, using the existing typed
    ///
    ///   `ChdConversionError`, not a raw internal string as the primary cue.
    #[test]
    fn blocked_item_reason_is_visible() {
        let directory = tempfile::tempdir().unwrap();
        let cue = source(directory.path());
        std::fs::write(cue.with_extension("chd"), b"existing").unwrap();
        let mut state = OpticalConversionPageState {
            source_root_draft: directory.path().display().to_string(),
            ..Default::default()
        };
        state.scan();
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Destination exists"));
        assert!(rendered_text_contains(
            &output,
            "EmuWiz will not replace it"
        ));
        assert!(rendered_text_contains(&output, "Planned output:"));
        assert!(rendered_text_contains(&output, "1 blocked"));
    }

    /// 7. Source-preservation wording is visible near the primary action.
    #[test]
    fn source_preservation_wording_is_visible() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.selected = Some(0);
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "Scanning and previewing never modifies your files."
        ));
        assert!(rendered_text_contains(
            &output,
            "Original source files are preserved unless the quarantine option above is"
        ));
        assert!(rendered_text_contains(
            &output,
            "Preview does not modify your files."
        ));
    }

    /// 8. Preview never mutates the source, for the selected-game path too
    ///
    ///   (the folder-scan path is already covered by
    ///   `scan_exposes_eligible_source_without_mutating_it`).
    #[test]
    fn preview_selected_never_mutates_the_source() {
        let directory = tempfile::tempdir().unwrap();
        let cue = source(directory.path());
        let before = std::fs::read(&cue).unwrap();
        let mut state = OpticalConversionPageState::default();
        state.set_selected_context(Some(SelectedConversionContext {
            path: cue.clone(),
            platform: Some("PlayStation".into()),
        }));
        state.preview_selected();
        assert!(state.candidates[0].plan.is_some());
        assert_eq!(std::fs::read(&cue).unwrap(), before);
    }

    /// 9. The page's primary-action hint changes with state, never staying
    ///
    ///   on one generic message regardless of progress.
    #[test]
    fn primary_action_hint_changes_by_state() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = OpticalConversionPageState::default();
        assert_eq!(
            next_step_hint(&state),
            "Next: choose a source folder or a selected game to begin."
        );

        state = ready_candidate_state(directory.path());
        assert_eq!(
            next_step_hint(&state),
            "Next: select a disc set below to preview its conversion."
        );

        state.selected = Some(0);
        assert_eq!(
            next_step_hint(&state),
            "Next: press Preview conversion below."
        );

        state.previewed = true;
        assert_eq!(
            next_step_hint(&state),
            "Next: review the preview, then confirm and convert."
        );

        state.confirm = true;
        assert_eq!(
            next_step_hint(&state),
            "Next: press Convert to apply this plan."
        );
    }

    /// 10. Technical/fingerprint details stay collapsed by default.
    #[test]
    fn technical_details_are_collapsed_by_default() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.selected = Some(0);
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Technical details"));
        assert!(!rendered_text_contains(&output, "canonical SHA-256"));
    }

    /// A published CHD whose source quarantine failed is never shown as a
    /// completed replacement.
    #[test]
    fn failed_source_quarantine_is_shown_as_needing_attention() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        let fingerprint = state.candidates[0]
            .plan
            .as_ref()
            .unwrap()
            .source_fingerprint
            .clone();
        state.result = Some(ChdConversionResult {
            target_path: directory.path().join("Game space ü.chd"),
            source_fingerprint: fingerprint.clone(),
            output_fingerprint: fingerprint,
            source_mode: ChdConversionSourceMode::QuarantineSource,
            source_quarantined: false,
            source_cleanup: ChdSourceCleanup::QuarantineFailed {
                detail: "synthetic quarantine refusal".into(),
                sources_restored: true,
            },
            transaction_id: "synthetic-transaction".into(),
        });
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Converted"));
        assert!(rendered_text_contains(&output, "Needs attention"));
        assert!(rendered_text_contains(
            &output,
            "originals could not be moved to quarantine"
        ));
        assert!(!rendered_text_contains(
            &output,
            "Originals quarantined after verification."
        ));
        assert!(!rendered_text_contains(&output, "Originals kept."));
    }

    fn converted_recovery_state(
        root: &Path,
        mode: ChdConversionSourceMode,
    ) -> OpticalConversionPageState {
        let cue = source(root);
        let plan = build_chd_conversion_plan(
            &cue,
            &cue.with_extension("chd"),
            mode,
            Some(Path::new("/usr/bin/chdman")),
        )
        .unwrap();
        let journal =
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir().unwrap();
        let (result, transaction) = execute_chd_conversion(
            &plan,
            TrustedRoots::from_paths([root]),
            &journal,
            root,
            &AtomicBool::new(false),
        )
        .unwrap();
        OpticalConversionPageState {
            source_root_draft: root.display().to_string(),
            result: Some(result),
            transaction: Some(transaction),
            ..Default::default()
        }
    }

    #[test]
    fn incomplete_source_undo_keeps_gui_recovery_and_never_claims_restoration() {
        if !Path::new("/usr/bin/chdman").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            converted_recovery_state(dir.path(), ChdConversionSourceMode::QuarantineSource);
        let target = state.result.as_ref().unwrap().target_path.clone();
        let before = std::fs::read(&target).unwrap();
        std::fs::write(dir.path().join("Track space ü.bin"), b"foreign blocker").unwrap();
        state.rollback();
        assert!(state.undo_incomplete.is_some());
        assert!(state.result.is_some());
        assert!(state.transaction.is_some());
        assert_eq!(std::fs::read(&target).unwrap(), before);
        assert_eq!(dsk_signal_lines(&state, 0.0)[1], "NEEDS RECOVERY");
        assert_eq!(
            next_step_hint(&state),
            "Undo needs recovery - see Result below."
        );
        assert_eq!(
            std::fs::read(dir.path().join("Track space ü.bin")).unwrap(),
            b"foreign blocker"
        );
        let output = render_at(&mut state, egui::vec2(1280.0, 5000.0));
        assert!(rendered_text_contains(&output, "Needs attention"));
        assert!(rendered_text_contains(&output, "Undo did not finish"));
        assert!(rendered_text_contains(&output, "Undo conversion"));
        assert!(!rendered_text_contains(
            &output,
            "Originals quarantined after verification."
        ));
        assert!(!rendered_text_contains(&output, "Verified CHD created:"));
        let id = state.result.as_ref().unwrap().transaction_id.clone();
        state.scan();
        state.set_selected_context(Some(SelectedConversionContext {
            path: dir.path().join("other.cue"),
            platform: None,
        }));
        state.preview_selected();
        state.convert();
        assert_eq!(state.result.as_ref().unwrap().transaction_id, id);
        assert!(state.transaction.is_some());
        assert!(state.selected_context.is_none());
    }

    #[test]
    fn source_undo_journal_error_keeps_gui_recovery_controls() {
        if !Path::new("/usr/bin/chdman").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            converted_recovery_state(dir.path(), ChdConversionSourceMode::QuarantineSource);
        // Private journal directory, so another test's journals cannot be obstructed.
        let blocked_journal = dir.path().join("blocked-journal");
        std::fs::write(&blocked_journal, b"foreign blocker").unwrap();
        let outcome = rollback_chd_conversion(
            state.transaction.as_mut().unwrap(),
            &blocked_journal,
            &AtomicBool::new(false),
        );
        assert!(outcome.is_err());
        state.record_undo_outcome(outcome);
        assert!(state.recovery_pending());
        assert!(state.transaction.is_some());
        assert!(state.result.as_ref().unwrap().target_path.exists());
        let output = render_at(&mut state, egui::vec2(1280.0, 5000.0));
        assert!(rendered_text_contains(&output, "Undo did not finish"));
        assert!(rendered_text_contains(&output, "Undo conversion"));
        assert!(!rendered_text_contains(
            &output,
            "Originals quarantined after verification."
        ));
    }

    #[test]
    fn complete_conversion_undo_clears_gui_state_in_both_source_modes() {
        if !Path::new("/usr/bin/chdman").is_file() {
            return;
        }
        for mode in [
            ChdConversionSourceMode::KeepSource,
            ChdConversionSourceMode::QuarantineSource,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut state = converted_recovery_state(dir.path(), mode);
            let target = state.result.as_ref().unwrap().target_path.clone();
            state.rollback();
            assert!(state.result.is_none());
            assert!(state.transaction.is_none());
            assert!(state.undo_incomplete.is_none());
            assert!(state.error.is_none());
            assert!(!target.exists());
            assert_eq!(
                std::fs::read(dir.path().join("Track space ü.bin")).unwrap(),
                vec![0x42u8; 2048 * 16]
            );
            assert!(dir.path().join("Game space ü.cue").exists());
        }
    }

    /// 11. A completed conversion shows a clear Converted/Verified summary.
    #[test]
    fn result_summary_shows_converted_and_verified() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.result = Some(ChdConversionResult {
            target_path: directory.path().join("Game space ü.chd"),
            source_fingerprint: state.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .source_fingerprint
                .clone(),
            output_fingerprint: state.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .source_fingerprint
                .clone(),
            source_mode: ChdConversionSourceMode::KeepSource,
            source_quarantined: false,
            source_cleanup: ChdSourceCleanup::NotRequested,
            transaction_id: "synthetic-transaction".into(),
        });
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Converted"));
        assert!(rendered_text_contains(&output, "Verified"));
        assert!(rendered_text_contains(&output, "Originals kept."));
    }

    /// 12. The primary action is reachable at a small ~1024x600 viewport
    ///     without scrolling - it sits at the very top of the page.
    #[test]
    fn primary_action_is_reachable_at_a_small_viewport() {
        let mut state = OpticalConversionPageState::default();
        let output = render_at(&mut state, egui::vec2(1024.0, 600.0));
        assert!(state.hero_texture.is_some());
        assert!(rendered_text_contains(&output, "Supported disc conversion"));
    }

    /// 13. The final section (the Result card) is reachable by scrolling
    ///     at a small viewport - never stranded below the max scroll extent.
    #[test]
    fn final_section_is_reachable_at_a_small_viewport() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.selected = Some(0);
        state.result = Some(ChdConversionResult {
            target_path: directory.path().join("Game space ü.chd"),
            source_fingerprint: state.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .source_fingerprint
                .clone(),
            output_fingerprint: state.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .source_fingerprint
                .clone(),
            source_mode: ChdConversionSourceMode::KeepSource,
            source_quarantined: false,
            source_cleanup: ChdSourceCleanup::NotRequested,
            transaction_id: "synthetic-transaction".into(),
        });
        let output = render_scrolled_to_bottom(&mut state, egui::vec2(1024.0, 600.0));
        assert!(rendered_text_contains(&output, "Undo conversion"));
    }

    // --- Visual language pass: page hero / workflow strip / button semantics ---

    /// 16. The page hero (title, purpose, motto) is present.
    #[test]
    fn page_hero_is_present() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(state.hero_texture.is_some());
        assert!(rendered_text_contains(&output, "CUE/BIN"));
        assert!(rendered_text_contains(&output, "CHD"));
        assert!(rendered_text_contains(
            &output,
            "Scanning and previewing never modify your files"
        ));
    }

    /// The workflow strip renders every real step of the flow, and tracks
    /// state correctly instead of a fabricated fixed step.
    #[test]
    fn workflow_step_reflects_the_real_flow() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = OpticalConversionPageState::default();
        assert_eq!(workflow_step(&state), 0);

        state = ready_candidate_state(directory.path());
        assert_eq!(workflow_step(&state), 1);

        state.selected = Some(0);
        state.previewed = true;
        assert_eq!(workflow_step(&state), 2);

        state.confirm = true;
        assert_eq!(workflow_step(&state), 3);

        state.result = Some(ChdConversionResult {
            target_path: directory.path().join("out.chd"),
            source_fingerprint: state.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .source_fingerprint
                .clone(),
            output_fingerprint: state.candidates[0]
                .plan
                .as_ref()
                .unwrap()
                .source_fingerprint
                .clone(),
            source_mode: ChdConversionSourceMode::KeepSource,
            source_quarantined: false,
            source_cleanup: ChdSourceCleanup::NotRequested,
            transaction_id: "synthetic".into(),
        });
        assert_eq!(workflow_step(&state), 4);
    }

    /// Destructive styling stays visually distinct from primary/secondary:
    /// the primary "Confirm and convert" action fills amber, while a
    /// destructive `ActionStyle::Destructive` button (used elsewhere in the
    /// app, e.g. quarantine review) fills the separate danger colour, never
    /// the same fill.
    #[test]
    fn destructive_style_stays_visually_distinct_from_primary() {
        assert_ne!(theme::ACCENT, theme::DANGER);
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = widgets::action_button(
                    ui,
                    "Confirm and convert",
                    widgets::ActionStyle::Primary,
                    true,
                );
                let _ = widgets::action_button(
                    ui,
                    "Remove permanently",
                    widgets::ActionStyle::Destructive,
                    true,
                );
            });
        });
    }

    /// The motif renders without panicking across the ready-fraction range,
    /// including degenerate zero-size and zero/one fraction edges.
    #[test]
    fn motif_rendering_is_fallback_safe() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                draw_dsk_motif(ui, egui::vec2(56.0, 56.0), 0.0);
                draw_dsk_motif(ui, egui::vec2(56.0, 56.0), 1.0);
                draw_dsk_motif(ui, egui::vec2(56.0, 56.0), 2.5);
                draw_dsk_motif(ui, egui::vec2(0.0, 0.0), 0.5);
            });
        });
    }

    /// The supported-disc-formats chip row shows only the one real
    /// CUE/BIN -> CHD pair this build supports, never a fabricated wider
    /// format set.
    #[test]
    fn supported_disc_format_chips_show_only_real_support() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "CUE/BIN"));
        assert!(rendered_text_contains(&output, "CHD"));
        for unsupported in ["IMG", "IMA", "D64", "HFE", "A2R"] {
            assert!(
                !rendered_text_contains(&output, unsupported),
                "{unsupported} must not be presented as a supported disc format"
            );
        }
    }

    /// The "Safety first" checklist states only true, backend-verified
    /// guarantees.
    #[test]
    fn safety_first_checklist_is_visible() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Safety first"));
        assert!(rendered_text_contains(
            &output,
            "Every converted file is fingerprint-verified before it counts as done"
        ));
    }

    /// The signal panel's status line is an honest projection of real page
    /// state, never a fabricated reading.
    #[test]
    fn dsk_signal_lines_reflect_real_state() {
        let mut state = OpticalConversionPageState::default();
        assert_eq!(
            dsk_signal_lines(&state, 0.0),
            ["FLOPPY POWER".to_string(), "IDLE".to_string()]
        );
        let directory = tempfile::tempdir().unwrap();
        state = ready_candidate_state(directory.path());
        assert_eq!(
            dsk_signal_lines(&state, 1.0),
            ["FLOPPY POWER".to_string(), "SCANNED 100%".to_string()]
        );
        state.confirm = true;
        assert_eq!(
            dsk_signal_lines(&state, 1.0),
            ["FLOPPY POWER".to_string(), "READY TO CONVERT".to_string()]
        );
    }

    /// No duplicate "Disc Conversion" heading is introduced by the hero.
    #[test]
    fn no_duplicate_page_title_is_rendered() {
        fn count_occurrences(shape: &egui::Shape, needle: &str, count: &mut usize) {
            match shape {
                egui::Shape::Text(text_shape) => {
                    if text_shape.galley.text() == needle {
                        *count += 1;
                    }
                }
                egui::Shape::Vec(nested) => {
                    for s in nested {
                        count_occurrences(s, needle, count);
                    }
                }
                _ => {}
            }
        }
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        let mut count = 0;
        for clipped in &output.shapes {
            count_occurrences(&clipped.shape, "Disc Conversion", &mut count);
        }
        assert_eq!(count, 1, "the accessible native title appears once");
    }

    #[test]
    fn approved_disc_conversion_art_caches_texture() {
        let decoded = image::load_from_memory(DISC_CONVERSION_HERO_PNG)
            .expect("approved Disc Conversion hero asset");
        assert_eq!((decoded.width(), decoded.height()), (1916, 821));

        let context = egui::Context::default();
        let mut state = OpticalConversionPageState::default();
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                assert!(show_disc_conversion_hero(ui, &mut state));
            });
        });
        assert!(state.hero_load_attempted);
        assert!(state.hero_texture.is_some());
    }

    #[test]
    fn poster_mode_keeps_live_conversion_capability_below_the_art() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(state.hero_texture.is_some());
        assert!(rendered_text_contains(&output, "CUE/BIN"));
        assert!(rendered_text_contains(&output, "CHD"));
        assert!(!rendered_text_contains(
            &output,
            "Review a safe conversion for a supported disc image."
        ));
    }

    #[test]
    fn native_conversion_hero_remains_available_as_fallback() {
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                show_disc_conversion_native_hero(ui, 0.0, &["FLOPPY POWER".into(), "IDLE".into()]);
            });
        });
        assert!(rendered_text_contains(&output, "Disc Conversion"));
    }

    /// `show_optical_conversion_page` still takes only the existing page
    /// state - no new backend/service call was added by this visual pass.
    #[test]
    fn show_page_signature_takes_only_existing_state() {
        fn _assert_signature(ui: &mut egui::Ui, state: &mut OpticalConversionPageState) {
            show_optical_conversion_page(ui, state);
        }
    }

    /// 15. No new conversion format is exposed as supported - CUE remains
    ///     the only recognised extension.
    #[test]
    fn no_new_conversion_format_is_exposed() {
        for extension in [
            "bin", "iso", "chd", "img", "gdi", "cdi", "nrg", "toc", "mds",
        ] {
            assert!(
                supported_capability_for_extension(Some(extension)).is_none(),
                "{extension} must not be presented as supported"
            );
        }
        let capability = supported_capability_for_extension(Some("cue")).unwrap();
        assert_eq!(capability.source_format, "CUE/BIN");
        assert_eq!(capability.target_format, "CHD");
    }

    fn psp_fixture(dir: &Path) -> PathBuf {
        let source = dir.join("PSP game with spaces.iso");
        std::fs::write(
            &source,
            vec![0x5au8; archivefs_core::psp_reversible_shrink::CSO_BLOCK_SIZE * 2],
        )
        .unwrap();
        source
    }

    #[test]
    fn psp_reversible_shrink_card_is_present_and_advanced_details_are_collapsed() {
        let mut state = OpticalConversionPageState::default();
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "Other supported conversions"
        ));
        assert!(!rendered_text_contains(&output, "PSP ISO -> CSO"));
        assert!(!rendered_text_contains(&output, "Original SHA-256:"));
    }

    #[test]
    fn psp_conversion_uses_player_facing_copy() {
        let context = egui::Context::default();
        let mut state = PspShrinkPageState::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show_psp_shrink_card(ui, &mut state));
        });
        assert!(rendered_text_contains(
            &output,
            "PSP software that supports this format"
        ));
        assert!(rendered_text_contains(
            &output,
            "original ISO is never deleted, replaced, or modified"
        ));
        assert!(!rendered_text_contains(&output, "codec"));
    }

    #[test]
    fn selected_media_summary_is_readable_and_keeps_path_advanced() {
        let mut state = OpticalConversionPageState::default();
        state.set_selected_context(Some(SelectedConversionContext {
            path: PathBuf::from("/library/Game Disc.cue"),
            platform: Some("PlayStation".into()),
        }));
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Game Disc.cue"));
        assert!(rendered_text_contains(&output, "Current format: CUE/BIN"));
        assert!(rendered_text_contains(&output, "Platform: PlayStation"));
        assert!(!rendered_text_contains(&output, "/library/Game Disc.cue"));
    }

    #[test]
    fn candidate_requires_explicit_preview_before_ready_to_convert() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.selected = Some(0);
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Plan summary"));
        assert!(rendered_text_contains(&output, "Ready to preview"));
        assert!(!rendered_text_contains(&output, "Ready to convert"));
        assert!(!rendered_text_contains(&output, "Confirm and convert"));
    }

    #[test]
    fn multi_data_track_blocker_is_explained_without_raw_enum() {
        let mut state = OpticalConversionPageState::default();
        state.candidates.push(Candidate {
            path: PathBuf::from("/library/Multi Track.cue"),
            plan: None,
            error: Some(ChdConversionError::InvalidSource(
                "multiple data tracks".into(),
            )),
        });
        let output = render(&mut state);
        assert!(rendered_text_contains(
            &output,
            "multi-track or unsupported track layout"
        ));
        assert!(!rendered_text_contains(&output, "InvalidSource"));
        assert!(rendered_text_contains(&output, "Technical details"));
    }

    #[test]
    fn stored_pregap_refusal_is_explained_as_not_preserved_and_never_lossless() {
        let mut state = OpticalConversionPageState::default();
        state.candidates.push(Candidate {
            path: PathBuf::from("/library/Pregap.cue"),
            plan: None,
            error: Some(ChdConversionError::InvalidSource(
                "line 4 is outside the verified layout [layout preservation: Track 2 has 00:00:02 of source-backed pregap (INDEX 00); the converter does not carry it, so converting would drop it.]"
                    .into(),
            )),
        });
        let output = render(&mut state);
        assert!(rendered_text_contains(&output, "Not preserved exactly"));
        assert!(rendered_text_contains(
            &output,
            "source-backed pregap (INDEX 00)"
        ));
        assert!(rendered_text_contains(&output, "Conversion is blocked"));
        assert!(!rendered_text_contains(&output, "Lossless"));
    }

    #[test]
    fn unsupported_layout_and_unavailable_tool_have_distinct_readiness() {
        let unsupported = Candidate {
            path: PathBuf::from("Unsupported.cue"),
            plan: None,
            error: Some(ChdConversionError::InvalidSource("MODE2 track".into())),
        };
        let unavailable = Candidate {
            path: PathBuf::from("Ready.cue"),
            plan: None,
            error: Some(ChdConversionError::ChdmanUnavailable(
                "missing reviewed tool".into(),
            )),
        };
        assert_eq!(candidate_bucket(&unsupported), CandidateBucket::Unsupported);
        assert_eq!(candidate_bucket(&unavailable), CandidateBucket::NeedsReview);
        assert_eq!(
            conversion_blocker_label(unavailable.error.as_ref().unwrap()),
            "Conversion tool unavailable"
        );
        assert!(
            conversion_blocker_reason(unavailable.error.as_ref().unwrap())
                .contains("cannot apply this conversion")
        );
    }

    #[test]
    fn repeated_candidate_widgets_have_stable_semantic_ids() {
        let first = PathBuf::from("/games/First.cue");
        let same = first.clone();
        let other = PathBuf::from("/games/Second.cue");
        assert_eq!(
            egui::Id::new(("conversion-candidate", &first)),
            egui::Id::new(("conversion-candidate", &same))
        );
        assert_ne!(
            egui::Id::new(("conversion-candidate", &first)),
            egui::Id::new(("conversion-candidate", &other))
        );
    }

    #[test]
    fn painting_does_not_advance_conversion_or_confirmation_state() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = ready_candidate_state(directory.path());
        state.selected = Some(0);
        let before = (
            state.selected,
            state.previewed,
            state.confirm,
            state.result.is_some(),
            state.conversion_failure.is_some(),
        );
        let _ = render(&mut state);
        assert_eq!(
            before,
            (
                state.selected,
                state.previewed,
                state.confirm,
                state.result.is_some(),
                state.conversion_failure.is_some(),
            )
        );
    }

    /// A scratch placement: diagnostics under the private temp root, the
    /// fixture folder configured as a game source. Never the real config.
    fn psp_scratch(directory: &Path) -> (PathBuf, PathBuf, DiagnosticsPlacement) {
        let root = std::fs::canonicalize(directory).unwrap();
        let games = root.join("games");
        let out = root.join("out");
        std::fs::create_dir(&games).unwrap();
        std::fs::create_dir(&out).unwrap();
        let diagnostics = root.join("diagnostics");
        std::fs::create_dir(&diagnostics).unwrap();
        // Private, as the diagnostics guard requires (umask may leave it
        // group-writable).
        std::fs::set_permissions(
            &diagnostics,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let placement = DiagnosticsPlacement {
            source_folders: vec![games.clone()],
            configured_dirs: vec![diagnostics],
            data_dir: None,
            allow_mount_root: false,
        };
        (psp_fixture(&games), out.join("result.cso"), placement)
    }

    fn psp_state(source: &Path, output: &Path) -> PspShrinkPageState {
        let mut state = PspShrinkPageState {
            source_draft: source.display().to_string(),
            output_draft: output.display().to_string(),
            ..Default::default()
        };
        state.inspect();
        state
    }

    #[test]
    fn psp_conversion_reports_four_separate_results_when_maxcso_is_installed() {
        let validator = match IndependentCsoValidator::locate() {
            Ok(validator) => validator,
            Err(error) => {
                eprintln!("SKIPPED: {error}");
                return;
            }
        };
        let directory = tempfile::tempdir().unwrap();
        let (source, output, placement) = psp_scratch(directory.path());
        let before = std::fs::read(&source).unwrap();
        let mut state = psp_state(&source, &output);
        state.convert_with(Ok(validator), Ok(placement));
        assert!(state.error.is_none(), "{:?}", state.error);
        let checks = &state.result.as_ref().unwrap().checks;
        assert!(checks.format_valid);
        assert_eq!(
            checks.emuwiz_restored_sha256,
            checks.independent_restored_sha256
        );
        assert_eq!(
            checks.emulator_compatibility,
            EmulatorCompatibility::NotTested
        );
        assert_eq!(std::fs::read(&source).unwrap(), before);
        let context = egui::Context::default();
        let rendered = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show_psp_shrink_card(ui, &mut state));
        });
        assert!(rendered_text_contains(&rendered, "Independent check:"));
        assert!(rendered_text_contains(
            &rendered,
            "Emulator compatibility: not tested"
        ));
    }

    #[test]
    fn psp_conversion_is_refused_without_an_independent_validator() {
        let directory = tempfile::tempdir().unwrap();
        let (source, output, placement) = psp_scratch(directory.path());
        let mut state = psp_state(&source, &output);
        state.convert_with(
            IndependentCsoValidator::maxcso_at(Path::new("/nonexistent/maxcso")),
            Ok(placement),
        );
        let error = state.error.as_deref().unwrap();
        assert!(error.contains("independent validator"), "{error}");
        assert!(error.contains("Nothing was written"), "{error}");
        assert!(state.result.is_none());
        assert!(!output.exists());
        assert!(
            !directory
                .path()
                .join("diagnostics")
                .join("psp-cso")
                .exists()
        );
    }

    #[test]
    fn psp_conversion_is_refused_when_the_game_folders_cannot_be_read() {
        let directory = tempfile::tempdir().unwrap();
        let (source, output, _) = psp_scratch(directory.path());
        let mut state = psp_state(&source, &output);
        state.convert_with(
            IndependentCsoValidator::maxcso_at(Path::new("/nonexistent/maxcso")),
            Err("no configuration".into()),
        );
        // The configuration is checked first, so this reaches the
        // configuration branch even though no validator exists either (the
        // missing-validator refusal has its own test with a valid placement).
        let error = state.error.as_deref().unwrap();
        assert!(
            error.contains("could not read the configured game folders"),
            "{error}"
        );
        assert!(error.contains("no configuration"), "{error}");
        assert!(error.contains("Nothing was written"), "{error}");
        assert!(!error.contains("independent validator"), "{error}");
        assert!(state.result.is_none());
        assert!(!output.exists());
    }

    #[test]
    fn psp_existing_output_is_refused_without_touching_source() {
        let directory = tempfile::tempdir().unwrap();
        let (source, output, placement) = psp_scratch(directory.path());
        std::fs::write(&output, b"keep this output").unwrap();
        let before = std::fs::read(&source).unwrap();
        let mut state = psp_state(&source, &output);
        state.convert_with(
            IndependentCsoValidator::maxcso_at(Path::new("/nonexistent/maxcso")),
            Ok(placement),
        );
        assert!(state.result.is_none());
        assert!(
            state
                .error
                .as_deref()
                .unwrap()
                .contains("will not overwrite")
        );
        assert_eq!(std::fs::read(&source).unwrap(), before);
        assert_eq!(std::fs::read(&output).unwrap(), b"keep this output");
    }

    #[test]
    fn hero_actions_always_report_a_visible_outcome() {
        let mut state = OpticalConversionPageState::default();
        assert_eq!(
            hero_scan_hint(&state, "Choose a source folder first."),
            "Choose a source folder first."
        );
        state.source_root_draft = "/does/not/exist".into();
        state.scan();
        assert!(hero_scan_hint(&state, "x").contains("could not be scanned"));
        let directory = tempfile::tempdir().unwrap();
        state.source_root_draft = directory.path().display().to_string();
        state.scan();
        assert!(hero_scan_hint(&state, "x").contains("No CUE/BIN disc sets"));
        source(directory.path());
        state.scan();
        assert!(hero_scan_hint(&state, "x").contains("Found 1 CUE/BIN disc set"));
    }

    #[test]
    fn hero_hint_is_rendered_under_the_hero_and_scan_does_not_mutate_sources() {
        let directory = tempfile::tempdir().unwrap();
        let cue = source(directory.path());
        let before = std::fs::read(&cue).unwrap();
        let mut state = OpticalConversionPageState {
            hero_hint: Some("Find your disc sets first, then pick one.".into()),
            ..Default::default()
        };
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                show_optical_conversion_page(ui, &mut state);
            });
        });
        let mut texts = Vec::new();
        fn gather(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.text().to_string()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| gather(shape, out)),
                _ => {}
            }
        }
        for shape in &output.shapes {
            gather(&shape.shape, &mut texts);
        }
        assert!(
            texts
                .iter()
                .any(|value| value.contains("Find your disc sets first"))
        );
        assert_eq!(std::fs::read(&cue).unwrap(), before);
    }
}
