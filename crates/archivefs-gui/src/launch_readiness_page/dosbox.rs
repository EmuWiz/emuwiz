//! Play for DOS games: DOSBox inside the bubblewrap sandbox.
//!
//! This is only the GUI over the core engine in
//! `archivefs_core::launch::{dosbox_autoexec, dosbox_execution, dosbox_sandbox}`.
//! It adds no launch logic of its own:
//!
//! 1. A background check finds the folder carrying the game's own
//!    `dosbox.conf`, the installed DOSBox, reviews `[autoexec]`, builds the
//!    command plan, asks the sandbox whether it would accept the grants, and
//!    probes that bubblewrap works on this machine. Every refusal is shown as
//!    a sentence; nothing is offered while any check fails.
//! 2. The user reads the folder that will be exposed (writable, to the game
//!    only), the start command and what else is shared, then explicitly
//!    approves them. The approval is minted by the core review itself and is
//!    kept only in memory for the review on screen.
//!    A game whose folder is linked into the library is reviewed in the real
//!    folder the link leads to. That folder is never made writable: the
//!    check also proves that this computer can give the game a private
//!    writable layer under EmuWiz's data folder, and refuses in words when
//!    it cannot. "Reset this game's changes" moves that layer aside.
//! 3. Launch goes through the shared standalone launch state to
//!    `preflight_and_launch_dosbox`, which re-reviews the folder, refuses if
//!    anything approved has moved, and only ever spawns inside the sandbox.
//!    There is no unsandboxed path, no Stop action and no "the game ran" claim.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::launch::dosbox_autoexec::AutoexecEffect;
use archivefs_core::launch::dosbox_sandbox::sandboxed_command;
use archivefs_core::launch::planning::CanonicalIdentityStatus;
use archivefs_core::launch::{
    BWRAP_PATH, DosBoxBindingRefusal, DosBoxConfigStatus, DosBoxGameReview, DosBoxHostAccess,
    DosBoxLaunchExecutionError, DosBoxLaunchPreflightErrorKind, DosBoxLaunchRequest,
    DosBoxLaunchSpawnError, DosBoxNativeLaunchBinding, DosBoxSandboxError,
    build_dosbox_command_plan, discover_dosbox_config, locate_dosbox_game_directory, probe_sandbox,
    resolve_dosbox_native_launch_binding,
};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui;

use super::{StandaloneLaunchRequest, StandaloneLaunchState};
use crate::ui::{components as widgets, theme};
use kept_changes::KeptAction;

/// The canonical platform DOSBox serves.
pub(crate) const DOS_PLATFORM_ID: &str = archivefs_core::launch::DOSBOX_SUPPORTED_PLATFORM_ID;

/// The tracking key the shared standalone launch state uses for DOSBox.
pub(super) const ADAPTER_KEY: &str = "DOSBox";

/// Everything a clean check found. Only this, plus an approval minted from
/// `review`, can become a launch request.
#[derive(Debug, Clone)]
pub(crate) struct DosBoxReady {
    pub(crate) review: DosBoxGameReview,
    pub(crate) binding: DosBoxNativeLaunchBinding,
    pub(crate) access: DosBoxHostAccess,
    /// Present when the game folder is linked into the library.
    pub(crate) linked: Option<LinkedReady>,
}

/// A linked game folder, and the game's kept changes as they were when it
/// was checked.
#[derive(Debug, Clone)]
pub(crate) struct LinkedReady {
    pub(crate) game: archivefs_core::launch::LinkedDosBoxGame,
    /// The folder that holds what the game changed, when it has one.
    pub(crate) changes: Option<archivefs_core::launch::dosbox_overlay::GameOverlay>,
    /// Set when those changes replace the reviewed `dosbox.conf` or start
    /// program: the game is not started until they are reset.
    pub(crate) replaced: Option<String>,
    /// How the game's changes are kept apart from the original.
    pub(crate) kept_by: KeptBy,
    /// The space each earlier saved disk uses, measured when it was checked.
    pub(crate) sizes: Vec<(PathBuf, u64)>,
    /// Unfinished copies left by a copy that was interrupted, with sizes.
    pub(crate) unfinished: Vec<(PathBuf, u64)>,
    /// What is left of removals that did not end, with sizes.
    pub(crate) removals: Vec<(PathBuf, u64)>,
    /// A "Use this one again" that was stopped halfway.
    pub(crate) interrupted: Option<archivefs_core::launch::dosbox_overlay::InterruptedUseAgain>,
}

/// How a linked game's changes are kept apart from its original folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeptBy {
    /// A private layer over the original; nothing is copied.
    Layer,
    /// EmuWiz's own copy of the game folder, at this path.
    Copy(PathBuf),
    /// This computer cannot layer changes and there is no copy yet: the
    /// player is asked once. The game is not started before the copy exists.
    CopyOffered(archivefs_core::launch::dosbox_folder_copy::CopyOffer),
}

impl LinkedReady {
    pub(crate) fn has_changes(&self) -> bool {
        matches!(self.kept_by, KeptBy::Copy(_))
            || self
                .changes
                .as_ref()
                .is_some_and(archivefs_core::launch::dosbox_overlay::GameOverlay::has_changes)
    }
}

/// The result of one background check of the selected game.
#[derive(Debug, Clone)]
pub(crate) enum DosBoxCheck {
    Ready(Box<DosBoxReady>),
    /// Plain sentences saying why DOSBox is not offered; never empty.
    Refused(Vec<String>),
}

