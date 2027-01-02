//! Compact, read-only launch-readiness presentation for GUI-v2 Game Details.
//!
//! The projector consumes the existing launch input and never performs
//! discovery, identity resolution, firmware inspection, or launch planning.

use crate::launch_readiness_page::{IdentityUnknownReason, LaunchReadinessInput};
use archivefs_core::launch::{
    CandidatePreference, FirmwareReadiness, LaunchBlockerKind, LaunchCandidate, LaunchPlan,
    LaunchReadiness, LaunchTarget, LaunchWarningKind,
};
use eframe::egui;
use std::path::Path;

mod diagnosis;
pub(crate) mod file_was_found;
mod flatpak_graphics;
pub(crate) mod folder_games;
pub(crate) mod known_unplayable;
pub(crate) mod route_truth;
pub(crate) mod source_availability;
pub(crate) mod text_damage;
mod vita3k_package;
pub(crate) use diagnosis::{
    Attempt, AttemptTracker, CHEAT_FILE_CHANGED, Cause, Finding, LaunchFailure,
    quick_close_headline,
};
pub(crate) use flatpak_graphics::{host_flatpak_graphics, note_flatpak_graphics};
pub(crate) use known_unplayable::note_known_unplayable;
pub(crate) use vita3k_package::note_vita3k_package;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadinessPresentationState {
    Checking,
    Ready,
    ReadyWithWarnings,
    NeedsEmulator,
    NeedsFirmware,
    NeedsIdentityReview,
    /// No trusted system is on record for this game.
    NeedsSystem,
    SourceUnavailable,
    MediaUnreadable,
    Blocked,
    /// A disc inside an archive that "Play from archive" starts. Nothing is
    /// wrong with it, and it is not called ready: whether its emulator is set
    /// up is asked when that button is pressed.
    InArchive,
    /// The game's drive, folder or file cannot be reached right now.
    NotAvailable,
    Stale,
}

/// Which of two named programs the player keeps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProgramSide {
    /// The path they set by hand.
    Set,
    /// The installation they chose in Emulator Setup.
    Chosen,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadinessAction {
    Play,
    SetUpEmulator,
    /// "Set up emulator" for an emulator whose setup panel is on the game's
    /// Launch page (native Atari800 and Caprice32: machine, ROMs, version
    /// check and consent are per-emulator setup shown beside the game), so
    /// the button opens that page instead of the Emulators section.
    SetUpEmulatorOnLaunchPage,
    CheckFirmware,
    ReviewIdentity,
    /// Identity unresolved though the system is known: open the evidence.
    VerifyIdentity,
    /// No trusted system on record: open the existing Choose system flow.
    ChooseSystem,
    /// The system came from the folder name only: open the Launch page,
    /// which offers a one-launch "Try anyway" (nothing saved) beside the
    /// permanent Change system.
    TryAnyway,
    CheckGamesFolder,
    /// The game's drive is away: open the list of game folders and their
    /// drive state.
    OpenGameFolders,
    ReviewProblem,
    ChooseEmulator,
    RecheckReadiness,
    /// Stop waiting for the check a pressed Play started; nothing launches.
    CancelCheck,
    ReviewDiscSet,
    /// An arcade game needs its MAME catalogue set up (choose, check, assign
    /// Arcade, verify): opens the Identify Games flow for Arcade.
    SetUpArcadeVerification,
    AddArcadeFolder,
    OpenActivity,
    /// A cheat launch was refused: start the same game with no cheats.
    PlayWithoutCheats,
    /// The cheat file of this game is not as EmuWiz left it: use the cheats
    /// in it for this game (ties it to the game's contents as they are now).
    UseSavedCheats,
    /// A disc inside a ZIP: mount or unpack it for this play, then start it.
    PlayFromZip,
    /// A zipped disc too big to play in place: open Game recovery at this
    /// game, which prepares a checked copy after its own confirmation.
    PrepareCopy,
    /// Game Details only: bring "Look up online" into view. Never reads a
    /// file or contacts Hasheous by itself.
    LookUpOnline,
    /// The chosen Flatpak of this emulator (the id its choice is saved
    /// under) can't be started yet: choose its one other installed copy
    /// instead, through Emulator Setup's own choice, then check again.
    UseOtherCopy(&'static str),
    /// Two different programs are named for one emulator (set by hand, and
    /// chosen in Emulator Setup): keep this one, in both places, only now.
    UseProgram {
        emulator: &'static str,
        side: ProgramSide,
    },
    /// A held game ([`HeldChoice`]): start the other startable route for
    /// this one launch ([`play_once_choice`]). Nothing is saved: no
    /// default, no installation choice, no remembered profile; the next
    /// Play asks again.
    PlayOnceInstead,
    /// Ratarmount (the program that opens ZIP, 7z and RAR files in place) is
    /// missing: ask once, then install the project's own checked release into
    /// EmuWiz's tools folder. Never replaces a Ratarmount the person has.
    InstallRatarmount,
    /// The Ratarmount in use can read this ZIP wrongly: play this one game
    /// with it this once. Nothing is remembered.
    PlayOnceAnyway,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IdentitySummary {
    StrongLocal,
    LaunchableWithWarning,
    NeedsReview,
    /// The saved catalogue holds an exact authoritative match, but launch
    /// still needs the file's own identity evidence.
    CatalogueVerified,
    /// The game's identity is verified by current, trusted evidence while
    /// launch readiness is still being checked. Says nothing about launch.
    Verified,
    /// A DAT match is on record, but this game's current proof is still
    /// being checked. Says nothing about launch.
    VerificationPending,
    /// The check finished without establishing current proof either way
    /// (setup gap, unreadable evidence, unavailable file). Not a disproof.
    VerificationNotConfirmed,
    /// This game's fresh check established its earlier proof is no longer
    /// current.
    RecheckNeeded,
    Mismatch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceSummary {
    Available,
    Unavailable,
    Unreadable,
    RecheckNeeded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FirmwareSummary {
    NotRequired,
    Ready,
    Missing,
    Unknown,
    /// PCSX2 chooses a BIOS file itself (never verified).
    ChosenByEmulator,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadinessFreshness {
    Current,
    Stale,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EmulatorSummary {
    pub(crate) name: String,
    pub(crate) profile: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GameReadinessSummary {
    pub(crate) status: ReadinessPresentationState,
    pub(crate) headline: String,
    pub(crate) explanation: String,
    pub(crate) emulator: Option<EmulatorSummary>,
    pub(crate) firmware: FirmwareSummary,
    pub(crate) identity: IdentitySummary,
    pub(crate) source: SourceSummary,
    pub(crate) warnings: Vec<String>,
    pub(crate) primary_action: Option<ReadinessAction>,
    pub(crate) details: Vec<String>,
    /// A few short sentences Game Details shows under the warning (the card
    /// does not): which BIOS file PCSX2 is set to and what to do.
    pub(crate) note: Option<String>,
    pub(crate) freshness: ReadinessFreshness,
    /// Everything currently blocking launch, most actionable first.
    pub(crate) findings: Vec<Finding>,
    /// What happened the last time Play was pressed for this game.
    pub(crate) attempt: Option<Attempt>,
    /// This game's last Play with cheats: cheats left out, and whether its
    /// saves are tracked as made with cheats (owner 2026-12-03).
    pub(crate) cheat_notes: Vec<crate::launch_readiness_page::CheatTrackingNote>,
    /// The cheats switched on in the cheat file Cheats & Mods keeps for this
    /// game, worked out from the file as it is now (never from the last
    /// Play), with the button that goes with it, where there is one.
    pub(crate) cheats_line: Option<(String, Option<ReadinessAction>)>,
    /// Play is ready and at least one other emulator could also be chosen
    /// for this game (the shared launch-choice gate, so a blocked or
    /// unavailable one never counts). The card then also offers "Choose
    /// emulator", which opens the Launch page's per-emulator choice controls;
    /// without it a planner's sole pick left no way to set a default.
    pub(crate) other_emulator_choosable: bool,
    /// Another route plays this game while the player's chosen copy stops
    /// its own emulator: said on the game's card before Play, with that
    /// refusal's own fixes ([`chosen_copy_aside`]).
    pub(crate) chosen_copy_aside: Option<ChosenCopyAside>,
    /// The player's chosen emulator can't start this game and Play does not
    /// switch to another by itself (owner 2026-12-22): why, and Fix,
    /// "Play once using …" and Choose another emulator ([`held_choice`]).
    pub(crate) held_choice: Option<HeldChoice>,
}

/// "Your chosen Flycast can't start this game: <reason>.", with three ways
/// on: Fix (the chosen copy's own fixes, or Emulator Setup; none where
/// nothing can make it usable, with `unfixable` said instead), "Play once
/// using <route>" (only when that route is startable; saves nothing) and
/// Choose another emulator (the Launch page's own choice controls).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeldChoice {
    pub(crate) line: String,
    /// The emulator the player chose, by the player's name for it. `None`
    /// when the saved choices can't be read.
    pub(crate) name: Option<String>,
    /// The same, for the card Emulator Setup opens at.
    pub(crate) adapter: Option<&'static str>,
    pub(crate) fixes: Vec<(ReadinessAction, String)>,
    /// Said in place of a Fix button that would lead nowhere.
    pub(crate) unfixable: Option<String>,
    /// "Play once using RetroArch": the label, and the launch option it
    /// starts this once ([`play_once_route`]).
    pub(crate) play_once: Option<(String, String)>,
    /// Held by a saved emulator default (no chosen copy): the card keeps
    /// that choice's own headline and words.
    pub(crate) saved_default: bool,
}

/// What the words of a held saved default say ("The emulator in your saved
/// emulator default for this system (duckstation at /apps/…) is no longer
/// available. …"), for the card's plain sentence.
struct SavedDefault<'words> {
    /// The option, as `launch_choice::describe_option_id` puts it.
    option: &'words str,
    /// "this game" or "this system".
    chosen_for: &'static str,
    /// The player's name for the emulator.
    name: String,
    adapter: Option<&'static str>,
    /// It is there, but something stops it.
    blocked: bool,
}

impl<'words> SavedDefault<'words> {
    /// `None` when the words name no emulator (the saved choices can't be
    /// read).
    fn of(detail: &'words str) -> Option<Self> {
        let rest = detail.strip_prefix("The emulator in your ")?;
        let (source, named) = rest.split_once(" (")?;
        let (option, state) = named.split_once(") is ")?;
        let id = option
            .split([' ', '('])
            .next()
            .filter(|id| !id.is_empty())?;
        let (name, adapter) = if id == "RetroArch" {
            (id.to_owned(), Some("RetroArch"))
        } else {
            let name = crate::emulator_setup::chosen_copy::display_name_of(id)
                .map_or_else(|| human_emulator_name(id), str::to_owned);
            let adapter = archivefs_core::launch::LAUNCH_COMPATIBILITY
                .iter()
                .flat_map(|system| system.standalone_adapters.iter().copied())
                .find(|adapter| *adapter == id);
            (name, adapter)
        };
        Some(Self {
            option,
            chosen_for: if source.ends_with("this system") {
                "this system"
            } else {
                "this game"
            },
            name,
            adapter,
            blocked: state.starts_with("blocked"),
        })
    }

    /// The first thing in this emulator's way, when it is there.
    fn problem(&self, plan: &LaunchPlan) -> Option<Finding> {
        use archivefs_core::launch::launch_choice::{describe_option_id, launch_option_id};
        if !self.blocked {
            return None;
        }
        let candidate = plan.candidates.iter().find(|candidate| {
            describe_option_id(&launch_option_id(&candidate.target)) == self.option
        })?;
        diagnosis::findings_for(candidate).into_iter().next()
    }

    fn line(&self, problem: Option<&Finding>) -> String {
        let what = match problem {
            Some(problem) => {
                let reason = problem.missing.as_deref().unwrap_or(problem.title);
                format!("can't be started: {}", reason.trim_end_matches('.'))
            }
            None if self.blocked => "can't be started".to_owned(),
            None => "can't be found".to_owned(),
        };
        format!(
            "{}, your choice for {}, {what}. No other emulator is used instead.",
            self.name, self.chosen_for
        )
    }
}

/// The held emulator's fixes: those of what stops it, else Emulator Setup at
/// its card. Choosing another emulator is the card's main button already.
fn held_fixes(problem: Option<&Finding>, name: &str) -> Vec<(ReadinessAction, String)> {
    let label = format!("Fix {name}");
    let mut fixes = problem.map(Finding::fixes).unwrap_or_default();
    fixes.retain(|(fix, _)| *fix != ReadinessAction::ChooseEmulator);
    for (fix, words) in &mut fixes {
        if *fix == ReadinessAction::SetUpEmulator {
            words.clone_from(&label);
        }
    }
    if fixes.is_empty() {
        fixes.push((ReadinessAction::SetUpEmulator, label));
    }
    fixes
}

/// The emulator a held game waits for, for the card Emulator Setup opens at.
pub(crate) fn held_adapter(plan: &LaunchPlan) -> Option<&'static str> {
    held_choice_gated(plan, &|_| false)?.adapter
}

/// The planner's own words for a settings folder it may not use; not a
/// reason the player can act on.
const PLANNER_NOT_ELIGIBLE: &str = "the discovered profile is not eligible";

/// Said on a held game whose saved emulator choices can't be read: nothing
/// in Emulator Setup fixes that file.
pub(crate) const SAVED_CHOICES_UNREADABLE: &str = "Your saved emulator choices can't be read; fix or remove that file, or choose another emulator.";

/// The player's name for a route.
fn route_display_name(candidate: &LaunchCandidate) -> String {
    match &candidate.target {
        LaunchTarget::RetroArchCore { .. } => "RetroArch".to_owned(),
        LaunchTarget::Standalone { adapter_id, .. } => {
            crate::emulator_setup::chosen_copy::display_name_of(adapter_id)
                .map_or_else(|| human_emulator_name(adapter_id), str::to_owned)
        }
    }
}

/// Whether the plan waits for the player because a choice can't be used
/// (`launch_choice::hold_for_new_choice`).
fn is_held(plan: &LaunchPlan) -> bool {
    plan.candidates.iter().any(|candidate| {
        candidate
            .warnings
            .iter()
            .any(|warning| warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable)
    })
}

/// The other route "Play once" starts for a held game: one that is not
/// blocked, carries no blocker at all (so no missing core or core tie), is
/// not the held emulator, and that the shared launch-choice gate lets the
/// player choose. `None` when there is none: the button is left out.
/// `launchable` is the Launch page's "Use once" gate
/// (`launch_readiness_page::launchable_once`): the first route that passes
/// it is the one offered, never an earlier one that fails it.
#[must_use]
pub(crate) fn play_once_route<'plan>(
    plan: &'plan LaunchPlan,
    launchable: &dyn Fn(&LaunchCandidate) -> bool,
) -> Option<&'plan LaunchCandidate> {
    use crate::emulator_setup::chosen_copy::stopped_by_chosen_copy;
    plan.candidates.iter().find(|candidate| {
        candidate.readiness != LaunchReadiness::Blocked
            && candidate.blockers.is_empty()
            && !stopped_by_chosen_copy(candidate)
            && archivefs_core::launch::launch_choice::is_choosable(plan, candidate)
            && launchable(candidate)
    })
}

/// The one-time xemu "Play once" offers on a held xemu card, with the
/// button's label: the other xemu the card's text names. Used for this start
/// only.
#[must_use]
pub(crate) fn xemu_once_offer(
    plan: &LaunchPlan,
) -> Option<(archivefs_core::patch_manager::XemuOnce, String)> {
    plan.candidates.iter().find_map(|candidate| {
        let LaunchTarget::Standalone { adapter_id, .. } = &candidate.target else {
            return None;
        };
        if *adapter_id != "xemu" {
            return None;
        }
        candidate
            .blockers
            .iter()
            .map(|blocker| blocker.detail.as_str())
            // A refused game or system choice holds the card with a warning
            // that carries the same words.
            .chain(
                candidate
                    .warnings
                    .iter()
                    .filter(|warning| {
                        warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable
                    })
                    .map(|warning| warning.detail.as_str()),
            )
            .find_map(crate::emulator_setup::chosen_copy::xemu_once_from)
    })
}

/// The one-time choice "Play once using …" makes: kept in memory for the
/// next launch of this game only, never saved (no default, no installation
/// choice, no remembered profile). `launchable` as in [`play_once_route`].
#[must_use]
pub(crate) fn play_once_choice(
    plan: &LaunchPlan,
    launchable: &dyn Fn(&LaunchCandidate) -> bool,
) -> Option<archivefs_core::launch::launch_choice::LaunchOnceChoice> {
    let candidate = play_once_route(plan, launchable)?;
    Some(archivefs_core::launch::launch_choice::LaunchOnceChoice {
        platform_id: plan.platform_id.clone()?,
        game_key: plan.game_key.clone()?,
        option_id: archivefs_core::launch::launch_choice::launch_option_id(&candidate.target),
    })
}

/// The [`HeldChoice`] for a plan where the player's chosen emulator can't
/// start the game: the plan is held for the player's choice, or the route
/// Play would use is that emulator, stopped by its chosen copy. `None` when
/// the game plays or nothing was chosen.
#[cfg(test)]
#[must_use]
pub(crate) fn held_choice(plan: &LaunchPlan) -> Option<HeldChoice> {
    held_choice_gated(plan, &|_| true)
}

/// [`held_choice`], with "Play once" offered only for a route `launchable`
/// lets start once (see [`play_once_route`]).
#[must_use]
pub(crate) fn held_choice_gated(
    plan: &LaunchPlan,
    launchable: &dyn Fn(&LaunchCandidate) -> bool,
) -> Option<HeldChoice> {
    use crate::emulator_setup::chosen_copy;
    let held = is_held(plan);
    let selected = selected_candidate(plan);
    let held_words = || {
        plan.candidates
            .iter()
            .flat_map(|candidate| &candidate.warnings)
            .filter(|warning| warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable)
            .map(|warning| warning.detail.as_str())
    };
    let saved = held_words().find_map(SavedDefault::of);
    // Nothing else could start it either: the chosen copy alone is what
    // stands between the player and the game.
    let nothing_starts = plan
        .candidates
        .iter()
        .all(|candidate| candidate.readiness == LaunchReadiness::Blocked);
    let stopped = plan.candidates.iter().find(|candidate| {
        chosen_copy::stopped_by_chosen_copy(candidate)
            // A saved default for another emulator is what holds the game.
            && saved.as_ref().is_none_or(|saved| {
                matches!(&candidate.target, LaunchTarget::Standalone { adapter_id, .. }
                    if saved.adapter == Some(*adapter_id))
            })
            && (held
                || selected.is_some_and(|selected| std::ptr::eq(selected, *candidate))
                || (nothing_starts
                    && candidate
                        .blockers
                        .iter()
                        .all(|blocker| blocker.kind == LaunchBlockerKind::ProfileIneligible)))
    });
    let play_once = play_once_route(plan, launchable)
        .zip(play_once_choice(plan, launchable))
        .map(|(route, once)| {
            (
                format!("Play once using {}", route_display_name(route)),
                once.option_id,
            )
        });
    let Some(stopped) = stopped else {
        // Two different programs named for one emulator: both ways, said and
        // offered; nothing starts, and nothing is chosen for the player.
        if let Some(warning) = plan
            .candidates
            .iter()
            .flat_map(|candidate| &candidate.warnings)
            .find(|warning| warning.kind == LaunchWarningKind::ProgramNamedTwice)
        {
            return Some(HeldChoice {
                line: warning.detail.clone(),
                name: Some("MAME".to_owned()),
                adapter: Some("mame"),
                fixes: [ProgramSide::Set, ProgramSide::Chosen]
                    .into_iter()
                    .map(|side| {
                        let action = ReadinessAction::UseProgram {
                            emulator: "mame",
                            side,
                        };
                        (action, action_label(action).to_owned())
                    })
                    .collect(),
                unfixable: None,
                play_once: None,
                saved_default: true,
            });
        }
        // An xemu that was asked or refused by the one xemu decision (a gone
        // game or system choice, say): its own reason, Fix, and the one other
        // xemu it names for Play once; never "can't be read". A saved-choices
        // file that cannot be read is not xemu's to fix: it keeps its own line
        // below (no "Fix xemu" that cannot repair it).
        let xemu_warning = plan.candidates.iter().find_map(|candidate| {
            matches!(&candidate.target, LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "xemu")
                .then(|| {
                    candidate.warnings.iter().find(|warning| {
                        warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable
                    })
                })
                .flatten()
        });
        if let Some(warning) = xemu_warning
            && !warning
                .detail
                .starts_with("Saved emulator choices cannot be read")
            && !chosen_copy::is_choices_unreadable_text(&warning.detail)
        {
            return Some(HeldChoice {
                line: warning.detail.clone(),
                name: Some("xemu".to_owned()),
                adapter: Some("xemu"),
                fixes: vec![(ReadinessAction::SetUpEmulator, "Fix xemu".to_owned())],
                unfixable: None,
                play_once: xemu_once_offer(plan).map(|(_, label)| (label, "xemu-once".to_owned())),
                saved_default: true,
            });
        }
        // Held by a saved emulator choice that can't be used, or by saved
        // choices that can't be read (nothing in Emulator Setup helps there).
        let Some(saved) = saved else {
            return Some(HeldChoice {
                line: held_words().next()?.to_owned(),
                name: None,
                adapter: None,
                fixes: Vec::new(),
                unfixable: Some(SAVED_CHOICES_UNREADABLE.to_owned()),
                play_once,
                saved_default: true,
            });
        };
        let problem = saved.problem(plan);
        return Some(HeldChoice {
            line: saved.line(problem.as_ref()),
            fixes: held_fixes(problem.as_ref(), &saved.name),
            unfixable: None,
            adapter: saved.adapter,
            name: Some(saved.name),
            play_once,
            saved_default: true,
        });
    };
    let LaunchTarget::Standalone { adapter_id, .. } = &stopped.target else {
        return None;
    };
    let display_name = chosen_copy::display_name_of(adapter_id)?;
    let detail = stopped
        .blockers
        .iter()
        .find(|blocker| {
            blocker.kind == LaunchBlockerKind::ProfileIneligible
                && chosen_copy::is_chosen_copy_text(&blocker.detail)
        })
        .map(|blocker| blocker.detail.as_str())
        .unwrap_or_default();
    let unfixable = chosen_copy::unfixable_line(detail);
    let fixes = if unfixable.is_some() {
        Vec::new()
    } else {
        let findings = diagnosis::findings_for(stopped);
        let problem = findings
            .iter()
            .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete);
        held_fixes(problem, display_name)
    };
    // The emulator's own reason beside the chosen copy's (Flycast's "not
    // set up yet", say), in its own words.
    let own = stopped
        .blockers
        .iter()
        .filter(|blocker| {
            blocker.kind == LaunchBlockerKind::ProfileIneligible
                && !chosen_copy::is_chosen_copy_text(&blocker.detail)
                && blocker.detail != PLANNER_NOT_ELIGIBLE
        })
        .map(|blocker| blocker.detail.trim().trim_end_matches('.'))
        .find(|own| !own.is_empty());
    let mut line = if detail.is_empty() {
        format!("Your chosen {display_name} can't start this game.")
    } else if chosen_copy::is_choices_unreadable_text(detail) {
        // The saved choices can't be read, so the player may never have
        // chosen this emulator: say that, never that a chosen copy is gone.
        detail.to_owned()
    } else if detail.starts_with(chosen_copy::XEMU_ASK_START) {
        // Nothing is chosen and several are there: the question itself.
        let mut question = detail.to_owned();
        if let Some(first) = question.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        format!("{}.", question.trim_end_matches('.'))
    } else {
        chosen_copy::held_sentence(display_name, detail)
    };
    if let Some(own) = own {
        line.push_str(&format!(" {display_name}'s own check: {own}."));
    }
    // A held xemu: "Play once using <the other xemu>" (named by its place),
    // starting that one for this game once and saving nothing.
    let play_once = play_once
        .or_else(|| xemu_once_offer(plan).map(|(_, label)| (label, "xemu-once".to_owned())));
    Some(HeldChoice {
        line,
        name: Some(display_name.to_owned()),
        adapter: Some(*adapter_id),
        fixes,
        unfixable,
        play_once,
        saved_default: false,
    })
}

/// "RetroArch plays this game; your chosen Flycast isn't ready: <reason>.",
/// with the fixes the chosen copy's refusal offers (Fix, Look
/// again, Use … instead, Set up emulator).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChosenCopyAside {
    pub(crate) line: String,
    pub(crate) fixes: Vec<(ReadinessAction, String)>,
}

/// The [`ChosenCopyAside`] for a plan whose automatic route starts the game
/// while an emulator's option is stopped by the player's chosen copy of it
/// (`chosen_copy::stopped_by_chosen_copy`). `None` when no such option, or
/// when nothing starts the game (the refusal then speaks for the game).
pub(crate) fn chosen_copy_aside(plan: &LaunchPlan) -> Option<ChosenCopyAside> {
    use crate::emulator_setup::chosen_copy;
    let route = selected_candidate(plan).filter(|candidate| {
        candidate.readiness != LaunchReadiness::Blocked
            && !chosen_copy::stopped_by_chosen_copy(candidate)
    })?;
    let route = match &route.target {
        LaunchTarget::RetroArchCore { .. } => "RetroArch".to_owned(),
        LaunchTarget::Standalone { adapter_id, .. } => chosen_copy::display_name_of(adapter_id)
            .map_or_else(|| human_emulator_name(adapter_id), str::to_owned),
    };
    plan.candidates.iter().find_map(|candidate| {
        let LaunchTarget::Standalone { adapter_id, .. } = &candidate.target else {
            return None;
        };
        let display_name = chosen_copy::display_name_of(adapter_id)?;
        let detail = candidate.blockers.iter().find(|blocker| {
            blocker.kind == LaunchBlockerKind::ProfileIneligible
                && chosen_copy::is_chosen_copy_text(&blocker.detail)
        })?;
        let mut fixes: Vec<(ReadinessAction, String)> = diagnosis::findings_for(candidate)
            .iter()
            .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete)
            .map(Finding::fixes)
            .unwrap_or_default();
        if fixes.is_empty() {
            fixes.push((
                ReadinessAction::SetUpEmulator,
                action_label(ReadinessAction::SetUpEmulator).to_owned(),
            ));
        }
        Some(ChosenCopyAside {
            line: chosen_copy::plays_instead_sentence(&route, display_name, &detail.detail),
            fixes,
        })
    })
}

