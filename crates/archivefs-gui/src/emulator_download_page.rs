//! Approval-bound managed emulator downloads for the Emulator Setup page.
//!
//! This is a thin GUI adapter over the existing
//! [`archivefs_core::emulator_download`] backend. It never downloads on its
//! own: a novice clicks **Download emulator**, EmuWiz resolves the exact
//! stable release and asset **read-only**, shows a confirmation panel, and
//! only after an explicit **Install emulator** click does any byte get
//! fetched or written. Discovery, Doctor findings and launch readiness stay
//! authoritative for whether Play is available - "Installed" here never
//! means "Ready to play".

mod side_by_side;
use archivefs_core::managed_emulator_install::beside::BesideRecovery;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use archivefs_core::emulator_download::{
    DownloadError, EMULATOR_DOWNLOAD_CATALOGUE, EmulatorDistribution, EmulatorDownloadCancellation,
    EmulatorDownloadOptions, EmulatorDownloadPlan, EmulatorDownloadProgress,
    EmulatorDownloadProgressPhase, EmulatorDownloadProgressReporter, EmulatorDownloadReceipt,
    EmulatorDownloadSpec, HttpsEmulatorDownloadTransport, download_and_install_resolved,
    emulator_download_spec, managed_appimage_install, resolve_download_plan,
};
use archivefs_core::managed_appimage_bootstrap::{
    ManagedAppImageBootstrapError, ManagedAppImageBootstrapReceipt, initialize_managed_appimage,
    managed_appimage_is_initialized,
};
use archivefs_core::managed_emulator_install::beside::BesideProfile;
use eframe::egui;

use crate::ui::{components as widgets, theme};

/// The install root the managed emulator flow reads and writes under
/// (`<data_dir>/emulators/<id>/…`). Resolved once via the same
/// `app_dirs::data_dir()` every other EmuWiz data path uses.
fn managed_root() -> Result<PathBuf, String> {
    archivefs_core::app_dirs::data_dir().map_err(|error| error.to_string())
}

/// One managed emulator's current, novice-facing state in the download UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EmulatorDownloadEntryState {
    /// A successfully EmuWiz-managed AppImage is present (not a claim about
    /// launch readiness).
    Installed(PathBuf),
    /// A managed PPSSPP/PCSX2 AppImage is present but has not created its
    /// emulator-owned first-run configuration yet.
    NeedsInitialization(PathBuf),
    /// The user has explicitly confirmed first-run initialization.
    AwaitingInitializationConfirmation(PathBuf),
    /// The explicit first-run operation is running.
    Initializing,
    /// Initialization failed; launch remains blocked until a later retry.
    InitializationFailed(ManagedAppImageBootstrapError),
    /// No managed install; a download is offered.
    NotInstalled,
    /// This emulator has no automated AppImage lane - the user installs it
    /// themselves and the existing manual/system setup paths still apply.
    ManualInstallRequired,
    /// Read-only release resolution is running.
    Checking,
    /// Resolution finished; the confirmation panel is shown. For a plan
    /// that would replace an existing managed binary, the replacement
    /// checkbox must be ticked before Install is enabled.
    ReadyToDownload(Box<EmulatorDownloadPlan>),
    /// A replacement plan whose replacement has been explicitly confirmed;
    /// Install is enabled.
    AwaitingConfirmation(Box<EmulatorDownloadPlan>),
    /// Downloading the asset.
    Downloading(EmulatorDownloadProgress),
    /// Validating the downloaded AppImage (ELF/AppImage + checksum).
    Verifying(EmulatorDownloadProgress),
    /// Atomically installing the validated file.
    Installing(EmulatorDownloadProgress),
    /// Installed in this session; carries the provenance receipt.
    Complete(Box<EmulatorDownloadReceipt>),
    /// The last operation was cancelled while it was still safe to stop.
    Cancelled,
    /// The last operation failed; carries the typed backend error.
    Failed(DownloadError),
    /// Defensive: an entry that is not a resolvable managed emulator.
    Unsupported,
}

impl EmulatorDownloadEntryState {
    fn plan(&self) -> Option<&EmulatorDownloadPlan> {
        match self {
            Self::ReadyToDownload(plan) | Self::AwaitingConfirmation(plan) => Some(plan),
            _ => None,
        }
    }

    fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading(_) | Self::Verifying(_) | Self::Installing(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EmulatorDownloadPageAction {
    /// Resolve metadata and inspect inputs only; the bool requests a local picker.
    ReviewSideBySide(String, Option<std::path::PathBuf>),
    /// Resolve the exact release/asset for `id`, read-only.
    Resolve(String),
    /// Install the plan currently held for `id` (Install emulator click).
    Install(String),
    /// Ask for confirmation before native first-run initialization.
    Initialize(String),
    /// Confirm native first-run initialization after its safety explanation.
    ConfirmInitialization(String),
    /// The user ticked the replacement-confirmation checkbox for `id`.
    ConfirmReplacement(String),
    /// Cancel the in-flight operation for `id`.
    Cancel(String),
    /// Dismiss a terminal (Complete / Failed / Cancelled) card for `id`.
    Dismiss(String),
    /// Undo one copy installed beside: (emulator id, install id).
    UndoBeside(String, String),
}

enum TaskResult {
    SideBySide(
        Box<
            Result<archivefs_core::managed_emulator_install::review::AppImageInstallReview, String>,
        >,
    ),
    Resolved(Result<EmulatorDownloadPlan, DownloadError>),
    Installed(Result<EmulatorDownloadReceipt, DownloadError>),
    Initialized(Result<ManagedAppImageBootstrapReceipt, ManagedAppImageBootstrapError>),
    /// A copy beside finished or undone: what to tell the player, or why not.
    Beside(BesideFinished),
}

/// What an install beside or an Undo came to: what History records and the
/// page says. Plain words, never a path or a value of the player's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BesideFinished {
    pub(crate) undo: bool,
    pub(crate) emulator_id: String,
    /// The version installed beside (an install that worked).
    pub(crate) version: Option<String>,
    pub(crate) ok: bool,
    pub(crate) sentence: String,
    /// The settings-and-saves folder of a separate copy that Undo kept, or
    /// that a new separate copy plays with (History names it).
    pub(crate) profile_folder: Option<PathBuf>,
    /// For an Undo: how the saved choice changed (History records it). Always
    /// `Unchanged` for an install.
    pub(crate) choice_change: archivefs_core::managed_emulator_install::beside::BesideChoiceChange,
}

/// One finished copy beside the player's own, for a page to list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BesideCopy {
    pub(crate) emulator_id: String,
    pub(crate) install_id: String,
    pub(crate) version: String,
    pub(crate) profile: BesideProfile,
    /// Said before the Undo press: what Play uses afterwards.
    pub(crate) undo_note: String,
    /// The program of that copy (what "use this version" chooses).
    pub(crate) program: PathBuf,
    /// The program file is not there any more (found when the list was read).
    pub(crate) program_missing: bool,
}