fn refused(reason: impl Into<String>) -> DosBoxCheck {
    DosBoxCheck::Refused(vec![reason.into()])
}

/// The full read-only check. `binding` and `bwrap` are injected so tests
/// never depend on what is installed. Nothing is started except the sandbox
/// probe (`true` inside bubblewrap); no game file is changed.
pub(crate) fn check_dosbox_game(
    selected: &Path,
    identity: &CanonicalIdentityStatus,
    binding: Result<DosBoxNativeLaunchBinding, DosBoxBindingRefusal>,
    access: DosBoxHostAccess,
    bwrap: &Path,
) -> DosBoxCheck {
    check_dosbox_game_in(
        selected,
        identity,
        binding,
        access,
        bwrap,
        archivefs_core::launch::dosbox_overlay::OverlayStore::in_data_dir(),
    )
}

/// [`check_dosbox_game`] with the place linked games' changes are kept, so
/// tests never use the real data folder.
pub(crate) fn check_dosbox_game_in(
    selected: &Path,
    identity: &CanonicalIdentityStatus,
    binding: Result<DosBoxNativeLaunchBinding, DosBoxBindingRefusal>,
    access: DosBoxHostAccess,
    bwrap: &Path,
    overlays: Result<archivefs_core::launch::dosbox_overlay::OverlayStore, String>,
) -> DosBoxCheck {
    match identity {
        CanonicalIdentityStatus::Unknown => {}
        CanonicalIdentityStatus::Resolved(resolved) if resolved.platform_id == DOS_PLATFORM_ID => {}
        _ => {
            return refused(
                "EmuWiz has not verified this game as a DOS game, so DOSBox is not offered.",
            );
        }
    }
    // A game reached through a library link is resolved once by the shared
    // link gate; everything below reads the real folder, which is never
    // written. An unusable link is refused here with the gate's reason.
    let linked = match archivefs_core::launch::locate_linked_dosbox_game(selected) {
        Ok(linked) => linked,
        Err(reason) => {
            return refused(format!(
                "This linked game cannot be used: {}. Nothing was changed.",
                reason.trim_end_matches('.')
            ));
        }
    };
    let real_selection = linked.as_ref().map_or_else(
        || selected.to_path_buf(),
        |linked| linked.folder.real.clone(),
    );
    let selected = real_selection.as_path();
    match std::fs::canonicalize(selected) {
        Ok(real) if real != selected => {
            return refused(format!(
                "The selected game path {} is not canonical or passes through a symbolic link. Select the real folder or executable at {}, then check again.",
                selected.display(),
                real.display()
            ));
        }
        Err(error) => {
            return refused(format!(
                "The selected game path {} is unavailable: {error}. Restore it, then check again.",
                selected.display()
            ));
        }
        _ => {}
    }
    let Some(game_directory) = locate_dosbox_game_directory(selected, None) else {
        return refused(format!(
            "No folder with a usable dosbox.conf was found at {} or the folders just above it. \
             EmuWiz only starts DOS games whose own dosbox.conf has an [autoexec] section naming \
             the program to run; it never picks a program from the file names.",
            selected.display()
        ));
    };
    let mut reasons = Vec::new();
    if let Err(refusal) = &binding {
        reasons.push(format!(
            "DOSBox is not installed or cannot be used: {}. Install DOSBox Staging (or DOSBox) \
             from your distribution, then check again.",
            refusal.detail().trim_end_matches('.')
        ));
    }
    let review = match archivefs_core::launch::review_dosbox_game_directory(&game_directory) {
        Ok(review) => review,
        Err(problem) => {
            reasons.push(problem.explanation());
            return DosBoxCheck::Refused(reasons);
        }
    };
    reasons.extend(review.problems.iter().map(|problem| problem.explanation()));
    if review.is_approvable()
        && let Err(reason) =
            archivefs_core::launch::UserApprovedDosBoxTarget::validate_review_paths(&review)
    {
        reasons.push(reason);
    }

    let config = discover_dosbox_config(&game_directory, &TrustedRoots::none());
    if !matches!(&config, DosBoxConfigStatus::Verified { config_path, .. } if *config_path == review.config_path)
    {
        reasons.push("dosbox.conf changed while it was being checked. Check again.".into());
    }
    // Preview validation only. No launch identity is minted until approval.
    let preview_identity =
        CanonicalIdentityStatus::Resolved(archivefs_core::launch::ResolvedIdentity {
            platform_id: DOS_PLATFORM_ID.into(),
            game_key: "dosbox-review-only".into(),
        });
    let plan = build_dosbox_command_plan(&preview_identity, &game_directory, &config, &binding);
    // Binding refusals were already explained above in plainer words.
    reasons.extend(
        plan.blockers
            .iter()
            .filter(|blocker| {
                !matches!(
                    blocker.kind,
                    archivefs_core::launch::LaunchBlockerKind::DosBoxBindingUnavailable
                        | archivefs_core::launch::LaunchBlockerKind::DosBoxVariantUnsupported
                )
            })
            .map(|blocker| sentence(&blocker.detail)),
    );
    if let Some(command) = &plan.command
        && let Err(error) = sandboxed_command(command, &access, bwrap)
    {
        reasons.push(sandbox_sentence(&error));
    }
    if let Err(error) = probe_sandbox(bwrap) {
        reasons.push(sandbox_sentence(&error));
    }
    let mut linked_ready = None;
    if let Some(game) = linked {
        match linked_game_layer(&game, &review, bwrap, overlays) {
            Ok((changes, replaced, kept_by)) => {
                use archivefs_core::launch::dosbox_overlay::bytes_in;
                let sizes = changes.as_ref().map_or_else(Vec::new, |changes| {
                    changes
                        .earlier()
                        .into_iter()
                        .map(|aside| {
                            let bytes = bytes_in(&aside.path);
                            (aside.path, bytes)
                        })
                        .collect()
                });
                let sized = |folders: Vec<PathBuf>| {
                    folders
                        .into_iter()
                        .map(|folder| {
                            let bytes = bytes_in(&folder);
                            (folder, bytes)
                        })
                        .collect::<Vec<_>>()
                };
                let unfinished = changes
                    .as_ref()
                    .map_or_else(Vec::new, |changes| sized(changes.unfinished_copies()));
                let removals = changes
                    .as_ref()
                    .map_or_else(Vec::new, |changes| sized(changes.unfinished_removals()));
                let interrupted = changes
                    .as_ref()
                    .and_then(|changes| changes.interrupted_use_again());
                linked_ready = Some(LinkedReady {
                    game,
                    changes,
                    replaced,
                    kept_by,
                    sizes,
                    unfinished,
                    removals,
                    interrupted,
                });
            }
            Err(reason) => reasons.push(reason),
        }
    }
    let Ok(binding) = binding else {
        return DosBoxCheck::Refused(reasons);
    };
    if !reasons.is_empty() || !review.is_approvable() {
        if reasons.is_empty() {
            reasons.push("The dosbox.conf review did not find one start program.".into());
        }
        return DosBoxCheck::Refused(reasons);
    }
    DosBoxCheck::Ready(Box::new(DosBoxReady {
        review,
        binding,
        access,
        linked: linked_ready,
    }))
}

