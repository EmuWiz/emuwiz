//! GUI-v2 presentation for the local-first bezel/decorations resolver.
//!
//! RetroArch apply is limited to the settings of the RetroArch install Play
//! selected for the game and uses the core shared transaction/history
//! executor for all mutation.

use crate::launch_readiness_page::RetroArchBezelLaunch;
use crate::ui::components::{StatusTone, banner, technical_details};
use archivefs_core::bezel_apply::BezelPlanRefusal;
use archivefs_core::bezel_apply::{
    BezelApplyPlan, BezelApplyRequest, BezelApplyStatus, BezelPlanError,
};
use archivefs_core::bezel_decorations::{
    BezelMatchContext, DecorationAsset, DecorationEmulatorSupport, DecorationEvidence,
    DecorationInGameDisplay, DecorationResolution, DecorationScope, DecorationSource,
    DecorationTarget, LocalBezelCatalogue, LocalBezelConfig, LocalBezelFileStatus,
    LocalBezelImageInfo, decoration_emulator_support, discover_local_bezel_catalogue,
    load_local_bezel_config, local_bezel_file_status, resolve_decoration,
    resolve_local_bezel_preview, save_local_bezel_config,
};
use archivefs_core::launch::RetroArchLaunchRequest;
use archivefs_core::patch_manager::{
    RetroArchBezelApplyOptions, apply_retroarch_bezel_plan_reported, default_shared_backup_root,
    default_shared_history_root, prepare_retroarch_bezel_plan,
};
use archivefs_core::patch_manager::{
    SharedApplyEntry, SharedApplyOutcome, SharedApplyResult, SharedApplyStatus,
    SharedRollbackPermissions,
};
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{SystemTime, UNIX_EPOCH};

type DiscoveryResult = Result<(LocalBezelConfig, LocalBezelCatalogue), String>;

/// Folder scans decode every candidate image, so they run off the UI thread
/// and only start once the panel is first shown.
#[derive(Default)]
enum Discovery {
    #[default]
    NotStarted,
    Running(Receiver<DiscoveryResult>),
    Done,
}

pub(super) struct BezelPanelState {
    pub selected_game: Option<String>,
    pub selected_platform: Option<String>,
    pub target: DecorationTarget,
    pub candidates: Vec<DecorationAsset>,
    pub resolution: DecorationResolution,
    pub config: LocalBezelConfig,
    pub catalogue: LocalBezelCatalogue,
    preview_id: Option<String>,
    preview_texture: Option<egui::TextureHandle>,
    preview_error: Option<String>,
    apply_plan: Option<BezelApplyPlan>,
    apply_error: Option<BezelPlanError>,
    apply_result: Option<ApplyOutcome>,
    apply_confirmation: bool,
    /// Separate consent to change files that already exist (a user's
    /// per-game override or a previous overlay). Never inferred.
    replacement_confirmation: bool,
    retroarch_config_path: Option<PathBuf>,
    retroarch_overlay_root: Option<PathBuf>,
    unavailable: Vec<(DecorationAsset, LocalBezelFileStatus)>,
    support: DecorationEmulatorSupport,
    discovery: Discovery,
    preview_job: Option<(String, Receiver<Result<egui::ColorImage, String>>)>,
    /// A candidate the user chose to look at; never changes the resolver's
    /// selection or what Apply uses.
    inspected_id: Option<String>,
    stale_notice: Option<String>,
    /// The single-file RetroArch launch Play would start for this game, or
    /// why there is none. Apply never guesses past an `Err`.
    launch_request: Result<RetroArchLaunchRequest, String>,
    identity_job: Option<Receiver<Result<RetroArchBezelLaunch, String>>>,
}

impl Default for BezelPanelState {
    fn default() -> Self {
        let target = DecorationTarget {
            emulator: "retroarch".into(),
            core: None,
        };
        let resolution = resolve_decoration(Vec::new(), target.clone());
        Self {
            support: decoration_emulator_support(&target),
            selected_game: None,
            selected_platform: None,
            target,
            candidates: resolution.candidates.clone(),
            resolution,
            config: LocalBezelConfig::default().bounded(),
            catalogue: LocalBezelCatalogue::default(),
            preview_id: None,
            preview_texture: None,
            preview_error: None,
            apply_plan: None,
            apply_error: None,
            apply_result: None,
            apply_confirmation: false,
            replacement_confirmation: false,
            retroarch_config_path: None,
            retroarch_overlay_root: None,
            unavailable: Vec::new(),
            discovery: Discovery::NotStarted,
            preview_job: None,
            inspected_id: None,
            stale_notice: None,
            launch_request: Err("EmuWiz has not checked how this game launches yet.".into()),
            identity_job: None,
        }
    }
}

impl BezelPanelState {
    /// Re-resolve after a local cache/import refresh.  The GUI never changes
    /// provider data while doing this.
    pub(super) fn resolve(&mut self) {
        self.support = decoration_emulator_support(&self.target);
        if self.catalogue.assets.is_empty() && !self.candidates.is_empty() {
            self.resolution = resolve_decoration(self.candidates.clone(), self.target.clone());
            return;
        }
        let context = BezelMatchContext {
            game_title: self.selected_game.clone(),
            platform: self.selected_platform.clone(),
            ..BezelMatchContext::default()
        };
        let preview = resolve_local_bezel_preview(&self.catalogue, &context, &self.target);
        self.resolution = preview.resolution;
        self.unavailable = preview.unavailable;
        self.candidates = self.resolution.candidates.clone();
        if let Some(id) = self.inspected_id.take() {
            if self.candidates.iter().any(|candidate| candidate.id == id) {
                self.inspected_id = Some(id);
            } else {
                self.stale_notice = Some(format!(
                    "The image you were looking at ({id}) is no longer a usable candidate, so the resolved choice is shown instead."
                ));
            }
        }
        self.preview_id = None;
        self.preview_job = None;
        self.preview_texture = None;
        self.preview_error = None;
        self.apply_plan = None;
        self.apply_error = None;
        self.apply_result = None;
        self.apply_confirmation = false;
        self.replacement_confirmation = false;
    }

    /// Called every frame by the Artwork page; only a real change of game
    /// re-resolves, so previews, reviewed plans and apply results survive.
    pub(super) fn set_game(&mut self, title: &str, platform: &str) {
        if self.selected_game.as_deref() == Some(title)
            && self.selected_platform.as_deref() == Some(platform)
        {
            return;
        }
        self.inspected_id = None;
        self.stale_notice = None;
        self.selected_game = Some(title.to_string());
        self.selected_platform = Some(platform.to_string());
        self.resolve();
    }

    pub(super) fn set_retroarch_scope(
        &mut self,
        config: Option<PathBuf>,
        overlays: Option<PathBuf>,
        core: Option<String>,
    ) {
        if self.retroarch_config_path == config
            && self.retroarch_overlay_root == overlays
            && self.target.core == core
        {
            return;
        }
        self.retroarch_config_path = config;
        self.retroarch_overlay_root = overlays;
        self.target.core = core;
        self.resolve();
    }

    fn refresh_catalogue(&mut self, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = load_local_bezel_config().map(|config| {
                let config = config.bounded();
                let catalogue = discover_local_bezel_catalogue(&config);
                (config, catalogue)
            });
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        self.discovery = Discovery::Running(receiver);
    }