/// Everything a page needs to draw the feature; nothing here draws.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BesideView {
    pub(crate) busy: bool,
    pub(crate) message: Option<String>,
    pub(crate) received: u64,
    pub(crate) total: Option<u64>,
    pub(crate) copies: Vec<BesideCopy>,
    /// What the start-up recovery did, one note per copy, until the person
    /// closes it ([`EmulatorDownloadPageState::dismiss_beside_recovered`]).
    pub(crate) recovered: Vec<BesideRecoveryNote>,
}

/// One thing the recovery at start did for a copy installed beside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BesideRecoveryNote {
    /// The emulator whose folder it was found in.
    pub(crate) emulator_id: String,
    pub(crate) outcome: BesideRecoveryKind,
    /// Plain words, ready to show.
    pub(crate) sentence: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BesideRecoveryKind {
    InstallFinished,
    InstallRemoved,
    UndoFinished,
    LeftAsItWas,
}

/// The emulator whose plan should be scrolled into view once it appears.
fn plan_reveal_key() -> egui::Id {
    egui::Id::new("emulator-download-plan-reveal")
}

/// Shared page state, held once on the app and threaded into Emulator Setup.
#[derive(Default)]
pub(crate) struct EmulatorDownloadPageState {
    side_by_side_busy: bool,
    /// An install beside or its Undo is running in the task slot.
    beside_busy: bool,
    /// What the last install beside or Undo came to, in plain words.
    beside_message: Option<String>,
    /// Finished copies beside the player's own (from EmuWiz's own records).
    beside_copies: Vec<archivefs_core::managed_emulator_install::beside::BesideJournal>,
    /// What the page shows for each copy, worked out when the list is read
    /// and after every choice (never per frame: it reads the saved choices).
    beside_listed: Vec<BesideCopy>,
    /// Unfinished installs were looked at once, at the app's start.
    beside_recovered: bool,
    /// The worker of that look (it may check, finish or remove a copy); no
    /// install or Undo beside starts until it is done.
    beside_recovery: Option<Receiver<Vec<(String, String, BesideRecovery)>>>,
    /// Notes from the recovery at start, kept until the person closes them.
    beside_recovery_notes: Vec<BesideRecoveryNote>,
    beside_finished: Option<BesideFinished>,
    side_by_side_reviews: BTreeMap<
        &'static str,
        Result<archivefs_core::managed_emulator_install::review::AppImageInstallReview, String>,
    >,
    entries: BTreeMap<&'static str, EmulatorDownloadEntryState>,
    task: Option<(String, Receiver<TaskResult>)>,
    cancellation: Option<EmulatorDownloadCancellation>,
    progress: Arc<Mutex<Option<EmulatorDownloadProgress>>>,
    /// Set to the emulator id when an install completes, so the app can
    /// refresh discovery / Doctor / readiness exactly once.
    completed_install: Option<String>,
    refreshed: bool,
}