/// Finds how this computer keeps a linked game's changes apart from the
/// original, and the changes the game already has. A game that has EmuWiz's
/// own copy of its folder stays on it. Otherwise the layer is proved (the
/// whole chain, run once with `true` over throw-away folders); where that
/// fails and the game has no layered changes, the copy is offered with its
/// size and place. `Err` is a sentence.
fn linked_game_layer(
    game: &archivefs_core::launch::LinkedDosBoxGame,
    review: &DosBoxGameReview,
    bwrap: &Path,
    overlays: Result<archivefs_core::launch::dosbox_overlay::OverlayStore, String>,
) -> Result<
    (
        Option<archivefs_core::launch::dosbox_overlay::GameOverlay>,
        Option<String>,
        KeptBy,
    ),
    String,
> {
    use archivefs_core::launch::dosbox_folder_copy;
    use archivefs_core::launch::dosbox_overlay::{RealFolder, changes_replace_reviewed_file};
    let sentence_of = |reason: String| {
        format!(
            "This game's folder is linked, so the original is never changed and what the game \
             saves is kept by EmuWiz instead. That is not possible here: {}.",
            reason.trim_end_matches('.')
        )
    };
    let overlays = overlays.map_err(sentence_of)?;
    let real = RealFolder::inspect(&game.folder.real).map_err(sentence_of)?;
    let changes = overlays.existing(&game.folder.row, &real, &review.config_sha256);
    let mut reviewed = vec![review.config_path.as_path()];
    if let Some(start) = &review.start {
        reviewed.push(start.program_file.as_path());
    }
    if let Some(copy) = changes.as_ref().and_then(dosbox_folder_copy::kept_copy) {
        // Not a refusal of the whole check: the page must still be able to
        // offer the reset that clears it.
        let replaced =
            dosbox_folder_copy::copy_replaces_reviewed_file(&copy, &real.path, &reviewed);
        return Ok((changes, replaced, KeptBy::Copy(copy)));
    }
    if let Err(reason) = archivefs_core::launch::probe_linked_dosbox_in(game, &overlays, bwrap) {
        if changes
            .as_ref()
            .is_some_and(|changes| changes.has_changes())
        {
            return Err(sentence_of(reason));
        }
        // Names and sizes of the original only; the folder for this game's
        // kept changes is made (empty) so the place can be named.
        let overlay = overlays
            .open(&game.folder.row, &real, &review.config_sha256)
            .map_err(sentence_of)?;
        let offer = dosbox_folder_copy::offer(&overlay, &std::sync::atomic::AtomicBool::new(false))
            .map_err(sentence_of)?;
        return Ok((Some(overlay), None, KeptBy::CopyOffered(offer)));
    }
    let replaced = changes
        .as_ref()
        .and_then(|changes| changes_replace_reviewed_file(changes, &reviewed));
    Ok((changes, replaced, KeptBy::Layer))
}