    fn poll_discovery(&mut self) {
        let Discovery::Running(receiver) = &self.discovery else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("the local bezel scan stopped before finishing".into())
            }
        };
        self.discovery = Discovery::Done;
        match result {
            Ok((config, catalogue)) => {
                self.config = config;
                self.catalogue = catalogue;
            }
            Err(error) => {
                self.catalogue = LocalBezelCatalogue {
                    warnings: vec![error],
                    ..LocalBezelCatalogue::default()
                };
            }
        }
        self.resolve();
    }

    fn add_root(&mut self, ctx: &egui::Context, root: PathBuf) {
        self.config.roots.push(root);
        self.config = self.config.clone().bounded();
        if let Err(error) = save_local_bezel_config(&self.config) {
            self.catalogue.warnings.push(error);
        }
        self.refresh_catalogue(ctx);
    }

    /// The asset shown in the picture: the user's inspected candidate when it
    /// is still a candidate, otherwise the resolver's selection.
    fn previewed_asset(&self) -> Option<DecorationAsset> {
        self.inspected_id
            .as_ref()
            .and_then(|id| {
                self.resolution
                    .candidates
                    .iter()
                    .find(|asset| &asset.id == id)
            })
            .or(self.resolution.selected.as_ref())
            .cloned()
    }

    /// Decoding runs on a worker; the thumbnail loader bounds source bytes,
    /// dimensions and output size. Results for an asset no longer being
    /// previewed are dropped.
    fn ensure_preview(&mut self, ctx: &egui::Context, asset: &DecorationAsset) {
        self.poll_preview(ctx);
        if self.preview_id.as_deref() == Some(asset.id.as_str()) {
            return;
        }
        self.preview_id = Some(asset.id.clone());
        self.preview_texture = None;
        self.preview_error = None;
        self.preview_job = None;
        let (DecorationSource::LocalPack { path } | DecorationSource::UserOverride { path }) =
            &asset.source
        else {
            self.preview_error = Some("This provider does not expose a local preview.".into());
            return;
        };
        let status = local_bezel_file_status(asset);
        if status != LocalBezelFileStatus::Available {
            self.preview_error = Some(format!("{path}: {}", status.label()));
            return;
        }
        let path = PathBuf::from(path);
        let Ok(cache) = super::thumbnail::cache_root() else {
            self.preview_error = Some("The preview cache is unavailable.".into());
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let worker_ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = super::thumbnail::load_local(&path, &cache).map(|pixels| pixels.image);
            let _ = sender.send(result);
            worker_ctx.request_repaint();
        });
        self.preview_job = Some((asset.id.clone(), receiver));
    }

    fn poll_preview(&mut self, ctx: &egui::Context) {
        let Some((id, receiver)) = &self.preview_job else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("The preview stopped before finishing. Refresh to try again.".into())
            }
        };
        let id = id.clone();
        self.preview_job = None;
        if self.preview_id.as_deref() != Some(id.as_str()) {
            return;
        }
        match result {
            Ok(image) => {
                self.preview_texture = Some(ctx.load_texture(
                    format!("bezel-preview-{id}"),
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
            Err(error) => self.preview_error = Some(error),
        }
    }

    pub(super) fn apply_supported(&self) -> bool {
        self.apply_plan
            .as_ref()
            .is_some_and(|plan| plan.status == BezelApplyStatus::Ready)
    }

    /// Called every frame by the Artwork page with the launch Play would use.
    /// A different launch invalidates any reviewed plan.
    pub(super) fn set_launch_request(&mut self, request: Result<RetroArchLaunchRequest, String>) {
        if self.launch_request == request {
            return;
        }
        self.launch_request = request;
        self.identity_job = None;
        self.apply_plan = None;
        self.apply_error = None;
        self.apply_confirmation = false;
        self.replacement_confirmation = false;
    }

    /// Planning needs what RetroArch will actually load: the launch preflight
    /// and the core's probed library name, gathered on a worker because the
    /// probe starts a child process.
    fn preview_apply(&mut self, ctx: &egui::Context) {
        self.apply_plan = None;
        self.apply_error = None;
        self.apply_result = None;
        self.apply_confirmation = false;
        self.replacement_confirmation = false;
        self.identity_job = None;
        let request = match &self.launch_request {
            Ok(request) => request.clone(),
            Err(detail) => {
                self.apply_error = Some(BezelPlanError {
                    refusal: BezelPlanRefusal::RetroArchLaunchIdentityUnknown,
                    path: None,
                    detail: detail.clone(),
                });
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        let worker_ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(crate::launch_readiness_page::retroarch_bezel_identity(
                &request,
            ));
            worker_ctx.request_repaint();
        });
        self.identity_job = Some(receiver);
    }

    fn poll_identity(&mut self) {
        let Some(receiver) = &self.identity_job else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("The launch check stopped before finishing. Preview again.".into())
            }
        };
        self.identity_job = None;
        match result {
            Ok(launch) => self.plan_with_launch(launch),
            Err(detail) => {
                self.apply_error = Some(BezelPlanError {
                    refusal: BezelPlanRefusal::RetroArchLaunchIdentityUnknown,
                    path: None,
                    detail,
                });
            }
        }
    }

    /// Plans against the RetroArch profile Play selected for this game, not
    /// the panel's own discovery, which has no answer when several RetroArch
    /// installs exist.
    fn plan_with_launch(&mut self, launch: RetroArchBezelLaunch) {
        let Some(asset) = self.resolution.selected.clone() else {
            self.apply_error = Some(BezelPlanError {
                refusal: archivefs_core::bezel_apply::BezelPlanRefusal::InvalidIdentity,
                path: None,
                detail: "a resolved bezel asset is required before planning apply".into(),
            });
            return;
        };
        let Some(image) = self.catalogue.images.get(&asset.id).cloned() else {
            self.apply_error = Some(BezelPlanError {
                refusal: archivefs_core::bezel_apply::BezelPlanRefusal::MissingSourceAsset,
                path: None,
                detail:
                    "the selected local bezel image is not available in the validated catalogue"
                        .into(),
            });
            return;
        };
        let identity = match &asset.evidence {
            DecorationEvidence::VerifiedIdentity { identity }
            | DecorationEvidence::CanonicalDatIdentity { identity } => identity.clone(),
            _ => self.selected_game.clone().unwrap_or_default(),
        };
        let request = BezelApplyRequest {
            source_asset: asset,
            source_image: image,
            resolved_identity: identity,
            platform: self.selected_platform.clone().unwrap_or_default(),
            emulator: self.target.emulator.clone(),
            core: Some(launch.identity.core_library_name.clone()),
            approved_roots: self
                .config
                .roots
                .iter()
                .cloned()
                .chain(launch.config.parent().map(PathBuf::from))
                .collect(),
            config_path: Some(launch.config),
            overlay_root: Some(launch.overlays),
            retroarch_launch: Some(launch.identity),
        };
        match prepare_retroarch_bezel_plan(&request) {
            Ok(plan) => self.apply_plan = Some(plan),
            Err(error) => self.apply_error = Some(error),
        }
    }

    fn apply(&mut self) {
        let Some(plan) = self.apply_plan.as_ref() else {
            return;
        };
        let replacement_approved = self.replacement_confirmation && plan_changes_existing(plan);
        // One click, one attempt: a repeat needs a fresh review.
        self.apply_confirmation = false;
        self.replacement_confirmation = false;
        let history = match default_shared_history_root() {
            Ok(path) => path,
            Err(error) => {
                self.apply_result = Some(ApplyOutcome::refused(format!("{error:?}")));
                return;
            }
        };
        let backup = match default_shared_backup_root() {
            Ok(path) => path,
            Err(error) => {
                self.apply_result = Some(ApplyOutcome::refused(format!("{error:?}")));
                return;
            }
        };
        let operation_id = archivefs_core::patch_manager::generate_shared_operation_id();
        match apply_retroarch_bezel_plan_reported(
            plan,
            &RetroArchBezelApplyOptions {
                general_approved: true,
                replacement_approved,
                operation_id,
                timestamp_unix_seconds: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_secs()),
                history_root: history,
                backup_root: backup,
            },
        ) {
            Ok(report) => self.apply_result = Some(ApplyOutcome::from_report(&report)),
            Err(error) => self.apply_result = Some(ApplyOutcome::refused(error.to_string())),
        }
    }
}

/// User-facing result of an apply attempt. The headline is plain language;
/// the raw status/refusal text lives only in `technical` (Details).
#[derive(Clone, Debug, PartialEq)]
struct ApplyOutcome {
    tone: StatusTone,
    headline: &'static str,
    detail: &'static str,
    undo_available: bool,
    technical: String,
    /// Per-file notes from the journal, such as permissions not kept.
    warnings: Vec<String>,
    /// Everything this Apply did was rolled back: there is nothing to undo.
    nothing_remains: bool,
}

impl ApplyOutcome {
    fn refused(technical: String) -> Self {
        Self {
            tone: StatusTone::Blocked,
            headline: "Apply refused",
            detail: "Nothing has changed.",
            undo_available: false,
            technical,
            warnings: Vec::new(),
            nothing_remains: true,
        }
    }

    /// The final state after the core's automatic rollback, not what the
    /// Apply attempted: a fully rolled-back Apply is a refusal with nothing
    /// to undo, and Undo is offered only when a fresh preview can run it.
    fn from_report(report: &archivefs_core::patch_manager::RetroArchBezelApplyReport) -> Self {
        use archivefs_core::patch_manager::BezelAutomaticRollback as R;
        let mut outcome = Self::from_result(&report.result, report.automatic_rollback);
        match report.automatic_rollback {
            R::NotNeeded => {}
            R::Completed => {
                outcome.tone = StatusTone::Blocked;
                outcome.headline = "Apply refused";
                outcome.detail = "EmuWiz could not finish this bezel change, so it undid the part it had made. No changes remain.";
                outcome.undo_available = false;
                outcome.nothing_remains = true;
            }
            R::Incomplete { undo_available } => {
                outcome.tone = StatusTone::Warning;
                outcome.headline = "Bezel only partly applied";
                outcome.detail = "Some changes remain and EmuWiz could not undo them automatically. Review History before retrying.";
                outcome.undo_available = undo_available && report.result.journal_path.is_some();
            }
        }
        // A retained backup is never hidden, whatever the outcome.
        outcome.warnings.extend(
            report
                .result
                .journal
                .entries
                .iter()
                .filter_map(|entry| entry.backup_path.as_ref())
                .map(|path| format!("A backup of the original file is kept at {}.", path.display)),
        );
        outcome.technical = format!(
            "{}; automatic rollback: {:?}",
            outcome.technical, report.automatic_rollback
        );
        outcome
    }

    fn from_result(
        result: &SharedApplyResult,
        automatic_rollback: archivefs_core::patch_manager::BezelAutomaticRollback,
    ) -> Self {
        let journal = result
            .journal_path
            .as_ref()
            .map_or_else(|| "not written".into(), |path| path.display().to_string());
        let technical = format!("{:?}; history journal: {journal}", result.journal.status);
        // Undo is only real when a history journal was persisted for a run
        // that actually wrote something.
        let (tone, headline, detail, wrote) = apply_status_text(result.journal.status);
        Self {
            tone,
            headline,
            detail,
            undo_available: wrote && result.journal_path.is_some(),
            nothing_remains: !wrote,
            technical,
            warnings: result
                .journal
                .entries
                .iter()
                .flat_map(|entry| {
                    warning_lines(entry, automatic_rollback)
                        .into_iter()
                        .chain(entry.failures.iter().map(|failure| failure.detail.clone()))
                })
                .collect(),
        }
    }
}