pub(crate) fn project(
    input: &LaunchReadinessInput,
    freshness: ReadinessFreshness,
) -> GameReadinessSummary {
    project_gated(input, freshness, &|candidate| {
        crate::launch_readiness_page::launchable_once(input, candidate)
    })
}

/// [`project`], with `launchable` the gate "Play once using …" must pass:
/// whether choosing that route once really builds a launch request (the
/// check behind the Launch page's "Use once").
pub(crate) fn project_gated(
    input: &LaunchReadinessInput,
    freshness: ReadinessFreshness,
    launchable: &dyn Fn(&LaunchCandidate) -> bool,
) -> GameReadinessSummary {
    let mut summary = match input {
        LaunchReadinessInput::EvidenceNotLoaded | LaunchReadinessInput::RetroArchNotScanned => {
            checking_summary()
        }
        // One fully preflighted Hatari profile launches through the isolated
        // disposable session, so it projects like any other ready plan (with
        // its visible identity-unverified warning and a Play action).
        LaunchReadinessInput::AtariSt(snapshot) if snapshot.launch_request().is_some() => {
            let mut summary = project_plan(&snapshot.plan(), true, true);
            summary.details.extend(snapshot.details());
            summary
        }
        LaunchReadinessInput::Bbc(snapshot) if snapshot.is_checking() => checking_summary(),
        LaunchReadinessInput::Bbc(snapshot) => {
            let mut summary = project_plan(&snapshot.plan(), true, true);
            if snapshot.launch_request().is_none() {
                summary.status = ReadinessPresentationState::Blocked;
                summary.headline = "This BBC Micro game cannot start yet".into();
                summary.explanation = snapshot.reason();
                summary.identity = IdentitySummary::NeedsReview;
                summary.primary_action = None;
            }
            summary.details.extend(snapshot.details());
            summary
        }
        LaunchReadinessInput::Pocket(snapshot) if snapshot.is_checking() => checking_summary(),
        LaunchReadinessInput::Pocket(snapshot) => {
            let mut summary = project_plan(&snapshot.plan(), true, true);
            if snapshot.launch_request().is_none() {
                summary.status = ReadinessPresentationState::Blocked;
                summary.headline = if snapshot.emulator_missing() {
                    format!("{} needs setup", snapshot.system().emulator())
                } else {
                    "This game cannot start yet".into()
                };
                summary.explanation = snapshot.reason();
                summary.primary_action = None;
            }
            summary.details.extend(snapshot.details());
            summary
        }
        LaunchReadinessInput::Switch(snapshot) if snapshot.is_checking() => checking_summary(),
        LaunchReadinessInput::Switch(snapshot) => {
            use crate::emulator_setup::ryujinx::Blocked;
            let mut summary = project_plan(&snapshot.plan(), true, true);
            let blocked = snapshot.blocked();
            if blocked != Blocked::No {
                summary.status = ReadinessPresentationState::Blocked;
                summary.headline = match blocked {
                    Blocked::NotInstalled => "Ryujinx is not installed",
                    Blocked::KeysMissing => "Ryujinx needs your Switch keys",
                    _ => "This Nintendo Switch game cannot start yet",
                }
                .into();
                summary.explanation = snapshot.reason();
                summary.identity = IdentitySummary::NeedsReview;
                // Missing keys: the Launch page opens Ryujinx so they can be
                // installed there. No emulator: the Emulators page installs it.
                summary.primary_action = match blocked {
                    Blocked::NotInstalled => Some(ReadinessAction::SetUpEmulator),
                    Blocked::KeysMissing => Some(ReadinessAction::Play),
                    _ => None,
                };
            }
            summary.details.extend(snapshot.details());
            summary
        }
        LaunchReadinessInput::AtariSt(snapshot) => {
            let mut summary = project_plan(&snapshot.plan(), true, true);
            summary.status = ReadinessPresentationState::Blocked;
            summary.headline = "This Atari ST game cannot start yet".into();
            summary.explanation = snapshot.reason();
            summary.identity = IdentitySummary::NeedsReview;
            summary.primary_action = None;
            summary.details.extend(snapshot.details());
            summary.details.push("This read-only media/profile projection never verifies a release or authorises Launch. Open Advanced details for each profile's TOS evidence and the existing backend command preview.".into());
            summary
        }
        LaunchReadinessInput::DosBoxReview => base(
            ReadinessPresentationState::Blocked,
            "Review the DOSBox start before playing",
            "Choose whether to approve the displayed game folder and start executable. User approval identifies a local launch target; it does not verify a game release against a DAT.",
            IdentitySummary::NeedsReview,
            SourceSummary::Available,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::Play),
        ),
        LaunchReadinessInput::IdentityUnknown(reason) => identity_unknown_summary(*reason),
        LaunchReadinessInput::DiscFilesUnresolved(detail) => base(
            ReadinessPresentationState::NeedsIdentityReview,
            "The disc's files need attention",
            &format!("{detail}. Restore or fix the file, then recheck."),
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::RecheckReadiness),
        ),
        LaunchReadinessInput::InspectionIncomplete => base(
            ReadinessPresentationState::NeedsIdentityReview,
            "Rescan to finish checking this game",
            archivefs_core::launch::INSPECTION_INCOMPLETE_REASON,
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::CheckGamesFolder),
        ),
        LaunchReadinessInput::IdentityConflicting => identity_summary(true),
        LaunchReadinessInput::Plan {
            plan,
            retroarch_scanned,
            standalone_scans_complete,
            ..
        } => project_plan(plan, *retroarch_scanned, *standalone_scans_complete),
    };
    summary.freshness = freshness;
    attach_duckstation_resolver_notices(&mut summary, input);
    attach_lost_saves_notice(&mut summary, input);
    attach_findings(&mut summary, input);
    attach_pcsx2_choice_note(&mut summary, input);
    if let LaunchReadinessInput::Plan { plan, .. } = input
        && matches!(
            summary.status,
            ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
        )
    {
        summary.chosen_copy_aside = chosen_copy_aside(plan);
    }
    attach_unchosen_retroarch_copy_note(&mut summary, input);
    if let LaunchReadinessInput::Plan { plan, .. } = input
        && !matches!(
            summary.status,
            ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
        )
        && let Some(held) = held_choice_gated(plan, launchable)
    {
        // ("Play once" only for a route that really starts this game once.)
        // Never switched away from by itself: the card says which emulator
        // the player chose and why it can't start this game. (A held saved
        // emulator default keeps its own headline and words.)
        if !held.saved_default && (!held.fixes.is_empty() || held.unfixable.is_some()) {
            summary.status = ReadinessPresentationState::NeedsEmulator;
            summary.headline = HELD_HEADLINE.into();
            summary.explanation = held_explanation(&held).into();
            // The held card below says why, with the fixes; nothing else
            // offers a way that leads nowhere.
            summary.findings.clear();
        }
        summary.primary_action = Some(ReadinessAction::ChooseEmulator);
        summary.held_choice = Some(held);
    }
    if freshness == ReadinessFreshness::Stale {
        summary.status = ReadinessPresentationState::Stale;
        summary.headline = "Readiness needs to be checked again".into();
        summary.explanation =
            "The emulator, firmware, source, or game changed since this result.".into();
        summary.primary_action = Some(ReadinessAction::RecheckReadiness);
    }
    summary
}

/// Said after every plain refusal of a check: nothing was lost.
const NOTHING_CHANGED: &str =
    "Nothing was changed: the game's identity, details and saves are kept.";

/// A check refused for a reason the player can act on: the badge, the
/// headline (also the reason on the disabled Play button) and what to do.
/// The button is always Check again.
fn plain_check_refusal(
    error: &str,
) -> Option<(ReadinessPresentationState, &'static str, &'static str)> {
    use crate::selected_evidence_page as reasons;
    const NOT_AVAILABLE: &str = "This game is not available right now";
    Some(match error {
        reasons::LINK_TARGET_UNAVAILABLE => (
            ReadinessPresentationState::NotAvailable,
            NOT_AVAILABLE,
            "Connect the drive or put the folder back, then choose Check again.",
        ),
        reasons::FILE_UNAVAILABLE => (
            ReadinessPresentationState::NotAvailable,
            NOT_AVAILABLE,
            "Connect the drive or put the file back, then choose Check again.",
        ),
        reasons::NOT_ALLOWED_TO_READ => (
            ReadinessPresentationState::MediaUnreadable,
            "EmuWiz is not allowed to open this game",
            "Give your account permission to read it, then choose Check again.",
        ),
        reasons::LINK_LEADS_BACK_TO_ITSELF => (
            ReadinessPresentationState::Blocked,
            "This game's link does not lead to a game",
            "Point the link at the game's real file or folder, then choose Check again.",
        ),
        _ => return None,
    })
}

/// A game that is "not available right now": says which folder it lives in
/// and whether its drive is not connected or connected but not answering
/// (`not_answering` is what the shared storage watch already remembers for
/// that file; nothing is read from the disk here), and adds a way to the page
/// that lists the game folders next to Check again. Does nothing for any
/// other state.
pub(crate) fn name_the_drive(
    summary: &mut GameReadinessSummary,
    game_file: &Path,
    not_answering: bool,
) {
    if summary.status != ReadinessPresentationState::NotAvailable {
        return;
    }
    let folder = game_file
        .parent()
        .map(|folder| folder.display().to_string())
        .filter(|folder| !folder.is_empty());
    let place = folder.map_or_else(String::new, |folder| format!(" ({folder})"));
    let words = if not_answering {
        format!(
            "Its drive{place} is connected but not answering right now. Give it a moment or check the drive, then choose Check again."
        )
    } else {
        format!(
            "Its drive or folder{place} is not connected. Plug it in or put the folder back, then choose Check again."
        )
    };
    summary.explanation = format!("{} {words}", summary.explanation);
    summary.findings.push(diagnosis::Finding {
        cause: diagnosis::Cause::GameFileUnavailable,
        title: "Where this game lives",
        why: "Open Game Folders lists each folder and whether its drive can be reached.",
        fix: Some(ReadinessAction::OpenGameFolders),
        missing: Some(words),
        technical: Vec::new(),
    });
}

/// A readiness check that stopped with an error is shown as that error, not
/// as the generic "changed since this result": rechecking a game whose file
/// is missing otherwise repeats that sentence forever without saying why.
/// The answer stays stale, so Play stays unavailable.
pub(super) fn describe_check_error(summary: &mut GameReadinessSummary, error: &str) {
    if summary.freshness != ReadinessFreshness::Stale {
        return;
    }
    if let Some((status, headline, next_step)) = plain_check_refusal(error) {
        summary.status = status;
        summary.headline = headline.into();
        summary.explanation = format!("{error} {NOTHING_CHANGED} {next_step}");
        summary.primary_action = Some(ReadinessAction::RecheckReadiness);
        return;
    }
    summary.headline = "EmuWiz couldn't check this game".into();
    summary.explanation = format!(
        "The check stopped with this error: {}. Nothing was changed. Fix the cause (for example reconnect the game's drive), then choose Check again.",
        error.trim().trim_end_matches('.')
    );
}

/// The shared DuckStation resolver's fallback or refusal, shown with the
/// Launch readiness so it is never a silent substitution.
fn attach_duckstation_resolver_notices(
    summary: &mut GameReadinessSummary,
    input: &LaunchReadinessInput,
) {
    let LaunchReadinessInput::Plan {
        plan, duckstation, ..
    } = input
    else {
        return;
    };
    let Some(context) = duckstation else {
        return;
    };
    let has_duckstation = plan.candidates.iter().any(|candidate| {
        matches!(
            &candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "duckstation",
                ..
            }
        )
    });
    if !has_duckstation {
        return;
    }
    // The summary shows only its first warnings, so the resolver's notice goes
    // first; the general warnings stay, in order, behind it.
    let mut at = 0;
    for notice in context.notices() {
        if !summary.warnings.contains(&notice) {
            summary.warnings.insert(at, notice);
            at += 1;
        }
    }
}

/// For a Sharp X68000 game, exactly what is missing: the one emulator core
/// that starts it, or the computer's own system files that core did not find.
fn name_what_x68000_misses(findings: &mut [diagnosis::Finding], plan: &LaunchPlan) {
    use diagnosis::Cause;
    if plan.platform_id.as_deref() != Some(archivefs_core::dat::dim_contents::PLATFORM) {
        return;
    }
    let files = plan
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.blockers)
        .filter(|blocker| blocker.kind == LaunchBlockerKind::RequiredFirmwareMissing)
        .find_map(|blocker| blocker.detail.split_once("missing: "))
        .map(|(_, files)| files);
    for finding in findings {
        match (finding.cause, files) {
            (Cause::EmulatorMissing, _) => {
                finding.missing = Some(
                    "Nothing installed here starts Sharp X68000 games; RetroArch with its PX68k core can"
                        .into(),
                );
            }
            (Cause::FirmwareMissing, Some(files)) => {
                finding.missing = Some(format!(
                    "Missing from RetroArch's system folder: {files}. EmuWiz does not supply these files"
                ));
            }
            _ => {}
        }
    }
}

/// Start of the line that says what a system usually needs besides an emulator.
pub(crate) const ALSO_NEEDED: &str = "Usually also needed";

/// With no emulator yet, what the system's emulator usually needs besides
/// itself (a BIOS file from the player's own console), from the table BIOS
/// Setup already uses. Said only when every emulator EmuWiz could suggest for
/// the system names the same one file kind; never a download source.
fn name_what_else_the_system_needs(findings: &mut [diagnosis::Finding], plan: &LaunchPlan) {
    let Some(platform) = plan.platform_id.as_deref() else {
        return;
    };
    let Some(kind) = archivefs_core::bios_projection::usual_bios_file_kind_for_platform(platform)
    else {
        return;
    };
    // Only what the last BIOS Setup check remembered is read here.
    use archivefs_core::bios_last_check::{LastCheck, last_check};
    let words = match last_check(&kind) {
        // Already there: nothing to tell.
        LastCheck::Found => return,
        LastCheck::NotFound => format!(
            "{ALSO_NEEDED}, and not in your BIOS folder at the last check: {kind} from your own console, added in BIOS Setup"
        ),
        LastCheck::NeverChecked => format!(
            "{ALSO_NEEDED}: {kind} from your own console, added in BIOS Setup once an emulator is set up"
        ),
    };
    for finding in findings {
        if finding.cause == diagnosis::Cause::EmulatorMissing && finding.missing.is_none() {
            finding.missing = Some(words.clone());
        }
    }
}

/// Play is ready but the game's own saves would be lost: said on the card,
/// and on the small one, which shows only the first warning.
fn attach_lost_saves_notice(summary: &mut GameReadinessSummary, input: &LaunchReadinessInput) {
    if summary.primary_action == Some(ReadinessAction::Play)
        && let LaunchReadinessInput::Plan {
            plan,
            amiga_whdload: Some(context),
            ..
        } = input
        && selected_candidate(plan).is_some_and(|candidate| context.loses_saves(&candidate.target))
    {
        summary.status = ReadinessPresentationState::ReadyWithWarnings;
        summary.warnings.insert(
            0,
            crate::launch_readiness_page::WHDLOAD_SAVES_NOT_KEPT.into(),
        );
    }
}

/// Adds the full list of blockers to a not-ready summary and points the
/// primary action at the most actionable one.
/// "PCSX2 will choose a BIOS itself": the short note for Game Details and the
/// details behind "Readiness details", worked out with the BIOS answer.
fn attach_pcsx2_choice_note(summary: &mut GameReadinessSummary, input: &LaunchReadinessInput) {
    let LaunchReadinessInput::Plan {
        plan,
        pcsx2: Some(context),
        ..
    } = input
    else {
        return;
    };
    let Some(candidate) = selected_candidate(plan) else {
        return;
    };
    let LaunchTarget::Standalone {
        adapter_id: "pcsx2",
        profile_id,
        ..
    } = &candidate.target
    else {
        return;
    };
    if !candidate
        .warnings
        .iter()
        .any(|warning| warning.kind == archivefs_core::launch::LaunchWarningKind::Pcsx2ChoosesBios)
    {
        return;
    }
    if let Some((note, details)) = context.choice_notes.get(profile_id) {
        summary.note = Some(note.clone());
        summary.details.push(details.clone());
    }
}

/// One plain line when Play will start the first of several different native
/// RetroArch programs because none is chosen (owner 2026-12-31: remembered
/// preferences win; with none, say which copy and keep the choice reachable).
fn attach_unchosen_retroarch_copy_note(
    summary: &mut GameReadinessSummary,
    input: &LaunchReadinessInput,
) {
    let LaunchReadinessInput::Plan {
        plan,
        retroarch: Some(context),
        ..
    } = input
    else {
        return;
    };
    if !matches!(
        summary.status,
        ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
    ) || summary.chosen_copy_aside.is_some()
    {
        return;
    }
    let Some(candidate) = selected_candidate(plan) else {
        return;
    };
    let LaunchTarget::RetroArchCore { profile, .. } = &candidate.target else {
        return;
    };
    if let Some(copy) = context.unchosen_native_copy(*profile) {
        // Shown like the other copy notes, with a small button that opens
        // Emulator Setup at the copies list (the route the disc card uses).
        summary.chosen_copy_aside = Some(ChosenCopyAside {
            line: unchosen_copy_line(&copy),
            fixes: vec![(ReadinessAction::SetUpEmulator, UNCHOSEN_COPY_BUTTON.into())],
        });
    }
}

/// The button on that line.
pub(crate) const UNCHOSEN_COPY_BUTTON: &str = "Choose…";

/// The line itself; the choice is made in Emulator Setup ("Use this installation").
pub(crate) fn unchosen_copy_line(copy: &std::path::Path) -> String {
    format!(
        "Several RetroArch copies are installed and none is chosen: Play starts {}.",
        copy.display()
    )
}

fn attach_findings(summary: &mut GameReadinessSummary, input: &LaunchReadinessInput) {
    use diagnosis::{Cause, findings_for};
    // Several ready choices and none picked: the question is the whole card.
    // A finding about one of the options must not turn "Choose emulator" into
    // "Set up emulator" for a game that can start.
    if summary.headline == CHOOSE_HEADLINE
        && summary.primary_action == Some(ReadinessAction::ChooseEmulator)
    {
        summary.findings.clear();
        return;
    }
    let named_disc_refusal = summary
        .explanation
        .starts_with(archivefs_core::launch::evidence_bridge::CUE_BIN_REFUSED_PREFIX);
    // The zipped-save refusal already offers Recheck (which refreshes
    // RetroArch, where the answer comes from); the generic safety-refusal
    // finding must not turn that into "Review problem".
    let zipped_save_refusal = matches!(input, LaunchReadinessInput::Plan { plan, .. }
    if plan.candidates.iter().flat_map(|candidate| &candidate.blockers).any(|blocker| {
        blocker.kind == LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe
            && blocker.detail == summary.explanation
    }));
    // The option whose findings speak for the game (see below).
    let mut speaking: Option<&LaunchCandidate> = None;
    let mut findings = match input {
        LaunchReadinessInput::IdentityConflicting => diagnosis::single(Cause::IdentityNotConfirmed),
        // Each reason already carries its own wording and next action.
        LaunchReadinessInput::IdentityUnknown(_) => Vec::new(),
        // Carries its own named reason and rescan action.
        LaunchReadinessInput::DosBoxReview | LaunchReadinessInput::DiscFilesUnresolved(_) => {
            Vec::new()
        }
        // Already carries its own reason and rescan action.
        LaunchReadinessInput::InspectionIncomplete => Vec::new(),
        LaunchReadinessInput::Plan { plan, .. } => {
            if plan.candidates.is_empty() {
                if summary.status == ReadinessPresentationState::NeedsEmulator {
                    diagnosis::single(Cause::EmulatorMissing)
                } else {
                    Vec::new()
                }
            } else {
                // An option blocked only by a core tie can be chosen, so it
                // speaks for the game before an option that cannot open the
                // file at all (Stella refusing a zipped 2600 cartridge must
                // not turn the action into "Check games folder").
                selected_candidate(plan)
                    .or_else(|| {
                        plan.candidates.iter().find(|c| {
                            !c.blockers.is_empty()
                                && c.blockers
                                    .iter()
                                    .all(|b| b.kind == LaunchBlockerKind::AmbiguousCore)
                        })
                    })
                    .or_else(|| plan.candidates.iter().find(|c| !c.blockers.is_empty()))
                    .map(|candidate| {
                        speaking = Some(candidate);
                        findings_for(candidate)
                    })
                    .unwrap_or_default()
            }
        }
        _ => Vec::new(),
    };
    if let LaunchReadinessInput::Plan { plan, .. } = input {
        name_what_x68000_misses(&mut findings, plan);
        name_what_else_the_system_needs(&mut findings, plan);
    }
    // The named disc refusal already explains the missing/unsafe companion.
    // Do not replace its recheck with a misleading missing-drive finding;
    // unrelated firmware or emulator findings remain visible.
    if named_disc_refusal {
        findings.retain(|finding| finding.cause != Cause::GameFileUnavailable);
        findings.insert(0, file_was_found::disc_problem(&summary.explanation));
    }
    if findings.is_empty()
        || matches!(
            summary.status,
            ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
        )
    {
        return;
    }
    if !named_disc_refusal
        && !zipped_save_refusal
        && let Some(fix) = findings[0].fix
    {
        // "Set up emulator" goes where that emulator's setup is: the
        // Launch page for Atari800 and Caprice32 (#753 defect 4).
        summary.primary_action = Some(match (fix, speaking) {
            (ReadinessAction::SetUpEmulator, Some(candidate)) => setup_action_for(candidate),
            _ => fix,
        });
    }
    summary.findings = findings;
}

fn checking_summary() -> GameReadinessSummary {
    base(
        ReadinessPresentationState::Checking,
        "Checking whether this game is ready",
        "EmuWiz is checking the game, emulator, and any required system software.",
        IdentitySummary::NeedsReview,
        SourceSummary::RecheckNeeded,
        FirmwareSummary::Unknown,
        None,
        None,
    )
}

fn identity_unknown_summary(reason: IdentityUnknownReason) -> GameReadinessSummary {
    match reason {
        IdentityUnknownReason::SystemNotChosen => base(
            ReadinessPresentationState::NeedsSystem,
            "Choose a system for this game",
            "EmuWiz does not know which system this game is for, so it cannot pick an emulator. Choose its system here, or open Detect Systems to settle a whole folder at once. Checking against a catalogue is optional and is not what is stopping Play.",
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::ChooseSystem),
        ),
        IdentityUnknownReason::UnsupportedArchive => base(
            ReadinessPresentationState::Blocked,
            "This archive format isn't supported for launch identity",
            "EmuWiz cannot read a game identity from this kind of archive and will not guess one. Extract the game from the archive, or use a supported format, then recheck readiness. Your file is untouched. Optional catalogue (DAT) verification is separate and is not what is stopping Play.",
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::RecheckReadiness),
        ),
        // No identity route exists for these, so there is nothing for a
        // "Verify identity" button to open: only a safe recheck is offered.
        reason @ (IdentityUnknownReason::NoIdentityCheck(_)
        | IdentityUnknownReason::UnsupportedFormat(_)
        | IdentityUnknownReason::AmigaHardDisk
        | IdentityUnknownReason::AmigaIpf
        | IdentityUnknownReason::NoLaunchRoute(_)
        | IdentityUnknownReason::FileNotChecked(_)) => base(
            ReadinessPresentationState::Blocked,
            &match reason {
                IdentityUnknownReason::NoIdentityCheck(system) => {
                    format!("EmuWiz has no identity check for {system} yet")
                }
                IdentityUnknownReason::NoLaunchRoute(system) => {
                    format!(
                        "This is {a_system} game; no installed emulator starts it",
                        a_system = archivefs_core::platform::with_article(system)
                    )
                }
                IdentityUnknownReason::UnsupportedFormat(_) => {
                    "EmuWiz does not read this file format yet".to_string()
                }
                _ => reason.banner_title().to_string(),
            },
            &reason.no_action_note().unwrap_or_default(),
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::RecheckReadiness),
        ),
        IdentityUnknownReason::FolderOnly(system) => base(
            ReadinessPresentationState::NeedsSystem,
            &format!("The {system} system is only a guess from the folder"),
            &format!(
                "EmuWiz only knows the system from the folder this file is in, and the file format is shared with other systems, so Play is not offered on that guess alone. If every game in this folder is for {system}, open the Launch page and say so once: the whole folder then plays with one click. Or Try anyway starts just this game once as {system} (or another compatible system) with a warning and saves nothing. To make it lasting for this game, change the system permanently on Review identity. Catalogue (DAT) verification is not required."
            ),
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::TryAnyway),
        ),
        // No "Try anyway": nothing installed could honour it.
        IdentityUnknownReason::FolderOnlyNoRoute(system) => base(
            ReadinessPresentationState::Blocked,
            &format!("Nothing installed here can try this as {system}"),
            &reason.banner_body(),
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::ReviewIdentity),
        ),
        IdentityUnknownReason::NotLookedAt { tryable, .. } => base(
            if tryable {
                ReadinessPresentationState::NeedsSystem
            } else {
                ReadinessPresentationState::Blocked
            },
            reason.banner_title(),
            &if tryable {
                format!(
                    "{} Or Try anyway starts it once, with a warning, and saves nothing.",
                    reason.blocker_text()
                )
            } else {
                reason.banner_body()
            },
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(if tryable {
                ReadinessAction::TryAnyway
            } else {
                ReadinessAction::RecheckReadiness
            }),
        ),
        IdentityUnknownReason::ChangedSinceVerified(_) => base(
            ReadinessPresentationState::Blocked,
            reason.banner_title(),
            &reason.banner_body(),
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::CheckGamesFolder),
        ),
        IdentityUnknownReason::SystemUnknown => base(
            ReadinessPresentationState::NeedsSystem,
            "The system for this game is not known",
            "No system is recorded for this game and the file does not name one, so Play is not offered on a guess. Try anyway starts it once as a compatible system you pick (only systems that use this file format and have an installed emulator), with a warning, and saves nothing unless you tick Remember this launch choice. Neither sets the game's system; choose it permanently on Review identity. Catalogue (DAT) verification is not required.",
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::TryAnyway),
        ),
        IdentityUnknownReason::MediaConflict { recorded, content } => base(
            ReadinessPresentationState::Blocked,
            &format!(
                "This file is {a_content} game, not {recorded}",
                a_content = archivefs_core::platform::with_article(content)
            ),
            &format!(
                "The file's own header says {content}, but the game is recorded as {recorded}. EmuWiz will not start it with {a_recorded} emulator. Review identity lets you change the system.",
                a_recorded = archivefs_core::platform::with_article(recorded)
            ),
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::ReviewIdentity),
        ),
        IdentityUnknownReason::NotConfirmed => base(
            ReadinessPresentationState::NeedsIdentityReview,
            "EmuWiz cannot tell which game this file is yet",
            "Play needs the file's own identity evidence to choose the right emulator settings. Optional catalogue (DAT) verification is a separate check and is not what is stopping Play. Verify identity shows what EmuWiz found.",
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::VerifyIdentity),
        ),
    }
}