fn sentence(text: &str) -> String {
    let text = text.trim().trim_end_matches('.');
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn sandbox_sentence(error: &DosBoxSandboxError) -> String {
    match error {
        DosBoxSandboxError::Unavailable(detail) => format!(
            "DOSBox only runs inside the bubblewrap sandbox, and the sandbox is not available \
             here: {}.",
            detail.trim_end_matches('.')
        ),
        DosBoxSandboxError::InvalidGrant(detail) => format!(
            "The sandbox refused this game folder or DOSBox installation: {}.",
            detail.trim_end_matches('.')
        ),
    }
}

/// A launch refusal or failure in words, never the debug form of the error.
pub(super) fn dosbox_refusal_text(error: &DosBoxLaunchExecutionError) -> String {
    use DosBoxLaunchPreflightErrorKind as K;
    match error {
        DosBoxLaunchExecutionError::Preflight(preflight) => {
            let detail = preflight.detail.trim().trim_end_matches('.');
            let next = match preflight.kind {
                K::GameDirectoryNotAbsolute
                | K::GameDirectoryNotFound
                | K::GameDirectoryIsSymlink
                | K::GameDirectoryNotDirectory => {
                    "The game folder is no longer where it was checked. Restore it, then check again."
                }
                K::GameDirectoryChanged | K::StartCommandNotApproved => {
                    "Something you approved has changed. Check again and review the folder before approving it again."
                }
                K::ExecutableUnavailable => {
                    "The DOSBox installation changed or is unavailable. Check again."
                }
                K::ConfigNotVerified | K::ConfigPathDrift => {
                    "The game's dosbox.conf changed or moved. Check again."
                }
                K::AutoexecUnsafe => "The game's [autoexec] section no longer passes review.",
                K::CommandBlocked | K::CommandMissing => {
                    "The DOSBox command could not be built safely. Check again."
                }
            };
            format!("DOSBox was not started: {detail}. {next}")
        }
        DosBoxLaunchExecutionError::Spawn(DosBoxLaunchSpawnError::Sandbox(error)) => {
            format!("DOSBox was not started. {}", sandbox_sentence(error))
        }
        DosBoxLaunchExecutionError::Spawn(DosBoxLaunchSpawnError::Spawn(error)) => {
            format!("DOSBox could not be started inside the sandbox: {error}.")
        }
        DosBoxLaunchExecutionError::Linked(reason) => {
            let reason = reason.trim().trim_end_matches('.');
            let mut reason = reason.chars();
            let reason = match reason.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), reason.as_str()),
                None => String::new(),
            };
            format!(
                "DOSBox was not started. {reason}. The original folder and the game's kept \
                 changes were not touched."
            )
        }
    }
}

/// What the user has approved, for exactly the check on screen.
pub(crate) fn launch_request(
    ready: &DosBoxReady,
    target: &archivefs_core::launch::UserApprovedDosBoxTarget,
) -> StandaloneLaunchRequest {
    StandaloneLaunchRequest::DosBox(Box::new(DosBoxLaunchRequest {
        game_directory: ready.review.game_directory.clone(),
        identity: archivefs_core::launch::DosBoxLaunchIdentity::UserApproved(target.clone()),
        expected_executable: ready.binding.executable.clone(),
        expected_variant: ready.binding.variant,
        expected_config_path: ready.review.config_path.clone(),
        approval: target.approval().clone(),
        host_access: ready.access.clone(),
        linked: ready.linked.as_ref().map(|linked| linked.game.clone()),
    }))
}

/// What the sandbox shares besides the game folder, in words.
pub(crate) fn shared_with_dosbox(access: &DosBoxHostAccess) -> String {
    let names: Vec<&str> = access
        .environment
        .iter()
        .filter_map(|(name, _)| match name.as_str() {
            "WAYLAND_DISPLAY" => Some("the Wayland display"),
            "DISPLAY" => Some("the X11 display (other X11 programs can see its window and keys)"),
            _ => None,
        })
        .collect();
    if names.is_empty() {
        "No display was found in this session, so DOSBox may not be able to open a window.".into()
    } else {
        format!(
            "Shared read-only: {}. Not shared: sound, network, your home folder, other games.",
            names.join(" and ")
        )
    }
}

fn effect_label(effect: &AutoexecEffect) -> String {
    match effect {
        AutoexecEffect::Harmless => "no effect outside DOSBox".into(),
        AutoexecEffect::Mount { drive } => format!("mounts part of this folder as {drive}:"),
        AutoexecEffect::SwitchDrive(drive) => format!("switches to {drive}:"),
        AutoexecEffect::ChangeDirectory => "changes folder inside a mounted drive".into(),
        AutoexecEffect::Exit => "closes DOSBox".into(),
        AutoexecEffect::Start => "starts the selected program".into(),
    }
}

type CheckKey = (PathBuf, CanonicalIdentityStatus);

/// The DOSBox part of the shared standalone launch state.
#[derive(Default)]
pub(crate) struct Panel {
    /// The game the Launch page is showing, set by its caller each frame.
    focus: Option<PathBuf>,
    key: Option<CheckKey>,
    job: Option<Receiver<DosBoxCheck>>,
    result: Option<DosBoxCheck>,
    /// Minted from `result`'s review when the user approved it; cleared by
    /// every new check.
    approval: Option<archivefs_core::launch::UserApprovedDosBoxTarget>,
    /// What "Reset this game's changes" did, until the next check.
    reset_note: Option<String>,
    /// The Reset confirmation is open.
    confirm_reset: bool,
    /// The copy of a linked game's folder being made now.
    copy_job: Option<copy::CopyJob>,
    /// The removal whose confirmation is open.
    confirm_remove: Option<Removal>,
    /// Reset, Use again, Keep or Remove being carried out. It goes on when
    /// another game is shown: what it moves must not be left half done.
    kept_job: Option<kept_changes::KeptJob>,
    /// What such an action did, by the game it was for, until that game is
    /// shown: it may end while another one is on screen.
    outcomes: std::collections::BTreeMap<PathBuf, String>,
}