/// An entry's warnings, worded for what its outcome and the automatic rollback
/// record. The engine writes a warning before it writes the file, and the
/// Apply journal is not updated by a rollback, so neither proves the warning
/// still describes the file.
///
/// A completed rollback restores only `ReplacedExisting` entries and passes
/// over unfinished ones, so `Completed` says nothing about an unfinished file.
fn warning_lines(
    entry: &SharedApplyEntry,
    automatic_rollback: archivefs_core::patch_manager::BezelAutomaticRollback,
) -> Vec<String> {
    use archivefs_core::patch_manager::BezelAutomaticRollback as R;
    let path = &entry.plan_entry.destination_relative_path.display;
    if entry.warnings.is_empty() {
        return Vec::new();
    }
    if entry.outcome == SharedApplyOutcome::ReplacedExisting && automatic_rollback == R::Completed {
        // The only engine warning is about the replacement's mode, so the
        // mode the rollback restores stands in for it.
        let permissions = SharedRollbackPermissions::for_recorded_mode(entry.destination_pre_mode);
        return vec![format!(
            "{path}: automatic rollback restored the original contents, so the replacement is gone. Permissions: {}.",
            permissions.summary()
        )];
    }
    let finished = matches!(
        entry.outcome,
        SharedApplyOutcome::InstalledNew | SharedApplyOutcome::ReplacedExisting
    );
    entry
        .warnings
        .iter()
        .map(|warning| match (finished, automatic_rollback) {
            (false, _) => format!(
                "{path}: {warning} (this file's Apply did not finish, so check it before relying on this)"
            ),
            (true, R::NotNeeded) => format!("{path}: {warning}"),
            (true, R::Completed) => {
                format!("{path}: {warning} (automatic rollback removed this file)")
            }
            (true, R::Incomplete { .. }) => format!(
                "{path}: {warning} (automatic rollback did not finish, so this file may be the original or the replacement; check it before relying on this)"
            ),
        })
        .collect()
}

/// Plain-language apply outcome for a finished shared-transaction journal:
/// tone, headline, detail, and whether anything was actually written.
/// `derive_status` only returns `Failed` when zero entries reached
/// `InstalledNew`/`ReplacedExisting`/`AlreadyInstalled`, so the `Failed`
/// detail states that provable fact rather than a general backup promise.
fn apply_status_text(status: SharedApplyStatus) -> (StatusTone, &'static str, &'static str, bool) {
    match status {
        SharedApplyStatus::Success => (
            StatusTone::Success,
            "Bezel applied",
            "The bezel configuration was written.",
            true,
        ),
        SharedApplyStatus::PartialFailure => (
            StatusTone::Warning,
            "Bezel only partly applied",
            "Some changes were made and some were not. Review the history before retrying.",
            true,
        ),
        SharedApplyStatus::Failed => (
            StatusTone::Blocked,
            "Apply failed",
            "The bezel could not be applied. Nothing was written, so your previous configuration was not changed.",
            false,
        ),
        SharedApplyStatus::DryRun => (
            StatusTone::Info,
            "Dry run only",
            "Nothing has changed.",
            false,
        ),
    }
}

fn refusal_label(refusal: &BezelPlanRefusal) -> &'static str {
    use BezelPlanRefusal::*;
    match refusal {
        MissingSourceAsset => "The bezel image is no longer available.",
        SourceSymlink => "The bezel image is a shortcut (symlink), which isn't allowed.",
        SourceOutsideApprovedRoot => "The bezel image is outside your approved bezel folders.",
        SourceTooLarge => "The bezel image is too large.",
        UnsupportedSource => "This kind of bezel image isn't supported.",
        InvalidIdentity => "No game was identified for this bezel.",
        InvalidViewport => "The bezel's screen cutout is not valid.",
        UnsupportedEmulator => "Applying bezels isn't supported for this emulator yet.",
        MissingRetroArchConfigPath => "RetroArch's config location was not found.",
        MissingRetroArchOverlayRoot => "RetroArch's overlay folder was not found.",
        DestinationOutsideApprovedRoot => "The destination is outside RetroArch's folders.",
        RetroArchConfigWriterMissing => "Writing RetroArch config is not available yet.",
        RetroArchCoreRequired => "Choose a RetroArch core first.",
        RetroArchConfigScopeInvalid => "The RetroArch config scope is not valid.",
        RetroArchOverlayOutsideConfigRoot => {
            "The overlay folder is outside RetroArch's config folder."
        }
        RetroArchUnsafeName => "The game or core name can't be used safely as a file name.",
        RetroArchDestinationUnsafe => "The destination isn't safe to write to.",
        RetroArchLaunchIdentityUnknown => {
            "EmuWiz can't confirm the exact game file and RetroArch core this game launches with, so it won't write a settings file RetroArch might never use."
        }
    }
}

fn show_apply_outcome(ui: &mut egui::Ui, outcome: &ApplyOutcome) {
    banner(ui, outcome.headline, outcome.detail, outcome.tone);
    for warning in &outcome.warnings {
        ui.label(warning);
    }
    ui.label(if outcome.undo_available {
        "Undo available"
    } else if outcome.nothing_remains {
        "Nothing to undo: no changes remain."
    } else {
        "Undo not available"
    });
    technical_details(ui, "bezel_apply_outcome_details", |ui| {
        ui.monospace(&outcome.technical);
    });
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut BezelPanelState) {
    ui.label("A bezel is a decorative border around the game screen. Preview a local image first; applying it changes the selected emulator's overlay settings, not the game.");

    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "Game: {}",
            state.selected_game.as_deref().unwrap_or("no game selected")
        ));
        ui.label(format!("Target: {}", state.target.emulator));
        if let Some(core) = &state.target.core {
            ui.label(format!("Core: {core}"));
        }
    });
    show_support(ui, &state.support);
    if matches!(state.discovery, Discovery::NotStarted) {
        state.refresh_catalogue(ui.ctx());
    }
    state.poll_discovery();
    let scanning = matches!(state.discovery, Discovery::Running(_));
    if ui
        .add_enabled(!scanning, egui::Button::new("Refresh local bezel preview"))
        .clicked()
    {
        state.refresh_catalogue(ui.ctx());
    }
    let pick_clicked = ui
        .add_enabled(!scanning, egui::Button::new("Add local bezel folder"))
        .clicked();
    if let Some(root) = crate::ui::picker::Dialog::new().pick_folder_if(ui.ctx(), pick_clicked) {
        state.add_root(ui.ctx(), root);
    }
    ui.collapsing("Local bezel folders", |ui| {
        if state.config.roots.is_empty() {
            ui.label("No local bezel folders configured.");
        } else {
            for root in &state.config.roots {
                ui.label(root.display().to_string());
            }
        }
        ui.small(format!(
            "Bounded discovery: depth {}, {} image assets",
            state.config.max_depth, state.config.max_assets
        ));
    });

    if scanning {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Scanning local bezel folders…");
        });
        return;
    }
    if let Some(notice) = &state.stale_notice {
        ui.label(notice);
    }
    let Some(selected) = state.resolution.selected.as_ref() else {
        ui.separator();
        ui.strong("No compatible local bezel is ready");
        ui.label(&state.resolution.reason);
        if state.catalogue.assets.is_empty() {
            ui.label("No local bezel assets found");
        }
        for warning in state.catalogue.warnings.iter().take(3) {
            ui.small(warning);
        }
        show_unavailable(ui, &state.unavailable);
        ui.label("There is no compatible image to apply. Add or check a local bezel folder, then refresh the preview. No emulator settings were changed by this check.");
        return;
    };

    ui.separator();
    ui.strong("Selected border image");
    crate::ui::components::technical_details(ui, "bezel_selection", |ui| {
        ui.label(format!("Asset: {}", selected.id));
        ui.label(format!("Precedence: {}", precedence_reason(selected)));
        ui.label(format!("Provider: {}", selected.provenance.provider));
        ui.label(format!("Reference: {}", selected.provenance.reference));
        ui.label(format!("Evidence: {}", evidence_label(&selected.evidence)));
    });
    if let DecorationSource::LocalPack { path } | DecorationSource::UserOverride { path } =
        &selected.source
    {
        ui.label(format!("Local asset: {path}"));
    }
    if let Some(info) = state.catalogue.images.get(&selected.id) {
        ui.label(format!(
            "Resolution: {}×{} ({})",
            info.width, info.height, info.format
        ));
    }
    if let Some(viewport) = selected.viewport.as_ref() {
        ui.label(format!(
            "Viewport / cutout: left {}, top {}, {}×{}",
            viewport.left, viewport.top, viewport.width, viewport.height
        ));
    } else {
        ui.label("Viewport / cutout: not supplied");
    }
    ui.label("Preview relationship: emulator viewport remains unchanged; no files are written.");

    let selected = selected.clone();
    let previewed = state.previewed_asset().unwrap_or_else(|| selected.clone());
    if previewed.id != selected.id {
        ui.label(format!(
            "Looking at alternate candidate {}. The resolver still selects {}, and Preview Apply uses that selection.",
            previewed.id, selected.id
        ));
        if ui.button("Show the resolved selection").clicked() {
            state.inspected_id = None;
        }
    }
    state.ensure_preview(ui.ctx(), &previewed);
    ui.group(|ui| match (&state.preview_texture, &state.preview_error) {
        (Some(texture), _) => paint_preview(
            ui,
            texture,
            &previewed,
            state.catalogue.images.get(&previewed.id),
        ),
        (_, Some(error)) => {
            ui.label("The border image could not be displayed. Check its location and use Refresh local bezel preview to try again. Previewing changes no emulator settings.");
            technical_details(ui, "bezel_image_error", |ui| { ui.label(error); });
        }
        (None, None) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading preview…");
            });
        }
    });

    let candidate_count = state.resolution.candidates.len();
    egui::CollapsingHeader::new(format!(
        "Candidates in precedence order ({candidate_count})"
    ))
    .id_salt("bezel_candidates")
    .show(ui, |ui| {
        ui.small(PRECEDENCE_RULE);
        for conflict in &state.resolution.conflicts {
            ui.colored_label(egui::Color32::YELLOW, format!("Conflict: {conflict}"));
        }
        let previewed_id = previewed.id.clone();
        for (rank, candidate) in state.resolution.candidates.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{}. {} · {} · {} · {}",
                    rank + 1,
                    precedence_reason(candidate),
                    evidence_label(&candidate.evidence),
                    candidate.provenance.provider,
                    candidate.id
                ));
                if let Some(info) = state.catalogue.images.get(&candidate.id) {
                    ui.small(format!("{}×{}", info.width, info.height));
                }
                if rank == 0 {
                    ui.small("selected");
                }
                if candidate.id == previewed_id {
                    ui.small("in preview");
                } else if ui.small_button("Look at this one").clicked() {
                    state.inspected_id = Some(candidate.id.clone());
                    state.stale_notice = None;
                }
            });
        }
        show_unavailable(ui, &state.unavailable);
    });

    ui.separator();
    state.poll_identity();
    let checking = state.identity_job.is_some();
    if ui
        .add_enabled(!checking, egui::Button::new("Preview Apply"))
        .clicked()
    {
        state.preview_apply(ui.ctx());
    }
    if checking {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Checking exactly how this game launches in RetroArch…");
        });
    }
    if let Some(error) = &state.apply_error {
        banner(
            ui,
            "Can't apply this bezel",
            &format!("{} Nothing has changed.", refusal_label(&error.refusal)),
            StatusTone::Blocked,
        );
        technical_details(ui, "bezel_plan_refusal_details", |ui| {
            ui.label(&error.detail);
            ui.monospace(format!("Refusal: {:?}", error.refusal));
            if let Some(path) = &error.path {
                ui.monospace(path.display().to_string());
            }
        });
    }
    if let Some(plan) = state.apply_plan.clone() {
        ui.collapsing("Planned changes", |ui| {
            ui.label(format!("Plan: {}", plan.plan_id));
            ui.label(format!("Source: {}", plan.source.path.display()));
            ui.label(format!("SHA-256: {}", plan.source.sha256));
            ui.label(format!("Target: {}", plan.target.emulator));
            if let Some(destination) = &plan.target.destination_root {
                ui.label(format!("Overlay destination: {}", destination.display()));
            }
            if let Some(entry) = plan.config_entries.first() {
                ui.label(format!(
                    "RetroArch reads this per-game override only when this exact file is launched normally with this core: {}. Cheat launches from EmuWiz use a temporary profile and ignore it.",
                    entry.path.display()
                ));
            }
            ui.label(format!("Files to change: {}", plan.files.len()));
            ui.label(format!("Config entries: {}", plan.config_entries.len()));
            for file in &plan.files {
                ui.monospace(format!(
                    "{}{}",
                    if file.exists { "change " } else { "create " },
                    file.path.display()
                ));
            }
            for conflict in &plan.conflicts {
                ui.colored_label(egui::Color32::YELLOW, format!("Conflict: {conflict}"));
            }
            for warning in &plan.warnings {
                ui.small(warning);
            }
            for refusal in &plan.refusals {
                ui.small(format!("Blocked: {}", refusal_label(refusal)));
            }
            ui.label("This changes only the reviewed overlay/configuration files listed above. Check the destination before confirming. Undo availability is shown below; do not remove its backup files.");
            if !state.apply_confirmation { ui.label("Apply stays unavailable until you confirm the reviewed plan."); }
            if !state.apply_supported() { ui.label("This plan cannot be applied safely. Review its conflicts and requirements, correct the setup, then preview again."); }
            ui.checkbox(
                &mut state.apply_confirmation,
                "I reviewed this plan and explicitly confirm it",
            );
            let needs_replacement = plan_changes_existing(&plan);
            if needs_replacement {
                ui.checkbox(
                    &mut state.replacement_confirmation,
                    "I also approve changing the existing files marked \"change\" above",
                );
            }
            if ui
                .add_enabled(
                    state.apply_confirmation
                        && (!needs_replacement || state.replacement_confirmation)
                        && state.apply_supported(),
                    egui::Button::new("Apply bezel configuration"),
                )
                .clicked()
            {
                state.apply();
            }
            // Nothing has been applied yet: describe Undo after Apply.
            ui.label(if plan.rollback.supported {
                "After Apply, Undo will be available in History."
            } else {
                "After Apply, Undo will not be available."
            });
            ui.small(&plan.rollback.reason);
        });
    }
    if let Some(result) = &state.apply_result {
        show_apply_outcome(ui, result);
        ui.label(format!(
            "Written configuration is not proof of in-game display. {}",
            in_game_text(&state.support.in_game_display)
        ));
    } else {
        ui.label("Status: preview only. Nothing on this panel has been applied.");
    }
    if state.apply_supported() {
        ui.label("Apply is available after confirmation.");
    } else {
        ui.label("Preview Apply is available; Apply uses the RetroArch settings this game launches with and needs explicit confirmation.");
    }
    ui.small(
        "Source artwork and ROMs are untouched; retroarch.cfg is never edited by this workflow.",
    );
}