/// An arcade game that cannot start for an arcade-specific reason. The four
/// situations are told apart (an incomplete set, a missing or unchecked MAME
/// catalogue, a game not yet verified against it); a missing game file is
/// reported by `note_file_missing`. Each has its true reason and one action.
fn arcade_unready_summary(plan: &LaunchPlan, details: &[String]) -> Option<GameReadinessSummary> {
    use LaunchBlockerKind as K;
    if !plan
        .platform_id
        .as_deref()
        .is_some_and(|platform| platform.eq_ignore_ascii_case("arcade"))
    {
        return None;
    }
    let has = |kind: K| {
        plan.candidates
            .iter()
            .any(|c| c.blockers.iter().any(|b| b.kind == kind))
    };
    if !plan
        .candidates
        .iter()
        .all(|c| c.readiness == LaunchReadiness::Blocked)
    {
        return None;
    }
    let (status, headline, explanation, identity, action) = if has(K::MameSetUnknown) {
        (
            ReadinessPresentationState::Blocked,
            "Your MAME does not know this game",
            "The installed MAME has no game of this name. A newer MAME may have it, or yours has it under another name. Your files are unchanged.",
            IdentitySummary::StrongLocal,
            ReadinessAction::SetUpEmulator,
        )
    } else if has(K::MameSetIncomplete) {
        (
            ReadinessPresentationState::Blocked,
            "This arcade set is incomplete",
            "MAME needs every file of this set (and any parent set it depends on). Some are missing from your library, so the game cannot start yet. Your files are unchanged.",
            IdentitySummary::StrongLocal,
            ReadinessAction::CheckGamesFolder,
        )
    } else if plan.candidates.iter().any(|c| {
        c.blockers
            .iter()
            .any(|b| diagnosis::arcade_needs_review(b.kind, &b.detail))
    }) {
        (
            ReadinessPresentationState::NeedsIdentityReview,
            "This arcade set needs a closer look",
            "EmuWiz's evidence for this set does not allow starting it, and checking the catalogue again will not change that by itself. The technical details say why. Your files are unchanged.",
            IdentitySummary::NeedsReview,
            ReadinessAction::ReviewProblem,
        )
    } else if has(K::MameSetFolderNotUsable) {
        // Nothing to set up: the folder's name or place is the problem.
        (
            ReadinessPresentationState::Blocked,
            "MAME can't be given this game's folder",
            "The folder's name or place has a character MAME cannot accept (for example a semicolon). Rename or move the folder, then check again. Your files are unchanged.",
            IdentitySummary::StrongLocal,
            ReadinessAction::RecheckReadiness,
        )
    } else if has(K::MameCouldNotRun) {
        // MAME would not start: waiting will not help, setting it up will.
        (
            ReadinessPresentationState::NeedsEmulator,
            "EmuWiz couldn't start MAME",
            "EmuWiz tried to ask MAME about this game, and MAME would not start. Check the MAME that EmuWiz is set to use. Your files are unchanged.",
            IdentitySummary::StrongLocal,
            ReadinessAction::SetUpEmulator,
        )
    } else if has(K::MameCheckDidNotFinish) {
        // MAME gave no answer (too slow, stopped, or could not run): that is
        // not a verdict on the game, so the one action is to ask again.
        (
            ReadinessPresentationState::Blocked,
            "MAME took too long to check this game",
            "The computer may be busy. MAME did not give an answer, so nothing is known against this game, and your files are unchanged. Try again.",
            IdentitySummary::StrongLocal,
            ReadinessAction::RecheckReadiness,
        )
    } else if has(K::MameSetVerdictUnavailable) || has(K::MameSetIdentityAmbiguous) {
        (
            ReadinessPresentationState::NeedsIdentityReview,
            "This arcade game is not verified yet",
            "The game's files are there, but it has not been checked against your MAME catalogue. Verifying only reads the files and never changes them.",
            IdentitySummary::NeedsReview,
            ReadinessAction::SetUpArcadeVerification,
        )
    } else if has(K::ContentNotResolved) {
        (
            ReadinessPresentationState::NeedsIdentityReview,
            "A MAME catalogue needs setting up",
            "The game's files are there, but EmuWiz has no checked MAME catalogue to tell which arcade game they are. Set it up once and this game becomes ready; your files are unchanged.",
            IdentitySummary::NeedsReview,
            ReadinessAction::SetUpArcadeVerification,
        )
    } else {
        return None;
    };
    Some(with_details(
        base(
            status,
            headline,
            explanation,
            identity,
            SourceSummary::Available,
            FirmwareSummary::Unknown,
            plan.candidates.first().and_then(emulator_for),
            Some(action),
        ),
        details.to_vec(),
    ))
}

fn identity_summary(conflicting: bool) -> GameReadinessSummary {
    base(
        ReadinessPresentationState::NeedsIdentityReview,
        if conflicting {
            "This file's evidence points to different games"
        } else {
            "EmuWiz cannot tell which game this file is yet"
        },
        if conflicting {
            "Evidence for this game conflicts, so EmuWiz will not guess which game to start. Review identity to choose the right match."
        } else {
            "Play needs the file's own identity evidence to choose the right emulator settings. Optional catalogue (DAT) verification is a separate check and is not what is stopping Play. Review identity shows what EmuWiz thinks it is."
        },
        if conflicting {
            IdentitySummary::Mismatch
        } else {
            IdentitySummary::NeedsReview
        },
        SourceSummary::RecheckNeeded,
        FirmwareSummary::Unknown,
        None,
        Some(ReadinessAction::ReviewIdentity),
    )
}

/// Why a DOS game shows Play before its DOSBox checks have run.
pub(crate) const DOSBOX_REVIEW_EXPLANATION: &str = "DOS games run only in DOSBox inside a sandbox. \
     Play shows the game folder and start command for you to approve; nothing starts until you \
     approve them and every check passes.";

fn project_plan(
    plan: &LaunchPlan,
    retroarch_scanned: bool,
    standalone_scans_complete: bool,
) -> GameReadinessSummary {
    let mut details = Vec::new();
    details.push(format!("Launch candidates: {}", plan.candidates.len()));
    if let Some(platform) = &plan.platform_id {
        details.push(format!("Platform: {platform}"));
    }

    // DOS games are not planned through the shared candidate list: the
    // Launch page runs the DOSBox folder review and sandbox checks, and asks
    // for approval before anything starts. Play opens that page.
    if plan.candidates.is_empty()
        && plan.platform_id.as_deref()
            == Some(crate::launch_readiness_page::dosbox::DOS_PLATFORM_ID)
    {
        return with_details(
            base(
                ReadinessPresentationState::Blocked,
                "Review the DOSBox start before playing",
                DOSBOX_REVIEW_EXPLANATION,
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::Play),
            ),
            details,
        );
    }

    // Acorn Archimedes, Acorn Electron and Casio Loopy play through MAME's
    // machines; they have no ordinary launch option, so say what is missing.
    let only_blocked_machine_routes = plan.candidates.iter().all(|candidate| {
        matches!(
            candidate.target,
            archivefs_core::launch::LaunchTarget::Standalone {
                adapter_id: "mame_software",
                ..
            }
        ) && !candidate.blockers.is_empty()
    });
    if only_blocked_machine_routes
        && let Some(answer) = plan
            .platform_id
            .as_deref()
            .and_then(super::mame_software_setup::setup)
    {
        let Some(setup) = answer else {
            return checking_summary_with_details(details);
        };
        use archivefs_core::launch::mame_software::SoftwareSetup;
        let (headline, explanation) = super::mame_software_setup::summary_text(&setup);
        let (status, firmware, action) = match setup {
            SoftwareSetup::MameMissing => (
                ReadinessPresentationState::NeedsEmulator,
                FirmwareSummary::Unknown,
                Some(ReadinessAction::SetUpEmulator),
            ),
            SoftwareSetup::BiosMissing(_) => (
                ReadinessPresentationState::NeedsFirmware,
                FirmwareSummary::Missing,
                Some(ReadinessAction::CheckFirmware),
            ),
            SoftwareSetup::Ready => (
                ReadinessPresentationState::Blocked,
                FirmwareSummary::Ready,
                None,
            ),
        };
        return with_details(
            base(
                status,
                headline,
                &explanation,
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                firmware,
                None,
                action,
            ),
            details,
        );
    }

    if plan.candidates.is_empty() {
        return if !retroarch_scanned || !standalone_scans_complete {
            checking_summary_with_details(details)
        } else {
            base(
                ReadinessPresentationState::NeedsEmulator,
                "An emulator is needed",
                "EmuWiz found the game, but no safe launch setup is ready.",
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::SetUpEmulator),
            )
        };
    }

    // A CUE/BIN disc that failed inspection already names the file at fault.
    if let Some(detail) = plan
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.blockers)
        .find(|blocker| {
            blocker.kind == LaunchBlockerKind::ContentNotResolved
                && blocker
                    .detail
                    .starts_with(archivefs_core::launch::evidence_bridge::CUE_BIN_REFUSED_PREFIX)
        })
        .map(|blocker| blocker.detail.clone())
    {
        return with_details(
            base(
                ReadinessPresentationState::NeedsIdentityReview,
                "The disc's files need attention",
                &detail,
                IdentitySummary::StrongLocal,
                SourceSummary::RecheckNeeded,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::RecheckReadiness),
            ),
            details,
        );
    }

    if plan.candidates.iter().any(|candidate| {
        candidate
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::InspectionIncomplete)
    }) {
        return with_details(
            base(
                ReadinessPresentationState::NeedsIdentityReview,
                "Rescan to finish checking this game",
                archivefs_core::launch::INSPECTION_INCOMPLETE_REASON,
                IdentitySummary::NeedsReview,
                SourceSummary::RecheckNeeded,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::CheckGamesFolder),
            ),
            details,
        );
    }

    if let Some(summary) = arcade_unready_summary(plan, &details) {
        return summary;
    }

    // One option's own content refusal (a zipped cartridge on a standalone
    // emulator that cannot open ZIPs) says nothing about the game when another
    // option can start it, or is blocked for its own reason (a core tie): the
    // card then follows those options, exactly as the Launch page does.
    let no_usable_option = plan
        .candidates
        .iter()
        .all(|candidate| candidate.readiness == LaunchReadiness::Blocked);
    let content_unresolved = |candidate: &LaunchCandidate| {
        candidate
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::ContentNotResolved)
    };
    if no_usable_option
        && plan.candidates.iter().all(content_unresolved)
        && let Some(candidate) = plan.candidates.first()
    {
        // A file confirmed missing gets its own message (`note_file_missing`);
        // here only "no route can open it as stored" is known.
        return with_details(
            base(
                ReadinessPresentationState::SourceUnavailable,
                "No emulator here can open this game file",
                "None of the installed emulators can start this file as it is stored. A game kept in an archive (such as a ZIP of a disc image) may need extracting, and a moved or disconnected folder must be reconnected.",
                IdentitySummary::StrongLocal,
                SourceSummary::Unavailable,
                firmware_for(candidate),
                emulator_for(candidate),
                Some(ReadinessAction::CheckGamesFolder),
            ),
            details,
        );
    }

    let media_refused = |candidate: &LaunchCandidate| {
        candidate.blockers.iter().any(|blocker| {
            matches!(
                blocker.kind,
                LaunchBlockerKind::MediaTopologyBlocked
                    | LaunchBlockerKind::MediaTopologyReviewRequired
                    | LaunchBlockerKind::ContentNotResolved
            )
        })
    };
    // Only when every option refuses the media itself; an option blocked for
    // its own reason (a core tie) is reported by the branches below.
    if no_usable_option
        && plan.candidates.iter().all(media_refused)
        && let Some(candidate) = plan.candidates.first()
    {
        return with_details(
            base(
                ReadinessPresentationState::MediaUnreadable,
                "The game file could not be read",
                "EmuWiz could not complete the checks needed for this media.",
                IdentitySummary::StrongLocal,
                SourceSummary::Unreadable,
                firmware_for(candidate),
                emulator_for(candidate),
                Some(ReadinessAction::ReviewProblem),
            ),
            details,
        );
    }

    let selected = selected_candidate(plan);
    // A saved emulator choice that can no longer be used never falls back to
    // another emulator (launch_choice), so say which one is missing and
    // offer the choice again instead of a generic "choose one".
    // `hold_for_new_choice` gives every remaining option this warning, so its
    // presence alone means the choice is held: a sole remaining option must
    // not fall through to the ready path (re-review of 17615e6c).
    if let Some(warning) = plan.candidates.iter().find_map(|candidate| {
        candidate.warnings.iter().find(|warning| {
            warning.kind
                == archivefs_core::launch::LaunchWarningKind::PreferredLaunchChoiceUnavailable
        })
    }) {
        return with_details(
            base(
                ReadinessPresentationState::NeedsEmulator,
                "Your saved emulator choice cannot be used",
                &format!(
                    "{} Use Choose another emulator to pick another one for this launch, or save a new default.",
                    warning.detail
                ),
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::ChooseEmulator),
            ),
            details,
        );
    }
    let eligible = plan
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.readiness != LaunchReadiness::Blocked && candidate.blockers.is_empty()
        })
        .count();
    if selected.is_none() && eligible > 1 {
        return with_details(
            base(
                ReadinessPresentationState::NeedsEmulator,
                CHOOSE_HEADLINE,
                "More than one safe emulator choice is available; choose one explicitly.",
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::ChooseEmulator),
            ),
            details,
        );
    }

    // Nothing is selected. With a saved PCSX2 choice the card shows that
    // copy's blocker, never another copy's; with none, the blocked copy that
    // gives a real reason rather than an unchosen copy that only says "not
    // eligible". Either way this can still show a copy Play would not use
    // when no copy is chosen and several are blocked for their own reasons.
    let saved = crate::launch_readiness_page::saved_pcsx2_choice();
    let candidate = selected
        .or_else(|| crate::launch_readiness_page::most_specific_blocked(plan, saved.as_ref()))
        .or_else(|| plan.candidates.first());
    let Some(candidate) = candidate else {
        return checking_summary_with_details(details);
    };
    details.extend(candidate_details(candidate));

    if candidate.blockers.iter().any(|blocker| {
        matches!(
            blocker.kind,
            LaunchBlockerKind::RequiredFirmwareMissing
                | LaunchBlockerKind::Rpcs3FirmwareUnavailable
                | LaunchBlockerKind::Vita3kFirmwareUnavailable
                | LaunchBlockerKind::XRoarFirmwareMissing
                | LaunchBlockerKind::XRoarFirmwareUnavailable
                | LaunchBlockerKind::TsugaruFirmwareMissing
                | LaunchBlockerKind::TsugaruFirmwareUnavailable
        )
    }) || candidate.firmware == FirmwareReadiness::Missing
    {
        return with_details(
            base(
                ReadinessPresentationState::NeedsFirmware,
                "This system needs firmware",
                "The selected emulator needs system software before this game can start.",
                IdentitySummary::StrongLocal,
                source_for(candidate),
                FirmwareSummary::Missing,
                emulator_for(candidate),
                Some(ReadinessAction::CheckFirmware),
            ),
            details,
        );
    }

    if let Some(blocker) = candidate
        .blockers
        .iter()
        .find(|blocker| blocker.kind == LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe)
    {
        // Same reason the launch would refuse with; Recheck also refreshes
        // RetroArch, which is where this answer comes from.
        return with_details(
            base(
                ReadinessPresentationState::Blocked,
                "RetroArch would lose this zipped game's saves",
                &blocker.detail,
                IdentitySummary::StrongLocal,
                source_for(candidate),
                firmware_for(candidate),
                emulator_for(candidate),
                Some(ReadinessAction::RecheckReadiness),
            ),
            details,
        );
    }

    if let Some(blocker) = candidate
        .blockers
        .iter()
        .find(|blocker| blocker.kind == LaunchBlockerKind::RetroArchArcadeSetNeedsArchive)
    {
        return with_details(
            base(
                ReadinessPresentationState::Blocked,
                "RetroArch cannot use this arcade layout",
                &blocker.detail,
                IdentitySummary::StrongLocal,
                source_for(candidate),
                firmware_for(candidate),
                emulator_for(candidate),
                Some(ReadinessAction::ReviewProblem),
            ),
            details,
        );
    }

    // A file the emulator cannot open as it is stored: say that, in the
    // emulator's own terms, not a generic "not ready" (#753 acceptance: the
    // Mesen card read "Game file unavailable" for a file it found).
    if let Some(refusal) = diagnosis::findings_for(candidate)
        .into_iter()
        .find(|finding| finding.cause == diagnosis::Cause::FormatUnsupported)
    {
        return with_details(
            base(
                ReadinessPresentationState::Blocked,
                refusal.title,
                refusal.why,
                IdentitySummary::StrongLocal,
                source_for(candidate),
                firmware_for(candidate),
                emulator_for(candidate),
                Some(refusal.fix.unwrap_or(ReadinessAction::ReviewProblem)),
            ),
            details,
        );
    }

    if let Some(blocker) = candidate.blockers.first() {
        let needs_emulator = matches!(
            blocker.kind,
            LaunchBlockerKind::NoInstallationCandidate
                | LaunchBlockerKind::ProfileIneligible
                | LaunchBlockerKind::CoreMissing
                | LaunchBlockerKind::RetroArchProfileMissing
                | LaunchBlockerKind::AmbiguousRetroArchProfile
                | LaunchBlockerKind::RetroArchCoreMismatch
                | LaunchBlockerKind::RetroArchExecutableMissing
                | LaunchBlockerKind::AmbiguousRetroArchExecutable
                | LaunchBlockerKind::RetroArchPathNotExact
        );
        return with_details(
            base(
                if needs_emulator {
                    ReadinessPresentationState::NeedsEmulator
                } else {
                    ReadinessPresentationState::Blocked
                },
                if needs_emulator {
                    "An emulator is needed"
                } else {
                    "This game is not ready yet"
                },
                if needs_emulator {
                    "EmuWiz found the game, but no safe launch setup is ready."
                } else {
                    "Review the reason below before trying again."
                },
                IdentitySummary::StrongLocal,
                source_for(candidate),
                firmware_for(candidate),
                emulator_for(candidate),
                Some(if needs_emulator {
                    setup_action_for(candidate)
                } else {
                    ReadinessAction::ReviewProblem
                }),
            ),
            details,
        );
    }

    let mut warnings = candidate
        .warnings
        .iter()
        .map(|warning| warning.detail.clone())
        .collect::<Vec<_>>();
    // One clear statement: the candidate's own (file-naming) warning wins; the
    // generic line is only a fallback for candidates that carry none.
    if candidate.firmware == FirmwareReadiness::PresentUnverified
        && !candidate.warnings.iter().any(|warning| {
            warning.kind == archivefs_core::launch::LaunchWarningKind::FirmwarePresentUnverified
        })
    {
        warnings.push("Firmware is present but not verified.".into());
    }
    let has_warning = candidate.readiness == LaunchReadiness::ReadyWithWarnings
        || !warnings.is_empty()
        || candidate.firmware == FirmwareReadiness::Unknown;
    let mut summary = base(
        if has_warning {
            ReadinessPresentationState::ReadyWithWarnings
        } else {
            ReadinessPresentationState::Ready
        },
        if has_warning {
            "Ready, with a warning"
        } else {
            "Ready to play"
        },
        if has_warning {
            "You can play, but review this note if you want more certainty."
        } else {
            "The selected emulator and game checks are ready."
        },
        if has_warning {
            IdentitySummary::LaunchableWithWarning
        } else {
            IdentitySummary::StrongLocal
        },
        source_for(candidate),
        firmware_for(candidate),
        emulator_for(candidate),
        Some(ReadinessAction::Play),
    );
    summary.warnings = warnings;
    if let Some(open) = candidate.warnings.iter().find(|warning| {
        warning.kind == archivefs_core::launch::LaunchWarningKind::WhdloadHelperNotChecked
    }) {
        summary.headline = NOT_CHECKED_HEADLINE.into();
        summary.explanation = open.detail.clone();
        // The card shows the first warning.
        summary.warnings.retain(|warning| warning != &open.detail);
        summary.warnings.insert(0, open.detail.clone());
    }
    summary.details = details;
    summary.other_emulator_choosable = plan.candidates.iter().any(|other| {
        !std::ptr::eq(other, candidate)
            && (archivefs_core::launch::launch_choice::is_choosable(plan, other)
                || blocked_only_by_an_installable_component(plan, other))
    });
    if !has_warning && let Some(emulator) = &summary.emulator {
        summary.explanation = format!(
            "EmuWiz can now prepare this game for {}. Checking readiness does not change your game files.",
            emulator.name
        );
    }
    summary
}

/// An emulator held back only by a component EmuWiz can install itself,
/// after the person confirms on that emulator's card (FS-UAE's IPF plugin).
/// "Choose emulator" leads to that card; choosing it still waits for the
/// install, because the card's own gate is unchanged.
fn blocked_only_by_an_installable_component(plan: &LaunchPlan, other: &LaunchCandidate) -> bool {
    plan.game_key.is_some()
        && !other.blockers.is_empty()
        && other.blockers.iter().all(|blocker| {
            blocker.kind == archivefs_core::launch::LaunchBlockerKind::FsUaeIpfBackendUnavailable
        })
}

/// FS-UAE's IPF plugin: the install (confirmed, with Undo) and its Undo are
/// the same card the legacy page has, shown here where the person is told the
/// plugin is missing. Offered only for a game that needs it.
fn show_ipf_plugin_install(ui: &mut egui::Ui, summary: &GameReadinessSummary) {
    let Some(emulator) = &summary.emulator else {
        return;
    };
    if !emulator.profile.starts_with("FsUae") {
        return;
    }
    let needed = summary
        .findings
        .iter()
        .any(|finding| finding.title == diagnosis::AMIGA_IPF_PLUGIN_TITLE);
    if let Some(plugins) = crate::launch_readiness_page::component_repair::plugins_dir_for_profile(
        ui,
        &emulator.profile,
    ) {
        crate::launch_readiness_page::component_repair::show_fsuae_plugin_repair_if(
            ui, &plugins, needed,
        );
    }
}

/// A save-folder finding comes from the last RetroArch scan; offer the
/// refresh that re-checks it (owner decision 2026-11-13).
pub(crate) fn offers_retroarch_refresh(summary: &GameReadinessSummary) -> bool {
    summary
        .warnings
        .iter()
        .any(|warning| warning.ends_with(archivefs_core::launch::RETROARCH_RECHECK_HINT))
}

fn base(
    status: ReadinessPresentationState,
    headline: &str,
    explanation: &str,
    identity: IdentitySummary,
    source: SourceSummary,
    firmware: FirmwareSummary,
    emulator: Option<EmulatorSummary>,
    primary_action: Option<ReadinessAction>,
) -> GameReadinessSummary {
    GameReadinessSummary {
        status,
        headline: headline.into(),
        explanation: explanation.into(),
        emulator,
        firmware,
        identity,
        source,
        warnings: Vec::new(),
        primary_action,
        details: Vec::new(),
        freshness: ReadinessFreshness::Current,
        findings: Vec::new(),
        note: None,
        attempt: None,
        cheat_notes: Vec::new(),
        cheats_line: None,
        other_emulator_choosable: false,
        chosen_copy_aside: None,
        held_choice: None,
    }
}

/// The headline of a game held for the player's chosen emulator.
pub(crate) const HELD_HEADLINE: &str = "Your chosen emulator can't start this game";
/// What a held game's card says before its reason and its three ways on.
pub(crate) const HELD_EXPLANATION: &str = "EmuWiz never switches to another emulator by itself. Fix it, play once with another emulator (your choice stays the same), or choose another emulator.";
/// The same, for a card with no "Play once" button: it never mentions one.
pub(crate) const HELD_EXPLANATION_NO_ONCE: &str =
    "EmuWiz never switches to another emulator by itself. Fix it, or choose another emulator.";

/// The held card's explanation: Play once is named only when its button is there.
pub(crate) fn held_explanation(held: &HeldChoice) -> &'static str {
    if held.play_once.is_some() {
        HELD_EXPLANATION
    } else {
        HELD_EXPLANATION_NO_ONCE
    }
}

fn with_details(mut summary: GameReadinessSummary, details: Vec<String>) -> GameReadinessSummary {
    summary.details = details;
    summary
}

fn checking_summary_with_details(details: Vec<String>) -> GameReadinessSummary {
    with_details(checking_summary(), details)
}

/// The card's headline when several ready emulators could start the game and
/// none is chosen.
pub(crate) const CHOOSE_HEADLINE: &str = "Choose how to play this game";

pub(crate) fn selected_candidate(plan: &LaunchPlan) -> Option<&LaunchCandidate> {
    let preferred = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.preference != CandidatePreference::Undetermined)
        .collect::<Vec<_>>();
    match preferred.as_slice() {
        [candidate] => Some(candidate),
        _ => {
            // A held option waits for the player's choice: it is never what
            // Play uses, so nothing reads it as the route.
            let ready = plan
                .candidates
                .iter()
                .filter(|candidate| {
                    candidate.readiness != LaunchReadiness::Blocked
                        && candidate.blockers.is_empty()
                        && !candidate.warnings.iter().any(|warning| {
                            warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable
                        })
                })
                .collect::<Vec<_>>();
            (ready.len() == 1).then(|| ready[0])
        }
    }
}

fn candidate_details(candidate: &LaunchCandidate) -> Vec<String> {
    let mut details = Vec::new();
    if !candidate.content.provenance.is_empty() {
        details.push(format!("Content: {}", candidate.content.provenance));
    }
    details.push(format!("Preference: {:?}", candidate.preference));
    details.extend(
        candidate
            .blockers
            .iter()
            .map(|blocker| format!("Blocker: {:?} — {}", blocker.kind, blocker.detail)),
    );
    details.extend(
        candidate
            .warnings
            .iter()
            .map(|warning| format!("Warning: {:?} — {}", warning.kind, warning.detail)),
    );
    details
}

