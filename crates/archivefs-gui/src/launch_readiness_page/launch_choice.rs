//! The Launch page's emulator choice controls over the shared core facility
//! ([`archivefs_core::launch::launch_choice`]).
//!
//! Each choosable candidate card offers "Use once", "Default for this game"
//! and "Default for <system>". Only a candidate that would produce a real
//! launch request once chosen is offered; choosing never bypasses readiness,
//! and launch preflight revalidates everything again. A one-time choice is
//! kept in memory only; defaults are saved to the versioned preferences file.
use std::path::PathBuf;

use archivefs_core::launch::launch_choice::{
    self as core_choice, LaunchChoiceInputs, LaunchChoiceSource, LaunchOnceChoice,
    LaunchPreference, LaunchPreferenceScope,
};
use archivefs_core::launch::{LaunchCandidate, LaunchPlan, LaunchTarget};
use eframe::egui;

/// The one-time choice a start was made with, taken from the plan the start
/// was built from. It belongs to ONE start and travels in that start's own
/// launch state; only a successful start uses the choice up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UseClaim {
    pub(crate) game_key: String,
    pub(crate) option_id: String,
}

impl UseClaim {
    pub(crate) fn xemu(game: &str, program_id: &str) -> Self {
        Self {
            game_key: game.to_owned(),
            option_id: format!("standalone/xemu/{program_id}"),
        }
    }
}

/// How far a start has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartPhase {
    /// Nothing tracked.
    Idle,
    /// Being prepared; not started yet.
    Starting,
    /// The program started (it may have closed again at once: still started).
    Started,
    /// Refused or failed, or its worker vanished.
    Failed,
}

/// Successes reported by launch states that the application does not own
/// (a page with a launch state of its own, such as the Playing Library). The
/// application takes them every frame and ends the one-time choice in the
/// same place as for its own launch states, so no start route can end it
/// anywhere else or forget to.
static REPORTED: std::sync::Mutex<Vec<UseClaim>> = std::sync::Mutex::new(Vec::new());

/// Reports the claim of a start that has started (from a page's own state).
pub(crate) fn report_success(claim: UseClaim) {
    REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(claim);
}