impl Panel {
    pub(crate) fn focus(&mut self, path: Option<&Path>) {
        let next = path.map(Path::to_path_buf);
        if self.focus != next {
            self.approval = None;
            self.key = None;
            self.result = None;
            self.job = None;
            self.reset_note = None;
            self.confirm_reset = false;
            self.confirm_remove = None;
            // A copy for the game that was on screen is not left running
            // unseen: it is cancelled and keeps nothing.
            if let Some(job) = self.copy_job.take() {
                job.cancel();
            }
        }
        self.focus = next;
    }

    fn restart(&mut self, ctx: &egui::Context, key: CheckKey) {
        self.key = Some(key.clone());
        self.result = None;
        self.approval = None;
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (path, identity) = key;
            let result = std::panic::catch_unwind(|| {
                check_dosbox_game(
                    &path,
                    &identity,
                    resolve_dosbox_native_launch_binding(),
                    DosBoxHostAccess::from_session_environment(),
                    Path::new(BWRAP_PATH),
                )
            })
            .unwrap_or_else(|_| refused("The DOSBox check stopped unexpectedly. Check again."));
            let _ = sender.send(result);
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        match job.try_recv() {
            Ok(result) => {
                self.result = Some(result);
                self.job = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.result = Some(refused("The DOSBox check stopped unexpectedly."));
                self.job = None;
            }
        }
    }

    /// Records the user's approval of the review on screen. Returns false
    /// (and records nothing) when that review cannot be approved.
    pub(crate) fn approve(&mut self) -> bool {
        let Some(DosBoxCheck::Ready(ready)) = &self.result else {
            return false;
        };
        let Some(start) = &ready.review.start else {
            return false;
        };
        self.approval = archivefs_core::launch::UserApprovedDosBoxTarget::approve(
            &ready.review,
            &ready.review.game_directory,
            &start.program_file,
        );
        self.approval.is_some()
    }

    /// Whether this game must wait for the action being carried out. Two
    /// library rows can lead to one real folder and so to the same kept
    /// changes; no linked game starts while any are being moved.
    fn waits(&self, ready: &DosBoxReady) -> bool {
        ready.linked.is_some() && self.kept_job.is_some()
    }

    fn request(&self) -> Option<StandaloneLaunchRequest> {
        let (Some(DosBoxCheck::Ready(ready)), Some(approval), Some((path, _))) =
            (&self.result, &self.approval, &self.key)
        else {
            return None;
        };
        if self.focus.as_ref().is_some_and(|focused| focused != path) || self.waits(ready) {
            return None;
        }
        Some(launch_request(ready, approval))
    }
}

/// Shared Blue/Gold review of a possible DOS launch target. A folder/config
/// suggests a review only; explicit approval creates local launch authority.
pub(super) fn show(
    ui: &mut egui::Ui,
    identity: &CanonicalIdentityStatus,
    state: &mut StandaloneLaunchState,
) {
    widgets::card(ui, |ui| {
        ui.strong("DOSBox (sandboxed)");
        let Some(path) = state.dosbox.focus.clone() else {
            ui.label("Open this game's Launch page to check DOSBox.");
            return;
        };
        if let Some(job) = &state.dosbox.kept_job {
            let for_this_game = job.is_for(&path);
            if let Some(outcome) = job.finished() {
                let game = job.game().to_path_buf();
                state.dosbox.outcomes.insert(game, outcome);
                state.dosbox.kept_job = None;
                // Checked again below, also when another linked game is on
                // screen: it may be a second row of the same folder.
                if !matches!(&state.dosbox.result,
                    Some(DosBoxCheck::Ready(ready)) if ready.linked.is_none())
                {
                    state.dosbox.key = None;
                }
            } else if for_this_game {
                // Neither Play nor a check while its files are being moved.
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(job.words());
                });
                return;
            }
        }
        if let Some(outcome) = state.dosbox.outcomes.remove(&path) {
            state.dosbox.reset_note = Some(outcome);
        }
        // Above the check's answer, whatever that is: also when the check
        // that follows is refused.
        if let Some(note) = &state.dosbox.reset_note {
            ui.label(note);
        }
        let key = (path, identity.clone());
        let launching = state.is_active();
        if state.dosbox.key.as_ref() != Some(&key) {
            if launching {
                // Never show another game's check; wait for the running one.
                ui.label(
                    "Another game is running. Close it, then DOSBox is checked for this game.",
                );
                return;
            }
            state.dosbox.restart(ui.ctx(), key.clone());
        }
        state.dosbox.poll();
        let mut check_again = false;
        match &state.dosbox.result {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking the game folder, DOSBox and the sandbox…");
                });
            }
            Some(DosBoxCheck::Refused(reasons)) => {
                widgets::banner(
                    ui,
                    "DOSBox will not start this game",
                    "Nothing was started and no file was changed.",
                    widgets::StatusTone::Blocked,
                );
                for reason in reasons {
                    ui.label(format!("• {reason}"));
                }
                check_again = ui.button("Check again").clicked();
            }
            Some(DosBoxCheck::Ready(ready)) => {
                let ready = ready.clone();
                check_again = show_ready(ui, &ready, state);
            }
        }
        if check_again && !state.is_active() {
            state.dosbox.restart(ui.ctx(), key);
        }
    });
}