fn source_for(candidate: &LaunchCandidate) -> SourceSummary {
    if candidate.content.has_runnable_path() {
        SourceSummary::Available
    } else if candidate.content.requires_mount {
        SourceSummary::RecheckNeeded
    } else {
        SourceSummary::Unavailable
    }
}

fn firmware_for(candidate: &LaunchCandidate) -> FirmwareSummary {
    match candidate.firmware {
        FirmwareReadiness::NotRequired => FirmwareSummary::NotRequired,
        FirmwareReadiness::Verified => FirmwareSummary::Ready,
        FirmwareReadiness::PresentUnverified => FirmwareSummary::Unknown,
        FirmwareReadiness::Missing => FirmwareSummary::Missing,
        FirmwareReadiness::Unknown => FirmwareSummary::Unknown,
        FirmwareReadiness::EmulatorChooses => FirmwareSummary::ChosenByEmulator,
    }
}

fn emulator_for(candidate: &LaunchCandidate) -> Option<EmulatorSummary> {
    match &candidate.target {
        LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } => Some(EmulatorSummary {
            // An emulator the player registered is named as they named it,
            // never by its internal adapter id ("custom").
            name: if *adapter_id == archivefs_core::launch::CUSTOM_STANDALONE_ADAPTER {
                format!(
                    "{} (an emulator you added)",
                    archivefs_core::custom_emulator::display_name(profile_id)
                        .unwrap_or_else(|| "An emulator you added".to_owned())
                )
            } else {
                human_emulator_name(adapter_id)
            },
            profile: profile_id.clone(),
        }),
        LaunchTarget::RetroArchCore { core_stem, .. } => Some(EmulatorSummary {
            name: format!("RetroArch · {core_stem}"),
            profile: "selected RetroArch profile".into(),
        }),
    }
}

pub(crate) fn human_emulator_name(adapter_id: &str) -> String {
    match adapter_id {
        "duckstation" => "DuckStation",
        "pcsx2" => "PCSX2",
        "ppsspp" => "PPSSPP",
        "rpcs3" => "RPCS3",
        "flycast" => "Flycast",
        "dolphin" => "Dolphin",
        "mame" => "MAME",
        "amiberry" => "Amiberry",
        "amiberry_cd" => "Amiberry (CD)",
        "fsuae" => "FS-UAE",
        "freej2me" => "FreeJ2ME-Plus",
        "pumpkinos" => "PumpkinOS",
        other => other,
    }
    .into()
}

pub(crate) fn status_tone(status: ReadinessPresentationState) -> crate::ui::components::StatusTone {
    match status {
        ReadinessPresentationState::Ready => crate::ui::components::StatusTone::Success,
        ReadinessPresentationState::InArchive => crate::ui::components::StatusTone::Info,
        ReadinessPresentationState::ReadyWithWarnings
        | ReadinessPresentationState::Checking
        | ReadinessPresentationState::NotAvailable
        | ReadinessPresentationState::Stale => crate::ui::components::StatusTone::Warning,
        ReadinessPresentationState::NeedsEmulator
        | ReadinessPresentationState::NeedsFirmware
        | ReadinessPresentationState::NeedsIdentityReview
        | ReadinessPresentationState::NeedsSystem
        | ReadinessPresentationState::SourceUnavailable
        | ReadinessPresentationState::MediaUnreadable
        | ReadinessPresentationState::Blocked => crate::ui::components::StatusTone::Blocked,
    }
}

/// The tone in the Blue view: red only for real failures (the file is gone or
/// unreadable, or something blocks it); a missing setup step is "needs
/// attention" (amber), not a failure.
pub(crate) fn blue_status_tone(
    status: ReadinessPresentationState,
) -> crate::ui::components::StatusTone {
    match status {
        ReadinessPresentationState::NeedsEmulator
        | ReadinessPresentationState::NeedsFirmware
        | ReadinessPresentationState::NeedsIdentityReview
        | ReadinessPresentationState::NeedsSystem => crate::ui::components::StatusTone::Warning,
        other => status_tone(other),
    }
}

/// A start whose needs EmuWiz could not look at: Play stays, but it is never
/// called ready.
const NOT_CHECKED_HEADLINE: &str = "Not checked";

fn summary_label(summary: &GameReadinessSummary) -> &'static str {
    if summary.status == ReadinessPresentationState::ReadyWithWarnings
        && summary.headline == NOT_CHECKED_HEADLINE
    {
        NOT_CHECKED_HEADLINE
    } else {
        status_label(summary.status)
    }
}

pub(crate) fn status_label(status: ReadinessPresentationState) -> &'static str {
    match status {
        ReadinessPresentationState::Checking => "Checking",
        ReadinessPresentationState::Ready => "Ready to play",
        ReadinessPresentationState::ReadyWithWarnings => "Ready with warning",
        ReadinessPresentationState::NeedsEmulator => "Emulator needed",
        ReadinessPresentationState::NeedsFirmware => "Firmware needed",
        // Launch needs the file's own evidence; identity confidence is
        // stated separately, so this never reads as an identity verdict.
        ReadinessPresentationState::NeedsIdentityReview => "File check needed",
        ReadinessPresentationState::NeedsSystem => "System needed",
        ReadinessPresentationState::SourceUnavailable => "Game file unavailable",
        ReadinessPresentationState::MediaUnreadable => "Game file unreadable",
        ReadinessPresentationState::Blocked => "Needs attention",
        ReadinessPresentationState::InArchive => "In an archive",
        ReadinessPresentationState::NotAvailable => "Not available",
        ReadinessPresentationState::Stale => "Needs checking",
    }
}

/// Adapters whose setup panel lives on the Launch page, not in Emulators.
const LAUNCH_PAGE_SETUP_ADAPTERS: [&str; 2] = ["atari800", "caprice32"];

/// Where "Set up emulator" takes a blocked candidate: its own setup panel on
/// the Launch page when it has one there, otherwise the Emulators section.
fn setup_action_for(candidate: &LaunchCandidate) -> ReadinessAction {
    match &candidate.target {
        LaunchTarget::Standalone { adapter_id, .. }
            if LAUNCH_PAGE_SETUP_ADAPTERS.contains(adapter_id) =>
        {
            ReadinessAction::SetUpEmulatorOnLaunchPage
        }
        _ => ReadinessAction::SetUpEmulator,
    }
}

/// The native emulators of the #753 collection. Each has its own card on the
/// Emulator Setup page, where its program is chosen.
const NATIVE_SETUP_CARDS: [&str; 5] = ["atari800", "caprice32", "mesen", "hatari", "amiberry"];

/// The Emulator Setup card "Set up emulator" should open at for this game,
/// when one of the #753 native emulators is the emulator in question: no
/// program was found or chosen for the game's system (no option at all), or
/// the game's only option is that emulator. `None` leaves the page at its
/// top, as before (#753 acceptance: the card was 27 wheel notches down).
pub(crate) fn setup_card_for(input: &LaunchReadinessInput) -> Option<&'static str> {
    let LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    // "Fix <emulator>" on a held game: the emulator the player chose.
    if let Some(held) = held_adapter(plan) {
        return NATIVE_SETUP_CARDS.into_iter().find(|card| *card == held);
    }
    // The planner never leaves the list empty: with nothing installed for
    // the system it holds one placeholder (adapter "none", blocked by
    // NoInstallationCandidate). Taken as the game's only option, that
    // placeholder matched no card, so the page opened at its top (#753
    // acceptance at 3e641d7c, Atari800 A-a and Caprice32 C-a). It is no
    // option: the system's own native emulator is the one to set up.
    let options: Vec<&LaunchCandidate> = plan
        .candidates
        .iter()
        .filter(|candidate| {
            !candidate
                .blockers
                .iter()
                .any(|blocker| blocker.kind == LaunchBlockerKind::NoInstallationCandidate)
        })
        .collect();
    match options.as_slice() {
        [] => {
            archivefs_core::launch::launch_compatibility_for_platform(plan.platform_id.as_deref()?)?
                .standalone_adapters
                .iter()
                .copied()
                .find(|adapter| NATIVE_SETUP_CARDS.contains(adapter))
        }
        [only] => match &only.target {
            LaunchTarget::Standalone { adapter_id, .. } => NATIVE_SETUP_CARDS
                .iter()
                .copied()
                .find(|card| card == adapter_id),
            LaunchTarget::RetroArchCore { .. } => None,
        },
        _ => None,
    }
}

pub(crate) fn action_label(action: ReadinessAction) -> &'static str {
    match action {
        ReadinessAction::Play => "Play",
        ReadinessAction::SetUpEmulator | ReadinessAction::SetUpEmulatorOnLaunchPage => {
            "Set up emulator"
        }
        ReadinessAction::CheckFirmware => "Check BIOS / Firmware",
        ReadinessAction::ReviewIdentity => "Review identity",
        ReadinessAction::VerifyIdentity => "Verify identity",
        ReadinessAction::ChooseSystem => "Choose system",
        ReadinessAction::TryAnyway => "Try anyway",
        ReadinessAction::CheckGamesFolder => "Check games folder",
        ReadinessAction::OpenGameFolders => "Open Game Folders",
        ReadinessAction::ReviewProblem => "Review problem",
        ReadinessAction::ChooseEmulator => "Choose emulator",
        ReadinessAction::RecheckReadiness => "Check again",
        ReadinessAction::CancelCheck => "Cancel",
        ReadinessAction::ReviewDiscSet => "Review multi-disc set",
        ReadinessAction::SetUpArcadeVerification => "Set up arcade verification",
        ReadinessAction::AddArcadeFolder => "Add a ROM or BIOS folder",
        ReadinessAction::OpenActivity => "Open Activity",
        ReadinessAction::PlayWithoutCheats => "Play without cheats",
        ReadinessAction::UseSavedCheats => "Use for this game",
        ReadinessAction::PlayFromZip => "Play from archive",
        ReadinessAction::PrepareCopy => "Prepare a copy",
        ReadinessAction::PlayOnceAnyway => "Play once anyway",
        ReadinessAction::LookUpOnline => super::hasheous_check::SHORTCUT_LABEL,
        ReadinessAction::UseOtherCopy(_) => "Use the other copy instead",
        ReadinessAction::UseProgram {
            side: ProgramSide::Set,
            ..
        } => "Use the one I set",
        ReadinessAction::UseProgram {
            side: ProgramSide::Chosen,
            ..
        } => "Use the one I chose",
        ReadinessAction::PlayOnceInstead => "Play once",
        ReadinessAction::InstallRatarmount => "Install Ratarmount",
    }
}

/// The main button's words: on a held game's card, Choose emulator is
/// "Choose another emulator".
fn primary_label(summary: &GameReadinessSummary, primary: ReadinessAction) -> &'static str {
    if summary.held_choice.is_some() && primary == ReadinessAction::ChooseEmulator {
        CHOOSE_ANOTHER_EMULATOR
    } else {
        action_label(primary)
    }
}

/// The held card's button to the Launch page's per-emulator choice
/// controls (which may save the player's explicit choice).
pub(crate) const CHOOSE_ANOTHER_EMULATOR: &str = "Choose another emulator";
pub(super) const PLAY_ONCE_HINT: &str =
    "Starts this game once with that emulator. Your chosen emulator stays your choice.";

const NOT_CHANGED: &str =
    "Your game was not changed. Checking launch readiness does not change your game files.";
const ALREADY_INSTALLED: &str = "If you already installed an emulator, choose its executable or profile in Emulator Setup. You do not need to download another copy just because it was not detected.";

/// `identity` is the page's identity wording. The launch projection's own
/// identity value follows which launch branch ran (a missing BIOS, an
/// emulator, a check still running), so it is only a fallback.
pub(crate) fn show(
    ui: &mut egui::Ui,
    summary: &GameReadinessSummary,
    identity: Option<&str>,
) -> Option<ReadinessAction> {
    let identity = identity.unwrap_or(identity_label(summary.identity));
    // Blue says each thing once: reassurance and facts that are fine wait
    // under "Readiness details". Every problem and warning stays in view.
    let brief = crate::ui::theme::blue_profile(ui);
    let mut action = None;
    crate::ui::components::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let tone = if crate::ui::theme::blue_profile(ui) {
                blue_status_tone(summary.status)
            } else {
                status_tone(summary.status)
            };
            crate::ui::components::status_badge(ui, summary_label(summary), tone);
            // "Ready to play" is said once, by the badge.
            if !(brief && summary.headline == summary_label(summary)) {
                ui.strong(&summary.headline);
            }
        });
        // The action sits directly under the state so it stays on screen in a
        // short window; the explanation and evidence chips follow it.
        let offers_choice = summary.primary_action == Some(ReadinessAction::Play)
            && summary.other_emulator_choosable;
        let action_count = 1 + usize::from(
            (summary.primary_action.is_some()
                && summary.primary_action != Some(ReadinessAction::Play))
                || offers_choice,
        );
        let available = ui.available_width();
        let gap = ui.spacing().item_spacing.x;
        // Two buttons share the row when each keeps a usable width; otherwise
        // they stack. `add_sized` does not wrap in a wrapping row, so never
        // rely on that: a narrow card used to push Play past its edge.
        let side_by_side = action_count == 2 && available >= 240.0;
        let slot = if brief
            && action_count == 1
            && summary.primary_action == Some(ReadinessAction::Play)
        {
            // Playing is what the page is for.
            available
        } else if side_by_side {
            ((available - gap) / 2.0).min(260.0)
        } else {
            available.min(260.0)
        };
        let button_layout = if action_count == 2 && !side_by_side {
            egui::Layout::top_down(egui::Align::Min)
        } else {
            egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true)
        };
        ui.allocate_ui_with_layout(egui::vec2(available, 0.0), button_layout, |ui| {
            if let Some(primary) = summary.primary_action {
                let label = egui::RichText::new(primary_label(summary, primary)).strong();
                let response = if brief {
                    crate::ui::neon::primary_fill(ui, egui::vec2(slot, 64.0), label)
                } else {
                    let fill = crate::ui::theme::primary_action_fill(ui);
                    ui.add_sized([slot, 64.0], egui::Button::new(label).fill(fill).wrap())
                };
                if response.clicked()
                {
                    action = Some(primary);
                }
            }
            if offers_choice
                && ui
                    .add_sized(
                        [slot, 64.0],
                        egui::Button::new(action_label(ReadinessAction::ChooseEmulator)).wrap(),
                    )
                    .on_hover_text("Other emulators can also start this game. Choose one for this launch, or save it as the default for this game or system.")
                    .clicked()
            {
                action = Some(ReadinessAction::ChooseEmulator);
            }
            // Play is always on screen so the page never changes shape: when
            // it cannot run, it is disabled and the headline above says why.
            if summary.primary_action != Some(ReadinessAction::Play) {
                let blue = crate::ui::theme::blue_profile(ui);
                let mut play = egui::Button::new(egui::RichText::new("Play").strong()).wrap();
                if blue {
                    play = play.fill(egui::Color32::TRANSPARENT);
                }
                let response = ui
                    .add_enabled_ui(false, |ui| ui.add_sized([slot, 64.0], play))
                    .inner
                    .on_disabled_hover_text(summary.headline.as_str());
                // Blue: disabled is dashed; the headline above is the reason.
                if blue {
                    crate::ui::components::paint_dashed_outline(
                        ui.painter(),
                        response.rect,
                        crate::ui::theme::blue::BORDER_STRONG,
                    );
                }
            }
        });
        // A finding's own reason replaces the generic sentence, not repeats it.
        // Blue says what to do; the full reasoning is under Readiness details.
        let short = brief.then(|| short_words(summary)).flatten();
        // A game that is ready needs no look-up beside Play.
        let tucked = brief && summary.status == ReadinessPresentationState::Ready;
        if let Some(words) = short {
            if !words.is_empty() {
                ui.label(words);
            }
        } else if summary.findings.is_empty() {
            ui.label(&summary.explanation);
        }
        if let Some(attempt) = &summary.attempt {
            if let Some(fix) = show_attempt(ui, attempt) {
                action = Some(fix);
            }
        }
        if short.is_none()
            && let Some(fix) = show_findings(ui, summary, brief)
        {
            action = Some(fix);
        }
        if summary.firmware == FirmwareSummary::Missing && summary.findings.is_empty() {
            ui.label("BIOS / firmware is the system software this emulator needs. Use your own legally obtained files in BIOS Setup; a matching filename alone does not prove the right file.");
        }
        if summary.status == ReadinessPresentationState::Stale {
            ui.label("The previous result is out of date. Recheck before trying to play; EmuWiz will not reuse an old approval.");
        }
        let explained = brief && !summary.findings.is_empty();
        if summary.status == ReadinessPresentationState::NeedsEmulator
            && !explained
            && short.is_none()
        {
            ui.label(ALREADY_INSTALLED);
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(emulator) = &summary.emulator
                // With nothing installed the plan holds a placeholder.
                && !(brief && emulator.name.eq_ignore_ascii_case("none"))
            {
                // A held game uses no emulator yet.
                let held = summary.held_choice.as_ref();
                match held.and_then(|held| held.name.as_deref()) {
                    Some(name) => ui.label(format!("Your choice: {name}")),
                    None => ui.label(format!("Using: {}", emulator.name)),
                };
            }
            // Blue says it once, beside "Review identity".
            if !brief {
                ui.label(format!("Identity: {identity}"));
            }
            if !tucked
                && ui
                    .button(action_label(ReadinessAction::LookUpOnline))
                    .on_hover_text(super::hasheous_check::SHORTCUT_HINT)
                    .clicked()
            {
                action = Some(ReadinessAction::LookUpOnline);
            }
            let fine = matches!(
                summary.firmware,
                FirmwareSummary::NotRequired | FirmwareSummary::Ready
            );
            if summary.firmware != FirmwareSummary::Unknown && !(brief && fine) {
                ui.label(format!("Firmware: {}", firmware_label(summary.firmware)));
            }
            let source_said = summary.source == SourceSummary::Available
                || summary.primary_action == Some(ReadinessAction::TryAnyway);
            if !brief || !source_said {
                let words = format!("Game file: {}", source_label(summary.source));
                if brief {
                    // Whole on the next row rather than split beside the button.
                    ui.add(egui::Label::new(words).extend());
                } else {
                    ui.label(words);
                }
            }
        });
        // The short note replaces the one-line warning it expands (said once).
        let said_in_note = summary.note.is_some();
        // Nor is the sentence under Play repeated as a warning.
        let explanation_said = short.is_none() && summary.findings.is_empty();
        for warning in summary
            .warnings
            .iter()
            .filter(|warning| {
                !(said_in_note
                    && warning.as_str() == archivefs_core::patch_manager::PCSX2_CHOOSES_WORDS)
                    && !(explanation_said && **warning == summary.explanation)
            })
            .take(2)
        {
            ui.colored_label(crate::ui::theme::warning(ui), warning);
        }
        if let Some(note) = &summary.note {
            ui.colored_label(crate::ui::theme::warning(ui), note);
        }
        // Before Play: another route plays this game while the chosen copy
        // stops its own emulator; that refusal's fixes are offered here.
        if let Some(aside) = &summary.chosen_copy_aside {
            ui.colored_label(crate::ui::theme::warning(ui), &aside.line);
            ui.horizontal_wrapped(|ui| {
                for (fix, label) in &aside.fixes {
                    if ui.small_button(label.as_str()).clicked() {
                        action = Some(*fix);
                    }
                }
            });
        }
        // A held game: why, and Fix / Play once / Choose another emulator.
        if let Some(held) = &summary.held_choice {
            ui.colored_label(
                crate::ui::theme::warning(ui),
                held_line_beside(&held.line, &summary.findings),
            );
            if let Some(line) = &held.unfixable {
                ui.label(line);
            }
            ui.horizontal_wrapped(|ui| {
                for (fix, label) in &held.fixes {
                    if ui.small_button(label.as_str()).clicked() {
                        action = Some(*fix);
                    }
                }
                if let Some((label, _)) = &held.play_once
                    && ui
                        .small_button(label.as_str())
                        .on_hover_text(PLAY_ONCE_HINT)
                        .clicked()
                {
                    action = Some(ReadinessAction::PlayOnceInstead);
                }
                // "Choose another emulator" is the card's main button.
            });
        }
        if let Some((words, button)) = &summary.cheats_line {
            ui.horizontal_wrapped(|ui| {
                ui.label(words);
                if let Some(button) = button
                    && ui.small_button(action_label(*button)).clicked()
                {
                    action = Some(*button);
                }
            });
        }
        for note in &summary.cheat_notes {
            note.show(ui);
        }
        if offers_retroarch_refresh(summary) && ui.small_button("Refresh RetroArch").clicked() {
            action = Some(ReadinessAction::RecheckReadiness);
        }
        show_ipf_plugin_install(ui, summary);
        ui.collapsing("Readiness details", |ui| {
            if tucked
                && ui
                    .button(action_label(ReadinessAction::LookUpOnline))
                    .on_hover_text(super::hasheous_check::SHORTCUT_HINT)
                    .clicked()
            {
                action = Some(ReadinessAction::LookUpOnline);
            }
            if short.is_some() {
                if summary.findings.is_empty() {
                    ui.label(&summary.explanation);
                }
                for finding in &summary.findings {
                    ui.strong(finding.title);
                    ui.label(finding.why);
                }
            }
            if explained {
                ui.label(NOT_CHANGED);
                if summary.status == ReadinessPresentationState::NeedsEmulator {
                    ui.label(ALREADY_INSTALLED);
                }
            }
            if let Some(emulator) = &summary.emulator {
                ui.label(format!("Profile: {}", emulator.profile));
            }
            for detail in &summary.details {
                ui.monospace(detail);
            }
            for finding in &summary.findings {
                for line in &finding.technical {
                    ui.monospace(line);
                }
            }
            ui.label(format!("Identity evidence: {identity}"));
            ui.label(format!("Source state: {}", source_label(summary.source)));
            ui.label(format!(
                "Firmware state: {}",
                firmware_label(summary.firmware)
            ));
        });
    });
    action
}

/// Blue's plain words for the everyday answers, which the button already
/// explains. `None`: the summary's own words are needed in full.
fn short_words(summary: &GameReadinessSummary) -> Option<&'static str> {
    // One thing to do only; several findings are listed as they are.
    if summary.findings.len() > 1 {
        return None;
    }
    if summary.headline == HELD_HEADLINE
        || (summary.held_choice.is_some() && summary.status != ReadinessPresentationState::Stale)
    {
        return Some(
            summary
                .held_choice
                .as_ref()
                .map_or(HELD_EXPLANATION_NO_ONCE, held_explanation),
        );
    }
    match (summary.status, summary.primary_action) {
        (ReadinessPresentationState::Ready, Some(ReadinessAction::Play)) => Some(""),
        (ReadinessPresentationState::NeedsSystem, Some(ReadinessAction::TryAnyway)) => {
            Some("Try anyway starts it once, with a warning. Nothing is saved as your choice.")
        }
        (ReadinessPresentationState::NeedsEmulator, Some(ReadinessAction::SetUpEmulator))
            if summary.findings.iter().all(|finding| {
                finding.title == diagnosis::NO_EMULATOR
                    && finding
                        .missing
                        .as_deref()
                        .is_none_or(|m| m.starts_with(ALSO_NEEDED))
            }) =>
        {
            Some(
                "Set up emulator shows what plays this game and how to get it. Already have one? Choose it there.",
            )
        }
        (ReadinessPresentationState::NeedsEmulator, Some(ReadinessAction::ChooseEmulator)) => {
            Some("More than one emulator can run this. Pick the one you like.")
        }
        _ => None,
    }
}

/// Shown while the checks have not reached a current answer.
pub(crate) const PLAY_WAITS_FOR_CHECKS: &str =
    "EmuWiz is checking that this game can start. Play is available once the checks pass.";

/// The Library's selected-game readiness, before it is drawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactReadiness {
    pub(crate) badge: &'static str,
    pub(crate) tone: ReadinessPresentationState,
    /// A check is running right now.
    pub(crate) spinner: bool,
    pub(crate) reason: String,
    /// Why Play is disabled, for its hover text.
    pub(crate) headline: String,
    /// Play is offered: for a current answer that says the game can start, or
    /// where pressing Play is what runs the one check left, the whole-file one.
    /// Never while a check is running. The launch itself checks again.
    pub(crate) play_enabled: bool,
    /// The step that fixes the first problem, if any.
    pub(crate) fix: Option<ReadinessAction>,
    /// No final answer yet.
    pub(crate) pending: bool,
    pub(crate) more_findings: usize,
    /// A held game ([`HeldChoice`]): its first Fix and "Play once using …",
    /// each with its label, offered beside Choose another emulator. Empty
    /// otherwise.
    pub(crate) held_actions: Vec<(ReadinessAction, String)>,
}

/// The reason a held game's compact card gives: the held line, then the
/// plain line where nothing in EmuWiz can fix it.
/// The held line without the reason the numbered list above it gives in full.
fn held_line_beside(line: &str, findings: &[Finding]) -> String {
    findings
        .iter()
        .filter_map(|finding| finding.missing.as_deref())
        .map(|reason| format!(": {}", reason.trim_end_matches('.')))
        .find(|reason| line.contains(reason.as_str()))
        .map_or_else(|| line.to_owned(), |reason| line.replacen(&reason, "", 1))
}

fn held_reason(held: &HeldChoice) -> String {
    match &held.unfixable {
        Some(line) => format!("{} {line}", held.line),
        None => held.line.clone(),
    }
}

/// The held card's first Fix and "Play once using …", for the compact card
/// and Big Picture.
fn held_actions(held: &HeldChoice) -> Vec<(ReadinessAction, String)> {
    held.fixes
        .first()
        .cloned()
        .into_iter()
        .chain(
            held.play_once
                .as_ref()
                .map(|(label, _)| (ReadinessAction::PlayOnceInstead, label.clone())),
        )
        .collect()
}