/// Whether applying `plan` may change a file that already exists, which the
/// shared transaction only allows with separate replacement approval.
fn plan_changes_existing(plan: &BezelApplyPlan) -> bool {
    !plan.conflicts.is_empty() || plan.files.iter().any(|file| file.exists)
}

const PRECEDENCE_RULE: &str = "Order: user override, then local pack, then provider; within each, game-specific, then system, then default; then evidence (verified identity, DAT identity, user mapping, platform, filename hint).";

fn in_game_text(display: &DecorationInGameDisplay) -> String {
    match display {
        DecorationInGameDisplay::Unconfirmed { reason } => {
            format!("In-game display: not confirmed. {reason}")
        }
        DecorationInGameDisplay::NotSupported { reason } => {
            format!("In-game display: not supported. {reason}")
        }
    }
}

fn show_support(ui: &mut egui::Ui, support: &DecorationEmulatorSupport) {
    ui.group(|ui| {
        ui.strong(format!("Emulator support: {}", support.emulator));
        ui.label(if support.local_preview {
            "Local image preview: available (read-only)"
        } else {
            "Local image preview: not available"
        });
        ui.label(if support.reviewed_apply {
            "Reviewed apply: available after explicit confirmation, with backup and Undo"
        } else {
            "Reviewed apply: not available for this emulator"
        });
        ui.label(in_game_text(&support.in_game_display));
    });
}

fn show_unavailable(ui: &mut egui::Ui, unavailable: &[(DecorationAsset, LocalBezelFileStatus)]) {
    if unavailable.is_empty() {
        return;
    }
    ui.strong(format!(
        "Skipped matching images ({}). Refresh after fixing them.",
        unavailable.len()
    ));
    for (asset, status) in unavailable {
        ui.small(format!("{} · {}", asset.id, status.label()));
    }
}

fn paint_preview(
    ui: &mut egui::Ui,
    texture: &egui::TextureHandle,
    asset: &DecorationAsset,
    info: Option<&LocalBezelImageInfo>,
) {
    let outer_size = egui::vec2(ui.available_width().min(560.0), 320.0);
    let (outer, _) = ui.allocate_exact_size(outer_size, egui::Sense::hover());
    let texture_size = texture.size_vec2();
    let scale = (outer.width() / texture_size.x).min(outer.height() / texture_size.y);
    let image_size = texture_size * scale;
    let image_rect = egui::Rect::from_center_size(outer.center(), image_size);
    ui.painter().image(
        texture.id(),
        image_rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    if let (Some(viewport), Some(info)) = (asset.viewport.as_ref(), info) {
        let x = image_rect.left() + image_rect.width() * viewport.left as f32 / info.width as f32;
        let y = image_rect.top() + image_rect.height() * viewport.top as f32 / info.height as f32;
        let right = image_rect.left()
            + image_rect.width() * viewport.left.saturating_add(viewport.width) as f32
                / info.width as f32;
        let bottom = image_rect.top()
            + image_rect.height() * viewport.top.saturating_add(viewport.height) as f32
                / info.height as f32;
        ui.painter().rect_stroke(
            egui::Rect::from_min_max(egui::pos2(x, y), egui::pos2(right, bottom)),
            0.0,
            egui::Stroke::new(2.0_f32, egui::Color32::LIGHT_GREEN),
            egui::StrokeKind::Inside,
        );
        ui.small("Green rectangle: configured game viewport / cutout");
    }
}

fn precedence_reason(asset: &DecorationAsset) -> &'static str {
    match (&asset.source, &asset.scope) {
        (DecorationSource::UserOverride { .. }, _) => "explicit user override",
        (_, DecorationScope::Game) => "game-specific asset",
        (_, DecorationScope::System) => "system fallback",
        (_, DecorationScope::Default) => "provider/default fallback",
    }
}