/// Returns whether the user asked to check again.
fn show_ready(ui: &mut egui::Ui, ready: &DosBoxReady, state: &mut StandaloneLaunchState) -> bool {
    let review = &ready.review;
    let Some(start) = review.start.as_ref() else {
        return false;
    };
    ui.label("Local DOS launch target — not a DAT-verified game release.");
    ui.label(format!("Game folder: {}", review.game_directory.display()));
    match &ready.linked {
        None => {
            ui.label(
                "DOSBox runs in a sandbox. The game can read and change every file in this \
                 folder (that is how its saves work), and nothing else of yours.",
            );
        }
        Some(linked) => {
            match &linked.kept_by {
                KeptBy::Layer => {
                    ui.label(LINKED_EXPLANATION);
                    if let Some(changes) = &linked.changes {
                        let how = match changes.mechanism().as_deref() {
                            Some("bubblewrap-overlay") => " (layered by the sandbox itself)",
                            Some("unshare-overlay") => {
                                " (layered by a mount step before the sandbox)"
                            }
                            _ => "",
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "This game's changes are kept in: {}{how}",
                                changes.mount.upper.display()
                            ))
                            .small()
                            .color(theme::muted(ui)),
                        );
                    }
                }
                KeptBy::Copy(copy) => {
                    ui.label(COPY_EXPLANATION);
                    ui.small(COPY_REMOVAL);
                    ui.label(
                        egui::RichText::new(format!("EmuWiz's copy is in: {}", copy.display()))
                            .small()
                            .color(theme::muted(ui)),
                    );
                }
                KeptBy::CopyOffered(_) => {}
            }
            if let Some(stopped) = &linked.interrupted {
                ui.label(interrupted_words(stopped));
            }
        }
    }
    if let Some(linked) = &ready.linked
        && let KeptBy::CopyOffered(offer) = &linked.kept_by
    {
        return show_copy_offer(ui, ready, linked, offer, state);
    }
    ui.label(format!(
        "{}: {}",
        ready.binding.variant.label(),
        ready.binding.executable.display()
    ));
    ui.label(shared_with_dosbox(&ready.access));
    ui.label(format!(
        "Start command (line {} of dosbox.conf): {}",
        start.line, start.command_text
    ));
    ui.label(format!("Starts: {}", start.program_file.display()));
    egui::CollapsingHeader::new(format!("All {} [autoexec] lines", review.lines.len()))
        .id_salt("dosbox-autoexec-lines")
        .show(ui, |ui| {
            for line in &review.lines {
                ui.label(format!(
                    "{:>3}  {}  — {}",
                    line.number,
                    line.text,
                    effect_label(&line.effect)
                ));
            }
        });
    ui.add_space(4.0);
    let mut check_again = false;
    let replaced = ready
        .linked
        .as_ref()
        .and_then(|linked| linked.replaced.as_deref());
    match state.dosbox.request() {
        _ if replaced.is_some() => {
            widgets::banner(
                ui,
                "This game's kept changes must be reset first",
                &sentence(replaced.unwrap_or_default()),
                widgets::StatusTone::Blocked,
            );
            check_again = ui.button("Check again").clicked();
        }
        _ if state.dosbox.waits(ready) => {
            ui.label(WAITS_FOR_KEPT_CHANGES);
        }
        None => {
            ui.label(
                "Approving lets this game change files in its folder. Only approve a game you \
                 trust; the sandbox limits the damage, it is not a guarantee.",
            );
            ui.horizontal(|ui| {
                if ui.button("Allow this folder and start command").clicked() {
                    state.dosbox.approve();
                }
                check_again = ui.button("Check again").clicked();
            });
        }
        Some(request) => {
            ui.label(
                egui::RichText::new("User-approved for this session. EmuWiz checks everything again before DOSBox starts.")
                    .small()
                    .color(theme::muted(ui)),
            );
            super::show_standalone_launch_action(ui, state, request);
            if !state.is_active() {
                ui.horizontal(|ui| {
                    if ui.button("Withdraw approval").clicked() {
                        state.dosbox.approval = None;
                    }
                    check_again = ui.button("Check again").clicked();
                });
            }
        }
    }
    // Never while the game is running: its layer is in use then. One action
    // at a time, also when the one still running is for another game.
    if let Some(linked) = &ready.linked
        && !state.is_active()
        && state.dosbox.kept_job.is_none()
    {
        if linked.has_changes()
            && ui
                .button(RESET_LABEL)
                .on_hover_text(
                    "Asks first. Everything this game saved or changed is moved aside (nothing \
                     is deleted) and can be brought back. The original folder is not involved.",
                )
                .clicked()
        {
            state.dosbox.confirm_reset = true;
        }
        // Owner instruction 11 (2026-12-05): Reset asks first.
        if state.dosbox.confirm_reset {
            let game = super::kept_disk::game_name(&ready.review.game_directory);
            match super::kept_disk::confirm_reset(ui.ctx(), &game, None) {
                Some(true) => {
                    state.dosbox.confirm_reset = false;
                    start_kept_action(ui, linked, KeptAction::Reset, state);
                }
                Some(false) => state.dosbox.confirm_reset = false,
                None => {}
            }
        }
        show_kept_storage(ui, ready, linked, state);
    }
    check_again
}