/// What the Library shows for a projection. `checksum_pending` means the
/// whole-file checksum (left to Game Details and Launch) has not run, so an
/// identity answer is not final yet.
pub(crate) fn compact(summary: &GameReadinessSummary, checksum_pending: bool) -> CompactReadiness {
    use ReadinessPresentationState as State;
    let refused = summary
        .attempt
        .as_ref()
        .is_some_and(|attempt| attempt.never_started());
    let reason = match (&summary.attempt, summary.findings.first()) {
        // A game refused when Play was pressed (Atari800's irregular or
        // oversized ATR, a disk Caprice32's launch check turns down) says
        // why here too, not only under Activity (#753 acceptance).
        // Led by the emulator's own words, "<Emu> could not be started: …";
        // the badge already says it needs attention (GAME ID wording).
        (Some(attempt), _) if attempt.refused_before_start() => {
            attempt
                .why()
                .replacen(" was not started", " could not be started", 1)
        }
        // MAME's list of missing files is the whole message: a title and a
        // general explanation around it would push it off the card.
        (_, Some(finding))
            if finding.cause == diagnosis::Cause::ArcadeSetIncomplete
                && finding.missing.is_some() =>
        {
            finding.missing.clone().unwrap_or_default()
        }
        (_, Some(finding)) => match &finding.missing {
            Some(missing) => format!("{}. {missing}. {}", finding.title, finding.why),
            None => format!("{}. {}", finding.title, finding.why),
        },
        (_, None) => summary.explanation.clone(),
    };
    // A held game: why its chosen emulator can't start it, with its Fix and
    // "Play once using …" beside Choose another emulator (owner 2026-12-22).
    let held = summary.held_choice.as_ref().filter(|_| !refused);
    let reason = held.map_or(reason, held_reason);
    let held_actions = held.map(held_actions).unwrap_or_default();
    let fix = summary
        .primary_action
        .filter(|action| *action != ReadinessAction::Play);
    let more_findings = summary.findings.len().saturating_sub(1);
    match summary.status {
        State::Checking => CompactReadiness {
            badge: status_label(State::Checking),
            tone: State::Checking,
            spinner: true,
            reason: PLAY_WAITS_FOR_CHECKS.into(),
            headline: summary.headline.clone(),
            play_enabled: false,
            fix: None,
            pending: true,
            more_findings: 0,
            held_actions: Vec::new(),
        },
        State::Stale => CompactReadiness {
            badge: status_label(State::Stale),
            tone: State::Stale,
            spinner: false,
            reason,
            headline: summary.headline.clone(),
            play_enabled: false,
            fix,
            pending: true,
            more_findings,
            held_actions: Vec::new(),
        },
        // A disc whose tracks are not all there is not a check still to come.
        State::NeedsIdentityReview
            if checksum_pending
                && summary
                    .findings
                    .first()
                    .is_none_or(|finding| finding.cause != diagnosis::Cause::DiscSetProblem) =>
        {
            CompactReadiness {
                badge: "Not fully checked",
                tone: State::Checking,
                spinner: false,
                headline: summary.headline.clone(),
                reason: "The full identity check reads the whole file, so it runs when you press \
                     Play. Nothing starts unless the check passes."
                    .into(),
                play_enabled: true,
                fix,
                pending: true,
                more_findings: 0,
                held_actions: Vec::new(),
            }
        }
        // MAME gave no answer: Play stays on. Pressing it asks MAME again,
        // with progress and Cancel, and starts only on a real acceptance.
        State::Blocked
            if summary.findings.first().is_some_and(|finding| {
                finding.cause == diagnosis::Cause::ArcadeCheckDidNotFinish
            }) =>
        {
            CompactReadiness {
                badge: status_label(State::Blocked),
                tone: State::Blocked,
                spinner: false,
                reason,
                headline: summary.headline.clone(),
                play_enabled: true,
                fix,
                pending: true,
                more_findings,
                held_actions: Vec::new(),
            }
        }
        status => {
            let ready = summary.primary_action == Some(ReadinessAction::Play);
            // A launchable-with-warning game states the warning itself (for
            // example which firmware files are unverified), not only a
            // generic note, while Play stays enabled.
            // Not when the last Play was refused: the readiness check still
            // says "ready" (the refusal comes from the launch itself), and the
            // warning replaced the refusal, so the card of a game that had
            // just been turned down looked exactly like a playable one (#753
            // acceptance at 3e641d7c, Atari800's irregular ATR). The refusal
            // leads and the badge says so; Play stays, to try again.
            let reason = if status == State::ReadyWithWarnings && ready && !refused {
                summary.warnings.first().cloned().unwrap_or(reason)
            } else {
                reason
            };
            let status = if refused && ready {
                State::Blocked
            } else {
                status
            };
            CompactReadiness {
                badge: if status == summary.status {
                    summary_label(summary)
                } else {
                    status_label(status)
                },
                tone: status,
                spinner: false,
                reason,
                headline: summary.headline.clone(),
                play_enabled: ready,
                fix,
                pending: false,
                more_findings,
                held_actions,
            }
        }
    }
}

/// The same once that whole-file check is running: Play waits for it.
pub(crate) fn compact_while_reading_whole_file(view: CompactReadiness) -> CompactReadiness {
    if !view.pending || !view.play_enabled {
        return view;
    }
    CompactReadiness {
        badge: status_label(ReadinessPresentationState::Checking),
        spinner: true,
        reason: PLAY_WAITS_FOR_CHECKS.into(),
        play_enabled: false,
        fix: None,
        ..view
    }
}

/// The card of a game whose pressed Play is waiting for MAME's answer: a
/// spinner, what is happening, and Cancel. Play is off until it answers.
pub(crate) fn compact_while_play_checks(view: CompactReadiness) -> CompactReadiness {
    compact_while_play_waits(
        view,
        "Checking this game with MAME. The game starts when MAME accepts it.",
    )
}

/// The card of a game whose pressed Play is waiting for something else (the
/// storage, firmware, a save question): never a button that looks ignored.
pub(crate) fn compact_while_play_waits(view: CompactReadiness, reason: &str) -> CompactReadiness {
    CompactReadiness {
        badge: status_label(ReadinessPresentationState::Checking),
        tone: ReadinessPresentationState::Checking,
        spinner: true,
        reason: reason.into(),
        play_enabled: false,
        fix: Some(ReadinessAction::CancelCheck),
        pending: true,
        ..view
    }
}

/// What was clicked on the compact card.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompactChoice {
    Action(ReadinessAction),
    /// The caller's own trailing button (the Library's Game details).
    Trailing,
}

/// Compact readiness for the Library's selected-game panel: the status, the
/// real reason, and one primary button. Play is primary when the game is
/// ready; until then Play stays on screen, disabled, with the reason, and the
/// fix, if any, is primary. `trailing` is one more secondary button, put
/// on the same row when it fits. Returns what was clicked; never launches.
pub(crate) fn show_compact(
    ui: &mut egui::Ui,
    view: &CompactReadiness,
    width: f32,
    reason_rows: usize,
    trailing: Option<&str>,
) -> Option<CompactChoice> {
    let blue = crate::ui::theme::blue_profile(ui);
    let mut choice = None;
    ui.horizontal(|ui| {
        let tone = if blue {
            blue_status_tone(view.tone)
        } else {
            status_tone(view.tone)
        };
        crate::ui::components::status_badge(ui, view.badge, tone);
        if view.spinner {
            // A whole-file check can keep this up for minutes.
            super::busy_symbol::show(ui);
        }
    });
    let mut reason = egui::text::LayoutJob::single_section(
        view.reason.clone(),
        egui::TextFormat {
            font_id: egui::FontId::proportional(crate::ui::theme::METADATA_SIZE),
            color: crate::ui::theme::SECONDARY_TEXT,
            ..Default::default()
        },
    );
    reason.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: reason_rows,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    let reason_response = ui
        .add(egui::Label::new(reason).wrap().selectable(false))
        .on_hover_text(view.reason.as_str());
    // Reserve the full reason block so a longer answer arriving after
    // "Checking" does not push the buttons down.
    let row_height = ui.fonts_mut(|fonts| {
        fonts.row_height(&egui::FontId::proportional(crate::ui::theme::METADATA_SIZE))
    });
    let reserved = row_height * reason_rows as f32;
    if reason_response.rect.height() < reserved {
        ui.add_space(reserved - reason_response.rect.height());
    }
    let gap = ui.spacing().item_spacing.x;
    let fill = crate::ui::theme::primary_action_fill(ui);
    let fix_is_primary = view.fix.is_some() && !view.play_enabled;
    let count = 1 + usize::from(view.fix.is_some());
    let inline_trailing = trailing.is_some() && width >= 3.0 * 144.0 + gap * 2.0;
    let slots = count + usize::from(inline_trailing);
    // Decided for the widest answer (a fix plus Play), so the arrangement does
    // not change when readiness resolves.
    let stacked = width < 2.0 * 144.0 + gap;
    let slot = if stacked {
        width
    } else {
        (width - gap * (slots - 1) as f32) / slots as f32
    };
    // Equal height also leaves room for a two-line action label. Stacked in
    // a narrow panel, three buttons of 64 points push Play and Cancel out of
    // view, so each is 48 (still two lines).
    let action_height = if stacked { 48.0 } else { 64.0 };
    let action_size = [slot, action_height];
    let fix_button = |ui: &mut egui::Ui, primary: bool| {
        let fix = view.fix?;
        let mut button = egui::Button::new(egui::RichText::new(action_label(fix)).strong()).wrap();
        if primary {
            button = button.fill(fill);
        }
        ui.add_sized(action_size, button)
            .on_hover_text(action_label(fix))
            .clicked()
            .then_some(CompactChoice::Action(fix))
    };
    let trailing_button = |ui: &mut egui::Ui, label: &str, width: f32| {
        ui.add_sized([width, action_height], egui::Button::new(label).wrap())
            .clicked()
            .then_some(CompactChoice::Trailing)
    };
    ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        if stacked {
            egui::Layout::top_down(egui::Align::Min)
        } else {
            egui::Layout::left_to_right(egui::Align::Min)
        },
        |ui| {
            if fix_is_primary {
                if let Some(clicked) = fix_button(ui, true) {
                    choice = Some(clicked);
                }
            } else if stacked {
                // Stacked: keep the fix button's slot so Play and the
                // trailing button stay put when a fix appears.
                ui.allocate_space(egui::vec2(slot, action_height));
            }
            let mut play = egui::Button::new(egui::RichText::new("Play").strong());
            if view.play_enabled && !fix_is_primary {
                play = play.fill(fill);
            } else if blue {
                play = play.fill(egui::Color32::TRANSPARENT);
            }
            let response = ui
                .add_enabled_ui(view.play_enabled, |ui| ui.add_sized(action_size, play))
                .inner;
            if view.play_enabled {
                if response.clicked() {
                    choice = Some(CompactChoice::Action(ReadinessAction::Play));
                }
            } else {
                let rect = response.rect;
                response.on_disabled_hover_text(view.headline.as_str());
                if blue {
                    crate::ui::components::paint_dashed_outline(
                        ui.painter(),
                        rect,
                        crate::ui::theme::blue::BORDER_STRONG,
                    );
                }
            }
            if !fix_is_primary && let Some(clicked) = fix_button(ui, false) {
                choice = Some(clicked);
            }
            if inline_trailing
                && let Some(label) = trailing
                && let Some(clicked) = trailing_button(ui, label, slot)
            {
                choice = Some(clicked);
            }
        },
    );
    // A held game: its Fix and "Play once using …", each a full-width
    // button under Choose another emulator.
    for (action, label) in &view.held_actions {
        let mut response = ui.add_sized([width, 44.0], egui::Button::new(label.as_str()).wrap());
        if *action == ReadinessAction::PlayOnceInstead {
            response = response.on_hover_text(PLAY_ONCE_HINT);
        }
        if response.clicked() {
            choice = Some(CompactChoice::Action(*action));
        }
    }
    if !inline_trailing
        && let Some(label) = trailing
        && let Some(clicked) = trailing_button(ui, label, width)
    {
        choice = Some(clicked);
    }
    if view.more_findings > 0 {
        ui.label(
            egui::RichText::new(format!(
                "{} more to fix. Game details lists them all.",
                view.more_findings
            ))
            .size(crate::ui::theme::METADATA_SIZE)
            .color(crate::ui::theme::SECONDARY_TEXT),
        );
    }
    choice
}

/// The Library's state before its check has started (the selection is still
/// settling): nothing is known yet, so it reads as Checking.
pub(crate) fn not_started_summary() -> GameReadinessSummary {
    checking_summary()
}

/// When more than one thing blocks the game, list them all now so nobody has
/// to fix one just to discover the next. The first one's button is already the
/// card's primary action, so it is not repeated.
fn show_findings(
    ui: &mut egui::Ui,
    summary: &GameReadinessSummary,
    brief: bool,
) -> Option<ReadinessAction> {
    if summary.findings.is_empty() {
        return None;
    }
    let mut action = None;
    if summary.findings.len() > 1 {
        ui.strong(format!("{} things need attention", summary.findings.len()));
    }
    for (index, finding) in summary.findings.iter().enumerate() {
        if summary.findings.len() > 1 {
            ui.label(egui::RichText::new(format!("{}. {}", index + 1, finding.title)).strong());
        } else {
            ui.label(egui::RichText::new(finding.title).strong());
        }
        if let Some(missing) = &finding.missing {
            ui.label(missing);
        }
        ui.label(finding.why);
        // The first finding's own fix is already the card's primary action
        // (unless it has its own words, such as "Use mGBA at … instead"); any
        // further way out it offers ("Look again") is shown here.
        let fixes = finding.fixes();
        let skip = usize::from(
            index == 0
                && fixes
                    .first()
                    .is_some_and(|(fix, label)| label.as_str() == action_label(*fix)),
        );
        ui.horizontal_wrapped(|ui| {
            for (fix, label) in fixes.iter().skip(skip) {
                if ui.button(label.as_str()).clicked() {
                    action = Some(*fix);
                }
            }
        });
    }
    if !brief {
        ui.label(NOT_CHANGED);
    }
    action
}

pub(crate) fn show_attempt(ui: &mut egui::Ui, attempt: &Attempt) -> Option<ReadinessAction> {
    ui.separator();
    ui.label(
        egui::RichText::new(attempt.title())
            .strong()
            .color(crate::ui::theme::warning(ui)),
    );
    ui.label(attempt.why());
    if let Some(hint) = attempt.hint() {
        ui.label(hint);
    }
    ui.label(attempt.again());
    let fix = attempt.fix();
    let clicked = ui.button(action_label(fix)).clicked();
    crate::ui::components::technical_details(ui, "launch_attempt_details", |ui| {
        ui.monospace(attempt.technical());
    });
    ui.separator();
    clicked.then_some(fix)
}

/// A game whose saved exact DAT match already verified it must not be told its
/// identity is "not confirmed". Launch is deliberately unchanged: it still
/// requires the file's own identity evidence (and re-reads the file when it
/// starts), so say exactly that instead of contradicting the verified status.
/// A Ready projection whose RetroArch launch is withheld for an installation
/// problem (an unusable saved choice, or a program that changed since the
/// last check) is not Ready: say why and route to Emulator Setup. Game-level
/// refusals are left to the projection.
pub(crate) fn note_retroarch_installation_refusal(
    summary: &mut GameReadinessSummary,
    refusal: &crate::launch_readiness_page::RetroArchRequestRefusal,
) {
    if !refusal.installation_problem()
        || !matches!(
            summary.status,
            ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
        )
    {
        return;
    }
    summary.status = ReadinessPresentationState::NeedsEmulator;
    summary.headline = "RetroArch can't be used as chosen".into();
    summary.explanation = refusal.message();
    summary.primary_action = Some(ReadinessAction::SetUpEmulator);
}

/// A file already found missing is never offered for Play and never left
/// reading as "Checking". DOS review offers Play without looking at the file.
pub(crate) fn note_file_missing(summary: &mut GameReadinessSummary) {
    if summary.primary_action == Some(ReadinessAction::Play)
        || summary.status == ReadinessPresentationState::Checking
    {
        summary.status = ReadinessPresentationState::SourceUnavailable;
        summary.headline = "The game file is unavailable".into();
        summary.explanation =
            "Reconnect its drive or restore the file, then open this game again.".into();
        summary.source = SourceSummary::Unavailable;
        summary.primary_action = Some(ReadinessAction::CheckGamesFolder);
    }
}

/// Game Details' DAT identity answer, on the identity line only: status,
/// headline and actions keep their answer. Never upgrades to Verified.
pub(crate) fn note_dat_identity(summary: &mut GameReadinessSummary, identity: IdentitySummary) {
    debug_assert!(matches!(
        identity,
        IdentitySummary::VerificationPending
            | IdentitySummary::VerificationNotConfirmed
            | IdentitySummary::RecheckNeeded
    ));
    if summary.identity == IdentitySummary::NeedsReview {
        summary.identity = identity;
    }
}

/// Callers pass only a current, strictly verified identity. While readiness
/// is still checking, only the identity line changes: the headline, status
/// and primary action keep saying launch has not been decided.
pub(crate) fn note_catalogue_verified(summary: &mut GameReadinessSummary) {
    if summary.status == ReadinessPresentationState::Checking
        && summary.identity == IdentitySummary::NeedsReview
    {
        summary.identity = IdentitySummary::Verified;
    }
    if summary.status == ReadinessPresentationState::NeedsIdentityReview
        && summary.identity == IdentitySummary::NeedsReview
    {
        summary.identity = IdentitySummary::CatalogueVerified;
        summary.headline = "Verified. Launch also needs the file's own identity".into();
        summary.explanation = "This game matched trusted identification data exactly. Before it plays, EmuWiz also reads the file's own identity data, and that could not be confirmed yet. The verification itself is fine; Verify identity shows what is known.".into();
    }
}

fn identity_label(identity: IdentitySummary) -> &'static str {
    match identity {
        IdentitySummary::StrongLocal => "Strong local identity",
        IdentitySummary::LaunchableWithWarning => "Launchable with warning",
        IdentitySummary::NeedsReview => "Needs review",
        IdentitySummary::CatalogueVerified => "Verified · file identity still needed to launch",
        IdentitySummary::Verified => "Verified",
        IdentitySummary::VerificationPending => "Checking verification",
        IdentitySummary::VerificationNotConfirmed => "Verification not yet confirmed",
        IdentitySummary::RecheckNeeded => "Re-check needed",
        IdentitySummary::Mismatch => "Mismatch / blocked",
    }
}

fn firmware_label(firmware: FirmwareSummary) -> &'static str {
    match firmware {
        FirmwareSummary::NotRequired => "Firmware not required",
        FirmwareSummary::Ready => "Firmware ready",
        FirmwareSummary::Missing => "Firmware missing",
        FirmwareSummary::Unknown => "Firmware state unknown",
        FirmwareSummary::ChosenByEmulator => "PCSX2 will choose a BIOS itself",
    }
}

fn source_label(source: SourceSummary) -> &'static str {
    match source {
        SourceSummary::Available => "Available",
        SourceSummary::Unavailable => "Unavailable",
        SourceSummary::Unreadable => "Unreadable",
        SourceSummary::RecheckNeeded => "Recheck needed",
    }
}