impl EmulatorDownloadPageState {
    /// The managed (automated AppImage lane) emulators, catalogue order.
    fn managed_specs() -> impl Iterator<Item = &'static EmulatorDownloadSpec> {
        EMULATOR_DOWNLOAD_CATALOGUE.iter().filter(|spec| {
            spec.distribution == EmulatorDistribution::GithubAppImage
                || archivefs_core::emulator_download::is_link_only(spec.id)
        })
    }

    /// The approval-bound bootstrap view is deliberately limited to the two
    /// policy lanes integrated in the clean release branch.
    fn managed_bootstrap_specs() -> impl Iterator<Item = &'static EmulatorDownloadSpec> {
        Self::managed_specs().filter(|spec| matches!(spec.id, "pcsx2" | "ppsspp"))
    }

    /// Recompute every non-transient entry from on-disk discovery. Called
    /// on first show and after an install completes. Never disturbs an
    /// in-flight or terminal-in-this-session entry.
    pub(crate) fn refresh(&mut self) {
        let root = managed_root().ok();
        self.refresh_from_root(root.as_deref());
    }

    /// [`Self::refresh`] against an explicit install root (test seam).
    fn refresh_from_root(&mut self, root: Option<&std::path::Path>) {
        self.refresh_from_root_with_initialization(root, |spec| {
            managed_appimage_is_initialized(spec).unwrap_or(false)
        });
    }

    fn refresh_from_root_with_initialization<F>(
        &mut self,
        root: Option<&std::path::Path>,
        is_initialized: F,
    ) where
        F: Fn(&EmulatorDownloadSpec) -> bool,
    {
        self.refreshed = true;
        for spec in EMULATOR_DOWNLOAD_CATALOGUE {
            let keep = matches!(
                self.entries.get(spec.id),
                Some(state)
                    if state.is_busy()
                        || matches!(
                            state,
                            EmulatorDownloadEntryState::ReadyToDownload(_)
                                | EmulatorDownloadEntryState::AwaitingConfirmation(_)
                                | EmulatorDownloadEntryState::Complete(_)
                                | EmulatorDownloadEntryState::Failed(_)
                                | EmulatorDownloadEntryState::InitializationFailed(_)
                                | EmulatorDownloadEntryState::Cancelled
                        )
            );
            if keep {
                continue;
            }
            let state = if spec.distribution != EmulatorDistribution::GithubAppImage {
                // A link-only emulator (DuckStation) that EmuWiz already
                // manages stays listed as installed, with no download button;
                // otherwise it is the official-page note.
                match root
                    .filter(|_| archivefs_core::emulator_download::is_link_only(spec.id))
                    .and_then(|root| managed_appimage_install(root, spec))
                {
                    Some(binary) => EmulatorDownloadEntryState::Installed(binary),
                    None => EmulatorDownloadEntryState::ManualInstallRequired,
                }
            } else if let Some(binary) = root.and_then(|root| managed_appimage_install(root, spec))
            {
                if matches!(spec.id, "ppsspp" | "pcsx2") && !is_initialized(spec) {
                    EmulatorDownloadEntryState::NeedsInitialization(binary)
                } else {
                    EmulatorDownloadEntryState::Installed(binary)
                }
            } else {
                EmulatorDownloadEntryState::NotInstalled
            };
            self.entries.insert(spec.id, state);
        }
    }

    /// Drain the background task channel and fold the result back in.
    pub(crate) fn poll(&mut self, context: &egui::Context) {
        if !self.refreshed {
            self.refresh();
        }
        if !self.beside_recovered {
            self.recover_beside_at_start(context);
        }
        self.poll_beside_recovery(context);
        // Live progress for whatever operation is running.
        if let Some((id, _)) = &self.task {
            let key = catalogue_id(id);
            let latest = self
                .progress
                .lock()
                .ok()
                .and_then(|progress| progress.clone());
            if !key.is_empty()
                && let Some(progress) = latest
                && self
                    .entries
                    .get(key)
                    .is_some_and(EmulatorDownloadEntryState::is_busy)
            {
                let mapped = match progress.phase {
                    EmulatorDownloadProgressPhase::Downloading => {
                        Some(EmulatorDownloadEntryState::Downloading(progress))
                    }
                    EmulatorDownloadProgressPhase::Validating => {
                        Some(EmulatorDownloadEntryState::Verifying(progress))
                    }
                    EmulatorDownloadProgressPhase::Installing => {
                        Some(EmulatorDownloadEntryState::Installing(progress))
                    }
                    _ => None,
                };
                if let Some(state) = mapped {
                    self.entries.insert(key, state);
                }
            }
        }

        let Some((id, receiver)) = self.task.as_ref() else {
            return;
        };
        let id = id.clone();
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(120));
                return;
            }
            Err(TryRecvError::Disconnected) if self.beside_busy => TaskResult::Beside(BesideFinished {
                undo: false,
                emulator_id: id.clone(),
                version: None,
                ok: false,
                profile_folder: None,
                choice_change: archivefs_core::managed_emulator_install::beside::BesideChoiceChange::Unchanged,
                sentence: "The worker stopped before it finished. If a copy was being installed, EmuWiz finishes or removes it when you next start EmuWiz and open Emulators.".into(),
            }),
            Err(TryRecvError::Disconnected) if self.side_by_side_busy => {
                TaskResult::SideBySide(Box::new(Err(
                    "The side-by-side review worker stopped; retry review. Nothing was installed."
                        .into(),
                )))
            }
            Err(TryRecvError::Disconnected) => TaskResult::Installed(Err(DownloadError::Io(
                "the emulator download background task stopped unexpectedly".into(),
            ))),
        };
        self.task = None;
        self.cancellation = None;
        if let Ok(mut progress) = self.progress.lock() {
            *progress = None;
        }
        self.apply_task_result(&id, result);
        context.request_repaint();
    }

    /// Fold one finished background result into the entry map. Extracted so
    /// state transitions are testable without threads or a network.
    fn apply_task_result(&mut self, id: &str, result: TaskResult) {
        let key = catalogue_id(id);
        if key.is_empty() {
            return;
        }
        match result {
            TaskResult::SideBySide(result) => {
                self.side_by_side_busy = false;
                self.side_by_side_reviews.insert(key, *result);
            }
            TaskResult::Beside(done) => {
                self.beside_busy = false;
                self.beside_message = Some(done.sentence.clone());
                self.beside_finished = Some(done);
                self.refresh_beside_copies();
            }
            TaskResult::Resolved(Ok(plan)) => {
                self.entries.insert(
                    key,
                    EmulatorDownloadEntryState::ReadyToDownload(Box::new(plan)),
                );
            }
            TaskResult::Resolved(Err(error)) => {
                self.entries
                    .insert(key, EmulatorDownloadEntryState::Failed(error));
            }
            TaskResult::Installed(Ok(receipt)) => {
                self.completed_install = Some(key.to_string());
                self.entries
                    .insert(key, EmulatorDownloadEntryState::Complete(Box::new(receipt)));
            }
            TaskResult::Installed(Err(DownloadError::Cancelled)) => {
                self.entries
                    .insert(key, EmulatorDownloadEntryState::Cancelled);
            }
            TaskResult::Installed(Err(error)) => {
                self.entries
                    .insert(key, EmulatorDownloadEntryState::Failed(error));
            }
            TaskResult::Initialized(Ok(receipt)) => {
                self.completed_install = Some(key.to_string());
                self.entries.insert(
                    key,
                    EmulatorDownloadEntryState::Installed(receipt.executable),
                );
            }
            TaskResult::Initialized(Err(error)) => {
                self.entries
                    .insert(key, EmulatorDownloadEntryState::InitializationFailed(error));
            }
        }
    }

    /// The emulator id whose install just completed, consumed once. The app
    /// uses this to re-run discovery / Doctor / readiness.
    pub(crate) fn take_completed_install(&mut self) -> Option<String> {
        self.completed_install.take()
    }

    pub(crate) fn handle(&mut self, action: EmulatorDownloadPageAction, context: egui::Context) {
        match action {
            EmulatorDownloadPageAction::ReviewSideBySide(id, picker) => {
                self.start_side_by_side(id, picker, context)
            }
            EmulatorDownloadPageAction::Resolve(id) => {
                // The person pressed Download: bring the plan into view once
                // when it first appears (`show_entry` takes this back).
                context.data_mut(|data| data.insert_temp(plan_reveal_key(), id.clone()));
                self.start_resolve(id, context)
            }
            EmulatorDownloadPageAction::Install(id) => self.start_install(id, context),
            EmulatorDownloadPageAction::Initialize(id) => self.request_initialization(id),
            EmulatorDownloadPageAction::ConfirmInitialization(id) => {
                self.start_initialization(id, context)
            }
            EmulatorDownloadPageAction::ConfirmReplacement(id) => {
                let key = catalogue_id(&id);
                if let Some(EmulatorDownloadEntryState::ReadyToDownload(plan)) =
                    self.entries.remove(key)
                {
                    self.entries
                        .insert(key, EmulatorDownloadEntryState::AwaitingConfirmation(plan));
                }
            }
            EmulatorDownloadPageAction::Cancel(_) => {
                if let Some(cancellation) = &self.cancellation {
                    cancellation.cancel();
                }
            }
            EmulatorDownloadPageAction::UndoBeside(id, install) => {
                self.start_undo_beside(id, install, context)
            }
            EmulatorDownloadPageAction::Dismiss(id) => {
                let key = catalogue_id(&id);
                self.entries.remove(key);
                self.refresh();
            }
        }
    }

    fn start_resolve(&mut self, id: String, context: egui::Context) {
        if self.task.is_some() {
            return;
        }
        let Some(spec) = emulator_download_spec(&id) else {
            self.entries
                .insert(catalogue_id(&id), EmulatorDownloadEntryState::Unsupported);
            return;
        };
        let key = catalogue_id(&id);
        self.entries
            .insert(key, EmulatorDownloadEntryState::Checking);
        let (sender, receiver) = mpsc::channel();
        self.task = Some((id.clone(), receiver));
        let spec_id = spec.id;
        thread::spawn(move || {
            let result = (|| {
                let root = managed_root().map_err(DownloadError::Io)?;
                let spec = emulator_download_spec(spec_id)
                    .ok_or_else(|| DownloadError::Unsupported("unknown emulator".into()))?;
                let transport = HttpsEmulatorDownloadTransport::new();
                resolve_download_plan(&root, spec, &transport, &EmulatorDownloadOptions::default())
            })();
            let _ = sender.send(TaskResult::Resolved(result));
            context.request_repaint();
        });
    }

    fn start_install(&mut self, id: String, context: egui::Context) {
        if self.task.is_some() {
            return;
        }
        let key = catalogue_id(&id);
        let plan = match self
            .entries
            .get(key)
            .and_then(EmulatorDownloadEntryState::plan)
        {
            // A replacement plan must be in AwaitingConfirmation (checkbox
            // ticked) before Install is honoured.
            Some(plan) if !plan.replaces_existing_managed => plan.clone(),
            Some(plan)
                if matches!(
                    self.entries.get(key),
                    Some(EmulatorDownloadEntryState::AwaitingConfirmation(_))
                ) =>
            {
                plan.clone()
            }
            _ => return,
        };
        let cancellation = EmulatorDownloadCancellation::default();
        self.cancellation = Some(cancellation.clone());
        let progress_handle = Arc::clone(&self.progress);
        if let Ok(mut current) = progress_handle.lock() {
            *current = None;
        }
        let reporter = EmulatorDownloadProgressReporter::new(move |event| {
            if let Ok(mut current) = progress_handle.lock() {
                *current = Some(event);
            }
        });
        let (sender, receiver) = mpsc::channel();
        self.task = Some((id.clone(), receiver));
        self.entries.insert(
            key,
            EmulatorDownloadEntryState::Downloading(EmulatorDownloadProgress {
                phase: EmulatorDownloadProgressPhase::Downloading,
                release_tag: Some(plan.release_tag.clone()),
                asset_name: Some(plan.asset_name.clone()),
                bytes_received: 0,
                total_bytes: None,
            }),
        );
        let plan_for_thread = plan.clone();
        thread::spawn(move || {
            let result = (|| {
                let root = managed_root().map_err(DownloadError::Io)?;
                let transport = HttpsEmulatorDownloadTransport::new();
                let options = EmulatorDownloadOptions {
                    cancellation: Some(cancellation),
                    progress: Some(reporter),
                    ..Default::default()
                };
                download_and_install_resolved(&root, &plan_for_thread, &transport, &options)
            })();
            let _ = sender.send(TaskResult::Installed(result));
            context.request_repaint();
        });
    }

    fn request_initialization(&mut self, id: String) {
        let key = catalogue_id(&id);
        if matches!(
            self.entries.get(key),
            Some(EmulatorDownloadEntryState::NeedsInitialization(_))
        ) {
            let path = match self.entries.remove(key) {
                Some(EmulatorDownloadEntryState::NeedsInitialization(path)) => path,
                _ => return,
            };
            self.entries.insert(
                key,
                EmulatorDownloadEntryState::AwaitingInitializationConfirmation(path),
            );
        }
    }

    fn start_initialization(&mut self, id: String, context: egui::Context) {
        if self.task.is_some() {
            return;
        }
        let key = catalogue_id(&id);
        let Some(EmulatorDownloadEntryState::AwaitingInitializationConfirmation(_)) =
            self.entries.get(key)
        else {
            return;
        };
        let Some(spec) = emulator_download_spec(&id) else {
            return;
        };
        self.entries
            .insert(key, EmulatorDownloadEntryState::Initializing);
        let (sender, receiver) = mpsc::channel();
        self.task = Some((id.clone(), receiver));
        let spec_id = spec.id;
        thread::spawn(move || {
            let result = (|| {
                let root = managed_root().map_err(ManagedAppImageBootstrapError::SpawnFailed)?;
                let spec = emulator_download_spec(spec_id)
                    .ok_or(ManagedAppImageBootstrapError::UnsupportedEmulator)?;
                initialize_managed_appimage(&root, spec)
            })();
            let _ = sender.send(TaskResult::Initialized(result));
            context.request_repaint();
        });
    }

    fn show_specs<I>(&self, ui: &mut egui::Ui, specs: I) -> Option<EmulatorDownloadPageAction>
    where
        I: Iterator<Item = &'static EmulatorDownloadSpec>,
    {
        let mut action = None;
        widgets::card(ui, |ui| {
            ui.heading("Download managed emulators");
            ui.label(
                "EmuWiz can download the official Linux AppImage for these emulators. Nothing is \
                 downloaded until you review the exact release and approve it. Installing an \
                 emulator does not by itself make a game ready to play - that is still decided by \
                 the checks above.",
            );
            ui.add_space(theme::SECTION_GAP);
            for spec in specs {
                let state = self
                    .entries
                    .get(spec.id)
                    .cloned()
                    .unwrap_or(EmulatorDownloadEntryState::NotInstalled);
                ui.group(|ui| {
                    if let Some(row_action) = self.show_entry(ui, spec, &state) {
                        action = Some(row_action);
                    }
                });
                ui.add_space(8.0);
            }
            if Self::managed_specs().next().is_none() {
                widgets::empty_state(
                    ui,
                    "No managed emulators",
                    "No emulator in the catalogue has an automated download lane.",
                    None,
                );
            }
        });
        action
    }

    /// Render the complete managed-emulator catalogue.
    ///
    /// Not currently reached: the app renders `show_bootstrap` instead,
    /// which deliberately presents only the two approval-bound policy
    /// targets (see its doc comment). Kept as the full-catalogue renderer
    /// for when policy admits more entries; wiring it is a product
    /// decision, not a lint fix.
    #[allow(dead_code)]
    pub(crate) fn show(&self, ui: &mut egui::Ui) -> Option<EmulatorDownloadPageAction> {
        self.show_specs(ui, Self::managed_specs())
    }

    /// Render the approval-bound workflow for the two integrated policy
    /// targets. Other catalogue entries are intentionally not presented here.
    pub(crate) fn show_bootstrap(&self, ui: &mut egui::Ui) -> Option<EmulatorDownloadPageAction> {
        let context = ui.ctx().clone();
        let shown =
            |spec: &&EmulatorDownloadSpec| !crate::gui_v2::setup_target::hides(&context, spec.id);
        // One emulator's own page has no download card when it has no download.
        let action = if Self::managed_bootstrap_specs().any(|spec| shown(&spec)) {
            self.show_specs(ui, Self::managed_bootstrap_specs().filter(shown))
        } else {
            None
        };
        if !self.beside_busy && !Self::managed_specs().any(|spec| shown(&spec)) {
            return action;
        }
        self.show_side_by_side(ui).or(action)
    }

    fn show_entry(
        &self,
        ui: &mut egui::Ui,
        spec: &EmulatorDownloadSpec,
        state: &EmulatorDownloadEntryState,
    ) -> Option<EmulatorDownloadPageAction> {
        let id = spec.id.to_string();
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(spec.display_name).strong());
            let busy = self.task.is_some();
            match state {
                EmulatorDownloadEntryState::Installed(_) => {
                    widgets::status_badge(ui, "Installed", widgets::StatusTone::Success);
                }
                EmulatorDownloadEntryState::NeedsInitialization(_) => {
                    widgets::status_badge(ui, "Needs initialization", widgets::StatusTone::Warning);
                }
                EmulatorDownloadEntryState::AwaitingInitializationConfirmation(_)
                | EmulatorDownloadEntryState::Initializing => {
                    widgets::status_badge(ui, "Initializing", widgets::StatusTone::Active);
                }
                EmulatorDownloadEntryState::InitializationFailed(_) => {
                    widgets::status_badge(
                        ui,
                        "Initialization failed",
                        widgets::StatusTone::Blocked,
                    );
                }
                EmulatorDownloadEntryState::NotInstalled => {
                    // A copy of the player's own is above; this is about one
                    // that EmuWiz would fetch.
                    if !crate::gui_v2::setup_target::alone_and_found(ui.ctx()) {
                        widgets::status_badge(ui, "Not installed", widgets::StatusTone::Pending);
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Download emulator"))
                        .clicked()
                    {
                        action = Some(EmulatorDownloadPageAction::Resolve(id.clone()));
                    }
                }
                EmulatorDownloadEntryState::ManualInstallRequired => {
                    widgets::status_badge(ui, "Manual install", widgets::StatusTone::Info);
                }
                EmulatorDownloadEntryState::Unsupported => {
                    widgets::status_badge(ui, "Unsupported", widgets::StatusTone::Blocked);
                }
                EmulatorDownloadEntryState::Checking => {
                    widgets::status_badge(ui, "Checking…", widgets::StatusTone::Active);
                }
                EmulatorDownloadEntryState::ReadyToDownload(_)
                | EmulatorDownloadEntryState::AwaitingConfirmation(_) => {
                    // Once, only after Download was pressed, so it never
                    // fights the person's own scrolling.
                    let wanted = ui
                        .ctx()
                        .data(|data| data.get_temp::<String>(plan_reveal_key()));
                    if wanted.as_deref() == Some(id.as_str()) {
                        ui.ctx()
                            .data_mut(|data| data.remove::<String>(plan_reveal_key()));
                        ui.scroll_to_cursor(Some(egui::Align::Center));
                    }
                    widgets::status_badge(ui, "Ready to install", widgets::StatusTone::Active);
                }
                EmulatorDownloadEntryState::Downloading(_) => {
                    widgets::status_badge(ui, "Downloading", widgets::StatusTone::Active);
                }
                EmulatorDownloadEntryState::Verifying(_) => {
                    widgets::status_badge(ui, "Verifying", widgets::StatusTone::Active);
                }
                EmulatorDownloadEntryState::Installing(_) => {
                    widgets::status_badge(ui, "Installing", widgets::StatusTone::Active);
                }
                EmulatorDownloadEntryState::Complete(_) => {
                    widgets::status_badge(ui, "Installed just now", widgets::StatusTone::Success);
                }
                EmulatorDownloadEntryState::Cancelled => {
                    widgets::status_badge(ui, "Cancelled", widgets::StatusTone::Warning);
                }
                EmulatorDownloadEntryState::Failed(_) => {
                    widgets::status_badge(ui, "Download failed", widgets::StatusTone::Blocked);
                }
            }
        });

        match state {
            EmulatorDownloadEntryState::Installed(path) => {
                ui.label(
                    "An EmuWiz-managed AppImage is installed. Whether a game will launch is still \
                     decided by the readiness checks above.",
                );
                widgets::technical_details(ui, ("emu-dl-installed", spec.id), |ui| {
                    widgets::detail_row(ui, "Path", &path.to_string_lossy());
                });
            }
            EmulatorDownloadEntryState::NeedsInitialization(path) => {
                ui.label(format!(
                    "A managed {} AppImage was found, but it has not created its first-run configuration yet.",
                    spec.display_name
                ));
                ui.label("EmuWiz will start it without a game, wait briefly for it to exit, and verify the configuration it creates.");
                if self.task.is_none()
                    && ui
                        .button(format!("Initialize {}", spec.display_name))
                        .clicked()
                {
                    action = Some(EmulatorDownloadPageAction::Initialize(id.clone()));
                }
                widgets::technical_details(ui, ("emu-dl-initialize", spec.id), |ui| {
                    widgets::detail_row(ui, "Managed AppImage", &path.to_string_lossy());
                });
            }
            EmulatorDownloadEntryState::AwaitingInitializationConfirmation(path) => {
                ui.label(format!(
                    "Initialize {} now? Nothing will be launched with a game, and EmuWiz will not create or edit its configuration.",
                    spec.display_name
                ));
                ui.label("The managed AppImage will be started directly with no shell command and stopped if it exceeds the short setup limit.");
                ui.horizontal(|ui| {
                    if self.task.is_none() && ui.button("Confirm initialization").clicked() {
                        action = Some(EmulatorDownloadPageAction::ConfirmInitialization(
                            id.clone(),
                        ));
                    }
                    if ui.button("Not now").clicked() {
                        action = Some(EmulatorDownloadPageAction::Dismiss(id.clone()));
                    }
                });
                widgets::technical_details(ui, ("emu-dl-initialize-confirm", spec.id), |ui| {
                    widgets::detail_row(ui, "Managed AppImage", &path.to_string_lossy());
                });
            }
            EmulatorDownloadEntryState::Initializing => {
                ui.label("EmuWiz is waiting for the emulator to finish first-run setup. No game was supplied.");
            }
            EmulatorDownloadEntryState::InitializationFailed(error) => {
                ui.label("Initialization did not prove that the emulator is ready. Launch remains blocked.");
                widgets::technical_details(ui, ("emu-dl-initialize-error", spec.id), |ui| {
                    ui.label(error.to_string());
                });
                if self.task.is_none() && ui.button("Try initialization again").clicked() {
                    action = Some(EmulatorDownloadPageAction::Initialize(id.clone()));
                }
            }
            EmulatorDownloadEntryState::NotInstalled => {
                let beside = self
                    .beside_listed
                    .iter()
                    .any(|copy| copy.emulator_id == spec.id);
                ui.label(format!(
                    "{} Download the official {} AppImage from {}.",
                    if beside {
                        "EmuWiz has installed another version beside yours (see Emulators); no main copy was installed by EmuWiz."
                    } else {
                        "Not installed by EmuWiz."
                    },
                    spec.official_project, spec.project_url
                ));
            }
            EmulatorDownloadEntryState::ManualInstallRequired => {
                ui.label(format!(
                    "{} does not have an automated download here. Install it yourself from {} - the \
                     existing setup steps for it still apply.",
                    spec.display_name, spec.project_url
                ));
            }
            EmulatorDownloadEntryState::Unsupported => {
                ui.label("This emulator cannot be downloaded automatically.");
            }
            EmulatorDownloadEntryState::Checking => {
                ui.label(
                    "Looking up the exact stable release and download. Nothing is downloaded yet.",
                );
            }
            EmulatorDownloadEntryState::ReadyToDownload(plan)
            | EmulatorDownloadEntryState::AwaitingConfirmation(plan) => {
                if let Some(row_action) = self.show_confirmation(ui, spec, plan, state) {
                    action = Some(row_action);
                }
            }
            EmulatorDownloadEntryState::Downloading(progress)
            | EmulatorDownloadEntryState::Verifying(progress)
            | EmulatorDownloadEntryState::Installing(progress) => {
                let phase_label = match state {
                    EmulatorDownloadEntryState::Downloading(_) => "Downloading the AppImage",
                    EmulatorDownloadEntryState::Verifying(_) => {
                        "Verifying the download (AppImage and checksum)"
                    }
                    _ => "Installing",
                };
                ui.label(phase_label);
                if let Some(total) = progress.total_bytes.filter(|total| *total > 0) {
                    let fraction = progress.bytes_received as f32 / total as f32;
                    ui.add(egui::ProgressBar::new(fraction.clamp(0.0, 1.0)).show_percentage());
                } else if progress.bytes_received > 0 {
                    ui.label(format!(
                        "{} received",
                        widgets::format_size(Some(progress.bytes_received))
                    ));
                }
                if matches!(state, EmulatorDownloadEntryState::Downloading(_))
                    && ui.button("Cancel").clicked()
                {
                    action = Some(EmulatorDownloadPageAction::Cancel(id.clone()));
                }
            }
            EmulatorDownloadEntryState::Complete(receipt) => {
                ui.label(format!(
                    "Installed {} {}. This does not by itself mean a game is ready to play.",
                    spec.display_name, receipt.release_tag
                ));
                widgets::technical_details(ui, ("emu-dl-receipt", spec.id), |ui| {
                    widgets::detail_row(ui, "Release", &receipt.release_tag);
                    widgets::detail_row(ui, "Asset", &receipt.asset_name);
                    widgets::detail_row(ui, "SHA-256", &receipt.sha256);
                    widgets::detail_row(
                        ui,
                        "Upstream digest verified",
                        if receipt.digest_verified {
                            "yes"
                        } else {
                            "no upstream digest published"
                        },
                    );
                    widgets::detail_row(ui, "Path", &receipt.installed_path.to_string_lossy());
                });
                if ui.button("Dismiss").clicked() {
                    action = Some(EmulatorDownloadPageAction::Dismiss(id.clone()));
                }
            }
            EmulatorDownloadEntryState::Cancelled => {
                ui.label("The download was cancelled. Nothing was installed or changed.");
                if ui.button("Dismiss").clicked() {
                    action = Some(EmulatorDownloadPageAction::Dismiss(id.clone()));
                }
            }
            EmulatorDownloadEntryState::Failed(error) => {
                let (short, technical) = novice_error(error);
                ui.label(short);
                widgets::technical_details(ui, ("emu-dl-error", spec.id), |ui| {
                    ui.label(technical);
                });
                ui.horizontal(|ui| {
                    if self.task.is_none() && ui.button("Try again").clicked() {
                        action = Some(EmulatorDownloadPageAction::Resolve(id.clone()));
                    }
                    if ui.button("Dismiss").clicked() {
                        action = Some(EmulatorDownloadPageAction::Dismiss(id.clone()));
                    }
                });
            }
        }
        action
    }

    fn show_confirmation(
        &self,
        ui: &mut egui::Ui,
        spec: &EmulatorDownloadSpec,
        plan: &EmulatorDownloadPlan,
        state: &EmulatorDownloadEntryState,
    ) -> Option<EmulatorDownloadPageAction> {
        let id = spec.id.to_string();
        let mut action = None;
        ui.label("Review this exact download before it is fetched:");
        widgets::detail_row(ui, "Emulator", &plan.display_name);
        widgets::detail_row(
            ui,
            "Release",
            plan.release_name
                .as_deref()
                .map(|name| format!("{name} ({})", plan.release_tag))
                .as_deref()
                .unwrap_or(&plan.release_tag),
        );
        widgets::detail_row(ui, "File", &plan.asset_name);
        widgets::detail_row(ui, "Source project", &plan.official_project);
        widgets::detail_row(ui, "From", &plan.asset_url);
        widgets::detail_row(ui, "Install to", &plan.destination_path.to_string_lossy());
        widgets::detail_row(
            ui,
            "Checksum",
            plan.expected_sha256.as_deref().unwrap_or(
                "not published by the project (the file is still verified as an AppImage)",
            ),
        );

        let confirmed = matches!(state, EmulatorDownloadEntryState::AwaitingConfirmation(_));
        if plan.replaces_existing_managed {
            widgets::banner(
                ui,
                "This will replace the emulator EmuWiz installed before",
                "An EmuWiz-managed AppImage is already installed here. Installing replaces it. \
                 No previous version is kept.",
                widgets::StatusTone::Warning,
            );
            let mut checkbox = confirmed;
            if ui
                .checkbox(&mut checkbox, "Replace the existing EmuWiz-managed install")
                .changed()
                && checkbox
            {
                action = Some(EmulatorDownloadPageAction::ConfirmReplacement(id.clone()));
            }
        }

        let install_enabled = self.task.is_none() && (!plan.replaces_existing_managed || confirmed);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(install_enabled, egui::Button::new("Install emulator"))
                .clicked()
            {
                action = Some(EmulatorDownloadPageAction::Install(id.clone()));
            }
            if ui.button("Not now").clicked() {
                action = Some(EmulatorDownloadPageAction::Dismiss(id.clone()));
            }
        });
        action
    }
}