/// The one-time question on a computer that cannot layer changes over a
/// linked folder, the running copy's progress with Cancel, and its outcome.
/// Returns whether to check again (after a finished copy).
fn show_copy_offer(
    ui: &mut egui::Ui,
    ready: &DosBoxReady,
    linked: &LinkedReady,
    offer: &archivefs_core::launch::dosbox_folder_copy::CopyOffer,
    state: &mut StandaloneLaunchState,
) -> bool {
    if let Some(job) = &state.dosbox.copy_job {
        if let Some(outcome) = job.finished() {
            state.dosbox.copy_job = None;
            state.dosbox.reset_note = Some(outcome);
            return true;
        }
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(job.progress_words());
        });
        ui.add(egui::ProgressBar::new(job.fraction()));
        if ui
            .button("Cancel")
            .on_hover_text("Stops the copy. Nothing is kept and the original is not changed.")
            .clicked()
        {
            job.cancel();
        }
        return false;
    }
    if state.dosbox.waits(ready) {
        ui.label(WAITS_FOR_KEPT_CHANGES);
        return false;
    }
    ui.label(offer.sentence());
    ui.label(
        "What the game saves or changes then goes into that copy and is there again next time.",
    );
    ui.small(COPY_REMOVAL);
    let short = offer.space_refusal();
    if let Some(short) = &short {
        ui.label(short);
    }
    let mut check_again = false;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(short.is_none(), egui::Button::new(copy::KEEP_LABEL))
            .clicked()
            && let Some(overlay) = &linked.changes
        {
            state.dosbox.reset_note = None;
            state.dosbox.copy_job = Some(copy::CopyJob::start(
                ui.ctx(),
                overlay.clone(),
                ready.review.config_path.clone(),
                copy::live_availability(),
            ));
        }
        check_again = ui.button("Check again").clicked();
    });
    show_kept_storage(ui, ready, linked, state);
    check_again
}

/// What is being removed, while its confirmation is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Removal {
    Earlier(PathBuf),
    Unfinished(PathBuf),
    /// What is left of a removal that did not end.
    Finish(PathBuf),
}

/// "Earlier saved disks" with their sizes, unfinished copies, and the
/// player's own removals behind their confirmations. Never shown while a
/// game runs.
fn show_kept_storage(
    ui: &mut egui::Ui,
    ready: &DosBoxReady,
    linked: &LinkedReady,
    state: &mut StandaloneLaunchState,
) {
    use super::kept_disk::{self, EarlierChoice, EarlierRow};
    let Some(changes) = &linked.changes else {
        return;
    };
    if state.is_active() || state.dosbox.copy_job.is_some() || state.dosbox.kept_job.is_some() {
        return;
    }
    let game = kept_disk::game_name(&ready.review.game_directory);
    let earlier: Vec<EarlierRow> = changes
        .earlier()
        .iter()
        .map(|aside| EarlierRow {
            bytes: linked
                .sizes
                .iter()
                .find(|(path, _)| *path == aside.path)
                .map(|(_, bytes)| *bytes),
            ..EarlierRow::from(aside)
        })
        .collect();
    let mut asked = None;
    match kept_disk::show_earlier(ui, &earlier, true) {
        Some(EarlierChoice::UseAgain(earlier)) => asked = Some(KeptAction::UseAgain(earlier)),
        Some(EarlierChoice::Tick(earlier, kept)) => asked = Some(KeptAction::Tick(earlier, kept)),
        Some(EarlierChoice::Remove(earlier)) => {
            state.dosbox.confirm_remove = Some(Removal::Earlier(earlier));
        }
        None => {}
    }
    for (partial, bytes) in &linked.unfinished {
        ui.horizontal(|ui| {
            ui.label(format!(
                "An unfinished copy of this game is left over ({}). It holds no progress.",
                archivefs_core::launch::dosbox_folder_copy::size_words(*bytes)
            ));
            if ui.button("Remove…").clicked() {
                state.dosbox.confirm_remove = Some(Removal::Unfinished(partial.clone()));
            }
        });
    }
    for (left, bytes) in &linked.removals {
        ui.horizontal(|ui| {
            ui.label(format!(
                "A removal you confirmed for this game did not finish. What is left still uses {}.",
                archivefs_core::launch::dosbox_folder_copy::size_words(*bytes)
            ));
            if ui
                .button("Finish removing…")
                .on_hover_text(left.display().to_string())
                .clicked()
            {
                state.dosbox.confirm_remove = Some(Removal::Finish(left.clone()));
            }
        });
    }
    match state.dosbox.confirm_remove.clone() {
        Some(Removal::Finish(path)) => {
            match linked.removals.iter().find(|(found, _)| *found == path) {
                None => state.dosbox.confirm_remove = None,
                Some((_, bytes)) => {
                    let question = finish_removal_question(&game, &path, *bytes);
                    match kept_disk::confirm_removal(ui.ctx(), &question, FINISH_REMOVAL_LABEL) {
                        Some(true) => {
                            state.dosbox.confirm_remove = None;
                            asked = Some(KeptAction::FinishRemoval(path));
                        }
                        Some(false) => state.dosbox.confirm_remove = None,
                        None => {}
                    }
                }
            }
        }
        Some(Removal::Earlier(path)) => match earlier.iter().find(|row| row.path == path) {
            None => state.dosbox.confirm_remove = None,
            Some(row) => {
                let question = kept_disk::remove_earlier_question(&game, row, earlier.len() == 1);
                match kept_disk::confirm_removal(
                    ui.ctx(),
                    &question,
                    kept_disk::REMOVE_EARLIER_LABEL,
                ) {
                    Some(true) => {
                        state.dosbox.confirm_remove = None;
                        asked = Some(KeptAction::RemoveEarlier(path));
                    }
                    Some(false) => state.dosbox.confirm_remove = None,
                    None => {}
                }
            }
        },
        Some(Removal::Unfinished(path)) => {
            match linked.unfinished.iter().find(|(found, _)| *found == path) {
                None => state.dosbox.confirm_remove = None,
                Some((_, bytes)) => {
                    let question = kept_disk::remove_unfinished_question(&game, *bytes);
                    match kept_disk::confirm_removal(
                        ui.ctx(),
                        &question,
                        kept_disk::REMOVE_UNFINISHED_LABEL,
                    ) {
                        Some(true) => {
                            state.dosbox.confirm_remove = None;
                            asked = Some(KeptAction::RemoveUnfinished(path));
                        }
                        Some(false) => state.dosbox.confirm_remove = None,
                        None => {}
                    }
                }
            }
        }
        None => {}
    }
    if let Some(action) = asked {
        start_kept_action(ui, linked, action, state);
    }
}