#[cfg(test)]
mod diagnosis_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use archivefs_core::launch::{
        LaunchBlocker, LaunchContentRef, LaunchPlanSummary, LaunchWarning,
    };
    use std::path::PathBuf;

    pub(crate) fn candidate(
        readiness: LaunchReadiness,
        firmware: FirmwareReadiness,
        blockers: Vec<LaunchBlocker>,
        warnings: Vec<LaunchWarning>,
        preference: CandidatePreference,
        path: Option<&str>,
    ) -> LaunchCandidate {
        LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "duckstation",
                profile_id: "default".into(),
                profile_path: None,
            },
            content: LaunchContentRef {
                kind: None,
                container: None,
                resolved_path: path.map(PathBuf::from),
                requires_mount: false,
                provenance: "synthetic fixture".into(),
            },
            firmware,
            blockers,
            warnings,
            readiness,
            preference,
        }
    }

    pub(crate) fn plan(candidates: Vec<LaunchCandidate>) -> LaunchReadinessInput {
        LaunchReadinessInput::Plan {
            plan: LaunchPlan {
                platform_id: Some("PSX".into()),
                game_key: Some("SLUS-00000".into()),
                summary: LaunchPlanSummary {
                    candidates: candidates.len(),
                    ready: candidates
                        .iter()
                        .filter(|candidate| candidate.readiness == LaunchReadiness::Ready)
                        .count(),
                    ready_with_warnings: candidates
                        .iter()
                        .filter(|candidate| {
                            candidate.readiness == LaunchReadiness::ReadyWithWarnings
                        })
                        .count(),
                    blocked: candidates
                        .iter()
                        .filter(|candidate| candidate.readiness == LaunchReadiness::Blocked)
                        .count(),
                },
                candidates,
                media_topology: None,
            },
            retroarch: None,
            retroarch_scanned: true,
            standalone_scans_complete: true,
            own_search_running: false,
            dolphin: None,
            pcsx2: None,
            duckstation: None,
            ppsspp: None,
            rpcs3: None,
            xemu: None,
            xenia: None,
            melonds: None,
            cemu: None,
            flycast: None,
            xroar: None,
            azahar: None,
            vita3k: None,
            vice: None,
            amiga_whdload: None,
            #[cfg(target_os = "linux")]
            shadps4: None,
        }
    }

    #[test]
    fn everyday_answers_are_short_and_real_problems_keep_their_words() {
        let mut summary = identity_unknown_summary(IdentityUnknownReason::FolderOnly("BBC Micro"));
        assert!(short_words(&summary).is_some_and(|words| words.contains("with a warning")));
        for (status, action) in [
            (
                ReadinessPresentationState::ReadyWithWarnings,
                ReadinessAction::Play,
            ),
            (
                ReadinessPresentationState::NeedsFirmware,
                ReadinessAction::CheckFirmware,
            ),
            (
                ReadinessPresentationState::Blocked,
                ReadinessAction::ReviewProblem,
            ),
            (
                ReadinessPresentationState::Stale,
                ReadinessAction::RecheckReadiness,
            ),
        ] {
            summary.status = status;
            summary.primary_action = Some(action);
            assert_eq!(short_words(&summary), None, "{status:?}");
        }
    }

    #[test]
    fn fully_ready_projects_to_play() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Ready);
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
    }

    fn arcade_layout_blocker() -> LaunchBlocker {
        LaunchBlocker::new(
            LaunchBlockerKind::RetroArchArcadeSetNeedsArchive,
            "RetroArch needs this arcade set as a ZIP or other supported archive. Your game is stored as an extracted MAME set, so use MAME for this copy.",
        )
    }

    #[test]
    fn extracted_arcade_set_for_fbneo_is_blocked_without_a_missing_file_claim() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![arcade_layout_blocker()],
                vec![],
                CandidatePreference::Undetermined,
                Some("/mnt/arcade/19xx"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Blocked);
        assert_eq!(summary.headline, "RetroArch cannot use this arcade layout");
        assert!(summary.explanation.contains("extracted MAME set"));
        assert!(summary.explanation.contains("use MAME"));
        let text = format!("{} {}", summary.headline, summary.explanation).to_lowercase();
        assert!(!text.contains("no longer available") && !text.contains("moved"));
        assert_ne!(
            summary.status,
            ReadinessPresentationState::SourceUnavailable
        );
    }

    #[test]
    fn ready_mame_stays_playable_beside_a_blocked_fbneo_candidate() {
        let mut fbneo = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![arcade_layout_blocker()],
            vec![],
            CandidatePreference::Undetermined,
            Some("/mnt/arcade/19xx"),
        );
        fbneo.target = LaunchTarget::RetroArchCore {
            profile: archivefs_core::emulator_environment::retroarch::ProfileRef {
                profile_kind: archivefs_core::emulator_environment::retroarch::ProfileKind::Native,
                scope: archivefs_core::emulator_environment::retroarch::ProfileScope::User,
            },
            core_stem: "fbneo".into(),
            platform_id: "Arcade",
        };
        let mame = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::Undetermined,
            Some("/mnt/arcade/19xx"),
        );
        let summary = project(&plan(vec![mame, fbneo]), ReadinessFreshness::Current);
        assert_eq!(summary.status, ReadinessPresentationState::Ready);
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
    }

    fn arcade_plan(kind: LaunchBlockerKind) -> LaunchReadinessInput {
        let mut blocked = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(kind, "fixture")],
            vec![],
            CandidatePreference::Undetermined,
            Some("/roms/arcade/pacman.zip"),
        );
        // A real arcade candidate launches through standalone MAME; the
        // central diagnosis reads the reason from that adapter.
        blocked.target = LaunchTarget::Standalone {
            adapter_id: "mame",
            profile_id: "default".into(),
            profile_path: None,
        };
        let mut input = plan(vec![blocked]);
        if let LaunchReadinessInput::Plan { plan, .. } = &mut input {
            plan.platform_id = Some("Arcade".into());
        }
        input
    }

    /// Owner directive 2026-12-10: an arcade game with no validated MAME
    /// catalogue must not read "Game file unavailable"; the situations are
    /// told apart and each offers its own next step.
    #[test]
    fn arcade_not_ready_says_the_real_reason_and_one_action() {
        let catalogue = project(
            &arcade_plan(LaunchBlockerKind::ContentNotResolved),
            ReadinessFreshness::Current,
        );
        assert_ne!(
            catalogue.status,
            ReadinessPresentationState::SourceUnavailable
        );
        assert_eq!(catalogue.headline, "A MAME catalogue needs setting up");
        assert_eq!(
            catalogue.primary_action,
            Some(ReadinessAction::SetUpArcadeVerification)
        );
        // A game this MAME lacks is not an incomplete set.
        let unknown = project(
            &arcade_plan(LaunchBlockerKind::MameSetUnknown),
            ReadinessFreshness::Current,
        );
        assert_eq!(unknown.headline, "Your MAME does not know this game");
        assert_eq!(unknown.primary_action, Some(ReadinessAction::SetUpEmulator));
        let unverified = project(
            &arcade_plan(LaunchBlockerKind::MameSetVerdictUnavailable),
            ReadinessFreshness::Current,
        );
        assert_eq!(unverified.headline, "This arcade game is not verified yet");
        // A mismatched identity is not fixed by setting a catalogue up again.
        let mismatch = project(
            &arcade_plan(LaunchBlockerKind::MameSetIdentityUnavailable),
            ReadinessFreshness::Current,
        );
        assert_ne!(
            mismatch.primary_action,
            Some(ReadinessAction::SetUpArcadeVerification)
        );
        assert_eq!(
            unverified.primary_action,
            Some(ReadinessAction::SetUpArcadeVerification)
        );
        // MAME gave no answer: the player is told to try again, never sent to
        // catalogue setup, and the game is not described as refused.
        let no_answer = project(
            &arcade_plan(LaunchBlockerKind::MameCheckDidNotFinish),
            ReadinessFreshness::Current,
        );
        assert_eq!(no_answer.headline, "MAME took too long to check this game");
        assert_eq!(
            no_answer.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        // Play stays on while MAME has given no answer; while the pressed Play
        // waits, Play is off and Cancel is offered. Nothing here launches.
        let card = compact(&no_answer, false);
        assert!(card.play_enabled && card.pending);
        assert_eq!(card.fix, Some(ReadinessAction::RecheckReadiness));
        let waiting = compact_while_play_checks(card);
        assert!(!waiting.play_enabled && waiting.spinner);
        assert_eq!(waiting.fix, Some(ReadinessAction::CancelCheck));
        // A real refusal keeps Play off, and could-not-run is not Play-able.
        let refused = project(
            &arcade_plan(LaunchBlockerKind::MameSetUnknown),
            ReadinessFreshness::Current,
        );
        assert!(!compact(&refused, false).play_enabled);
        let no_mame = project(
            &arcade_plan(LaunchBlockerKind::MameCouldNotRun),
            ReadinessFreshness::Current,
        );
        assert_eq!(no_mame.headline, "EmuWiz couldn't start MAME");
        assert_eq!(no_mame.primary_action, Some(ReadinessAction::SetUpEmulator));
        let incomplete = project(
            &arcade_plan(LaunchBlockerKind::MameSetIncomplete),
            ReadinessFreshness::Current,
        );
        assert_eq!(incomplete.headline, "This arcade set is incomplete");
        assert_ne!(
            incomplete.primary_action,
            Some(ReadinessAction::SetUpArcadeVerification)
        );
        assert_eq!(
            action_label(ReadinessAction::SetUpArcadeVerification),
            "Set up arcade verification"
        );
    }

    /// Census 2026-11-10 (NES/Game Gear/... zips): the Launch page offered
    /// Play through RetroArch while Game Details said "The game file is
    /// unavailable", taken from the standalone option's own ZIP refusal.
    #[test]
    fn a_zipped_cartridge_refused_by_one_option_stays_playable_through_another() {
        let mesen = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::ContentNotResolved,
                "a zipped cartridge launches through RetroArch only",
            )],
            vec![],
            CandidatePreference::Undetermined,
            Some("/mnt/nes/Game.zip"),
        );
        let retroarch = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/mnt/nes/Game.zip"),
        );
        let summary = project(
            &plan(vec![mesen.clone(), retroarch]),
            ReadinessFreshness::Current,
        );
        assert_ne!(
            summary.status,
            ReadinessPresentationState::SourceUnavailable
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        // Atari 2600 zip: the other options are blocked by a core tie, not by
        // the file, so the card must not say the file cannot be opened.
        let tied = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::AmbiguousCore,
                "more than one installed RetroArch core resolves to Atari2600",
            )],
            vec![],
            CandidatePreference::Undetermined,
            Some("/mnt/a2600/Game.zip"),
        );
        let summary = project(
            &plan(vec![mesen.clone(), tied]),
            ReadinessFreshness::Current,
        );
        assert_ne!(
            summary.status,
            ReadinessPresentationState::SourceUnavailable
        );
        // Census 2026-11-10: the media branch said "could not be read" here.
        assert_ne!(summary.status, ReadinessPresentationState::MediaUnreadable);
        // Census 2026-11-10 (059ae25a): the action followed the option that
        // cannot open ZIPs ("Check games folder"); the tie can be chosen.
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::ChooseEmulator)
        );
        // With nothing else, the refusal is still reported - without claiming
        // the folder is unreachable (the file may simply be an archive).
        let alone = project(&plan(vec![mesen]), ReadinessFreshness::Current);
        assert_eq!(alone.status, ReadinessPresentationState::SourceUnavailable);
        assert!(!alone.explanation.contains("cannot be reached"));
    }

    #[test]
    fn ready_with_warning_does_not_become_blocked() {
        let warning = LaunchWarning {
            kind: LaunchWarningKind::OptionalFirmwareMissing,
            detail: "title only".into(),
        };
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![warning],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(
            summary.status,
            ReadinessPresentationState::ReadyWithWarnings
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert_eq!(summary.identity, IdentitySummary::LaunchableWithWarning);
    }

    #[test]
    fn missing_firmware_projects_to_firmware_action() {
        let blocker = LaunchBlocker {
            kind: LaunchBlockerKind::RequiredFirmwareMissing,
            detail: "missing BIOS".into(),
        };
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::Missing,
                vec![blocker],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::NeedsFirmware);
        assert_eq!(summary.primary_action, Some(ReadinessAction::CheckFirmware));
    }

    /// The remembered BIOS check is one memory for the whole test program:
    /// a test that records into it, or reads what a card says from it, holds
    /// this so another test cannot change it in between.
    static BIOS_MEMORY: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn with_no_emulator_the_card_says_what_the_system_usually_needs_besides_one() {
        use archivefs_core::bios_last_check::record;
        let _memory = BIOS_MEMORY.lock().unwrap_or_else(|held| held.into_inner());
        // Never checked: the hint says "usually".
        record(&[], 0);
        let said = |platform: &str| {
            let mut input = plan(vec![]);
            if let LaunchReadinessInput::Plan { plan, .. } = &mut input {
                plan.platform_id = Some(platform.into());
            }
            let summary = project(&input, ReadinessFreshness::Current);
            assert_eq!(summary.status, ReadinessPresentationState::NeedsEmulator);
            (summary.findings[0].missing.clone(), short_words(&summary))
        };
        let (ps2, short) = said("PS2");
        let ps2 = ps2.expect("PS2 needs a BIOS besides PCSX2");
        assert!(ps2.starts_with(ALSO_NEEDED), "{ps2}");
        assert!(ps2.contains("PS2 BIOS from your own console"), "{ps2}");
        assert!(ps2.contains("BIOS Setup"), "{ps2}");
        assert!(!ps2.contains("http"), "never a download source: {ps2}");
        // The short line about Set up emulator is still said.
        assert!(short.is_some_and(|line| line.starts_with("Set up emulator")));
        assert!(said("PSX").0.unwrap().contains("PS1 BIOS"));
        // A system whose emulators differ or need more says nothing extra.
        assert_eq!(said("Amiga").0, None, "emulators differ");
        assert_eq!(said("NES").0, None);

        // After a BIOS check: found = nothing said; not found = said so.
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("SCPH-10000.BIN"), b"x").unwrap();
        let inventory =
            archivefs_core::bios_projection::inspect_master_root(folder.path()).unwrap();
        let plans = archivefs_core::bios_projection::plan_projections(&inventory).plans;
        record(&plans, 1);
        assert_eq!(
            said("PS2").0,
            None,
            "the PS2 BIOS was found at the last check"
        );
        let ps1 = said("PSX").0.expect("no PS1 BIOS was found");
        assert!(
            ps1.contains("not in your BIOS folder at the last check"),
            "{ps1}"
        );
        assert!(ps1.contains("PS1 BIOS"), "{ps1}");
        record(&[], 2);
    }

    #[test]
    fn an_x68000_game_names_the_core_or_the_system_file_it_lacks() {
        let _memory = BIOS_MEMORY.lock().unwrap_or_else(|held| held.into_inner());
        let said = |platform: &str, kind, detail: &str, firmware| {
            let mut input = plan(vec![candidate(
                LaunchReadiness::Blocked,
                firmware,
                vec![LaunchBlocker {
                    kind,
                    detail: detail.into(),
                }],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.zip"),
            )]);
            if let LaunchReadinessInput::Plan { plan, .. } = &mut input {
                plan.platform_id = Some(platform.into());
            }
            let summary = project(&input, ReadinessFreshness::Current);
            assert_ne!(summary.primary_action, Some(ReadinessAction::Play));
            (
                summary.findings[0].missing.clone(),
                short_words(&summary).is_some(),
                compact(&summary, false).reason,
            )
        };
        let none = LaunchBlockerKind::NoInstallationCandidate;
        let (missing, short, reason) =
            said("Sharp X68000", none, "nothing", FirmwareReadiness::Unknown);
        assert!(
            missing
                .unwrap()
                .contains("RetroArch with its PX68k core can")
        );
        assert!(!short, "the short line would hide it");
        assert!(reason.contains("PX68k core"), "{reason}");

        let file = LaunchBlockerKind::RequiredFirmwareMissing;
        let detail = "required firmware/BIOS is missing: keropi/iplrom.dat";
        let (missing, _, reason) = said("Sharp X68000", file, detail, FirmwareReadiness::Missing);
        assert!(
            missing
                .unwrap()
                .contains("system folder: keropi/iplrom.dat")
        );
        assert!(reason.contains("keropi/iplrom.dat"), "{reason}");

        // Other systems keep their words; PlayStation also says what it
        // usually needs besides an emulator (a BIOS from the person's console).
        let (missing, short, _) = said("PSX", none, "nothing", FirmwareReadiness::Unknown);
        assert!(
            missing.is_some_and(|said| said.starts_with(ALSO_NEEDED) && !said.contains("X68000")),
            "PlayStation says only what it usually needs"
        );
        assert!(short);
    }

    #[test]
    fn source_and_media_failures_precede_emulator_details() {
        let blocker = LaunchBlocker {
            kind: LaunchBlockerKind::ContentNotResolved,
            detail: "missing source".into(),
        };
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![blocker],
                vec![],
                CandidatePreference::SoleEligible,
                None,
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(
            summary.status,
            ReadinessPresentationState::SourceUnavailable
        );
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::CheckGamesFolder)
        );
    }

    #[test]
    fn unresolved_disc_files_offer_the_existing_in_place_recheck() {
        let summary = project(
            &LaunchReadinessInput::DiscFilesUnresolved(
                "This disc cannot be launched: missing Track 02 audio.bin".into(),
            ),
            ReadinessFreshness::Current,
        );
        assert!(summary.explanation.contains("Track 02 audio.bin"));
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        assert_eq!(
            summary.status,
            ReadinessPresentationState::NeedsIdentityReview
        );
    }

    #[test]
    fn a_refused_cue_bin_disc_names_the_file_instead_of_a_generic_missing_source() {
        let blocker = LaunchBlocker {
            kind: LaunchBlockerKind::ContentNotResolved,
            detail: format!(
                "{}a file the CUE sheet needs is missing: /games/Track 02 audio.bin. Recheck its sheet and companion tracks",
                archivefs_core::launch::evidence_bridge::CUE_BIN_REFUSED_PREFIX
            ),
        };
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![blocker],
                vec![],
                CandidatePreference::SoleEligible,
                None,
            )]),
            ReadinessFreshness::Current,
        );
        assert!(summary.explanation.contains("Track 02 audio.bin"));
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        assert_ne!(summary.headline, "The game file is unavailable");
        assert!(
            summary
                .findings
                .iter()
                .all(|finding| { finding.cause != diagnosis::Cause::GameFileUnavailable })
        );
    }

    #[test]
    fn multiple_safe_candidates_require_choice() {
        let summary = project(
            &plan(vec![
                candidate(
                    LaunchReadiness::Ready,
                    FirmwareReadiness::NotRequired,
                    vec![],
                    vec![],
                    CandidatePreference::Undetermined,
                    Some("/game.iso"),
                ),
                candidate(
                    LaunchReadiness::Ready,
                    FirmwareReadiness::NotRequired,
                    vec![],
                    vec![],
                    CandidatePreference::Undetermined,
                    Some("/game.iso"),
                ),
            ]),
            ReadinessFreshness::Current,
        );
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::ChooseEmulator)
        );
    }

    /// The remembered emulator choice is part of the plan the worker must
    /// share with the foreground: it turns "choose one" into Play.
    #[test]
    fn a_remembered_choice_among_safe_candidates_is_ready_not_a_choice() {
        let summary = project(
            &plan(vec![
                candidate(
                    LaunchReadiness::Ready,
                    FirmwareReadiness::NotRequired,
                    vec![],
                    vec![],
                    CandidatePreference::Remembered,
                    Some("/game.iso"),
                ),
                candidate(
                    LaunchReadiness::Ready,
                    FirmwareReadiness::NotRequired,
                    vec![],
                    vec![],
                    CandidatePreference::Undetermined,
                    Some("/game.iso"),
                ),
            ]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Ready);
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
    }

    /// A remembered emulator that is blocked must not let a clean alternative
    /// make the game Ready: without the memory the alternative looks clean.
    #[test]
    fn a_blocked_remembered_candidate_beside_a_clean_one_is_not_ready() {
        let summary = project(
            &plan(vec![
                candidate(
                    LaunchReadiness::Blocked,
                    FirmwareReadiness::NotRequired,
                    vec![LaunchBlocker {
                        kind: LaunchBlockerKind::NoInstallationCandidate,
                        detail: "remembered profile is gone".into(),
                    }],
                    vec![],
                    CandidatePreference::Remembered,
                    Some("/game.iso"),
                ),
                candidate(
                    LaunchReadiness::Ready,
                    FirmwareReadiness::NotRequired,
                    vec![],
                    vec![],
                    CandidatePreference::Undetermined,
                    Some("/game.iso"),
                ),
            ]),
            ReadinessFreshness::Current,
        );
        assert_ne!(
            summary.status,
            ReadinessPresentationState::Ready,
            "{summary:?}"
        );
    }

    /// Job #22: an installation refusal withdraws Ready and routes to Setup
    /// with its own reason; game-format refusals never do.
    #[test]
    fn installation_refusal_withdraws_ready_but_game_refusals_do_not() {
        use crate::launch_readiness_page::RetroArchRequestRefusal as R;
        use crate::retroarch_installation_setup::SelectionIssue;
        use archivefs_core::emulator_environment::retroarch::installation_selection::SelectedExecutableProblem as P;
        let ready = || {
            project(
                &plan(vec![candidate(
                    LaunchReadiness::Ready,
                    FirmwareReadiness::NotRequired,
                    vec![],
                    vec![],
                    CandidatePreference::SoleEligible,
                    Some("/game.iso"),
                )]),
                ReadinessFreshness::Current,
            )
        };
        let selection = |problem| {
            R::Installation(SelectionIssue::Unusable {
                path: "/chosen/retroarch".into(),
                problem,
            })
        };
        let mut messages = Vec::new();
        for refusal in [
            selection(P::Missing),
            selection(P::NotExecutable),
            selection(P::FlatpakLauncher),
            selection(P::UnsupportedProgram),
            selection(P::NotDiscovered),
            R::Installation(SelectionIssue::Unreadable("not a regular file".into())),
            R::ProgramChanged("/usr/games/retroarch".into()),
            R::ProgramMissing,
        ] {
            let mut summary = ready();
            assert_eq!(summary.status, ReadinessPresentationState::Ready);
            note_retroarch_installation_refusal(&mut summary, &refusal);
            assert_eq!(
                summary.status,
                ReadinessPresentationState::NeedsEmulator,
                "{refusal:?}"
            );
            assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
            assert_eq!(summary.explanation, refusal.message());
            messages.push(refusal.message());
        }
        assert!(messages[0].contains("no longer there"));
        assert!(messages[2].contains("Flatpak"));
        let mut distinct = messages.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), messages.len(), "each reason is told apart");
        for refusal in [
            R::NotPlainFile,
            R::MultiDisc,
            R::NeedsMount,
            R::NotRetroArch,
        ] {
            assert!(!refusal.installation_problem());
            let mut summary = ready();
            note_retroarch_installation_refusal(&mut summary, &refusal);
            assert_eq!(
                summary.status,
                ReadinessPresentationState::Ready,
                "{refusal:?}"
            );
            assert!(!refusal.message().contains("RetroArch program you chose"));
        }
    }

    #[test]
    fn stale_freshness_overrides_ready_projection() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Stale,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Stale);
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
    }

    #[test]
    fn a_failed_check_names_its_error_instead_of_a_change() {
        let ready = || {
            plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )])
        };
        let mut summary = project(&ready(), ReadinessFreshness::Stale);
        describe_check_error(
            &mut summary,
            "game.chd: No such file or directory (os error 2).",
        );
        assert_eq!(summary.status, ReadinessPresentationState::Stale);
        assert_eq!(summary.headline, "EmuWiz couldn't check this game");
        assert!(
            summary
                .explanation
                .contains("No such file or directory (os error 2). Nothing")
        );
        assert!(!summary.explanation.contains("changed since this result"));
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        // A current answer is never rewritten.
        let mut current = project(&ready(), ReadinessFreshness::Current);
        let before = current.headline.clone();
        describe_check_error(&mut current, "boom");
        assert_eq!(current.headline, before);
    }

    fn refused(error: &str) -> GameReadinessSummary {
        let mut summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Stale,
        );
        describe_check_error(&mut summary, error);
        summary
    }

    /// Owner 2026-12-05, wording by the design owner: an unavailable link
    /// target is a plain refusal with the reason and the next step, never
    /// the raw error or a path. Badge "Not available", button "Check again".
    #[test]
    fn an_unavailable_link_target_is_explained_in_plain_words() {
        let summary = refused(crate::selected_evidence_page::LINK_TARGET_UNAVAILABLE);
        assert_eq!(summary.headline, "This game is not available right now");
        assert_eq!(
            summary.explanation,
            "The drive or folder this game is on cannot be reached. The drive may not be \
             connected, or the folder may have been moved. Nothing was changed: the game's \
             identity, details and saves are kept. Connect the drive or put the folder back, \
             then choose Check again."
        );
        assert_eq!(status_label(summary.status), "Not available");
        // Play is not offered: the one action is Check again. (Play itself
        // stays on screen, disabled, with the headline as its reason.)
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        assert_eq!(
            action_label(ReadinessAction::RecheckReadiness),
            "Check again"
        );
        assert_eq!(summary.freshness, ReadinessFreshness::Stale);
    }

    /// The other refusals a player can act on are each worded truthfully: a
    /// file that cannot be reached is not called missing, and a permission
    /// refusal or a link loop is not called unreachable.
    #[test]
    fn a_missing_file_a_permission_refusal_and_a_link_loop_are_each_explained() {
        use crate::selected_evidence_page as reasons;
        let file = refused(reasons::FILE_UNAVAILABLE);
        assert_eq!(file.headline, "This game is not available right now");
        assert_eq!(status_label(file.status), "Not available");
        assert_eq!(
            file.explanation,
            "This game's file cannot be reached where EmuWiz last saw it. The drive may not be \
             connected, or the file may have been moved or renamed. Nothing was changed: the \
             game's identity, details and saves are kept. Connect the drive or put the file \
             back, then choose Check again."
        );
        let refusal = refused(reasons::NOT_ALLOWED_TO_READ);
        assert_eq!(refusal.headline, "EmuWiz is not allowed to open this game");
        assert_eq!(status_label(refusal.status), "Game file unreadable");
        assert_eq!(
            refusal.explanation,
            "This game's file or folder is there, but your user account is not allowed to read \
             it. Nothing was changed: the game's identity, details and saves are kept. Give \
             your account permission to read it, then choose Check again."
        );
        let circle = refused(reasons::LINK_LEADS_BACK_TO_ITSELF);
        assert_eq!(circle.headline, "This game's link does not lead to a game");
        assert_eq!(status_label(circle.status), "Needs attention");
        assert_eq!(
            circle.explanation,
            "This game's link leads back to itself, so there is no game file behind it. Nothing \
             was changed: the game's identity, details and saves are kept. Point the \
             link at the game's real file or folder, then choose Check again."
        );
        for summary in [file, refusal, circle] {
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::RecheckReadiness)
            );
            assert!(!summary.explanation.contains("The check stopped"));
            assert!(!summary.explanation.contains("missing"));
            assert!(!summary.explanation.contains("deleted"));
        }
        assert!(
            !refused(reasons::NOT_ALLOWED_TO_READ)
                .explanation
                .contains("reached")
        );
        assert!(
            !refused(reasons::LINK_LEADS_BACK_TO_ITSELF)
                .explanation
                .contains("reached")
        );
    }

    #[test]
    fn missing_emulator_projects_to_setup_action() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![LaunchBlocker {
                    kind: LaunchBlockerKind::NoInstallationCandidate,
                    detail: "no profile".into(),
                }],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::NeedsEmulator);
        assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
    }

    #[test]
    fn a_dos_game_routes_play_to_the_dosbox_review_not_emulator_setup() {
        let mut input = plan(vec![]);
        let LaunchReadinessInput::Plan {
            plan: dos_plan,
            retroarch_scanned,
            ..
        } = &mut input
        else {
            unreachable!()
        };
        dos_plan.platform_id = Some("DOS".into());
        // RetroArch has no DOS lane, so an unscanned RetroArch must not hold
        // the DOS game in Checking.
        *retroarch_scanned = false;
        let summary = project(&input, ReadinessFreshness::Current);
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert_eq!(summary.status, ReadinessPresentationState::Blocked);
        assert_eq!(summary.explanation, DOSBOX_REVIEW_EXPLANATION);
        let view = compact(&summary, false);
        assert!(view.play_enabled);
        assert_eq!(view.fix, None);
        assert_eq!(
            route_for_play(),
            Some(crate::gui_v2::routes::Route::Task {
                section: crate::gui_v2::routes::Section::Launch,
                game: 7,
            })
        );
    }

    fn route_for_play() -> Option<crate::gui_v2::routes::Route> {
        crate::gui_v2::native_workflows::route_for_action(ReadinessAction::Play, 7)
    }

    #[test]
    fn invalid_profile_is_an_emulator_setup_problem() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![LaunchBlocker {
                    kind: LaunchBlockerKind::ProfileIneligible,
                    detail: "profile is not eligible".into(),
                }],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
    }

    /// #753 acceptance (05ca84d5, Caprice32 C8): a verified DSK whose header
    /// was overwritten was refused as "System taken from the folder name",
    /// with "confirm the system and it can be started" and nothing to
    /// confirm. It now says the file changed since it was verified, and
    /// neither message promises a confirmation the page may not have.
    #[test]
    fn a_file_changed_since_it_was_verified_says_so_and_promises_no_confirmation() {
        use crate::launch_readiness_page::IdentityUnknownReason as R;
        let changed = R::ChangedSinceVerified("Amstrad CPC");
        for text in [changed.banner_body(), changed.blocker_text()] {
            assert!(text.contains("changed since"), "{text}");
            assert!(
                text.contains("may not be a valid Amstrad CPC game file"),
                "{text}"
            );
            assert!(text.contains("will not start it"), "{text}");
        }
        assert_eq!(
            changed.banner_title(),
            "This file has changed since it was verified"
        );
        // It is refused outright: no identity screen, no try.
        assert!(!changed.has_identity_screen());
        let summary = project(
            &LaunchReadinessInput::IdentityUnknown(changed),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Blocked);
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::CheckGamesFolder)
        );
        let card = compact(&summary, false);
        assert!(!card.play_enabled);
        assert!(card.reason.contains("changed"), "{}", card.reason);
        for reason in [changed, R::FolderOnly("Amstrad CPC")] {
            for text in [reason.banner_body(), reason.blocker_text()] {
                let text = text.to_lowercase();
                assert!(!text.contains("confirm the system"), "{text}");
            }
        }
    }

    /// #753 acceptance at 3e641d7c (Caprice32 alone, an uncatalogued DSK):
    /// the card promised "Try anyway starts it once as Amstrad CPC" and
    /// nothing installed could try it.
    #[test]
    fn a_folder_guess_nothing_installed_can_try_promises_no_try() {
        use crate::launch_readiness_page::IdentityUnknownReason as R;
        let reason = R::FolderOnlyNoRoute("Amstrad CPC");
        // Changing the system stays open.
        assert!(reason.has_identity_screen());
        let summary = project(
            &LaunchReadinessInput::IdentityUnknown(reason),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Blocked);
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::ReviewIdentity)
        );
        let card = compact(&summary, false);
        assert!(!card.play_enabled);
        for text in [
            card.reason.clone(),
            reason.banner_body(),
            reason.blocker_text(),
        ] {
            assert!(text.contains("an Amstrad CPC game"), "{text}");
            assert!(!text.contains("a Amstrad"), "{text}");
            assert!(!text.contains("Try anyway"), "{text}");
            assert!(!text.contains("starts it once"), "{text}");
        }
        // The body states only what holds whether or not the file was
        // compared with a catalogue, so it never contradicts a "DAT: Not
        // checked" line, and it ends with something the player can do.
        let body = reason.banner_body();
        assert!(body.contains("no catalogue confirms this file"), "{body}");
        assert!(!body.contains("matches no catalogue"), "{body}");
        assert!(
            body.contains("A RetroArch core for Amstrad CPC can try"),
            "{body}"
        );
        assert!(body.ends_with("use Review identity."), "{body}");
        // Where a try exists the wording is unchanged but for the article.
        let tryable = R::FolderOnly("Amstrad CPC").banner_body();
        assert!(tryable.contains("this is an Amstrad CPC game"), "{tryable}");
        assert!(tryable.contains("as an Amstrad CPC game"), "{tryable}");
    }

    /// #753 acceptance (05ca84d5): with no program found or chosen, "Set up
    /// emulator" opened Emulator Setup at the top of its long page instead
    /// of at the emulator's own card.
    #[test]
    fn set_up_emulator_names_the_native_emulators_card_when_no_program_is_set_up() {
        for (platform, card) in [
            ("Atari 8-bit", "atari800"),
            ("Amstrad CPC", "caprice32"),
            ("NES", "mesen"),
            ("AtariST", "hatari"),
            ("Amiga", "amiberry"),
        ] {
            let mut input = plan(vec![]);
            if let LaunchReadinessInput::Plan { plan, .. } = &mut input {
                plan.platform_id = Some(platform.into());
            }
            let summary = project(&input, ReadinessFreshness::Current);
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::SetUpEmulator),
                "{platform}"
            );
            assert_eq!(setup_card_for(&input), Some(card), "{platform}");
        }
        // What the planner really builds with nothing installed for the
        // system: one placeholder option, adapter "none", blocked by
        // NoInstallationCandidate. It is no option, so the card is the same
        // (#753 acceptance at 3e641d7c: the page stayed at its top).
        let mut placeholder = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::Unknown,
            vec![LaunchBlocker {
                kind: LaunchBlockerKind::NoInstallationCandidate,
                detail: "no discovered standalone profile or installed RetroArch core targets this platform".into(),
            }],
            vec![],
            CandidatePreference::Undetermined,
            Some("/game.atr"),
        );
        placeholder.target = LaunchTarget::Standalone {
            adapter_id: "none",
            profile_id: String::new(),
            profile_path: None,
        };
        for (platform, card) in [("Atari 8-bit", "atari800"), ("Amstrad CPC", "caprice32")] {
            let mut input = plan(vec![placeholder.clone()]);
            if let LaunchReadinessInput::Plan { plan, .. } = &mut input {
                plan.platform_id = Some(platform.into());
            }
            assert_eq!(
                project(&input, ReadinessFreshness::Current).primary_action,
                Some(ReadinessAction::SetUpEmulator),
                "{platform}"
            );
            assert_eq!(setup_card_for(&input), Some(card), "{platform}");
        }
        // A system none of them plays, or a game with other options, keeps
        // the page at its top.
        assert_eq!(setup_card_for(&plan(vec![])), None);
        assert_eq!(
            setup_card_for(&LaunchReadinessInput::IdentityConflicting),
            None
        );
    }

    /// #753 acceptance: "Set up emulator" for a blocked native Atari800 or
    /// Caprice32 candidate opened the Emulators section, which has no setup
    /// for them; their setup panel is on the game's Launch page.
    #[test]
    fn set_up_emulator_opens_the_launch_page_where_the_atari800_and_caprice32_setup_is() {
        for adapter_id in ["atari800", "caprice32"] {
            let mut blocked = candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::Unknown,
                vec![LaunchBlocker {
                    kind: LaunchBlockerKind::ProfileIneligible,
                    detail: "setup incomplete".into(),
                }],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.atr"),
            );
            blocked.target = LaunchTarget::Standalone {
                adapter_id,
                profile_id: "unselected".into(),
                profile_path: None,
            };
            let summary = project(&plan(vec![blocked]), ReadinessFreshness::Current);
            assert_eq!(summary.status, ReadinessPresentationState::NeedsEmulator);
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::SetUpEmulatorOnLaunchPage),
                "{adapter_id}"
            );
            assert_eq!(
                action_label(ReadinessAction::SetUpEmulatorOnLaunchPage),
                "Set up emulator"
            );
            assert_eq!(
                crate::gui_v2::native_workflows::route_for_action(
                    ReadinessAction::SetUpEmulatorOnLaunchPage,
                    7
                ),
                Some(crate::gui_v2::routes::Route::Task {
                    section: crate::gui_v2::routes::Section::Launch,
                    game: 7,
                })
            );
        }
        // Every other emulator's setup stays in the Emulators section.
        assert_eq!(
            crate::gui_v2::native_workflows::route_for_action(ReadinessAction::SetUpEmulator, 7),
            Some(crate::gui_v2::routes::Route::Section(
                crate::gui_v2::routes::Section::Emulators
            ))
        );
    }

    /// The card's identity line is the page's identity wording. The launch
    /// projection's own value follows the launch branch (missing firmware,
    /// an emulator needed, a check still running) and used to read as an
    /// identity verdict beside the page's Identity line.
    #[test]
    fn the_card_states_the_pages_identity_never_a_launch_branch_value() {
        use ReadinessPresentationState as State;
        let page = "Name hint only · not verified";
        let cases = [
            base(
                State::NeedsFirmware,
                "This system needs firmware",
                "fixture",
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                FirmwareSummary::Missing,
                None,
                Some(ReadinessAction::CheckFirmware),
            ),
            base(
                State::NeedsEmulator,
                "An emulator is needed",
                "fixture",
                IdentitySummary::StrongLocal,
                SourceSummary::Available,
                FirmwareSummary::Unknown,
                None,
                Some(ReadinessAction::SetUpEmulator),
            ),
            base(
                State::ReadyWithWarnings,
                "Ready, with a warning",
                "fixture",
                IdentitySummary::LaunchableWithWarning,
                SourceSummary::Available,
                FirmwareSummary::Ready,
                None,
                Some(ReadinessAction::Play),
            ),
            checking_summary(),
            identity_summary(true),
        ];
        for summary in cases {
            let context = egui::Context::default();
            let output = context.run(egui::RawInput::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    show(ui, &summary, Some(page));
                });
            });
            let strings = super::super::tests::text(&output);
            let status = summary.status;
            assert!(
                strings
                    .iter()
                    .any(|line| *line == format!("Identity: {page}")),
                "{status:?}: {strings:?}"
            );
            for launch_value in [
                "Strong local identity",
                "Launchable with warning",
                "Needs review",
                "Mismatch / blocked",
                "Identity needs review",
            ] {
                assert!(
                    !strings.iter().any(|line| line.contains(launch_value)),
                    "{status:?} shows {launch_value}: {strings:?}"
                );
            }
        }
        assert_eq!(
            status_label(State::NeedsIdentityReview),
            "File check needed"
        );
    }

    #[test]
    fn verified_identity_while_checking_changes_only_the_identity_line() {
        let mut checking = project(
            &LaunchReadinessInput::EvidenceNotLoaded,
            ReadinessFreshness::Current,
        );
        let before = checking.clone();
        assert_eq!(before.identity, IdentitySummary::NeedsReview);
        note_catalogue_verified(&mut checking);
        assert_eq!(checking.identity, IdentitySummary::Verified);
        assert_eq!(identity_label(checking.identity), "Verified");
        // Identity is not launch readiness: still checking, no Play.
        assert_eq!(checking.status, ReadinessPresentationState::Checking);
        assert_eq!(checking.headline, before.headline);
        assert_eq!(checking.explanation, before.explanation);
        assert_eq!(checking.primary_action, before.primary_action);
        assert_ne!(checking.primary_action, Some(ReadinessAction::Play));
        assert_eq!(checking.source, before.source);
        // Without verified identity nothing changes.
        let unverified = project(
            &LaunchReadinessInput::EvidenceNotLoaded,
            ReadinessFreshness::Current,
        );
        assert_eq!(unverified.identity, IdentitySummary::NeedsReview);
    }

    #[test]
    fn identity_inputs_are_never_called_verified_by_the_summary() {
        let unknown = project(
            &LaunchReadinessInput::IdentityUnknown(
                crate::launch_readiness_page::IdentityUnknownReason::NotConfirmed,
            ),
            ReadinessFreshness::Current,
        );
        assert_eq!(unknown.identity, IdentitySummary::NeedsReview);
        let conflicting = project(
            &LaunchReadinessInput::IdentityConflicting,
            ReadinessFreshness::Current,
        );
        assert_eq!(conflicting.identity, IdentitySummary::Mismatch);
    }

    #[test]
    fn optional_warning_preserves_play_action() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::PresentUnverified,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(
            summary.status,
            ReadinessPresentationState::ReadyWithWarnings
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
    }

    fn text_rects(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn gather(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => out.push((
                    text.galley.text().to_string(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| gather(shape, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|shape| gather(&shape.shape, &mut out));
        out
    }

    /// Lays the card out once, then clicks the centre of the button labelled
    /// `label` and reports what the card asked the page to do.
    fn click_card_button(
        summary: &GameReadinessSummary,
        label: &str,
    ) -> (Vec<String>, Option<ReadinessAction>) {
        click_rendered_button(summary, label, |ui, summary| show(ui, summary, None))
    }

    /// The same, for the Library's compact card at a 1024x600-sized column.
    fn click_compact_button(
        summary: &GameReadinessSummary,
        label: &str,
    ) -> (Vec<String>, Option<ReadinessAction>) {
        click_rendered_button(summary, label, |ui, summary| {
            match show_compact(ui, &compact(summary, false), 240.0, 2, None) {
                Some(CompactChoice::Action(action)) => Some(action),
                _ => None,
            }
        })
    }

    fn click_rendered_button(
        summary: &GameReadinessSummary,
        label: &str,
        render: impl Fn(&mut egui::Ui, &GameReadinessSummary) -> Option<ReadinessAction>,
    ) -> (Vec<String>, Option<ReadinessAction>) {
        let context = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let run = |events: Vec<egui::Event>| {
            let mut action = None;
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        action = render(ui, summary);
                    });
                },
            );
            (output, action)
        };
        let (layout, _) = run(Vec::new());
        let rects = text_rects(&layout);
        let labels = rects.iter().map(|(text, _)| text.clone()).collect();
        let Some((_, rect)) = rects.iter().find(|(text, _)| text == label) else {
            return (labels, None);
        };
        let at = rect.center();
        let button = egui::PointerButton::Primary;
        let modifiers = egui::Modifiers::NONE;
        let (_, action) = run(vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button,
                pressed: true,
                modifiers,
            },
            egui::Event::PointerButton {
                pos: at,
                button,
                pressed: false,
                modifiers,
            },
        ]);
        (labels, action)
    }

    #[test]
    fn ready_card_offers_exactly_one_enabled_play() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        let (labels, action) = click_card_button(&summary, "Play");
        assert_eq!(labels.iter().filter(|label| *label == "Play").count(), 1);
        assert_eq!(action, Some(ReadinessAction::Play));
    }

    /// Owner 2026-11-11: PS1 showed one Play for the planner's sole pick
    /// (a reviewed SwanStation core) while standalone DuckStation was also
    /// ready, so "Default for PSX" was unreachable. Another choosable
    /// emulator now adds "Choose emulator" beside Play; a blocked or
    /// unavailable one never does.
    fn custom_candidate(id: &str, preference: CandidatePreference) -> LaunchCandidate {
        let mut custom = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            preference,
            Some("/game.fds"),
        );
        custom.target = LaunchTarget::Standalone {
            adapter_id: archivefs_core::launch::CUSTOM_STANDALONE_ADAPTER,
            profile_id: format!("custom:{id}"),
            profile_path: None,
        };
        custom
    }

    #[test]
    fn two_ready_registered_emulators_ask_which_one_and_never_say_setup_is_incomplete() {
        let blocked_other = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker {
                kind: LaunchBlockerKind::ProfileIneligible,
                detail: "Mesen is not set up for this game.".into(),
            }],
            vec![],
            CandidatePreference::Undetermined,
            Some("/game.fds"),
        );
        for extra in [vec![], vec![blocked_other]] {
            let mut candidates = vec![
                custom_candidate("a", CandidatePreference::Undetermined),
                custom_candidate("b", CandidatePreference::Undetermined),
            ];
            candidates.extend(extra);
            let summary = project(&plan(candidates), ReadinessFreshness::Current);
            assert_eq!(summary.headline, CHOOSE_HEADLINE);
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::ChooseEmulator)
            );
            assert!(!summary.explanation.contains("setup is incomplete"));
        }
    }

    #[test]
    fn a_registered_emulator_is_named_as_its_owner_named_it_never_by_its_adapter_id() {
        let summary = project(
            &plan(vec![custom_candidate(
                "a",
                CandidatePreference::SoleEligible,
            )]),
            ReadinessFreshness::Current,
        );
        let name = summary.emulator.expect("an emulator").name;
        assert!(name.ends_with("(an emulator you added)"), "{name}");
        assert_ne!(name, "custom");
    }

    #[test]
    fn a_ready_sole_pick_offers_choose_emulator_only_when_another_is_choosable() {
        let sole = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.chd"),
        );
        let other_ready = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::Verified,
            vec![],
            vec![],
            CandidatePreference::Undetermined,
            Some("/game.chd"),
        );
        let summary = project(
            &plan(vec![sole.clone(), other_ready]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert!(summary.other_emulator_choosable);
        let (labels, action) = click_card_button(&summary, "Choose emulator");
        assert_eq!(action, Some(ReadinessAction::ChooseEmulator), "{labels:?}");
        let (labels, action) = click_card_button(&summary, "Play");
        assert_eq!(labels.iter().filter(|label| *label == "Play").count(), 1);
        assert_eq!(action, Some(ReadinessAction::Play));

        for unavailable in [
            LaunchBlocker::new(
                LaunchBlockerKind::NoInstallationCandidate,
                "the chosen DuckStation is no longer installed",
            ),
            LaunchBlocker::new(LaunchBlockerKind::RequiredFirmwareMissing, "no BIOS"),
        ] {
            let blocked = candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::Missing,
                vec![unavailable],
                vec![],
                CandidatePreference::Undetermined,
                Some("/game.chd"),
            );
            let summary = project(
                &plan(vec![sole.clone(), blocked]),
                ReadinessFreshness::Current,
            );
            assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
            assert!(!summary.other_emulator_choosable);
            let (labels, action) = click_card_button(&summary, "Choose emulator");
            assert_eq!(action, None);
            assert!(!labels.iter().any(|label| label == "Choose emulator"));
        }

        let alone = project(&plan(vec![sole]), ReadinessFreshness::Current);
        assert!(!alone.other_emulator_choosable);
    }

    /// FS-UAE for a zipped IPF game is blocked only by its missing IPF
    /// plugin, which its own card installs after the person confirms.
    /// "Choose emulator" leads there, or the install could never be reached.
    #[test]
    fn an_emulator_missing_only_an_installable_plugin_is_reachable() {
        let sole = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.zip"),
        );
        let needs_plugin = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::FsUaeIpfBackendUnavailable,
                "FS-UAE has no IPF plugin",
            )],
            vec![],
            CandidatePreference::Undetermined,
            Some("/game.zip"),
        );
        let summary = project(
            &plan(vec![sole.clone(), needs_plugin.clone()]),
            ReadinessFreshness::Current,
        );
        assert!(summary.other_emulator_choosable);
        let (labels, action) = click_card_button(&summary, "Choose emulator");
        assert_eq!(action, Some(ReadinessAction::ChooseEmulator), "{labels:?}");

        // Anything more than the plugin still keeps it out.
        let mut also_missing = needs_plugin;
        also_missing.blockers.push(LaunchBlocker::new(
            LaunchBlockerKind::RequiredFirmwareMissing,
            "no Kickstart",
        ));
        let summary = project(&plan(vec![sole, also_missing]), ReadinessFreshness::Current);
        assert!(!summary.other_emulator_choosable);
    }

    /// Owner 2026-11-11: a missing saved PSX default showed only "More than
    /// one safe emulator choice is available". The card now names the
    /// missing selection, routes to Choose emulator and never offers Play,
    /// even when just one other emulator remains.
    #[test]
    fn a_missing_saved_choice_is_named_and_offers_choose_emulator_not_play() {
        let held = |preference| {
            candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![LaunchWarning::new(
                    archivefs_core::launch::LaunchWarningKind::PreferredLaunchChoiceUnavailable,
                    "The emulator in your saved emulator default for this system (duckstation at /apps/DuckStationRemoved) is no longer available. No other emulator is used instead; choose one to continue.",
                )],
                preference,
                Some("/game.chd"),
            )
        };
        for candidates in [
            vec![held(CandidatePreference::Undetermined)],
            vec![
                held(CandidatePreference::Undetermined),
                held(CandidatePreference::Undetermined),
            ],
        ] {
            let summary = project(&plan(candidates), ReadinessFreshness::Current);
            assert_eq!(summary.status, ReadinessPresentationState::NeedsEmulator);
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::ChooseEmulator)
            );
            assert!(summary.headline.contains("saved emulator choice"));
            assert!(
                summary
                    .explanation
                    .contains("duckstation at /apps/DuckStationRemoved")
            );
            assert!(summary.explanation.contains(CHOOSE_ANOTHER_EMULATOR));
            let (labels, action) = click_card_button(&summary, CHOOSE_ANOTHER_EMULATOR);
            assert_eq!(action, Some(ReadinessAction::ChooseEmulator), "{labels:?}");
            let (_, action) = click_card_button(&summary, "Play");
            assert_eq!(action, None, "Play stays inert");
        }
    }

    /// A game held because the player's chosen DuckStation AppImage has
    /// gone: with `stand_in`, a ready PCSX2 option "Play once" can name;
    /// without, nothing else could start it (the dead end the compact card
    /// and Big Picture must still explain).
    pub(crate) fn held_duckstation(stand_in: bool) -> LaunchReadinessInput {
        use crate::emulator_setup::chosen_copy;
        let sentence = chosen_copy::sentence(
            "DuckStation",
            &archivefs_core::emulator_install_choice::ChosenCopyProblem::Gone,
            Some("/apps/DuckStation.AppImage"),
        );
        let mut chosen = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::ProfileIneligible,
                sentence.clone(),
            )],
            vec![],
            CandidatePreference::Undetermined,
            Some("/game.chd"),
        );
        chosen.target = LaunchTarget::Standalone {
            adapter_id: "duckstation",
            profile_id: "duckstation:chosen-copy-unusable".into(),
            profile_path: None,
        };
        let mut candidates = vec![chosen];
        if stand_in {
            let mut other = candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![LaunchWarning::new(
                    LaunchWarningKind::PreferredLaunchChoiceUnavailable,
                    sentence,
                )],
                CandidatePreference::Undetermined,
                Some("/game.chd"),
            );
            other.target = LaunchTarget::Standalone {
                adapter_id: "pcsx2",
                profile_id: "pcsx2:stand-in".into(),
                profile_path: None,
            };
            candidates.push(other);
        }
        plan(candidates)
    }

    /// The Library's compact card of a held game says why its chosen
    /// emulator can't start it and offers the first Fix and "Play once
    /// using …" beside Choose another emulator; with no other emulator
    /// (a gone DuckStation AppImage alone) it still says why and offers
    /// the Fix, never a dead end.
    #[test]
    fn the_compact_card_of_a_held_game_says_why_and_offers_fix_and_play_once() {
        let summary = project_gated(
            &held_duckstation(true),
            ReadinessFreshness::Current,
            &|_| true,
        );
        let held = summary.held_choice.clone().expect("held");
        let view = compact(&summary, false);
        assert_eq!(view.reason, held.line);
        assert!(
            view.reason
                .starts_with("Your chosen DuckStation can't start this game: "),
            "{}",
            view.reason
        );
        assert!(!view.play_enabled);
        assert_eq!(view.fix, Some(ReadinessAction::ChooseEmulator));
        assert_eq!(
            view.held_actions,
            vec![
                (ReadinessAction::SetUpEmulator, "Fix DuckStation".to_owned()),
                (
                    ReadinessAction::PlayOnceInstead,
                    "Play once using PCSX2".to_owned()
                ),
            ]
        );
        let (labels, action) = click_compact_button(&summary, "Play once using PCSX2");
        assert_eq!(action, Some(ReadinessAction::PlayOnceInstead), "{labels:?}");
        let (labels, action) = click_compact_button(&summary, "Fix DuckStation");
        assert_eq!(action, Some(ReadinessAction::SetUpEmulator), "{labels:?}");

        // No other emulator at all: still the reason and the Fix.
        let summary = project(&held_duckstation(false), ReadinessFreshness::Current);
        assert_eq!(summary.headline, HELD_HEADLINE);
        let view = compact(&summary, false);
        assert!(
            view.reason
                .starts_with("Your chosen DuckStation can't start this game: "),
            "{}",
            view.reason
        );
        assert_eq!(
            view.held_actions,
            vec![(ReadinessAction::SetUpEmulator, "Fix DuckStation".to_owned())]
        );
        let (labels, action) = click_compact_button(&summary, "Fix DuckStation");
        assert_eq!(action, Some(ReadinessAction::SetUpEmulator), "{labels:?}");
    }

    /// "Play once" offers the first route the "Use once" gate lets start,
    /// never an earlier unblocked one that fails it (which would hide a
    /// route that works).
    #[test]
    fn play_once_skips_a_route_the_use_once_gate_refuses() {
        let mut input = held_duckstation(true);
        let LaunchReadinessInput::Plan { plan, .. } = &mut input else {
            unreachable!()
        };
        let mut second = plan.candidates[1].clone();
        second.target = LaunchTarget::Standalone {
            adapter_id: "pcsx2",
            profile_id: "pcsx2:second".into(),
            profile_path: None,
        };
        plan.candidates.push(second);
        let gate = |candidate: &LaunchCandidate| {
            matches!(
                &candidate.target,
                LaunchTarget::Standalone { profile_id, .. } if profile_id == "pcsx2:second"
            )
        };
        let LaunchReadinessInput::Plan { plan, .. } = &input else {
            unreachable!()
        };
        // The first unblocked route fails the gate, the second passes.
        assert!(!gate(&plan.candidates[1]));
        assert_eq!(
            play_once_route(plan, &gate).map(|route| &route.target),
            Some(&plan.candidates[2].target)
        );
        assert_eq!(
            play_once_choice(plan, &gate).map(|once| once.option_id),
            Some("standalone/pcsx2/pcsx2:second".to_owned())
        );
        let summary = project_gated(&input, ReadinessFreshness::Current, &gate);
        assert_eq!(
            summary.held_choice.expect("held").play_once,
            Some((
                "Play once using PCSX2".to_owned(),
                "standalone/pcsx2/pcsx2:second".to_owned()
            ))
        );
        // Nothing passes: no "Play once" at all.
        let summary = project_gated(&input, ReadinessFreshness::Current, &|_| false);
        assert_eq!(summary.held_choice.expect("held").play_once, None);
    }

    /// A held saved emulator default (no chosen copy) gets the same Fix
    /// route, Emulator Setup for the emulator it names; where the saved
    /// choices can't be read, the plain line instead of a Fix.
    #[test]
    fn the_held_line_does_not_repeat_a_reason_the_list_gives() {
        let line = "FS-UAE, your choice for this system, can't be started: It needs a file. \
                    Look here. No other emulator is used instead.";
        let mut findings = diagnosis::single(diagnosis::Cause::SafetyRefusal);
        assert_eq!(held_line_beside(line, &findings), line);
        findings[0].missing = Some("It needs a file. Look here".into());
        assert_eq!(
            held_line_beside(line, &findings),
            "FS-UAE, your choice for this system, can't be started. No other emulator is used \
             instead."
        );
    }

    #[test]
    fn a_held_saved_default_offers_fix_for_its_emulator() {
        let held_by = |detail: &str| {
            plan(vec![candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![LaunchWarning::new(
                    LaunchWarningKind::PreferredLaunchChoiceUnavailable,
                    detail,
                )],
                CandidatePreference::Undetermined,
                Some("/game.chd"),
            )])
        };
        let summary = project(
            &held_by(
                "The emulator in your saved emulator default for this system (duckstation at /apps/DuckStationRemoved) is no longer available. No other emulator is used instead; choose one to continue.",
            ),
            ReadinessFreshness::Current,
        );
        let held = summary.held_choice.clone().expect("held");
        assert!(held.saved_default);
        assert_eq!(
            held.fixes,
            vec![(ReadinessAction::SetUpEmulator, "Fix DuckStation".to_owned())]
        );
        assert_eq!(held.unfixable, None);
        // For a person: no folder, no "is blocked", no "pick the one you like".
        assert_eq!(
            held.line,
            "DuckStation, your choice for this system, can't be found. No other emulator is used instead."
        );
        assert_eq!(short_words(&summary), Some(HELD_EXPLANATION_NO_ONCE));
        assert!(summary.headline.contains("saved emulator choice"));
        let (labels, action) = click_card_button(&summary, "Fix DuckStation");
        assert_eq!(action, Some(ReadinessAction::SetUpEmulator), "{labels:?}");

        let core = project(
            &held_by(
                "The emulator in your saved emulator default for this game (RetroArch core mednafen_psx (native, user)) is blocked. No other emulator is used instead; choose one to continue.",
            ),
            ReadinessFreshness::Current,
        );
        let core = core.held_choice.expect("held");
        assert_eq!(
            core.fixes,
            vec![(ReadinessAction::SetUpEmulator, "Fix RetroArch".to_owned())]
        );
        assert_eq!(
            core.line,
            "RetroArch, your choice for this game, can't be started. No other emulator is used instead."
        );

        let unreadable = project(
            &held_by("Saved emulator choices cannot be read, so none is used: broken file"),
            ReadinessFreshness::Current,
        );
        let held = unreadable.held_choice.expect("held");
        assert!(held.fixes.is_empty());
        assert_eq!(held.unfixable.as_deref(), Some(SAVED_CHOICES_UNREADABLE));
    }

    /// Owner 2026-12-22: a game whose chosen emulator can't start it is
    /// held, never handed to another emulator by itself. Its card says why
    /// and offers Fix (the chosen copy's own fixes), "Play once using …"
    /// (the other startable route, nothing saved) and Choose another
    /// emulator; Play stays inert.
    #[test]
    fn a_held_chosen_emulator_card_offers_fix_play_once_and_choose_another() {
        use crate::emulator_setup::chosen_copy;
        let sentence = chosen_copy::sentence(
            "DuckStation",
            &archivefs_core::emulator_install_choice::ChosenCopyProblem::Gone,
            Some("/apps/DuckStation.AppImage"),
        );
        let mut chosen = candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::ProfileIneligible,
                sentence.clone(),
            )],
            vec![],
            CandidatePreference::Undetermined,
            Some("/game.chd"),
        );
        chosen.target = LaunchTarget::Standalone {
            adapter_id: "duckstation",
            profile_id: "duckstation:chosen-copy-unusable".into(),
            profile_path: None,
        };
        let mut stand_in = candidate(
            LaunchReadiness::ReadyWithWarnings,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![LaunchWarning::new(
                LaunchWarningKind::PreferredLaunchChoiceUnavailable,
                sentence.clone(),
            )],
            CandidatePreference::Undetermined,
            Some("/game.chd"),
        );
        stand_in.target = LaunchTarget::Standalone {
            adapter_id: "pcsx2",
            profile_id: "pcsx2:stand-in".into(),
            profile_path: None,
        };
        let input = plan(vec![chosen, stand_in]);
        // No launch request can be built for the stand-in here (no PCSX2 is
        // set up in this fixture): no "Play once", never one that fails.
        let without = project(&input, ReadinessFreshness::Current);
        assert_eq!(without.headline, HELD_HEADLINE);
        assert_eq!(
            without
                .held_choice
                .as_ref()
                .map(|held| held.play_once.clone()),
            Some(None)
        );
        let (labels, _) = click_card_button(&without, "Play once using PCSX2");
        assert!(
            !labels.iter().any(|label| label.starts_with("Play once")),
            "{labels:?}"
        );
        // Where it can be built (the Launch page's "Use once" gate): offered.
        let summary = project_gated(&input, ReadinessFreshness::Current, &|_| true);
        assert_eq!(summary.headline, HELD_HEADLINE);
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::ChooseEmulator)
        );
        let held = summary.held_choice.clone().expect("held card");
        assert_eq!(
            held.line,
            chosen_copy::held_sentence("DuckStation", &sentence)
        );
        assert_eq!(
            held.play_once.as_ref().map(|(label, _)| label.as_str()),
            Some("Play once using PCSX2")
        );
        // Only the held card speaks: no finding repeats a fix.
        assert!(summary.findings.is_empty(), "{:?}", summary.findings);
        let (labels, action) = click_card_button(&summary, "Play once using PCSX2");
        assert_eq!(action, Some(ReadinessAction::PlayOnceInstead), "{labels:?}");
        let (labels, action) = click_card_button(&summary, CHOOSE_ANOTHER_EMULATOR);
        assert_eq!(action, Some(ReadinessAction::ChooseEmulator), "{labels:?}");
        let (labels, action) = click_card_button(&summary, "Fix DuckStation");
        assert_eq!(action, Some(ReadinessAction::SetUpEmulator), "{labels:?}");
        let (labels, action) = click_card_button(&summary, "Look again");
        assert_eq!(
            action,
            Some(ReadinessAction::RecheckReadiness),
            "{labels:?}"
        );
        let (_, action) = click_card_button(&summary, "Play");
        assert_eq!(action, None, "Play stays inert");
        // Nothing reads the stand-in as Play's route.
        let LaunchReadinessInput::Plan { plan, .. } = &input else {
            unreachable!()
        };
        assert!(selected_candidate(plan).is_none());
        // The one-time choice names the stand-in, for this game only.
        let once = play_once_choice(plan, &|_| true).expect("one-time choice");
        assert_eq!(once.option_id, "standalone/pcsx2/pcsx2:stand-in");
        assert_eq!(once.game_key, "SLUS-00000");
        // A Play once that could not start falls back to the Launch page,
        // as Play does.
        assert_eq!(
            crate::gui_v2::native_workflows::route_for_action(ReadinessAction::PlayOnceInstead, 7),
            Some(crate::gui_v2::routes::Route::Task {
                section: crate::gui_v2::routes::Section::Launch,
                game: 7,
            })
        );
    }

    #[test]
    fn blocked_card_keeps_play_visible_but_inert_and_routes_the_fix() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![LaunchBlocker {
                    kind: LaunchBlockerKind::NoInstallationCandidate,
                    detail: "no profile".into(),
                }],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        let (labels, play) = click_card_button(&summary, "Play");
        assert!(
            labels.iter().any(|label| label == "Play"),
            "Play stays visible"
        );
        assert_eq!(play, None, "a blocked game must not launch");
        let (_, fix) = click_card_button(&summary, "Set up emulator");
        assert_eq!(fix, Some(ReadinessAction::SetUpEmulator));
    }

    #[test]
    fn checking_card_shows_inert_play_and_no_other_action() {
        let summary = project(
            &LaunchReadinessInput::EvidenceNotLoaded,
            ReadinessFreshness::Current,
        );
        let (labels, play) = click_card_button(&summary, "Play");
        assert!(labels.iter().any(|label| label == "Play"));
        assert_eq!(play, None);
    }

    #[test]
    fn compact_ready_card_offers_one_enabled_play() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        let (labels, action) = click_compact_button(&summary, "Play");
        assert_eq!(labels.iter().filter(|label| *label == "Play").count(), 1);
        assert!(labels.iter().any(|label| label.ends_with("Ready to play")));
        assert_eq!(action, Some(ReadinessAction::Play));
    }

    /// #753 acceptance at 3e641d7c: Atari800 turned an irregular ATR down
    /// when Play was pressed, and the Library card went on saying "Ready
    /// with warning" with the firmware note, as for a playable disk.
    #[test]
    fn compact_card_of_a_game_refused_at_play_leads_with_the_refusal() {
        let warning = LaunchWarning::new(
            LaunchWarningKind::FirmwarePresentUnverified,
            "required firmware is present but its contents were not verified",
        );
        let mut summary = project(
            &plan(vec![candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::PresentUnverified,
                vec![],
                vec![warning],
                CandidatePreference::SoleEligible,
                Some("/game.atr"),
            )]),
            ReadinessFreshness::Current,
        );
        let before = compact(&summary, false);
        assert_eq!(before.badge, "Ready with warning");
        summary.attempt = Some(Attempt::CouldNotStart {
            cause: diagnosis::StartFailure::Refused,
            reason: "Atari800 was not started: Not a supported small ATR/XFD floppy envelope."
                .into(),
            technical: String::new(),
        });
        let view = compact(&summary, false);
        assert!(
            view.reason
                .starts_with("Atari800 could not be started: Not a supported"),
            "{}",
            view.reason
        );
        assert!(!view.reason.contains("firmware"), "{}", view.reason);
        assert_eq!(view.badge, "Needs attention");
        assert_eq!(view.tone, ReadinessPresentationState::Blocked);
        // Trying again is harmless: nothing starts unless the check passes.
        assert!(view.play_enabled);

        // A session that ran and then exited with an error is no refusal:
        // the card keeps its readiness (#753 acceptance at 151ae17a).
        summary.attempt = Some(Attempt::CouldNotStart {
            cause: diagnosis::StartFailure::Other,
            reason: "Atari800 failed: exit status: 1".into(),
            technical: "Atari800 failed: exit status: 1 · X Error of failed request: BadDrawable"
                .into(),
        });
        let ran = compact(&summary, false);
        assert_eq!(ran.badge, "Ready with warning");
        assert_eq!(ran.tone, ReadinessPresentationState::ReadyWithWarnings);
        assert!(ran.play_enabled);
    }

    #[test]
    fn compact_card_names_the_unverified_firmware_once_and_keeps_play() {
        let warning = LaunchWarning::new(
            LaunchWarningKind::FirmwarePresentUnverified,
            "Nothing needs doing: the system files are there. EmuWiz has not checked their contents, so if a game does not start, one of them may be the wrong version: kick34005.A500.",
        );
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::PresentUnverified,
                vec![],
                vec![warning],
                CandidatePreference::SoleEligible,
                Some("/game.adf"),
            )]),
            ReadinessFreshness::Current,
        );
        let unverified = summary
            .warnings
            .iter()
            .filter(|text| text.contains("not verified") || text.contains("not checked"))
            .count();
        assert_eq!(unverified, 1, "{:?}", summary.warnings);
        let view = compact(&summary, false);
        assert!(view.reason.contains("kick34005.A500"), "{}", view.reason);
        assert!(view.reason.starts_with("Nothing needs doing"));
        assert!(view.play_enabled);
    }

    #[test]
    fn compact_blocked_card_names_the_reason_and_routes_the_fix_not_play() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::Missing,
                vec![LaunchBlocker {
                    kind: LaunchBlockerKind::RequiredFirmwareMissing,
                    detail: "missing BIOS".into(),
                }],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        let (labels, play) = click_compact_button(&summary, "Play");
        assert!(
            labels.iter().any(|label| label == "Play"),
            "Play stays visible"
        );
        assert_eq!(play, None, "a blocked game must not launch");
        assert!(
            labels
                .iter()
                .any(|label| label.ends_with("Firmware needed"))
        );
        let finding = summary.findings.first().expect("a firmware finding");
        assert!(
            labels.iter().any(|label| label.starts_with(finding.title)),
            "the real reason is shown: {labels:?}"
        );
        let (_, fix) = click_compact_button(&summary, "Check BIOS / Firmware");
        assert_eq!(fix, Some(ReadinessAction::CheckFirmware));
    }

    #[test]
    fn compact_checking_card_keeps_play_off_until_the_checks_pass() {
        let summary = project(
            &LaunchReadinessInput::EvidenceNotLoaded,
            ReadinessFreshness::Current,
        );
        let (labels, play) = click_compact_button(&summary, "Play");
        assert!(labels.iter().any(|label| label.ends_with("Checking")));
        assert!(!labels.iter().any(|label| label.ends_with("Ready to play")));
        assert!(labels.iter().any(|label| label == PLAY_WAITS_FOR_CHECKS));
        assert!(labels.iter().any(|label| label == "Play"), "still visible");
        assert_eq!(play, None, "a click does nothing while checking");
    }

    #[test]
    fn a_check_that_failed_keeps_play_off_and_offers_recheck() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Ready,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Stale,
        );
        let view = compact(&summary, false);
        assert!(view.pending);
        assert!(!view.play_enabled);
        assert_eq!(view.fix, Some(ReadinessAction::RecheckReadiness));
        assert_ne!(view.badge, status_label(ReadinessPresentationState::Ready));
    }

    #[test]
    fn identity_waiting_on_the_checksum_is_not_shown_as_a_refusal() {
        let summary = project(
            &LaunchReadinessInput::IdentityUnknown(
                crate::launch_readiness_page::IdentityUnknownReason::NotConfirmed,
            ),
            ReadinessFreshness::Current,
        );
        assert_eq!(
            summary.status,
            ReadinessPresentationState::NeedsIdentityReview
        );
        let deferred = compact(&summary, true);
        assert_eq!(deferred.badge, "Not fully checked");
        assert!(deferred.play_enabled && deferred.pending);
        let running = compact_while_reading_whole_file(deferred.clone());
        assert!(!running.play_enabled && running.pending && running.spinner);
        assert_eq!(
            running.badge,
            status_label(ReadinessPresentationState::Checking)
        );
        assert_eq!(deferred.fix, Some(ReadinessAction::VerifyIdentity));
        // Once the checksum has run, the same answer is a current refusal.
        let current = compact(&summary, false);
        assert!(!current.play_enabled && !current.pending);
        assert_eq!(current.fix, Some(ReadinessAction::VerifyIdentity));
    }

    #[test]
    fn compact_card_points_to_game_details_for_further_problems() {
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::Missing,
                vec![
                    LaunchBlocker {
                        kind: LaunchBlockerKind::RequiredFirmwareMissing,
                        detail: "missing BIOS".into(),
                    },
                    LaunchBlocker {
                        kind: LaunchBlockerKind::NoInstallationCandidate,
                        detail: "no profile".into(),
                    },
                ],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.iso"),
            )]),
            ReadinessFreshness::Current,
        );
        let (labels, _) = click_compact_button(&summary, "Play");
        if summary.findings.len() > 1 {
            assert!(
                labels
                    .iter()
                    .any(|label| label.ends_with("Game details lists them all.")),
                "{labels:?}"
            );
        } else {
            assert!(!labels.iter().any(|label| label.contains("more to fix")));
        }
    }

    #[test]
    fn unknown_firmware_is_not_shown_as_a_status() {
        let summary = project(
            &LaunchReadinessInput::EvidenceNotLoaded,
            ReadinessFreshness::Current,
        );
        let (labels, _) = click_card_button(&summary, "Play");
        assert!(
            !labels
                .iter()
                .any(|label| label.contains("Firmware state unknown"))
        );
    }

    fn duckstation_input(
        authority: crate::emulator_setup::profile_resolution::DuckStationLaunchAuthority,
    ) -> LaunchReadinessInput {
        use archivefs_core::patch_manager::{
            DuckStationProfileDiscovery, DuckStationProfileDiscoveryRoots,
        };
        let mut input = plan(vec![candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.iso"),
        )]);
        if let LaunchReadinessInput::Plan { duckstation, .. } = &mut input {
            *duckstation = Some(crate::launch_readiness_page::DuckStationLaunchContext {
                multidisc: None,
                discovery: DuckStationProfileDiscovery {
                    profiles: Vec::new(),
                    complete: true,
                },
                roots: DuckStationProfileDiscoveryRoots {
                    home: PathBuf::from("/h"),
                    xdg_config_home: PathBuf::from("/h/.config"),
                    xdg_data_home: PathBuf::from("/h/.local/share"),
                    xdg_config_home_explicit: false,
                    explicit_configuration_roots: Vec::new(),
                    portable_configuration_roots: Vec::new(),
                    explicit_executables: Vec::new(),
                    known_version_outputs: Default::default(),
                    appimage_directory: None,
                    path_override: Some(Vec::new()),
                },
                firmware_evidence: Vec::new(),
                verified_ps1_serial: None,
                authority,
            });
        }
        input
    }

    #[test]
    fn a_gone_chosen_copy_is_said_in_launch_readiness_and_nothing_else_is_used() {
        use crate::emulator_setup::profile_resolution::{
            CHOSEN_GONE, DuckStationLaunchAuthority as A,
        };
        let summary = project(
            &duckstation_input(A::Refused {
                reason: CHOSEN_GONE.into(),
            }),
            ReadinessFreshness::Current,
        );
        let text = summary.warnings.join("\n");
        assert!(text.contains("you chose can't be found"), "{text}");
        assert!(
            text.contains("will not use any other installation"),
            "{text}"
        );
        assert!(!text.contains("fallback"), "{text}");
    }

    #[test]
    fn the_gone_chosen_copy_survives_the_two_warning_display_limit() {
        use crate::emulator_setup::profile_resolution::{
            CHOSEN_GONE, DuckStationLaunchAuthority as A,
        };
        let mut input = duckstation_input(A::Refused {
            reason: CHOSEN_GONE.into(),
        });
        if let LaunchReadinessInput::Plan { plan, .. } = &mut input {
            let candidate = plan.candidates.first_mut().expect("candidate");
            candidate.warnings = vec![
                LaunchWarning::new(
                    LaunchWarningKind::OptionalFirmwareMissing,
                    "First general warning.",
                ),
                LaunchWarning::new(
                    LaunchWarningKind::OptionalFirmwareMissing,
                    "Second general warning.",
                ),
                LaunchWarning::new(
                    LaunchWarningKind::OptionalFirmwareMissing,
                    "Third general warning.",
                ),
            ];
        }
        let summary = project(&input, ReadinessFreshness::Current);
        // Exactly what the summary draws: its first two warnings.
        let shown: Vec<&String> = summary.warnings.iter().take(2).collect();
        assert!(shown[0].contains("you chose can't be found"), "{shown:?}");
        let all = summary.warnings.join("\n");
        for general in ["First general", "Second general", "Third general"] {
            assert!(all.contains(general), "general warning kept: {all}");
        }
    }

    #[test]
    fn a_resolver_refusal_is_visible_in_launch_readiness() {
        use crate::emulator_setup::profile_resolution::DuckStationLaunchAuthority as A;
        let summary = project(
            &duckstation_input(A::Refused {
                reason: "Your forced DuckStation choice is unavailable.".into(),
            }),
            ReadinessFreshness::Current,
        );
        let text = summary.warnings.join("\n");
        assert!(
            text.contains("Your forced DuckStation choice is unavailable."),
            "{text}"
        );
        assert!(
            !text.contains("shared resolver") && !text.contains(" mode)"),
            "{text}"
        );
        assert!(
            text.contains("will not use any other installation"),
            "{text}"
        );
    }

    #[test]
    fn an_ordinary_resolver_selection_adds_no_launch_warning() {
        use crate::emulator_setup::profile_resolution::DuckStationLaunchAuthority as A;
        let summary = project(
            &duckstation_input(A::Authorised {
                executable: PathBuf::from("/apps/DuckStation.AppImage"),
                profile_root: PathBuf::from("/apps"),
                layout: archivefs_core::emulator_profile_resolver::ProfileLayout::Portable,
                mode: "AUTO",
                why: Vec::new(),
                notes: Vec::new(),
            }),
            ReadinessFreshness::Current,
        );
        assert!(summary.warnings.is_empty(), "{:?}", summary.warnings);
    }

    #[test]
    fn save_folder_warning_keeps_play_and_offers_retroarch_refresh() {
        let detail = format!(
            "In-game progress may fail to save. RetroArch's save-file folder /gone does not exist. {}",
            archivefs_core::launch::RETROARCH_RECHECK_HINT
        );
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::ReadyWithWarnings,
                FirmwareReadiness::NotRequired,
                vec![],
                vec![LaunchWarning::new(
                    archivefs_core::launch::LaunchWarningKind::RetroArchSaveDirectoryUnusable,
                    detail.clone(),
                )],
                CandidatePreference::SoleEligible,
                Some("/game.sfc"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(
            summary.status,
            ReadinessPresentationState::ReadyWithWarnings
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert!(summary.warnings.contains(&detail));
        assert!(offers_retroarch_refresh(&summary));
        let (_, refresh) = click_card_button(&summary, "Refresh RetroArch");
        assert_eq!(refresh, Some(ReadinessAction::RecheckReadiness));
    }

    #[test]
    fn zipped_save_blocker_states_the_reason_and_offers_recheck_not_play() {
        let reason = format!(
            "This game is inside a ZIP ... /gone does not exist ... {}",
            archivefs_core::launch::RETROARCH_RECHECK_HINT
        );
        let summary = project(
            &plan(vec![candidate(
                LaunchReadiness::Blocked,
                FirmwareReadiness::NotRequired,
                vec![LaunchBlocker::new(
                    LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe,
                    reason.clone(),
                )],
                vec![],
                CandidatePreference::SoleEligible,
                Some("/game.zip"),
            )]),
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.status, ReadinessPresentationState::Blocked);
        assert_eq!(summary.explanation, reason);
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        let (_, play) = click_card_button(&summary, "Play");
        assert_eq!(play, None, "a refused zipped game must not launch");
    }
}

#[cfg(test)]
mod dosbox_approval_tests {
    use super::*;
    #[test]
    fn local_dos_review_offers_play_without_claiming_verified_identity() {
        let summary = project(
            &LaunchReadinessInput::DosBoxReview,
            ReadinessFreshness::Current,
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert_eq!(summary.identity, IdentitySummary::NeedsReview);
        assert!(
            summary
                .explanation
                .contains("does not verify a game release")
        );
        assert!(compact(&summary, false).play_enabled);
    }
}

#[cfg(test)]
mod identity_reason_wording_tests {
    use super::*;

    fn summary(reason: IdentityUnknownReason) -> GameReadinessSummary {
        project(
            &LaunchReadinessInput::IdentityUnknown(reason),
            ReadinessFreshness::Current,
        )
    }

    #[test]
    fn system_not_chosen_offers_choose_system_not_identity_review() {
        let s = summary(IdentityUnknownReason::SystemNotChosen);
        assert_eq!(s.status, ReadinessPresentationState::NeedsSystem);
        assert_eq!(status_label(s.status), "System needed");
        assert_eq!(s.primary_action, Some(ReadinessAction::ChooseSystem));
        assert_eq!(action_label(ReadinessAction::ChooseSystem), "Choose system");
        assert!(s.headline.contains("Choose a system"));
        assert!(s.explanation.contains("optional"));
        assert_ne!(status_label(s.status), "Identity needs review");
    }

    #[test]
    fn unsupported_archive_says_so_and_never_identity_review() {
        let s = summary(IdentityUnknownReason::UnsupportedArchive);
        assert_ne!(status_label(s.status), "Identity needs review");
        assert!(s.headline.contains("archive format isn't supported"));
        assert!(s.explanation.contains("Extract"));
        assert!(s.explanation.contains("not what is stopping Play"));
        assert_eq!(s.primary_action, Some(ReadinessAction::RecheckReadiness));
        assert!(s.findings.is_empty());
        assert!(!s.explanation.contains("Review identity"));
    }

    #[test]
    fn unconfirmed_identity_offers_verify_identity() {
        let s = summary(IdentityUnknownReason::NotConfirmed);
        assert_eq!(s.status, ReadinessPresentationState::NeedsIdentityReview);
        assert_eq!(s.primary_action, Some(ReadinessAction::VerifyIdentity));
        assert_eq!(
            action_label(ReadinessAction::VerifyIdentity),
            "Verify identity"
        );
        assert!(s.explanation.contains("not what is stopping Play"));
    }

    #[test]
    fn conflicting_identity_keeps_review_identity() {
        let s = project(
            &LaunchReadinessInput::IdentityConflicting,
            ReadinessFreshness::Current,
        );
        assert_eq!(s.primary_action, Some(ReadinessAction::ReviewIdentity));
        // The badge names the launch step; the identity verdict is the page's.
        assert_eq!(status_label(s.status), "File check needed");
    }

    #[test]
    fn chooser_and_verify_actions_route_to_the_identity_screen() {
        use crate::gui_v2::native_workflows::route_for_action;
        for action in [
            ReadinessAction::ChooseSystem,
            ReadinessAction::VerifyIdentity,
        ] {
            assert_eq!(
                route_for_action(action, 7),
                Some(crate::gui_v2::routes::Route::ReviewIdentity(7))
            );
        }
    }

    #[test]
    fn the_arcade_setup_action_opens_the_arcade_check_page() {
        assert_eq!(
            crate::gui_v2::native_workflows::route_for_action(
                ReadinessAction::SetUpArcadeVerification,
                7
            ),
            Some(crate::gui_v2::routes::Route::PlatformCheck("Arcade".into()))
        );
    }

    #[test]
    fn launch_page_blockers_differ_per_reason() {
        use IdentityUnknownReason as R;
        let texts: Vec<_> = [R::SystemNotChosen, R::UnsupportedArchive, R::NotConfirmed]
            .iter()
            .map(|r| (r.blocker_text(), r.banner_title()))
            .collect();
        assert_ne!(texts[0], texts[1]);
        assert_ne!(texts[1], texts[2]);
        assert!(
            R::UnsupportedArchive
                .blocker_text()
                .contains("not supported")
        );
        for r in [R::SystemNotChosen, R::UnsupportedArchive, R::NotConfirmed] {
            assert!(
                !r.blocker_text()
                    .to_lowercase()
                    .contains("dat verification is required")
            );
        }
    }

    #[test]
    fn no_route_reasons_offer_only_a_recheck_never_a_dead_end_verify_identity_action() {
        use IdentityUnknownReason as R;
        for r in [
            R::NoIdentityCheck("Sharp X68000"),
            R::UnsupportedFormat("Atari 2600"),
            R::AmigaHardDisk,
            R::AmigaIpf,
        ] {
            let s = summary(r);
            assert_eq!(
                s.primary_action,
                Some(ReadinessAction::RecheckReadiness),
                "{r:?}"
            );
            assert!(!r.has_identity_screen());
            let text = format!("{} {}", s.headline, s.explanation);
            assert!(!text.contains("cannot tell which game"), "{text}");
            assert!(!text.contains("Extract the game"), "{text}");
            assert!(!text.contains("Verify identity"), "{text}");
            assert!(!text.contains("Nothing about your file"), "{text}");
            assert!(!text.contains("Choose system"), "{text}");
            assert!(
                text.contains("not caused by missing DAT verification"),
                "{text}"
            );
        }
        let s = summary(R::NoIdentityCheck("Sharp X68000"));
        assert!(s.headline.contains("no identity check for Sharp X68000"));
        assert!(
            s.explanation
                .contains("not caused by missing DAT verification")
        );
    }

    #[test]
    fn choose_system_and_verify_identity_actions_are_kept() {
        use IdentityUnknownReason as R;
        assert_eq!(
            summary(R::SystemNotChosen).primary_action,
            Some(ReadinessAction::ChooseSystem)
        );
        assert_eq!(
            summary(R::NotConfirmed).primary_action,
            Some(ReadinessAction::VerifyIdentity)
        );
        assert!(R::SystemNotChosen.has_identity_screen() && R::NotConfirmed.has_identity_screen());
    }

    #[test]
    fn amiga_reasons_reuse_the_amiga_readiness_wording() {
        use IdentityUnknownReason as R;
        assert!(
            R::AmigaHardDisk
                .blocker_text()
                .contains("private working copy")
        );
        assert!(R::AmigaIpf.blocker_text().contains("CAPS/SPS"));
    }

    #[test]
    fn new_reasons_never_enable_play_or_report_ready_like_the_old_ones() {
        use IdentityUnknownReason as R;
        for r in [
            R::SystemNotChosen,
            R::UnsupportedArchive,
            R::NotConfirmed,
            R::NoIdentityCheck("MSX"),
            R::UnsupportedFormat("Atari 2600"),
            R::AmigaHardDisk,
            R::AmigaIpf,
        ] {
            let s = summary(r);
            assert!(!compact(&s, false).play_enabled, "{r:?}");
            assert_ne!(s.primary_action, Some(ReadinessAction::Play), "{r:?}");
            assert!(
                !matches!(
                    s.status,
                    ReadinessPresentationState::Ready
                        | ReadinessPresentationState::ReadyWithWarnings
                ),
                "{r:?}"
            );
        }
    }
}

#[cfg(test)]
mod drive_away_tests {
    use super::*;

    fn with_status(status: ReadinessPresentationState) -> GameReadinessSummary {
        base(
            status,
            "headline",
            "The game is not here.",
            IdentitySummary::NeedsReview,
            SourceSummary::RecheckNeeded,
            FirmwareSummary::Unknown,
            None,
            Some(ReadinessAction::RecheckReadiness),
        )
    }

    fn unavailable() -> GameReadinessSummary {
        with_status(ReadinessPresentationState::NotAvailable)
    }

    #[test]
    fn a_game_whose_drive_is_away_names_its_folder_and_offers_the_folder_list() {
        let mut summary = unavailable();
        name_the_drive(&mut summary, Path::new("/media/games/PS2/a.iso"), false);
        assert!(summary.explanation.contains("/media/games/PS2"));
        assert!(summary.explanation.contains("is not connected"));
        let finding = summary.findings.last().unwrap();
        assert_eq!(finding.fix, Some(ReadinessAction::OpenGameFolders));
    }

    #[test]
    fn a_drive_that_is_connected_but_not_answering_is_worded_differently() {
        let mut summary = unavailable();
        name_the_drive(&mut summary, Path::new("/media/games/PS2/a.iso"), true);
        assert!(summary.explanation.contains("not answering"));
        assert!(!summary.explanation.contains("is not connected"));
    }

    #[test]
    fn other_states_are_left_alone() {
        let mut summary = with_status(ReadinessPresentationState::NeedsSystem);
        let before = summary.explanation.clone();
        name_the_drive(&mut summary, Path::new("/x/a.iso"), false);
        assert_eq!(summary.explanation, before);
        assert!(summary.findings.is_empty());
    }
}

/// The held-choice card answers `ProgramNamedTwice` with MAME's two buttons
/// and changes MAME's program. That is right only while MAME is the one
/// emulator that raises the warning: another emulator that starts to raise it
/// must carry its own name here first, so this fails until it does.
#[cfg(test)]
mod program_named_twice_is_mames {
    #[test]
    fn only_the_mame_arcade_refinement_raises_it() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut raisers = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && std::fs::read_to_string(&path)
                        .unwrap()
                        .contains(concat!("LaunchWarningKind::ProgramNamed", "Twice,"))
                {
                    raisers.push(path.strip_prefix(&root).unwrap().to_path_buf());
                }
            }
        }
        assert_eq!(
            raisers,
            [std::path::PathBuf::from(
                "emulator_setup/readiness_input.rs"
            )],
            "a new raiser of ProgramNamedTwice must carry its emulator to the card"
        );
    }
}