/// The successes reported since the last call.
pub(crate) fn take_reported() -> Vec<UseClaim> {
    std::mem::take(
        &mut *REPORTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// A launch state that holds the claim of its own start.
///
/// The claim is OFFERED just before a button's start and adopted by the
/// start itself, at the one place it goes into preparation; a start with
/// nothing on offer therefore clears any older claim (no start ever inherits
/// the claim of another). The offer is withdrawn right after the start.
pub(crate) trait ClaimedStart {
    fn claim_slot(&mut self) -> &mut Option<UseClaim>;
    fn offer_slot(&mut self) -> &mut Option<UseClaim>;
    fn start_phase(&self) -> StartPhase;

    fn offer_claim(&mut self, claim: Option<UseClaim>) {
        *self.offer_slot() = claim;
    }

    /// The start was refused (something is already running): what was
    /// offered for it is dropped, so a later start can never take it.
    fn drop_offer(&mut self) {
        *self.offer_slot() = None;
    }

    /// The start has gone into preparation: it takes what was offered (also
    /// nothing, which clears the previous start's claim).
    fn adopt_offer(&mut self) {
        let offered = self.offer_slot().take();
        *self.claim_slot() = offered;
    }

    /// Once per frame: the claim of a start that has started is handed over
    /// (once); that of a failed one is dropped, the choice staying.
    fn take_success(&mut self) -> Option<UseClaim> {
        match self.start_phase() {
            StartPhase::Started => self.claim_slot().take(),
            StartPhase::Failed | StartPhase::Idle => {
                *self.claim_slot() = None;
                None
            }
            StartPhase::Starting => None,
        }
    }
}

/// Saved preferences (or why they could not be read) plus the unsaved
/// one-time choice. `Default` reads nothing from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchChoiceState {
    pub(crate) preferences: Result<Vec<LaunchPreference>, String>,
    pub(crate) once: Option<LaunchOnceChoice>,
    /// The last save failure, shown until the next successful change.
    pub(crate) save_error: Option<String>,
    path: Option<PathBuf>,
}

impl Default for LaunchChoiceState {
    fn default() -> Self {
        Self {
            preferences: Ok(Vec::new()),
            once: None,
            save_error: None,
            path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaunchChoiceAction {
    UseOnce(LaunchOnceChoice),
    SetDefault(LaunchPreference),
    ClearDefault {
        scope: LaunchPreferenceScope,
        platform_id: String,
        game_key: Option<String>,
    },
}

impl LaunchChoiceState {
    /// Reads the user's saved preferences from the EmuWiz config directory.
    pub(crate) fn load_default() -> Self {
        match core_choice::default_launch_preferences_path() {
            Ok(path) => Self::load_at(path),
            Err(error) => Self {
                preferences: Err(error),
                ..Self::default()
            },
        }
    }

    pub(crate) fn load_at(path: PathBuf) -> Self {
        Self {
            preferences: core_choice::load_launch_preferences_at(&path),
            once: None,
            save_error: None,
            path: Some(path),
        }
    }

    pub(crate) fn inputs(&self) -> LaunchChoiceInputs<'_> {
        LaunchChoiceInputs {
            once: self.once.as_ref(),
            preferences: self.preferences.as_deref().map_err(String::as_str),
        }
    }

    /// A start succeeded: it uses up the one-time choice only if the choice
    /// in force is the very one that start was made with (game AND program).
    /// Refused or failed starts, other games, other programs and a choice
    /// made after the start began leave it in place.
    pub(crate) fn used_by_success(&mut self, claim: &UseClaim) {
        if self.once.as_ref().is_some_and(|once| {
            once.game_key == claim.game_key && once.option_id == claim.option_id
        }) {
            self.once = None;
        }
    }

    /// [`Self::used_by_success`] for an xemu start named by its game and
    /// program (profile) id.
    pub(crate) fn xemu_started(&mut self, game: &str, program_id: &str) {
        self.used_by_success(&UseClaim::xemu(game, program_id));
    }

    /// Applies one explicit user action. Saved changes are written atomically
    /// and then reloaded from disk, so the page shows exactly what was stored.
    pub(crate) fn handle(&mut self, action: LaunchChoiceAction) {
        let game = match &action {
            LaunchChoiceAction::UseOnce(once) => {
                self.once = Some(once.clone());
                self.save_error = None;
                return;
            }
            LaunchChoiceAction::SetDefault(preference) => {
                (preference.platform_id.clone(), preference.game_key.clone())
            }
            LaunchChoiceAction::ClearDefault {
                platform_id,
                game_key,
                ..
            } => (platform_id.clone(), game_key.clone()),
        };
        let Some(path) = self.path.clone() else {
            self.save_error = Some("Emulator choices cannot be saved in this session.".into());
            return;
        };
        let result = match &action {
            LaunchChoiceAction::SetDefault(preference) => {
                core_choice::set_launch_preference_at(&path, preference)
            }
            LaunchChoiceAction::ClearDefault {
                scope,
                platform_id,
                game_key,
            } => core_choice::clear_launch_preference_at(
                &path,
                *scope,
                platform_id,
                game_key.as_deref(),
            ),
            LaunchChoiceAction::UseOnce(_) => unreachable!("handled above"),
        };
        // A saved change for this game (or its system) supersedes a one-time
        // choice that would otherwise keep outranking it.
        if result.is_ok()
            && self.once.as_ref().is_some_and(|once| {
                once.platform_id == game.0
                    && game.1.as_deref().is_none_or(|key| key == once.game_key)
            })
        {
            self.once = None;
        }
        self.save_error = result.err();
        self.preferences = core_choice::load_launch_preferences_at(&path);
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }
}

fn source_label(source: LaunchChoiceSource, platform_id: &str) -> String {
    match source {
        LaunchChoiceSource::Once => "Chosen for the next launch of this game (not saved)".into(),
        LaunchChoiceSource::Game => "Default for this game".into(),
        LaunchChoiceSource::System => format!("Default for {platform_id} games"),
    }
}

/// The choice controls for one candidate card. `launchable_if_chosen` must
/// come from the same launch-request gate the Launch buttons use.
pub(super) fn show_controls(
    ui: &mut egui::Ui,
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    state: &LaunchChoiceState,
    launchable_if_chosen: bool,
) -> Option<LaunchChoiceAction> {
    let (Some(platform_id), Some(game_key)) = (&plan.platform_id, &plan.game_key) else {
        return None;
    };
    if !core_choice::is_choosable(plan, candidate) {
        // Said before anyone picks it, so no one chooses an emulator that
        // can't start this game and only then finds the game held.
        if let Some(reason) = unavailable_reason(plan, candidate) {
            let _ = ui
                .add_enabled(false, egui::Button::new(CANT_CHOOSE))
                .on_disabled_hover_text(reason.as_str());
            ui.label(egui::RichText::new(reason).small());
        }
        return None;
    }
    let option_id = core_choice::launch_option_id(&candidate.target);
    let chosen = core_choice::chosen_source(plan, candidate, state.inputs());
    let mut action = None;
    // A demonstrated save-state problem in RetroArch PUAE that FS-UAE does
    // not have: shown on the FS-UAE card as a recommendation, never applied
    // by itself (the person still chooses).
    if platform_id == "Amiga"
        && matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "fsuae",
                ..
            }
        )
        && let Some(note) = archivefs_core::launch::fsuae_ipf_zip::save_state_note(game_key)
    {
        ui.label(egui::RichText::new(format!("Recommended: {note}")).small());
    }
    ui.horizontal_wrapped(|ui| {
        if let Some(source) = chosen {
            ui.label(egui::RichText::new(source_label(source, platform_id)).strong());
            let clear = match source {
                LaunchChoiceSource::Once => None,
                LaunchChoiceSource::Game => {
                    Some((LaunchPreferenceScope::Game, "Forget game default"))
                }
                LaunchChoiceSource::System => {
                    Some((LaunchPreferenceScope::System, "Forget system default"))
                }
            };
            if let Some((scope, label)) = clear
                && ui.button(label).clicked()
            {
                action = Some(LaunchChoiceAction::ClearDefault {
                    scope,
                    platform_id: platform_id.clone(),
                    game_key: (scope == LaunchPreferenceScope::Game).then(|| game_key.clone()),
                });
            }
        }
        if !launchable_if_chosen {
            ui.label(
                egui::RichText::new(
                    "EmuWiz cannot launch this option here, so it cannot be chosen.",
                )
                .small(),
            );
            return;
        }
        if chosen != Some(LaunchChoiceSource::Once) && ui.button("Use once").clicked() {
            action = Some(LaunchChoiceAction::UseOnce(LaunchOnceChoice {
                platform_id: platform_id.clone(),
                game_key: game_key.clone(),
                option_id: option_id.clone(),
            }));
        }
        // Every game can keep its own choice, identified or not: choosing
        // an emulator is a preference, not an identity claim (owner decision
        // 2026-12-02). Core stores an unidentified game's choice by its
        // contents and its system.
        if chosen != Some(LaunchChoiceSource::Game) && ui.button("Default for this game").clicked()
        {
            action = Some(LaunchChoiceAction::SetDefault(LaunchPreference::game(
                platform_id,
                game_key,
                &option_id,
            )));
        }
        if chosen != Some(LaunchChoiceSource::System)
            && ui.button(format!("Default for {platform_id}")).clicked()
        {
            action = Some(LaunchChoiceAction::SetDefault(LaunchPreference::system(
                platform_id,
                &option_id,
            )));
        }
    });
    action
}

/// The disabled choice button of an emulator that can't start this game.
pub(crate) const CANT_CHOOSE: &str = "Can't be chosen for this game";

/// Why the player can't choose `candidate` for this game, from the same
/// candidate readiness the choice gate reads (`launch_choice::is_choosable`):
/// its first blocker, in its own words. `None` when it can be chosen, or the
/// game has no system or identity to keep a choice under.
#[must_use]
pub(crate) fn unavailable_reason(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Option<String> {
    if plan.platform_id.is_none()
        || plan.game_key.is_none()
        || core_choice::is_choosable(plan, candidate)
    {
        return None;
    }
    let detail = candidate
        .blockers
        .iter()
        .map(|blocker| blocker.detail.trim())
        .find(|detail| !detail.is_empty())
        .unwrap_or("EmuWiz can't start this game with it.");
    Some(format!("Can't start this game: {detail}"))
}

/// Page-level notices: unreadable saved choices or a failed save.
pub(super) fn show_notices(ui: &mut egui::Ui, plan: &LaunchPlan, state: &LaunchChoiceState) {
    if !core_choice::is_adopted(plan) {
        return;
    }
    if let Err(error) = &state.preferences {
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Saved emulator choices cannot be read: {error}. Fix or remove the file, or use an emulator once."),
        );
    }
    if let Some(error) = &state.save_error {
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Your emulator choice was not saved: {error}"),
        );
    }
}

/// The plan as it would be if `candidate` were chosen once, so the caller can
/// ask the ordinary launch gate whether choosing it would offer Launch.
pub(super) fn plan_if_chosen(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Option<LaunchPlan> {
    let (Some(platform_id), Some(game_key)) = (&plan.platform_id, &plan.game_key) else {
        return None;
    };
    let once = LaunchOnceChoice {
        platform_id: platform_id.clone(),
        game_key: game_key.clone(),
        option_id: core_choice::launch_option_id(&candidate.target),
    };
    let mut simulated = plan.clone();
    // Clear earlier holds so only this hypothetical choice decides.
    for other in &mut simulated.candidates {
        other.warnings.retain(|warning| {
            warning.kind
                != archivefs_core::launch::LaunchWarningKind::PreferredLaunchChoiceUnavailable
        });
    }
    matches!(
        core_choice::apply(
            &mut simulated,
            LaunchChoiceInputs {
                once: Some(&once),
                preferences: Ok(&[]),
            },
        ),
        core_choice::LaunchChoiceOutcome::Applied { .. }
    )
    .then_some(simulated)
}

#[cfg(test)]
mod claim_tests;
#[cfg(test)]
mod tests;