/// Resolve a possibly-arbitrary id string to a `'static` catalogue id, or
/// `""` if it is not in the catalogue (never inserted).
fn catalogue_id(id: &str) -> &'static str {
    emulator_download_spec(id).map(|spec| spec.id).unwrap_or("")
}

/// A short, plain-language message plus the raw technical detail for one
/// typed backend failure. The short line is shown first; the raw error goes
/// under "Technical details".
pub(crate) fn novice_error(error: &DownloadError) -> (String, String) {
    let short = match error {
        DownloadError::Cancelled => "The download was cancelled. Nothing was installed.",
        DownloadError::HttpStatus(_)
        | DownloadError::Io(_)
        | DownloadError::TruncatedTransfer { .. }
        | DownloadError::ContentLengthInvalid => {
            "The download did not finish. Check your internet connection and try again."
        }
        DownloadError::ReleaseNotFound => {
            "EmuWiz could not find a stable release to download safely."
        }
        DownloadError::AmbiguousRelease(_) | DownloadError::InvalidRelease(_) => {
            "The project's release list was not something EmuWiz could pick from safely."
        }
        DownloadError::InvalidAsset(_) => {
            "EmuWiz could not find exactly one Linux x86_64 AppImage in that release."
        }
        DownloadError::ChecksumMismatch { .. } => {
            "The downloaded file did not match the checksum the project published. It was not installed."
        }
        DownloadError::InvalidImage | DownloadError::TooSmall => {
            "The downloaded file was not a valid Linux AppImage. It was not installed."
        }
        DownloadError::TooLarge => {
            "The download was larger than EmuWiz's safety limit and was stopped."
        }
        DownloadError::InvalidDigest(_) => {
            "The checksum the project published was not in a form EmuWiz could verify."
        }
        DownloadError::RedirectRejected(_) | DownloadError::RedirectLimit => {
            "The download tried to send EmuWiz somewhere it does not trust. It was stopped."
        }
        DownloadError::Unsupported(_) => "This emulator cannot be downloaded automatically here.",
    };
    (short.to_string(), error.to_string())
}