/// Carries `action` out on a worker; `show` says what happened and checks
/// the game again.
fn start_kept_action(
    ui: &egui::Ui,
    linked: &LinkedReady,
    action: KeptAction,
    state: &mut StandaloneLaunchState,
) {
    let Some(game) = state.dosbox.focus.clone() else {
        return;
    };
    state.dosbox.approval = None;
    state.dosbox.reset_note = None;
    state.dosbox.kept_job = Some(kept_changes::KeptJob::start(
        ui.ctx(),
        game,
        linked.clone(),
        action,
    ));
}

fn freed(bytes: u64) -> String {
    format!(
        "Removed. {} was freed.",
        archivefs_core::launch::dosbox_folder_copy::size_words(bytes)
    )
}

const FINISH_REMOVAL_LABEL: &str = "Finish removing";

fn finish_removal_question(game: &str, left: &Path, bytes: u64) -> (String, String) {
    (
        format!("Finish removing what is left for {game}?"),
        format!(
            "You asked EmuWiz to remove this before, and it did not finish. What is left ({}) \
             is in {}. It may be incomplete, and removing it cannot be undone. The original \
             game, your current changes and the other earlier saved disks are not affected.",
            archivefs_core::launch::dosbox_folder_copy::size_words(bytes),
            left.display()
        ),
    )
}

/// Says that nothing is in use after a "Use this one again" that was stopped
/// halfway, and where both sets are.
fn interrupted_words(
    stopped: &archivefs_core::launch::dosbox_overlay::InterruptedUseAgain,
) -> String {
    let mut words = format!(
        "Bringing back earlier changes did not finish, so none of this game's changes are in use \
         now. Nothing was deleted. The ones you chose are in: {}.",
        stopped.chosen.display()
    );
    for aside in &stopped.moved_aside {
        words.push_str(&format!(
            " The ones used before are in: {}.",
            aside.display()
        ));
    }
    words.push_str(" Choose the ones you want under Earlier saved disks before you play.");
    words
}

pub(crate) const WAITS_FOR_KEPT_CHANGES: &str = "EmuWiz is still working on the kept changes of a linked DOS game, which may be this one under another name. This game can be started as soon as that is done.";

mod copy;
mod kept_changes;

pub(crate) const RESET_LABEL: &str = "Reset this game's changes";

pub(crate) const CANNOT_TELL_RESET: &str = "EmuWiz could not move the changes aside, because it cannot tell whether this game's emulator is still running. The saved disk was left exactly as it is: nothing was changed or deleted. Close the emulator, then try again.";

/// Where the copy goes later and what frees its space.
pub(crate) const COPY_REMOVAL: &str = "To stop using the copy later, choose Reset this game's changes on this page. The copy then moves to Earlier saved disks, where Remove… frees its space. EmuWiz removes nothing by itself.";

pub(crate) const COPY_EXPLANATION: &str = "This game's folder is linked into your library, so EmuWiz never changes it. This computer cannot layer changes over a linked folder, so the game is played from EmuWiz's own copy of the folder: what the game saves or changes goes into that copy and is there again next time. DOSBox runs in a sandbox and can read and change that copy and nothing else of yours.";

pub(crate) const LINKED_EXPLANATION: &str = "This game's folder is linked into your library, so EmuWiz never changes it. DOSBox runs in a sandbox and sees the folder with a private layer on top: what the game saves or changes is kept by EmuWiz and is there again next time. The game can read this folder and nothing else of yours.";

/// Moves the game's kept changes aside and says where they went.
pub(crate) fn reset_linked_changes(
    linked: &LinkedReady,
    observer: &dyn archivefs_core::save_snapshots::tree_restore::safety::QuiescenceProvider,
) -> String {
    let Some(changes) = &linked.changes else {
        return "This game has no kept changes.".into();
    };
    match changes.reset_when_closed(observer) {
        Ok(Some(kept)) => format!(
            "This game's changes were moved aside, not deleted: {}. It starts fresh next time.",
            kept.display()
        ),
        Ok(None) => "This game has no kept changes.".into(),
        Err(reason) if reason.contains("cannot tell whether") => CANNOT_TELL_RESET.into(),
        Err(reason) => format!(
            "The changes could not be moved aside: {}. Nothing was deleted.",
            reason.trim_end_matches('.')
        ),
    }
}

#[cfg(test)]
#[path = "dosbox_tests.rs"]
mod tests;

#[cfg(test)]
impl super::StandaloneLaunchState {
    pub(crate) fn dosbox_approval_for_test(
        &mut self,
        target: Option<archivefs_core::launch::UserApprovedDosBoxTarget>,
    ) -> bool {
        if let Some(target) = target {
            self.dosbox.approval = Some(target);
        }
        self.dosbox.approval.is_some()
    }
}