fn evidence_label(evidence: &DecorationEvidence) -> String {
    match evidence {
        DecorationEvidence::VerifiedIdentity { identity } => {
            format!("verified identity {identity}")
        }
        DecorationEvidence::CanonicalDatIdentity { identity } => format!("DAT identity {identity}"),
        DecorationEvidence::PlatformIdentity { platform } => format!("platform {platform}"),
        DecorationEvidence::ExplicitUserMapping { mapping } => format!("user mapping {mapping}"),
        DecorationEvidence::FilenameHint { value } => format!("filename hint {value}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(id: &str, scope: DecorationScope) -> DecorationAsset {
        DecorationAsset {
            id: id.into(),
            scope,
            source: DecorationSource::LocalPack {
                path: format!("{id}.png"),
            },
            evidence: DecorationEvidence::VerifiedIdentity {
                identity: "game".into(),
            },
            targets: vec![DecorationTarget {
                emulator: "retroarch".into(),
                core: None,
            }],
            readiness: archivefs_core::bezel_decorations::DecorationReadiness::Ready,
            provenance: archivefs_core::bezel_decorations::DecorationProvenance {
                provider: "local-test".into(),
                reference: id.into(),
                retrieved_at_unix_seconds: None,
            },
            viewport: Some(archivefs_core::bezel_decorations::ViewportMetadata {
                left: 10,
                top: 10,
                width: 100,
                height: 80,
            }),
        }
    }

    #[test]
    fn preview_state_exposes_provenance_and_precedence_without_apply() {
        let mut state = BezelPanelState {
            selected_game: Some("Game".into()),
            target: DecorationTarget {
                emulator: "retroarch".into(),
                core: None,
            },
            candidates: vec![
                asset("system", DecorationScope::System),
                asset("game", DecorationScope::Game),
            ],
            resolution: resolve_decoration(
                vec![
                    asset("system", DecorationScope::System),
                    asset("game", DecorationScope::Game),
                ],
                DecorationTarget {
                    emulator: "retroarch".into(),
                    core: None,
                },
            ),
            ..BezelPanelState::default()
        };
        state.resolve();
        assert_eq!(
            state
                .resolution
                .selected
                .as_ref()
                .map(|asset| asset.id.as_str()),
            Some("game")
        );
        assert_eq!(
            state.resolution.selected.as_ref().map(precedence_reason),
            Some("game-specific asset")
        );
        assert_eq!(
            state
                .resolution
                .selected
                .as_ref()
                .unwrap()
                .provenance
                .provider,
            "local-test"
        );
        assert!(!state.apply_supported());
    }

    #[test]
    fn unsupported_target_is_preview_only() {
        let state = BezelPanelState::default();
        assert!(!state.apply_supported());
    }

    #[test]
    fn unavailable_source_renders_a_safe_preview_fallback() {
        let candidate = asset("missing", DecorationScope::Game);
        let mut state = BezelPanelState {
            selected_game: Some("Game".into()),
            selected_platform: Some("SNES".into()),
            target: DecorationTarget {
                emulator: "retroarch".into(),
                core: None,
            },
            candidates: vec![candidate.clone()],
            resolution: resolve_decoration(
                vec![candidate.clone()],
                DecorationTarget {
                    emulator: "retroarch".into(),
                    core: None,
                },
            ),
            config: LocalBezelConfig::default().bounded(),
            catalogue: LocalBezelCatalogue {
                assets: vec![candidate],
                ..LocalBezelCatalogue::default()
            },
            discovery: Discovery::Done,
            ..BezelPanelState::default()
        };
        let context = egui::Context::default();
        let _ = context.run(Default::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
        });
        assert!(state.preview_error.is_some());
    }

    fn texts(output: &egui::FullOutput) -> String {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.text().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render(outcome: &ApplyOutcome) -> String {
        let context = egui::Context::default();
        let output = context.run(Default::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show_apply_outcome(ui, outcome));
        });
        texts(&output)
    }

    #[test]
    fn unknown_launch_identity_refusal_is_plain() {
        let refusal = BezelPlanRefusal::RetroArchLaunchIdentityUnknown;
        let label = refusal_label(&refusal);
        assert_ne!(label, format!("{refusal:?}"));
        assert!(label.contains("exact game file"));
    }

    #[test]
    fn refusal_is_plain_blocked_and_says_nothing_changed() {
        let refusal = BezelPlanRefusal::SourceOutsideApprovedRoot;
        let label = refusal_label(&refusal);
        assert_ne!(label, format!("{refusal:?}"));
        let outcome = ApplyOutcome::refused("SourceOutsideApprovedRoot".into());
        assert_eq!(outcome.tone, StatusTone::Blocked);
        assert!(outcome.detail.contains("Nothing has changed"));
        let rendered = render(&outcome);
        assert!(rendered.contains("Nothing has changed"));
        assert!(rendered.contains("Nothing to undo: no changes remain."));
        assert!(!rendered.contains("Undo available"));
        // Raw code stays behind the collapsed Technical details disclosure.
        assert!(rendered.contains("Technical details"));
        assert!(!rendered.contains("SourceOutsideApprovedRoot"));
    }

    #[test]
    fn undo_wording_follows_whether_anything_was_written() {
        let ok = ApplyOutcome {
            tone: StatusTone::Success,
            headline: "Bezel applied",
            detail: "",
            undo_available: true,
            technical: "Success".into(),
            warnings: vec!["existing permissions 4755 were not kept".into()],
            nothing_remains: false,
        };
        assert!(render(&ok).contains("Undo available"));
        assert!(!render(&ok).contains("Undo not available"));
        // Journal notes (for example dropped special permission bits) are
        // shown with the result, not only in a later Undo preview.
        assert!(render(&ok).contains("existing permissions 4755 were not kept"));
        assert_eq!(
            ApplyOutcome::refused("x".into()).tone,
            StatusTone::Blocked,
            "failure must never use the success tone"
        );
    }

    /// A partly failed bezel Apply: the override replacement refused after its
    /// backup was made, the overlay file installed.
    fn partial_result() -> SharedApplyResult {
        use archivefs_core::patch_manager::{
            PreviewAdapter, PreviewDestinationState, PreviewProposedAction, SharedApplyContext,
            SharedApplyEntry, SharedApplyFailure, SharedApplyFailureKind, SharedApplyJournal,
            SharedApplyOutcome, SharedPlanEntry, SharedTransactionPath,
        };
        let path = |p: &str| SharedTransactionPath::from_path(std::path::Path::new(p));
        let entry = |relative: &str, outcome, backup: Option<&str>, failure: bool| {
            SharedApplyEntry {
                plan_entry: SharedPlanEntry {
                    adapter: PreviewAdapter::RetroArch,
                    selected_archive: path("/bezels/game.png"),
                    verified_game_identity: "game".into(),
                    source_path: path("/stage/source"),
                    source_digest: "a".repeat(64),
                    destination_root: path("/retroarch"),
                    destination_relative_path: path(relative),
                    destination_pre_state: PreviewDestinationState::Missing,
                    destination_pre_digest: None,
                    proposed_action: PreviewProposedAction::Install,
                    backup_required: backup.is_some(),
                    parent_creation_approved: true,
                    content_verification: None,
                },
                destination_existed_before_apply: Some(backup.is_some()),
                destination_parent_existed_before_apply: Some(true),
                observed_source_digest: None,
                observed_destination_digest: None,
                backup_path: backup.map(path),
                backup_digest: None,
                destination_pre_mode: None,
                temporary_path: None,
                final_destination_digest: None,
                created_directories: Vec::new(),
                replacement_approved: true,
                verification_succeeded: !failure,
                outcome,
                publication: Default::default(),
                stages: Vec::new(),
                warnings: Vec::new(),
                failures: if failure {
                    vec![SharedApplyFailure {
                    kind: SharedApplyFailureKind::AtomicReplaceUnsupported,
                    path: None,
                    detail: "this folder's filesystem cannot replace files atomically, so EmuWiz refused and changed nothing".into(),
                }]
                } else {
                    Vec::new()
                },
            }
        };
        SharedApplyResult {
            journal: SharedApplyJournal {
                schema_version: 1,
                operation_id: "op".into(),
                plan_id: "plan".into(),
                timestamp_unix_seconds: 0,
                context: SharedApplyContext {
                    adapter: PreviewAdapter::RetroArch,
                    selected_archive: path("/bezels/game.png"),
                    verified_game_identity: "game".into(),
                    profile_id: "retroarch".into(),
                    source_mode: "retroarch_bezel".into(),
                },
                approved_source_root: path("/stage"),
                destination_root: path("/retroarch"),
                created_root_directories: Vec::new(),
                dry_run: false,
                entries: vec![
                    entry(
                        "overlays/game.png",
                        SharedApplyOutcome::InstalledNew,
                        None,
                        false,
                    ),
                    entry(
                        "config/core/game.cfg",
                        SharedApplyOutcome::WriteFailed,
                        Some("/backups/op/override.bak"),
                        true,
                    ),
                ],
                status: SharedApplyStatus::PartialFailure,
                rollback_operation_id: None,
            },
            journal_path: Some(std::path::PathBuf::from("/history/op.json")),
            journal_failure: None,
        }
    }

    fn report(
        automatic_rollback: archivefs_core::patch_manager::BezelAutomaticRollback,
    ) -> archivefs_core::patch_manager::RetroArchBezelApplyReport {
        archivefs_core::patch_manager::RetroArchBezelApplyReport {
            result: partial_result(),
            automatic_rollback,
        }
    }

    /// Job #22 (exFAT): everything rolled back is a refusal with nothing to
    /// undo, never "partly applied" with Undo; the kept backup stays visible.
    #[test]
    fn fully_rolled_back_apply_is_refused_with_nothing_to_undo() {
        use archivefs_core::patch_manager::BezelAutomaticRollback as R;
        let outcome = ApplyOutcome::from_report(&report(R::Completed));
        assert_eq!(outcome.tone, StatusTone::Blocked);
        assert!(!outcome.undo_available);
        let rendered = render(&outcome);
        assert!(rendered.contains("Apply refused"), "{rendered}");
        assert!(rendered.contains("No changes remain"), "{rendered}");
        assert!(
            rendered.contains("Nothing to undo: no changes remain."),
            "{rendered}"
        );
        assert!(!rendered.contains("partly applied"), "{rendered}");
        assert!(!rendered.contains("Some changes were made"), "{rendered}");
        assert!(!rendered.contains("Undo available"), "{rendered}");
        assert!(
            rendered.contains("cannot replace files atomically"),
            "{rendered}"
        );
        assert!(
            rendered.contains("A backup of the original file is kept at /backups/op/override.bak."),
            "{rendered}"
        );
    }

    /// Changes genuinely remain: partial wording, and Undo only when a fresh
    /// preview says it can run; the backup is shown either way.
    #[test]
    fn genuinely_partial_apply_keeps_partial_wording_and_offers_only_real_undo() {
        use archivefs_core::patch_manager::BezelAutomaticRollback as R;
        for undo_available in [true, false] {
            let outcome = ApplyOutcome::from_report(&report(R::Incomplete { undo_available }));
            assert_eq!(outcome.tone, StatusTone::Warning);
            assert_eq!(outcome.undo_available, undo_available);
            let rendered = render(&outcome);
            assert!(rendered.contains("Bezel only partly applied"), "{rendered}");
            assert!(rendered.contains("Some changes remain"), "{rendered}");
            assert!(!rendered.contains("No changes remain"), "{rendered}");
            assert!(!rendered.contains("Nothing to undo"), "{rendered}");
            assert_eq!(
                rendered.contains("Undo available"),
                undo_available,
                "{rendered}"
            );
            assert!(rendered.contains("/backups/op/override.bak"), "{rendered}");
        }
    }

    use archivefs_core::patch_manager::BezelAutomaticRollback as BezelRollback;

    const WARNING: &str =
        "existing permissions 4755 were not kept; the replaced file is owner-only 0600";
    const OVERRIDE: &str = "config/core/game.cfg";
    const OVERLAY: &str = "overlays/game.png";

    /// `partial_result` with the engine's warning on the override, whose
    /// journalled outcome is `outcome`.
    fn warned_report(
        outcome: SharedApplyOutcome,
        automatic_rollback: archivefs_core::patch_manager::BezelAutomaticRollback,
    ) -> archivefs_core::patch_manager::RetroArchBezelApplyReport {
        let mut report = report(automatic_rollback);
        let entry = &mut report.result.journal.entries[1];
        entry.outcome = outcome;
        entry.destination_pre_mode = Some(0o4755);
        entry.warnings = vec![WARNING.into()];
        if matches!(automatic_rollback, BezelRollback::NotNeeded) {
            report.result.journal.status = SharedApplyStatus::Failed;
        }
        report
    }

    /// The warning as it read before #283: a replacement stated as plain fact.
    fn states_replacement_as_fact(text: &str) -> bool {
        text.lines().any(|line| {
            line.contains("the replaced file is owner-only")
                && !line.contains("did not finish")
                && !line.contains("automatic rollback")
        })
    }

    fn warning_text(report: &archivefs_core::patch_manager::RetroArchBezelApplyReport) -> String {
        ApplyOutcome::from_report(report).warnings.join("\n")
    }

    /// Negative control: the assertions below would have caught the old line.
    #[test]
    fn the_old_unqualified_warning_is_recognised_as_misleading() {
        assert!(states_replacement_as_fact(WARNING));
        assert!(states_replacement_as_fact(&format!(
            "{OVERRIDE}: {WARNING}"
        )));
    }

    #[test]
    fn a_failed_write_says_its_apply_did_not_finish() {
        for rollback in [
            BezelRollback::NotNeeded,
            BezelRollback::Completed,
            BezelRollback::Incomplete {
                undo_available: false,
            },
        ] {
            let report = warned_report(SharedApplyOutcome::WriteFailed, rollback);
            let rendered = render(&ApplyOutcome::from_report(&report));
            assert!(!states_replacement_as_fact(&rendered), "{rendered}");
            assert!(rendered.contains(OVERRIDE), "{rendered}");
            assert!(rendered.contains(WARNING), "{rendered}");
            assert!(rendered.contains("did not finish"), "{rendered}");
            assert!(!rendered.contains("restored the original"), "{rendered}");
        }
    }

    #[test]
    fn a_completed_rollback_says_the_replacement_is_gone_and_keeps_the_permission_loss() {
        let report = warned_report(
            SharedApplyOutcome::ReplacedExisting,
            BezelRollback::Completed,
        );
        let rendered = render(&ApplyOutcome::from_report(&report));
        assert!(!states_replacement_as_fact(&rendered), "{rendered}");
        assert!(
            rendered.contains(&format!(
                "{OVERRIDE}: automatic rollback restored the original contents"
            )),
            "{rendered}"
        );
        assert!(rendered.contains("the replacement is gone"), "{rendered}");
        assert!(
            rendered.contains("owner-only 0600; the original 4755 is not restored automatically"),
            "{rendered}"
        );
        assert!(!rendered.contains("the replaced file"), "{rendered}");
    }

    #[test]
    fn an_incomplete_rollback_claims_neither_state() {
        for undo_available in [true, false] {
            let report = warned_report(
                SharedApplyOutcome::ReplacedExisting,
                BezelRollback::Incomplete { undo_available },
            );
            let rendered = render(&ApplyOutcome::from_report(&report));
            assert!(!states_replacement_as_fact(&rendered), "{rendered}");
            assert!(rendered.contains(WARNING), "{rendered}");
            assert!(
                rendered.contains("may be the original or the replacement"),
                "{rendered}"
            );
            assert!(!rendered.contains("restored the original"), "{rendered}");
            assert!(!rendered.contains("the replacement is gone"), "{rendered}");
        }
    }

    #[test]
    fn a_finished_apply_keeps_the_plain_warning() {
        let report = warned_report(
            SharedApplyOutcome::ReplacedExisting,
            BezelRollback::NotNeeded,
        );
        assert_eq!(
            warning_lines(&report.result.journal.entries[1], BezelRollback::NotNeeded),
            vec![format!("{OVERRIDE}: {WARNING}")]
        );
    }

    /// Only the entry carrying a warning gets a line, and the failure detail
    /// and kept backup still appear beside it.
    #[test]
    fn warning_wording_follows_each_files_own_outcome() {
        let mut report = warned_report(SharedApplyOutcome::WriteFailed, BezelRollback::Completed);
        report.result.journal.entries[0].warnings = vec!["overlay note".into()];
        let text = warning_text(&report);
        assert!(
            text.contains(&format!(
                "{OVERLAY}: overlay note (automatic rollback removed this file)"
            )),
            "{text}"
        );
        assert!(text.contains("did not finish"), "{text}");
        assert!(text.contains("cannot replace files atomically"), "{text}");
        assert!(
            text.contains("A backup of the original file is kept at /backups/op/override.bak."),
            "{text}"
        );
    }

    /// A state with a selected, resolved asset and a stubbed preview texture
    /// (so `ensure_preview`'s "unavailable" fallback - which claims unbounded
    /// remaining height via `centered_and_justified` - never runs and pushes
    /// the rest of the page outside this frame's rendered bounds).
    fn state_with_selected_asset_and_plan(plan: BezelApplyPlan) -> BezelPanelState {
        let candidate = asset("game", DecorationScope::Game);
        BezelPanelState {
            selected_game: Some("Game".into()),
            selected_platform: Some("SNES".into()),
            target: DecorationTarget {
                emulator: "retroarch".into(),
                core: None,
            },
            candidates: vec![candidate.clone()],
            resolution: resolve_decoration(
                vec![candidate.clone()],
                DecorationTarget {
                    emulator: "retroarch".into(),
                    core: None,
                },
            ),
            config: LocalBezelConfig::default().bounded(),
            catalogue: LocalBezelCatalogue {
                assets: vec![candidate],
                ..LocalBezelCatalogue::default()
            },
            apply_plan: Some(plan),
            preview_id: Some("game".to_string()),
            discovery: Discovery::Done,
            ..BezelPanelState::default()
        }
    }

    fn plan_with_rollback(supported: bool, reason: &str) -> BezelApplyPlan {
        BezelApplyPlan {
            schema_version: 1,
            plan_id: "test-plan".into(),
            status: BezelApplyStatus::Ready,
            source: archivefs_core::bezel_apply::BezelPlanSource {
                path: "game.png".into(),
                sha256: "0".repeat(64),
                size_bytes: 1,
                provenance: archivefs_core::bezel_decorations::DecorationProvenance {
                    provider: "local-test".into(),
                    reference: "game".into(),
                    retrieved_at_unix_seconds: None,
                },
            },
            transfer_strategy:
                archivefs_core::bezel_apply::BezelAssetTransferStrategy::CopyReadOnlySource,
            target: archivefs_core::bezel_apply::BezelPlanTarget {
                emulator: "retroarch".into(),
                core: None,
                resolved_identity: "game".into(),
                platform: "SNES".into(),
                config_path: None,
                destination_root: None,
            },
            viewport: None,
            files: Vec::new(),
            config_entries: Vec::new(),
            conflicts: Vec::new(),
            warnings: Vec::new(),
            refusals: Vec::new(),
            rollback: archivefs_core::bezel_apply::BezelRollbackInfo {
                supported,
                backup_paths: Vec::new(),
                exact_restore: supported,
                reason: reason.to_string(),
            },
        }
    }

    fn text_bounds(output: &egui::FullOutput, wanted: &str) -> Vec<egui::Rect> {
        fn gather(shape: &egui::Shape, wanted: &str, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == wanted => {
                    out.push(egui::Rect::from_min_size(text.pos, text.galley.size()));
                }
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        gather(shape, wanted, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            gather(&clipped.shape, wanted, &mut out);
        }
        out
    }

    /// "Planned changes" is an `egui::CollapsingHeader`, closed by default,
    /// so its body (including the Undo line) never renders until clicked
    /// open - this simulates exactly that click, the same way the project's
    /// own `gui_v2::tests::click_label` helper does.
    fn render_planned_changes(plan: BezelApplyPlan) -> String {
        let mut state = state_with_selected_asset_and_plan(plan);
        let context = egui::Context::default();
        context.style_mut(|style| style.animation_time = 0.0);
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 4000.0),
            )),
            ..Default::default()
        };
        let mut texture = None;
        let _ = context.run(raw_input.clone(), |ctx| {
            texture = Some(ctx.load_texture(
                "bezel-test-stub",
                egui::ColorImage::new([1, 1], vec![egui::Color32::WHITE]),
                egui::TextureOptions::LINEAR,
            ));
        });
        state.preview_texture = texture;
        let layout = context.run(raw_input.clone(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
        });
        let point = text_bounds(&layout, "Planned changes")
            .into_iter()
            .next()
            .expect("\"Planned changes\" header must be on screen")
            .center();
        for pressed in [true, false] {
            let mut input = raw_input.clone();
            input.events = vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = context.run(input, |context| {
                egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
            });
        }
        let _ = context.run(raw_input.clone(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
        });
        let output = context.run(raw_input, |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
        });
        texts(&output)
    }

    #[test]
    fn planned_changes_explicitly_states_undo_available() {
        let rendered =
            render_planned_changes(plan_with_rollback(true, "An exact backup was recorded."));
        assert!(rendered.contains("After Apply, Undo will be available in History."));
        assert!(!rendered.contains("Undo will not be available"));
        assert!(!rendered.contains("Undo: "));
        assert!(rendered.contains("An exact backup was recorded."));
    }

    #[test]
    fn planned_changes_explicitly_states_undo_not_available() {
        let rendered =
            render_planned_changes(plan_with_rollback(false, "No backup root was configured."));
        assert!(rendered.contains("After Apply, Undo will not be available."));
        assert!(!rendered.contains("Undo will be available"));
        assert!(!rendered.contains("Undo: "));
        assert!(rendered.contains("No backup root was configured."));
    }

    /// `derive_status` only returns `Failed` when zero entries reached
    /// InstalledNew/ReplacedExisting/AlreadyInstalled, so this reassurance
    /// must describe that provable fact, not a general backup promise.
    #[test]
    fn failed_apply_reassurance_matches_the_derive_status_guarantee() {
        let (tone, headline, detail, wrote) = apply_status_text(SharedApplyStatus::Failed);
        assert_eq!(tone, StatusTone::Blocked);
        assert_eq!(headline, "Apply failed");
        assert!(detail.contains("Nothing was written"));
        assert!(!wrote, "Failed must never claim anything was written");
    }

    fn png(path: &std::path::Path) {
        image::RgbaImage::from_pixel(32, 16, image::Rgba([1, 2, 3, 255]))
            .save(path)
            .unwrap();
    }

    fn scanned_state(root: &std::path::Path, title: &str) -> BezelPanelState {
        let config = LocalBezelConfig {
            roots: vec![root.to_path_buf()],
            ..LocalBezelConfig::default()
        };
        let mut state = BezelPanelState {
            catalogue: discover_local_bezel_catalogue(&config),
            config,
            discovery: Discovery::Done,
            ..BezelPanelState::default()
        };
        state.set_game(title, "SNES");
        state
    }

    /// Clicks the first on-screen text equal to `label`, then renders twice.
    fn click_text(
        context: &egui::Context,
        raw_input: &egui::RawInput,
        state: &mut BezelPanelState,
        label: &str,
    ) -> egui::FullOutput {
        let layout = context.run(raw_input.clone(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, state));
        });
        let point = text_bounds(&layout, label)
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("{label:?} must be on screen"))
            .center();
        for pressed in [true, false] {
            let mut input = raw_input.clone();
            input.events = vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = context.run(input, |context| {
                egui::CentralPanel::default().show(context, |ui| show(ui, state));
            });
        }
        let _ = context.run(raw_input.clone(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, state));
        });
        context.run(raw_input.clone(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, state));
        })
    }

    #[test]
    fn per_frame_set_game_keeps_the_reviewed_plan_until_the_game_changes() {
        let mut state = state_with_selected_asset_and_plan(plan_with_rollback(true, "ok"));
        state.set_game("Game", "SNES");
        state.set_retroarch_scope(None, None, None);
        assert!(
            state.apply_plan.is_some(),
            "same game must not drop the plan"
        );
        assert_eq!(state.preview_id.as_deref(), Some("game"));
        state.set_game("Other Game", "SNES");
        assert!(state.apply_plan.is_none());
        assert!(state.preview_id.is_none());
    }

    #[test]
    fn stale_inspected_candidate_falls_back_to_the_resolved_choice() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("Game.png");
        let system = root.path().join("snes.png");
        png(&game);
        png(&system);
        std::fs::write(
            format!("{}.json", system.display()),
            r#"{"platform":"SNES"}"#,
        )
        .unwrap();
        let mut state = scanned_state(root.path(), "Game");
        let system_id = system.display().to_string();
        assert_eq!(
            state.resolution.selected.as_ref().unwrap().id,
            game.display().to_string()
        );
        state.inspected_id = Some(system_id.clone());
        assert_eq!(state.previewed_asset().unwrap().id, system_id);
        std::fs::remove_file(&system).unwrap();
        state.resolve();
        assert!(state.inspected_id.is_none());
        assert!(state.stale_notice.as_deref().unwrap().contains("no longer"));
        assert_eq!(
            state.previewed_asset().unwrap().id,
            game.display().to_string()
        );
        assert_eq!(state.unavailable.len(), 1);
    }

    #[test]
    fn missing_selected_image_falls_back_and_reports_without_loading() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("Game.png");
        png(&game);
        let mut state = scanned_state(root.path(), "Game");
        std::fs::remove_file(&game).unwrap();
        let context = egui::Context::default();
        let output = context.run(Default::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
        });
        let rendered = texts(&output);
        assert!(state.preview_job.is_none());
        // The stale selection was found at render-time preview, not by a rescan.
        assert!(
            state
                .preview_error
                .as_deref()
                .is_some_and(|error| error.contains("missing")),
            "{rendered}"
        );
        state.resolve();
        assert!(state.resolution.selected.is_none());
        assert!(state.resolution.reason.contains("none of their images"));
    }

    #[test]
    fn late_preview_result_for_another_asset_is_dropped() {
        let context = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        sender
            .send(Ok(egui::ColorImage::new(
                [1, 1],
                vec![egui::Color32::WHITE],
            )))
            .unwrap();
        let mut state = BezelPanelState {
            preview_id: Some("current".into()),
            preview_job: Some(("old".into(), receiver)),
            discovery: Discovery::Done,
            ..BezelPanelState::default()
        };
        state.poll_preview(&context);
        assert!(state.preview_job.is_none());
        assert!(state.preview_texture.is_none());
    }

    #[test]
    fn default_state_does_not_scan_until_the_panel_is_shown() {
        let state = BezelPanelState::default();
        assert!(matches!(state.discovery, Discovery::NotStarted));
        assert!(state.catalogue.assets.is_empty());
    }

    #[test]
    fn panel_states_support_honestly_and_never_claims_in_game_display() {
        for emulator in ["retroarch", "dolphin"] {
            let mut state = state_with_selected_asset_and_plan(plan_with_rollback(true, "ok"));
            state.apply_plan = None;
            state.target.emulator = emulator.into();
            state.resolve();
            let context = egui::Context::default();
            let output = context.run(Default::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
            });
            let rendered = texts(&output);
            assert!(rendered.contains(&format!("Emulator support: {emulator}")));
            assert!(rendered.contains("In-game display: not"), "{rendered}");
            assert!(!rendered.to_lowercase().contains("will display"));
            assert!(!rendered.to_lowercase().contains("will appear"));
        }
    }

    #[test]
    fn compact_1024x600_layout_keeps_candidates_and_support_within_width() {
        let root = tempfile::tempdir().unwrap();
        let deep = root
            .path()
            .join("a-very-long-local-bezel-pack-folder-name-for-layout-checks")
            .join("another-deeply-nested-system-folder-with-a-long-name");
        std::fs::create_dir_all(&deep).unwrap();
        for name in ["Game.png", "game.PNG"] {
            png(&deep.join(name));
        }
        let mut state = scanned_state(root.path(), "Game");
        assert_eq!(state.resolution.candidates.len(), 2);
        // Keep the picture worker (and its app-data thumbnail cache) out of
        // this layout check; the spinner placeholder is rendered instead.
        state.preview_id = state
            .resolution
            .selected
            .as_ref()
            .map(|asset| asset.id.clone());
        let context = egui::Context::default();
        context.style_mut(|style| style.animation_time = 0.0);
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 600.0),
            )),
            ..Default::default()
        };
        let output = click_text(
            &context,
            &raw_input,
            &mut state,
            "Candidates in precedence order (2)",
        );
        let rendered = texts(&output);
        assert!(rendered.contains("1. game-specific asset"), "{rendered}");
        assert!(rendered.contains("Conflict:"), "{rendered}");
        for wanted in ["Look at this one", "Emulator support: retroarch"] {
            let bounds = text_bounds(&output, wanted);
            assert!(!bounds.is_empty(), "{wanted} missing");
        }
        let mut widest = 0.0_f32;
        fn walk(shape: &egui::Shape, widest: &mut f32) {
            match shape {
                egui::Shape::Text(text) => {
                    *widest = widest.max(text.pos.x + text.galley.size().x);
                }
                egui::Shape::Vec(nested) => nested.iter().for_each(|shape| walk(shape, widest)),
                _ => {}
            }
        }
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut widest);
        }
        assert!(
            widest <= 1024.0,
            "text overflows the 1024px window: {widest}"
        );
    }

    #[test]
    fn replacement_needs_its_own_confirmation_and_is_never_inferred() {
        let mut plan = plan_with_rollback(true, "ok");
        assert!(!plan_changes_existing(&plan));
        plan.files
            .push(archivefs_core::bezel_apply::BezelPlannedFile {
                path: "/cfg/config/snes9x/game.cfg".into(),
                purpose: archivefs_core::bezel_apply::BezelFilePurpose::EmulatorConfig,
                exists: true,
                existing_sha256: Some("0".repeat(64)),
            });
        assert!(plan_changes_existing(&plan));
        let rendered = render_planned_changes(plan);
        assert!(rendered.contains("I also approve changing the existing files"));
    }

    #[test]
    fn apply_attempt_clears_both_confirmations() {
        let mut state = state_with_selected_asset_and_plan(plan_with_rollback(true, "ok"));
        state.apply_confirmation = true;
        state.replacement_confirmation = true;
        // The stub plan has no config scope, so the attempt is refused
        // without touching the filesystem.
        state.apply();
        assert!(!state.apply_confirmation);
        assert!(!state.replacement_confirmation);
        assert!(state.apply_result.is_some());
    }

    #[test]
    fn preview_apply_without_a_launch_refuses_and_starts_nothing() {
        let mut state = state_with_selected_asset_and_plan(plan_with_rollback(true, "ok"));
        state.launch_request =
            Err("This game doesn't launch in RetroArch as one plain file.".into());
        state.preview_apply(&egui::Context::default());
        assert!(state.identity_job.is_none());
        assert!(state.apply_plan.is_none());
        let error = state.apply_error.as_ref().unwrap();
        assert_eq!(
            error.refusal,
            BezelPlanRefusal::RetroArchLaunchIdentityUnknown
        );
        assert!(error.detail.contains("one plain file"));
    }

    /// A bezel pack with one viewport-tagged image for "Game", plus a native
    /// and a Flatpak-style RetroArch install, each with its own settings.
    fn two_installs(root: &std::path::Path) -> (BezelPanelState, PathBuf, PathBuf) {
        let bezels = root.join("bezels");
        std::fs::create_dir_all(&bezels).unwrap();
        png(&bezels.join("Game.png"));
        std::fs::write(
            bezels.join("Game.png.json"),
            r#"{"viewport":{"left":4,"top":2,"width":24,"height":12}}"#,
        )
        .unwrap();
        let mut configs = Vec::new();
        for install in ["native", "flatpak"] {
            let dir = root.join(install).join("retroarch");
            std::fs::create_dir_all(dir.join("overlays")).unwrap();
            std::fs::write(dir.join("retroarch.cfg"), "video_driver = \"gl\"\n").unwrap();
            configs.push(dir.join("retroarch.cfg"));
        }
        let state = scanned_state(&bezels, "Game");
        (state, configs.remove(0), configs.remove(0))
    }

    fn launch_from(config: &std::path::Path) -> RetroArchBezelLaunch {
        RetroArchBezelLaunch {
            identity: archivefs_core::bezel_apply::RetroArchContentIdentity {
                content_path: "/roms/Game (USA).sfc".into(),
                core_library_name: "Snes9x".into(),
                home: None,
            },
            config: config.to_path_buf(),
            overlays: config.parent().unwrap().join("overlays"),
        }
    }

    fn planned_override(state: &BezelPanelState) -> PathBuf {
        let plan = state
            .apply_plan
            .as_ref()
            .unwrap_or_else(|| panic!("expected a plan, got {:?}", state.apply_error));
        assert_eq!(plan.status, BezelApplyStatus::Ready);
        plan.config_entries[0].path.clone()
    }

    #[test]
    fn one_install_plans_against_the_settings_play_uses() {
        let root = tempfile::tempdir().unwrap();
        let (mut state, native, _) = two_installs(root.path());
        let overlays = native.parent().unwrap().join("overlays");
        state.set_retroarch_scope(Some(native.clone()), Some(overlays.clone()), None);
        state.plan_with_launch(launch_from(&native));
        let root_dir = native.parent().unwrap();
        assert_eq!(
            planned_override(&state),
            root_dir.join("config/Snes9x/Game (USA).cfg")
        );
        let plan = state.apply_plan.as_ref().unwrap();
        assert_eq!(plan.target.config_path.as_ref(), Some(&native));
        assert!(
            plan.files
                .iter()
                .all(|file| file.path.starts_with(root_dir))
        );
    }

    #[test]
    fn several_installs_still_plan_against_the_one_play_selected() {
        let root = tempfile::tempdir().unwrap();
        // The panel's own discovery finds no single install when there are
        // several, so it has no scope; Play's profile decides.
        let (mut state, native, _) = two_installs(root.path());
        state.plan_with_launch(launch_from(&native));
        assert_eq!(
            planned_override(&state),
            native
                .parent()
                .unwrap()
                .join("config/Snes9x/Game (USA).cfg")
        );
    }

    #[test]
    fn a_mismatched_panel_scope_never_redirects_the_bezel() {
        let root = tempfile::tempdir().unwrap();
        let (mut state, native, flatpak) = two_installs(root.path());
        let flatpak_overlays = flatpak.parent().unwrap().join("overlays");
        state.set_retroarch_scope(Some(flatpak.clone()), Some(flatpak_overlays), None);
        state.plan_with_launch(launch_from(&native));
        let native_root = native.parent().unwrap();
        assert!(planned_override(&state).starts_with(native_root));
        let plan = state.apply_plan.as_ref().unwrap();
        assert!(
            plan.files
                .iter()
                .all(|file| file.path.starts_with(native_root))
        );
        assert!(
            !plan
                .files
                .iter()
                .any(|file| file.path.starts_with(flatpak.parent().unwrap()))
        );
    }

    /// An installed Flatpak RetroArch as discovery finds it, with the
    /// settings RetroArch 1.22.2 writes on first run plus `overlay_directory`.
    fn flatpak_profile(
        root: &std::path::Path,
        overlay: &str,
    ) -> archivefs_core::emulator_environment::retroarch::RetroArchProfile {
        use archivefs_core::emulator_environment::retroarch::{
            DiscoveryEnvironment, ProfileKind, discover_retroarch_environment,
        };
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::copy("/bin/true", root.join("bin/flatpak")).unwrap();
        std::fs::create_dir_all(root.join("uf/app/org.libretro.RetroArch/current/active/files"))
            .unwrap();
        let config = root.join(".var/app/org.libretro.RetroArch/config/retroarch");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("retroarch.cfg"),
            format!(
                "libretro_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/cores\"\n\
                 libretro_info_path = \"/app/share/libretro/info\"\n\
                 overlay_directory = \"{overlay}\"\nvideo_driver = \"gl\"\n"
            ),
        )
        .unwrap();
        let environment = DiscoveryEnvironment {
            home: Some(root.as_os_str().into()),
            xdg_config_home: Some(root.join("config").into()),
            path: Some(root.join("bin").into()),
            explicit_executables: vec![],
            user_flatpak_root: root.join("uf"),
            system_flatpak_root: root.join("sf"),
            app_image_search_roots: vec![],
            desktop_file_roots: vec![],
        };
        discover_retroarch_environment(
            &archivefs_core::emulator_environment::HostReadOnlyFilesystem,
            &environment,
        )
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.profile_kind == ProfileKind::Flatpak && p.evidence.flatpak_metadata_found)
        .unwrap()
    }

    #[test]
    fn a_flatpak_bezel_is_planned_into_its_own_data_folder_where_its_sandbox_sees_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut state, _, _) = two_installs(root.path());
        // RetroArch's first-run overlay folder is inside the application,
        // which is read-only: the bezel goes into the Flatpak's own folder.
        let profile = flatpak_profile(root.path(), "/app/share/libretro/overlays");
        let overlays = archivefs_core::patch_manager::flatpak_overlay_root(&profile).unwrap();
        let data = root
            .path()
            .join(".var/app/org.libretro.RetroArch/config/retroarch");
        assert_eq!(overlays, data.join("overlays"));
        let config = data.join("retroarch.cfg");
        state.plan_with_launch(RetroArchBezelLaunch {
            identity: archivefs_core::bezel_apply::RetroArchContentIdentity {
                content_path: "/roms/Game (USA).sfc".into(),
                core_library_name: "Snes9x".into(),
                home: Some(root.path().to_path_buf()),
            },
            config: config.clone(),
            overlays,
        });
        assert_eq!(
            planned_override(&state),
            data.join("config/Snes9x/Game (USA).cfg")
        );
        let plan = state.apply_plan.as_ref().unwrap();
        assert_eq!(plan.target.config_path.as_ref(), Some(&config));
        assert!(
            plan.files.iter().all(|file| file.path.starts_with(&data)),
            "{:?}",
            plan.files
        );
        assert!(
            !plan.files.iter().any(|file| file.path.starts_with("/app")),
            "never into the read-only application"
        );
    }

    #[test]
    fn a_flatpak_overlay_folder_its_sandbox_cannot_see_is_refused_with_what_works() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("elsewhere/overlays");
        let profile = flatpak_profile(root.path(), outside.to_str().unwrap());
        let reason = archivefs_core::patch_manager::flatpak_overlay_root(&profile).unwrap_err();
        assert!(
            reason.contains("Settings > Directory > Overlay")
                && reason.contains("native RetroArch"),
            "{reason}"
        );
    }

    #[test]
    fn a_different_launch_invalidates_the_reviewed_plan() {
        let mut state = state_with_selected_asset_and_plan(plan_with_rollback(true, "ok"));
        state.launch_request = Err("a".into());
        state.set_launch_request(Err("a".into()));
        assert!(state.apply_plan.is_some());
        state.set_launch_request(Err("b".into()));
        assert!(state.apply_plan.is_none());
    }
}