#[cfg(test)]
impl EmulatorDownloadPageState {
    pub(crate) fn entry(&self, id: &str) -> Option<&EmulatorDownloadEntryState> {
        self.entries.get(catalogue_id(id))
    }

    pub(crate) fn test_refresh_from_root(&mut self, root: &std::path::Path) {
        // Keep this seam independent of the developer's real HOME/XDG
        // configuration. Production refresh still performs the real evidence
        // lookup through `managed_appimage_is_initialized`.
        self.refresh_from_root_with_initialization(Some(root), |_| false);
    }

    fn test_ingest(&mut self, id: &str, result: TaskResult) {
        self.apply_task_result(id, result);
    }

    fn test_set_needs_initialization(&mut self, id: &str, path: PathBuf) {
        self.entries.insert(
            catalogue_id(id),
            EmulatorDownloadEntryState::NeedsInitialization(path),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::emulator_download::{
        EmulatorDownloadPlan, EmulatorDownloadReceipt, ReleaseSelectionPolicy, install_appimage_at,
    };
    use std::path::PathBuf;

    #[test]
    fn the_old_side_by_side_readiness_group_is_gone_from_bootstrap_confirmation() {
        fn text(shape: &egui::epaint::Shape, lines: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(t) => lines.push(t.galley.text().to_string()),
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        text(shape, lines);
                    }
                }
                _ => {}
            }
        }
        let mut state = EmulatorDownloadPageState::default();
        let p = plan("pcsx2", false, "/nonexistent/not-written".into());
        state.test_ingest("pcsx2", TaskResult::Resolved(Ok(p)));
        let output = egui::Context::default().run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 2000.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(state.show_bootstrap(ui).is_none());
                });
            },
        );
        let mut lines = Vec::new();
        for shape in output.shapes {
            text(&shape.shape, &mut lines);
        }
        let text = lines.join("\n");
        // The developer-language readiness group is gone; the plan itself is shown.
        assert!(!text.contains("Side-by-side AppImage readiness"), "{text}");
        assert!(
            !text.contains("Side-by-side installation is disabled"),
            "{text}"
        );
        assert!(!text.contains("Metadata refused:"), "{text}");
        assert!(text.contains("Checksum"), "{text}");
        assert!(state.task.is_none());
    }

    fn plan(id: &str, replaces: bool, dest: PathBuf) -> EmulatorDownloadPlan {
        EmulatorDownloadPlan {
            asset_size: None,
            emulator_id: id.to_string(),
            display_name: "PCSX2".into(),
            distribution: EmulatorDistribution::GithubAppImage,
            official_project: "PCSX2".into(),
            project_url: "https://github.com/PCSX2/pcsx2".into(),
            release_tag: "v1.2.3".into(),
            release_name: Some("Stable release".into()),
            asset_name: "pcsx2-x86_64.AppImage".into(),
            asset_url:
                "https://github.com/PCSX2/pcsx2/releases/download/v1.2.3/pcsx2-x86_64.AppImage"
                    .into(),
            expected_sha256: None,
            upstream_digest: None,
            destination_path: dest,
            selection_policy: ReleaseSelectionPolicy::default(),
            replaces_existing_managed: replaces,
        }
    }

    fn receipt(id: &str, dest: PathBuf) -> EmulatorDownloadReceipt {
        EmulatorDownloadReceipt {
            emulator_id: id.to_string(),
            release_tag: "v1.2.3".into(),
            asset_name: "pcsx2-x86_64.AppImage".into(),
            installed_path: dest,
            sha256: "0".repeat(64),
            upstream_digest: None,
            digest_verified: false,
        }
    }

    fn image() -> Vec<u8> {
        let mut bytes = vec![0u8; 1_048_576];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes
    }

    #[test]
    fn refresh_classifies_managed_vs_manual_vs_missing() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = EmulatorDownloadPageState::default();
        state.test_refresh_from_root(temp.path());
        // GithubAppImage lane, nothing installed.
        assert_eq!(
            state.entry("pcsx2"),
            Some(&EmulatorDownloadEntryState::NotInstalled)
        );
        // Manual lane emulators are never offered a managed download.
        assert_eq!(
            state.entry("dolphin"),
            Some(&EmulatorDownloadEntryState::ManualInstallRequired)
        );
        assert_eq!(
            state.entry("shadps4"),
            Some(&EmulatorDownloadEntryState::ManualInstallRequired)
        );

        // Lay down a real managed install and re-classify. A fresh isolated
        // profile has no emulator-owned first-run evidence yet, so PCSX2 is
        // installed but still needs its explicit initialization step. The
        // old expectation passed only when the test inherited a developer's
        // real PCSX2 configuration from HOME/XDG.
        let spec = emulator_download_spec("pcsx2").unwrap();
        let destination = install_appimage_at(temp.path(), spec, &image(), None).unwrap();
        state.test_refresh_from_root(temp.path());
        assert_eq!(
            state.entry("pcsx2"),
            Some(&EmulatorDownloadEntryState::NeedsInitialization(
                destination
            ))
        );
    }

    #[test]
    fn initialized_managed_bootstrap_emulators_are_installed() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = EmulatorDownloadPageState::default();
        let pcsx2 = emulator_download_spec("pcsx2").unwrap();
        let ppsspp = emulator_download_spec("ppsspp").unwrap();
        let pcsx2_path = install_appimage_at(temp.path(), pcsx2, &image(), None).unwrap();
        let ppsspp_path = install_appimage_at(temp.path(), ppsspp, &image(), None).unwrap();

        state.refresh_from_root_with_initialization(Some(temp.path()), |spec| {
            matches!(spec.id, "pcsx2" | "ppsspp")
        });

        assert_eq!(
            state.entry("pcsx2"),
            Some(&EmulatorDownloadEntryState::Installed(pcsx2_path))
        );
        assert_eq!(
            state.entry("ppsspp"),
            Some(&EmulatorDownloadEntryState::Installed(ppsspp_path))
        );
    }

    #[test]
    fn refresh_is_read_only_and_never_creates_the_managed_tree() {
        // Opening Emulator Setup runs this discovery pass. It must classify
        // every catalogue entry without writing anything - no `emulators/`
        // directory, no provenance marker, no placeholder binary.
        let temp = tempfile::tempdir().unwrap();
        let mut state = EmulatorDownloadPageState::default();
        state.test_refresh_from_root(temp.path());
        assert_eq!(
            state.entry("pcsx2"),
            Some(&EmulatorDownloadEntryState::NotInstalled)
        );
        assert!(
            std::fs::read_dir(temp.path()).unwrap().next().is_none(),
            "discovery must not create anything under the managed root"
        );
        // Re-running discovery is still inert.
        state.test_refresh_from_root(temp.path());
        assert!(std::fs::read_dir(temp.path()).unwrap().next().is_none());
    }

    #[test]
    fn an_existing_managed_link_only_emulator_stays_listed_without_a_download() {
        let temp = tempfile::tempdir().unwrap();
        let duck = emulator_download_spec("duckstation").unwrap();
        let directory = temp.path().join("emulators/duckstation");
        std::fs::create_dir_all(&directory).unwrap();
        let binary = directory.join(duck.installed_binary);
        std::fs::write(&binary, b"x").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(directory.join("install.json"), b"{}").unwrap();
        let mut state = EmulatorDownloadPageState::default();
        state.test_refresh_from_root(temp.path());
        assert_eq!(
            state.entry("duckstation"),
            Some(&EmulatorDownloadEntryState::Installed(binary))
        );
        // Without a managed copy it is only the official-page note.
        let empty = tempfile::tempdir().unwrap();
        let mut none = EmulatorDownloadPageState::default();
        none.test_refresh_from_root(empty.path());
        assert_eq!(
            none.entry("duckstation"),
            Some(&EmulatorDownloadEntryState::ManualInstallRequired)
        );
    }

    #[test]
    fn manual_lane_emulator_never_exposes_a_managed_download_row() {
        // The section only iterates GithubAppImage-lane specs.
        let ids: Vec<_> = EmulatorDownloadPageState::managed_specs()
            .map(|spec| spec.id)
            .collect();
        assert!(ids.contains(&"pcsx2"));
        assert!(!ids.contains(&"dolphin"));
        assert!(!ids.contains(&"scummvm"));
        assert!(!ids.contains(&"shadps4"));
        assert!(!ids.contains(&"retroarch"));
    }

    #[test]
    fn managed_bootstrap_view_contains_only_pcsx2_and_ppsspp() {
        let ids: Vec<_> = EmulatorDownloadPageState::managed_bootstrap_specs()
            .map(|spec| spec.id)
            .collect();
        assert_eq!(ids, vec!["pcsx2", "ppsspp"]);
    }

    #[test]
    fn a_resolved_plan_moves_to_ready_to_download_not_installing() {
        let mut state = EmulatorDownloadPageState::default();
        let dest = PathBuf::from("/data/emulators/pcsx2/pcsx2.AppImage");
        state.test_ingest(
            "pcsx2",
            TaskResult::Resolved(Ok(plan("pcsx2", false, dest.clone()))),
        );
        match state.entry("pcsx2") {
            Some(EmulatorDownloadEntryState::ReadyToDownload(resolved)) => {
                assert_eq!(resolved.release_tag, "v1.2.3");
                assert_eq!(resolved.destination_path, dest);
            }
            other => panic!("expected ReadyToDownload, got {other:?}"),
        }
        // No install started - take_completed_install is still None.
        assert!(state.take_completed_install().is_none());
    }

    #[test]
    fn install_is_not_started_without_confirmation_for_a_replacement_plan() {
        let ctx = egui::Context::default();
        let mut state = EmulatorDownloadPageState::default();
        let dest = PathBuf::from("/data/emulators/pcsx2/pcsx2.AppImage");
        state.test_ingest(
            "pcsx2",
            TaskResult::Resolved(Ok(plan("pcsx2", true, dest.clone()))),
        );
        // Install click on a replacement plan that has NOT been confirmed:
        // nothing happens (no task, still ReadyToDownload).
        state.handle(
            EmulatorDownloadPageAction::Install("pcsx2".into()),
            ctx.clone(),
        );
        assert!(state.task.is_none());
        assert!(matches!(
            state.entry("pcsx2"),
            Some(EmulatorDownloadEntryState::ReadyToDownload(_))
        ));

        // After explicit confirmation it becomes AwaitingConfirmation.
        state.handle(
            EmulatorDownloadPageAction::ConfirmReplacement("pcsx2".into()),
            ctx.clone(),
        );
        assert!(matches!(
            state.entry("pcsx2"),
            Some(EmulatorDownloadEntryState::AwaitingConfirmation(_))
        ));
    }

    #[test]
    fn a_successful_install_flags_a_readiness_refresh_exactly_once() {
        let mut state = EmulatorDownloadPageState::default();
        let dest = PathBuf::from("/data/emulators/pcsx2/pcsx2.AppImage");
        state.test_ingest(
            "pcsx2",
            TaskResult::Installed(Ok(receipt("pcsx2", dest.clone()))),
        );
        assert!(matches!(
            state.entry("pcsx2"),
            Some(EmulatorDownloadEntryState::Complete(_))
        ));
        assert_eq!(state.take_completed_install().as_deref(), Some("pcsx2"));
        // Consumed - not raised again.
        assert!(state.take_completed_install().is_none());
    }

    #[test]
    fn a_failed_install_keeps_the_typed_error_for_technical_details() {
        let mut state = EmulatorDownloadPageState::default();
        state.test_ingest(
            "pcsx2",
            TaskResult::Installed(Err(DownloadError::ChecksumMismatch {
                expected: "aa".into(),
                actual: "bb".into(),
            })),
        );
        match state.entry("pcsx2") {
            Some(EmulatorDownloadEntryState::Failed(error)) => {
                let (short, technical) = novice_error(error);
                assert!(short.to_lowercase().contains("checksum"));
                assert!(technical.contains("aa") && technical.contains("bb"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        // A cancelled install is its own state, never Failed.
        state.test_ingest(
            "pcsx2",
            TaskResult::Installed(Err(DownloadError::Cancelled)),
        );
        assert!(matches!(
            state.entry("pcsx2"),
            Some(EmulatorDownloadEntryState::Cancelled)
        ));
    }

    #[test]
    fn every_typed_download_error_has_a_distinct_plain_language_lead() {
        let errors = [
            DownloadError::Cancelled,
            DownloadError::HttpStatus(503),
            DownloadError::ReleaseNotFound,
            DownloadError::AmbiguousRelease("x".into()),
            DownloadError::InvalidAsset("x".into()),
            DownloadError::ChecksumMismatch {
                expected: "a".into(),
                actual: "b".into(),
            },
            DownloadError::InvalidImage,
            DownloadError::TooLarge,
            DownloadError::RedirectRejected("x".into()),
            DownloadError::Unsupported("x".into()),
        ];
        for error in errors {
            let (short, technical) = novice_error(&error);
            assert!(!short.is_empty());
            assert!(!technical.is_empty());
            // The plain lead never simply echoes the raw Display string.
            assert_ne!(short, technical);
        }
    }

    #[test]
    fn dismiss_returns_a_terminal_entry_to_discovery_state() {
        let ctx = egui::Context::default();
        let temp = tempfile::tempdir().unwrap();
        let mut state = EmulatorDownloadPageState::default();
        state.test_refresh_from_root(temp.path());
        state.test_ingest("pcsx2", TaskResult::Installed(Err(DownloadError::TooLarge)));
        assert!(matches!(
            state.entry("pcsx2"),
            Some(EmulatorDownloadEntryState::Failed(_))
        ));
        state.handle(EmulatorDownloadPageAction::Dismiss("pcsx2".into()), ctx);
        // refresh() inside Dismiss uses the real data dir; the entry is at
        // least no longer a Failed card.
        assert!(!matches!(
            state.entry("pcsx2"),
            Some(EmulatorDownloadEntryState::Failed(_))
        ));
    }

    #[test]
    fn initialization_requires_a_separate_explicit_confirmation() {
        let ctx = egui::Context::default();
        let mut state = EmulatorDownloadPageState::default();
        state.test_set_needs_initialization("ppsspp", PathBuf::from("/managed/ppsspp.AppImage"));
        state.handle(EmulatorDownloadPageAction::Initialize("ppsspp".into()), ctx);
        assert!(matches!(
            state.entry("ppsspp"),
            Some(EmulatorDownloadEntryState::AwaitingInitializationConfirmation(_))
        ));
        assert!(state.task.is_none());
    }
}
