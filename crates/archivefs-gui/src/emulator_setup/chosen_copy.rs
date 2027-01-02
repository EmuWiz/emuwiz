//! When the installation the player chose for an emulator cannot be used,
//! Play refuses to start a different copy of that emulator (which may keep
//! other saves and settings) and says why in one plain sentence, on that
//! emulator's own entry. Other emulators wait for the player's choice only
//! when the chosen emulator would have been the game's automatic route with
//! a working copy; a game another emulator already plays keeps playing.
//!
//! Owner rule (2026-12-22): never switch away from the chosen emulator by
//! itself. A held game's card explains why and offers Fix <emulator>,
//! "Play once using <other route>" (nothing saved) and Choose another
//! emulator (the Launch page's own choice controls).

use std::path::{Path, PathBuf};

use archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport;
use archivefs_core::emulator_install_choice::{ChosenCopyProblem, FlatpakStart};
use archivefs_core::launch::{
    CandidatePreference, CanonicalIdentityStatus, FirmwareReadiness, LaunchBlockerKind,
    LaunchCandidate, LaunchContentRef, LaunchPlan, LaunchReadiness, LaunchTarget,
    RememberedPreference, StandaloneProfileInput,
};

/// How an emulator's finders follow the saved choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// `prefer_chosen_installation`: a program or a Flatpak.
    Installation,
    /// `prefer_chosen`: a program only
    /// (`emulator_install_choice::PROGRAM_CHOICE_EMULATORS`).
    Program,
}

/// One emulator whose finders keep only the chosen copy, so a chosen copy
/// that cannot be used leaves Play nothing to start for it.
#[derive(Clone, Copy, Debug)]
struct Choosable {
    /// The launch adapter's id.
    adapter_id: &'static str,
    /// The id the choice is saved under (and the finder asks with).
    choice_id: &'static str,
    display_name: &'static str,
    rule: Rule,
}

const fn choosable(
    adapter_id: &'static str,
    choice_id: &'static str,
    display_name: &'static str,
    rule: Rule,
) -> Choosable {
    Choosable {
        adapter_id,
        choice_id,
        display_name,
        rule,
    }
}

/// Every emulator whose finders honour a saved choice: Play refuses for each
/// of them, and this page explains each refusal the same way.
const CHOOSABLE: &[Choosable] = &[
    choosable("pcsx2", "PCSX2", "PCSX2", Rule::Installation),
    choosable(
        "duckstation",
        "DuckStation",
        "DuckStation",
        Rule::Installation,
    ),
    choosable("ppsspp", "PPSSPP", "PPSSPP", Rule::Installation),
    choosable("rpcs3", "RPCS3", "RPCS3", Rule::Installation),
    choosable("melonds", "melonDS", "melonDS", Rule::Installation),
    choosable("cemu", "Cemu", "Cemu", Rule::Installation),
    choosable("dolphin", "Dolphin", "Dolphin", Rule::Installation),
    choosable("amiberry", "Amiberry", "Amiberry", Rule::Program),
    choosable("atari800", "Atari800", "Atari800", Rule::Program),
    choosable("beebjit", "beebjit", "beebjit", Rule::Program),
    choosable("caprice32", "Caprice32", "Caprice32", Rule::Program),
    choosable("azahar", "Azahar", "Azahar", Rule::Program),
    choosable("desmume", "DeSmuME", "DeSmuME", Rule::Program),
    choosable("fsuae", "FS-UAE", "FS-UAE", Rule::Program),
    choosable("flycast", "Flycast", "Flycast", Rule::Program),
    choosable("hatari", "Hatari", "Hatari", Rule::Program),
    choosable("mesen", "Mesen", "Mesen", Rule::Program),
    choosable("mgba", "mGBA", "mGBA", Rule::Program),
    choosable("openmsx", "openMSX", "openMSX", Rule::Program),
    choosable("rmg", "RMG", "RMG", Rule::Program),
    choosable("sameboy", "SameBoy", "SameBoy", Rule::Program),
    choosable("shadps4", "shadPS4", "shadPS4", Rule::Program),
    choosable("snes9x", "Snes9x", "Snes9x", Rule::Program),
    choosable("stella", "Stella", "Stella", Rule::Program),
    choosable("vice", "VICE", "VICE", Rule::Program),
    choosable("vita3k", "Vita3K", "Vita3K", Rule::Program),
    choosable("xemu", "xemu", "xemu", Rule::Program),
];

/// One emulator whose chosen copy explains why Play has nothing of it to
/// start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Unusable {
    pub(crate) adapter_id: &'static str,
    pub(crate) sentence: String,
    /// The id the choice is saved under.
    pub(crate) choice_id: &'static str,
    pub(crate) display_name: &'static str,
    pub(crate) problem: Option<ChosenCopyProblem>,
    /// The chosen copy as the player would recognise it: its path, or "the
    /// Flatpak <id>".
    pub(crate) chosen: Option<String>,
}

/// The chosen copy of `choice_id`, as the player would recognise it: the
/// program's path, or the Flatpak's id. Reads the saved choices, so it is
/// never called from a test.
#[must_use]
pub(crate) fn chosen_copy_named(choice_id: &str) -> Option<String> {
    use archivefs_core::emulator_install_choice::Choice;
    Some(
        match archivefs_core::emulator_install_choice::get(choice_id)? {
            Choice::Path { path } => path.display().to_string(),
            Choice::Flatpak { app_id } => format!("the Flatpak {app_id}"),
        },
    )
}

/// Every other installed copy of the emulator saved under `choice_id`: for
/// a chosen Flatpak Play can't start yet, the programs its finder finds; for
/// a chosen program that has gone, the AppImage an update renamed beside it
/// and the other programs its finder finds. Sorted, without duplicates.
/// Reads the real installations, so it is never called from a test.
#[must_use]
pub(crate) fn other_copies(choice_id: &str) -> Vec<PathBuf> {
    other_copies_for(
        choice_id,
        archivefs_core::emulator_install_choice::get(choice_id),
    )
}

/// [`other_copies`] for a choice already taken from memory (a worker is
/// handed it).
#[must_use]
pub(crate) fn other_copies_for(
    choice_id: &str,
    choice: Option<archivefs_core::emulator_install_choice::Choice>,
) -> Vec<PathBuf> {
    use archivefs_core::emulator_install_choice::{self as choices, Choice};
    let mut found = match choice {
        None => return Vec::new(),
        Some(Choice::Flatpak { .. }) => choices::other_programs(choice_id),
        Some(Choice::Path { path }) => {
            let mut found: Vec<PathBuf> = choices::renamed_appimage(&path).into_iter().collect();
            found.extend(choices::other_programs(choice_id));
            found
        }
    };
    found.sort();
    found.dedup();
    found
}

/// The one other installed copy "Use … instead" offers ([`other_copies`]).
/// `None` when there is none or more than one (the player then chooses in
/// Emulator Setup). Reads the real installations, so it is never called
/// from a test.
#[must_use]
pub(crate) fn other_copy(choice_id: &str) -> Option<PathBuf> {
    match other_copies(choice_id).as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    }
}

/// The copy "Use … instead" may save when pressed: the copy found now, only
/// when it is the very copy the button showed. `None` (save nothing) when
/// the copies changed since the card was drawn.
#[must_use]
pub(crate) fn confirm_other_copy(
    shown: Option<&Path>,
    found_now: Option<PathBuf>,
) -> Option<PathBuf> {
    found_now.filter(|found| shown == Some(found.as_path()))
}

/// What the card says when the copies changed between drawing the button
/// and pressing it.
pub(crate) const COPIES_CHANGED: &str = "The copies changed; look again.";

/// How the refusal of a chosen Flatpak that can't be started yet begins.
const FLATPAK_NOT_STARTABLE: &str = "You chose the Flatpak version of ";
const CANT_START_YET: &str = ", which EmuWiz can't start yet.";
const OTHER_COPY_AT: &str = " Your other copy is at ";
/// Ends the refusal of a chosen Flatpak that can't be started yet when no
/// other copy of that emulator is installed: nothing in EmuWiz helps.
const NO_OTHER_COPY: &str = " No other copy of ";

/// The refusal of a chosen Flatpak that can't be started yet, with no other
/// copy of that emulator installed.
#[must_use]
pub(crate) fn flatpak_without_other_copy(display_name: &str) -> String {
    format!(
        "{FLATPAK_NOT_STARTABLE}{display_name}{CANT_START_YET}{NO_OTHER_COPY}{display_name} is installed."
    )
}
const GONE_START: &str = "The copy of ";

/// The sentence shown wherever Play's refusal is shown. `chosen` names the
/// chosen copy (its path, or its Flatpak) when it is known; for a chosen
/// Flatpak that can't be started yet it is the other installed copy.
#[must_use]
pub(crate) fn sentence(
    display_name: &str,
    problem: &ChosenCopyProblem,
    chosen: Option<&str>,
) -> String {
    match problem {
        ChosenCopyProblem::FlatpakNotStartable => match chosen {
            Some(other) => format!(
                "{FLATPAK_NOT_STARTABLE}{display_name}{CANT_START_YET}{OTHER_COPY_AT}{other}."
            ),
            None => format!(
                "{FLATPAK_NOT_STARTABLE}{display_name}{CANT_START_YET} Open Emulator Setup to choose another copy."
            ),
        },
        ChosenCopyProblem::Gone => match chosen {
            Some(chosen) => format!(
                "{GONE_START}{display_name} you chose can't be found: EmuWiz looked for {chosen} and it isn't there. If it's on a drive that isn't connected, connect it and press Look again. Or press Fix {display_name} to pick another copy."
            ),
            None => format!(
                "{GONE_START}{display_name} you chose can't be found. If it's on a drive that isn't connected, connect it and press Look again. Or press Fix {display_name} to pick another copy."
            ),
        },
        ChosenCopyProblem::NotReady => format!(
            "{GONE_START}{display_name} you chose isn't ready to play yet (a copy that has never been opened has no settings folder). Open it once on its own, or open Emulator Setup to choose another copy."
        ),
        ChosenCopyProblem::PlaceUnavailable { folder } => format!(
            "{GONE_START}{display_name} you chose is in {}, which isn't available. Connect that drive and press Look again, or press Fix {display_name} to pick another copy.",
            folder.display()
        ),
        ChosenCopyProblem::ChoicesUnreadable { kept_copy } => {
            archivefs_core::emulator_install_choice::choices_unreadable_sentence(
                display_name,
                kept_copy,
            )
        }
    }
}

/// [`sentence`] for the Emulator Setup page itself, where "open Emulator Setup"
/// would send the player to the page they are already on. The next step is
/// said where the buttons are: Look again on the same card.
#[must_use]
pub(crate) fn sentence_here(
    display_name: &str,
    problem: &ChosenCopyProblem,
    chosen: Option<&str>,
) -> String {
    sentence(display_name, problem, chosen)
        .replace(
            "Open it once on its own, or open Emulator Setup to choose another copy.",
            "Open it once on its own, then press Look again on this card.",
        )
        .replace(
            "Open Emulator Setup to choose another copy.",
            "Press Look again on this card to check for another copy.",
        )
}

/// [`sentence`] for a chosen copy that has gone, naming the one other copy
/// "Use … instead" offers (an AppImage an update renamed, say).
#[must_use]
pub(crate) fn gone_with_other_copy(
    display_name: &str,
    chosen: Option<&str>,
    other: &Path,
) -> String {
    format!(
        "{}{OTHER_COPY_AT}{}.",
        sentence(display_name, &ChosenCopyProblem::Gone, chosen),
        other.display()
    )
}

/// The question text when more than one xemu is there and none is chosen.
pub(crate) const XEMU_ASK_START: &str = "there is more than one xemu here";
const ONCE_PROGRAM_AT: &str = " You can play once with the xemu at ";
const ONCE_FLATPAK: &str = " You can play once with the xemu Flatpak.";
const ONCE_SEVERAL: &str =
    " More than one other xemu was found; open Emulator Setup to choose which one.";

/// What the card says about playing once with another xemu: the one other
/// that can start, with its drive named when it differs, or where to go when
/// there are several. Empty when there is none.
#[must_use]
pub(crate) fn xemu_once_sentence(
    others: &[archivefs_core::patch_manager::XemuOnce],
    chosen_flatpak: bool,
) -> String {
    use archivefs_core::patch_manager::XemuOnce;
    match others {
        [] => String::new(),
        [XemuOnce::Program(path)] => format!(
            "{ONCE_PROGRAM_AT}{}.{}",
            path.display(),
            if chosen_flatpak {
                " It uses xemu's own drive and saves, not the Flatpak's."
            } else {
                ""
            }
        ),
        [XemuOnce::Flatpak] => format!("{ONCE_FLATPAK} It uses the Flatpak's own drive and saves."),
        _ => ONCE_SEVERAL.to_owned(),
    }
}

/// The one-time xemu a refusal's text offers, and the button's label.
#[must_use]
pub(crate) fn xemu_once_from(
    detail: &str,
) -> Option<(archivefs_core::patch_manager::XemuOnce, String)> {
    use archivefs_core::patch_manager::XemuOnce;
    if let Some((_, rest)) = detail.split_once(ONCE_PROGRAM_AT) {
        let path = rest.split(". It uses ").next().unwrap_or(rest);
        let path = path.strip_suffix('.').unwrap_or(path);
        let note = if rest.contains("not the Flatpak's") {
            " (its own drive and saves, not the Flatpak's)"
        } else {
            ""
        };
        return Some((
            XemuOnce::Program(PathBuf::from(path)),
            format!("Play once using xemu at {path}{note}"),
        ));
    }
    detail.contains(ONCE_FLATPAK).then(|| {
        (
            XemuOnce::Flatpak,
            "Play once using the xemu Flatpak (its own drive and saves)".to_owned(),
        )
    })
}

/// Whether a blocker's text is one of these refusals.
#[must_use]
pub(crate) fn is_refusal(detail: &str) -> bool {
    detail.starts_with(XEMU_ASK_START)
        || (detail.starts_with(GONE_START) && detail.contains(" you chose "))
        || flatpak_not_startable(detail).is_some()
}

/// The emulator a refusal names.
fn refusal_entry(detail: &str) -> Option<&'static Choosable> {
    let display_name = match detail.strip_prefix(FLATPAK_NOT_STARTABLE) {
        Some(rest) => rest.split_once(CANT_START_YET)?.0,
        None => {
            detail
                .strip_prefix(GONE_START)?
                .split_once(" you chose ")?
                .0
        }
    };
    CHOOSABLE
        .iter()
        .find(|entry| entry.display_name == display_name)
}

/// For a refusal that names one other installed copy (a chosen Flatpak
/// that can't be started yet, or a chosen program that has gone): the id
/// the emulator's choice is saved under and that copy.
#[must_use]
pub(crate) fn offered_copy(detail: &str) -> Option<(&'static str, PathBuf)> {
    let entry = refusal_entry(detail)?;
    let (_, other) = detail.rsplit_once(OTHER_COPY_AT)?;
    // The path ends where the "Play once" words begin (they follow it).
    let other = [ONCE_PROGRAM_AT, ONCE_FLATPAK, ONCE_SEVERAL]
        .iter()
        .filter_map(|marker| other.find(marker))
        .min()
        .map_or(other, |end| &other[..end]);
    let other = other
        .trim_end()
        .strip_suffix('.')
        .unwrap_or(other.trim_end());
    (!other.is_empty()).then(|| (entry.choice_id, PathBuf::from(other)))
}

/// [`offered_copy`] with the label of its one button
/// ("Use mGBA at /usr/bin/mgba-qt instead").
#[must_use]
pub(crate) fn use_other_copy(detail: &str) -> Option<(&'static str, String)> {
    let entry = refusal_entry(detail)?;
    let (choice_id, other) = offered_copy(detail)?;
    Some((
        choice_id,
        format!("Use {} at {} instead", entry.display_name, other.display()),
    ))
}

/// For the refusal of a chosen Flatpak that can't be started yet: the id
/// the emulator's choice is saved under and, when there is one other
/// installed copy, the label of the one button that switches to it
/// ("Use mGBA at /usr/bin/mgba-qt instead").
#[must_use]
pub(crate) fn flatpak_not_startable(detail: &str) -> Option<(&'static str, Option<String>)> {
    if !detail.starts_with(FLATPAK_NOT_STARTABLE) {
        return None;
    }
    let entry = refusal_entry(detail)?;
    Some((
        entry.choice_id,
        use_other_copy(detail).map(|(_, label)| label),
    ))
}

/// The end of the profile id of the entry [`add_missing_entries`] adds.
const UNUSABLE_ENTRY: &str = ":chosen-copy-unusable";
const NOT_USED_START: &str = "Your chosen ";
const NOT_USED_MIDDLE: &str = " isn't used for these games yet; ";
const NOT_USED_END: &str = " plays them.";

/// Whether a blocker's text is [`not_used_sentence`].
fn is_not_used_text(detail: &str) -> bool {
    detail.starts_with(NOT_USED_START) && detail.contains(NOT_USED_MIDDLE)
}

const NOT_READY: &str = " you chose isn't ready to play yet";

/// Gives [`not_used_sentence`] or the "isn't ready to play yet" refusal the
/// emulator's own reason, in place of a guess ("never been opened"), so the
/// card can say what to do. Every other text stays as it is.
#[cfg(target_os = "linux")]
pub(crate) fn say_own_reason(detail: &mut String, reason: &str) {
    if is_not_used_text(detail) && detail.ends_with(NOT_USED_END) {
        detail.push(' ');
        detail.push_str(reason);
    } else if is_not_ready(detail)
        && let Some(name) = refused_name(detail)
    {
        *detail = format!("{GONE_START}{name}{NOT_READY}: {reason}");
    }
}

/// The reason [`say_own_reason`] gave.
fn own_reason(detail: &str) -> Option<&str> {
    let reason = if is_not_used_text(detail) {
        detail.split_once(NOT_USED_END)?.1
    } else {
        let (_, after) = detail.strip_prefix(GONE_START)?.split_once(NOT_READY)?;
        after.strip_prefix(": ")?
    };
    let reason = reason.trim().trim_end_matches('.');
    (!reason.is_empty()).then_some(reason)
}

/// The name of the emulator a refusal is about.
#[must_use]
pub(crate) fn refused_name(detail: &str) -> Option<&'static str> {
    refusal_entry(detail).map(|entry| entry.display_name)
}

/// Whether a blocker's text is one this module set for a chosen copy: a
/// refusal, the "choices can't be read" sentence, or "isn't used for these
/// games yet".
#[must_use]
pub(crate) fn is_chosen_copy_text(detail: &str) -> bool {
    is_refusal(detail)
        || detail == MGBA_APPIMAGE_NOT_STARTABLE
        || is_not_used_text(detail)
        || is_choices_unreadable_text(detail)
}

/// Whether `detail` is the shared "saved choices can't be read" sentence
/// (`choices_unreadable_sentence`): no copy is known to be chosen at all.
#[must_use]
pub(crate) fn is_choices_unreadable_text(detail: &str) -> bool {
    detail.starts_with("EmuWiz could not ") && detail.contains(", so it will not guess which ")
}

/// Whether `candidate` is stopped by its emulator's chosen copy: it is the
/// entry [`add_missing_entries`] added, or [`explain`] gave one of its "not
/// eligible" blockers the chosen copy's sentence. Steps that run after
/// [`explain`] leave such a candidate's text alone and never make it the
/// automatic route in place of one that starts the game.
#[must_use]
pub(crate) fn stopped_by_chosen_copy(candidate: &LaunchCandidate) -> bool {
    matches!(&candidate.target, LaunchTarget::Standalone { profile_id, .. } if profile_id.ends_with(UNUSABLE_ENTRY))
        || candidate.blockers.iter().any(|blocker| {
            blocker.kind == LaunchBlockerKind::ProfileIneligible
                && is_chosen_copy_text(&blocker.detail)
        })
}

/// The id a copy of an emulator is saved under, from the profile id the
/// launch check names (`pcsx2-flatpak-user-…`) or, failing that, the name the
/// player knows it by. `None` for an emulator whose copy can't be chosen.
#[must_use]
pub(crate) fn choice_id_for(name: &str, profile: &str) -> Option<&'static str> {
    let adapter = profile
        .split(['-', ':'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    CHOOSABLE
        .iter()
        .find(|entry| !adapter.is_empty() && entry.adapter_id == adapter)
        .or_else(|| {
            CHOOSABLE
                .iter()
                .find(|entry| entry.display_name.eq_ignore_ascii_case(name))
        })
        .map(|entry| entry.choice_id)
}

/// The name the player knows the emulator saved under `adapter_id` by, for
/// an emulator whose finders honour a saved choice.
#[must_use]
pub(crate) fn display_name_of(adapter_id: &str) -> Option<&'static str> {
    CHOOSABLE
        .iter()
        .find(|entry| entry.adapter_id == adapter_id)
        .map(|entry| entry.display_name)
}

/// The game's own card, when another route plays the game while the chosen
/// copy stops its emulator: "RetroArch plays this game; your chosen Flycast
/// isn't ready: <reason>." `detail` is the chosen copy's text on that
/// emulator's entry.
#[must_use]
pub(crate) fn plays_instead_sentence(route: &str, display_name: &str, detail: &str) -> String {
    if is_not_used_text(detail) {
        // Picking a copy in Emulator Setup is not choosing that emulator for
        // a game or system. This copy has no set-up that starts this game, so
        // it can't be chosen for it either: never send the player there.
        let reason = own_reason(detail).map_or_else(String::new, |reason| format!(": {reason}"));
        return format!(
            "{route} plays this game. The {display_name} you picked in Emulator Setup can't start it yet{reason}."
        );
    }
    let reason = own_reason(detail).unwrap_or(detail.trim().trim_end_matches('.'));
    format!("{route} plays this game; your chosen {display_name} isn't ready: {reason}.")
}

/// Owner rule (2026-12-22): an installation choice alone, for an emulator
/// that is never this game's automatic route (the mGBA AppImage on GB, GBC
/// and GBA games RetroArch plays, opt-in Mesen on NES), holds nothing: those
/// games keep playing, and the card says "The mGBA you picked in Emulator
/// Setup can't start it yet" ([`plays_instead_sentence`]). Set this to `true` to hold
/// every game a chosen emulator is offered for instead.
pub(crate) const INSTALLATION_CHOICE_ALONE_HOLDS: bool = false;

/// The chosen mGBA is an AppImage, which Play can't start yet (Play's mGBA
/// pairs only a program named `mgba` on `PATH` with its settings folder).
/// Nothing in Emulator Setup makes that copy usable, so no Fix is offered.
pub(crate) const MGBA_APPIMAGE_NOT_STARTABLE: &str = "EmuWiz can't start this mGBA AppImage yet; install mGBA so it's on your PATH, or play with another emulator.";

/// The held game's card: "Your chosen Flycast can't start this game:
/// <reason>." `detail` is the chosen copy's text on that emulator's entry.
#[must_use]
pub(crate) fn held_sentence(display_name: &str, detail: &str) -> String {
    let reason = match own_reason(detail) {
        Some(reason) => reason,
        // "RetroArch plays them" is not so while the game is held.
        None if is_not_used_text(detail) => {
            return format!("Your chosen {display_name} can't start this game.");
        }
        None => detail.trim().trim_end_matches('.'),
    };
    format!("Your chosen {display_name} can't start this game: {reason}.")
}

/// For a chosen copy nothing can make usable (an mGBA AppImage, or a
/// chosen Flatpak EmuWiz can't start yet with no other copy installed): the
/// plain line shown instead of a Fix button that would lead nowhere.
#[must_use]
pub(crate) fn unfixable_line(detail: &str) -> Option<String> {
    if detail == MGBA_APPIMAGE_NOT_STARTABLE {
        return Some(MGBA_APPIMAGE_NOT_STARTABLE.to_owned());
    }
    // Only when there is really no other copy: with one, "Use … instead";
    // with several, Emulator Setup ("Fix <emulator>") to pick one.
    let (_, _) = flatpak_not_startable(detail)?;
    let name = refusal_entry(detail)?.display_name;
    if !detail.ends_with(&format!("{NO_OTHER_COPY}{name} is installed.")) {
        return None;
    }
    Some(format!(
        "EmuWiz can't start the Flatpak of {name} yet; install {name} another way, or play with another emulator."
    ))
}

/// Whether such a refusal is about a drive or folder that isn't available
/// (the choice is kept), rather than a copy that has gone.
#[must_use]
pub(crate) fn is_place_unavailable(detail: &str) -> bool {
    is_refusal(detail) && detail.contains(", which isn't available.")
}

/// Whether such a refusal is about a chosen copy that is there but cannot
/// be started yet.
#[must_use]
pub(crate) fn is_not_ready(detail: &str) -> bool {
    is_refusal(detail) && detail.contains(NOT_READY)
}

/// Whether the builder offers the emulator saved under `choice_id` for
/// `platform_id` at all (`launch_compatibility_for_platform`). Nothing is
/// looked up, and no other copy is searched for, for a system that
/// emulator doesn't play.
#[must_use]
pub(crate) fn offered_for(choice_id: &str, platform_id: &str) -> bool {
    let Some(entry) = CHOOSABLE.iter().find(|entry| entry.choice_id == choice_id) else {
        return false;
    };
    archivefs_core::launch::launch_compatibility_for_platform(platform_id)
        .is_some_and(|row| row.standalone_adapters.contains(&entry.adapter_id))
}

/// The emulators, among those offered in `profiles`, for which Play has no
/// usable settings folder because of the chosen copy. Worked out from this
/// search's own answer, never from an earlier one. `problem` is
/// `emulator_install_choice::chosen_copy_problem`, `chosen` is
/// [`chosen_copy_named`] and `other` is [`other_copies`] (an `Option` of one
/// copy works too); all take the id the
/// choice is saved under. `other` is asked only for a chosen Flatpak that
/// can't be started yet and for a chosen copy that has gone.
#[must_use]
pub(crate) fn unusable<Others: IntoIterator<Item = PathBuf>>(
    profiles: &[StandaloneProfileInput],
    problem: impl Fn(&str) -> Option<ChosenCopyProblem>,
    chosen: impl Fn(&str) -> Option<String>,
    other: impl Fn(&str) -> Others,
) -> Vec<Unusable> {
    // The one other copy "Use … instead" offers, or how many there are.
    let others = |choice_id: &str| {
        let mut found: Vec<PathBuf> = other(choice_id).into_iter().collect();
        found.sort();
        found.dedup();
        found
    };
    CHOOSABLE
        .iter()
        .filter(|entry| {
            !profiles
                .iter()
                .any(|profile| profile.adapter_id == entry.adapter_id && profile.eligible)
        })
        .filter_map(|entry| {
            let problem = problem(entry.choice_id)?;
            // A program that is there but not offered is only "not ready"
            // when this search looked for that emulator at all; some are
            // looked for only for certain games (WHDLoad, for example).
            if entry.rule == Rule::Program
                && problem == ChosenCopyProblem::NotReady
                && !profiles
                    .iter()
                    .any(|profile| profile.adapter_id == entry.adapter_id)
            {
                return None;
            }
            let chosen = chosen(entry.choice_id);
            let sentence = match problem {
                ChosenCopyProblem::FlatpakNotStartable => {
                    match others(entry.choice_id).as_slice() {
                        [] => flatpak_without_other_copy(entry.display_name),
                        [one] => sentence(
                            entry.display_name,
                            &problem,
                            Some(one.display().to_string().as_str()),
                        ),
                        // Several: Emulator Setup, to choose one of them.
                        _ => sentence(entry.display_name, &problem, None),
                    }
                }
                ChosenCopyProblem::Gone => match others(entry.choice_id).as_slice() {
                    [one] => gone_with_other_copy(entry.display_name, chosen.as_deref(), one),
                    _ => sentence(entry.display_name, &problem, chosen.as_deref()),
                },
                ChosenCopyProblem::NotReady
                    if entry.adapter_id == "mgba"
                        && chosen.as_deref().is_some_and(|chosen| {
                            chosen.to_ascii_lowercase().ends_with(".appimage")
                        }) =>
                {
                    MGBA_APPIMAGE_NOT_STARTABLE.to_owned()
                }
                _ => sentence(entry.display_name, &problem, chosen.as_deref()),
            };
            Some(Unusable {
                adapter_id: entry.adapter_id,
                sentence,
                choice_id: entry.choice_id,
                display_name: entry.display_name,
                problem: Some(problem),
                chosen,
            })
        })
        .collect()
}

/// What the window is told about the copy chosen for `choice_id` without
/// reading the disk: the facts a worker found ([`super::program_facts`]), or
/// `Checking` while it looks. The disk is read on the worker only.
pub(crate) fn copies_known(choice_id: &str, platform: &str) -> super::program_facts::Facts {
    use super::program_facts::{FactKind, ProgramFacts, Subject, facts, shared};
    use archivefs_core::emulator_install_choice as choices;
    let id = choice_id.to_owned();
    // Tests keep their choices per thread while the store is shared by the
    // whole process, so a test's facts are its own thread's.
    #[cfg(test)]
    let extra = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::thread::current().id().hash(&mut hasher);
        hasher.finish() | 1
    };
    #[cfg(not(test))]
    let extra = 0_u64;
    let ask = || {
        // The subject (which carries the choices' generation) is built BEFORE
        // the choices are read, on the asking thread, and the worker only
        // looks at the disk. A choice saved in between then lands under the
        // old key (harmless); read first, the old choice would be kept under
        // the new generation and the wrong copy judged until the next change.
        let subject = Subject::now(FactKind::Copies, choice_id, platform, 0, extra);
        let choice = choices::get(choice_id);
        let unreadable = choices::choices_unreadable();
        let id = id.clone();
        facts(shared(), &subject, move || ProgramFacts::Copies {
            chosen: choice.as_ref().and_then(|c| c.path().map(PathBuf::from)),
            problem: choices::chosen_copy_problem_for(&id, unreadable, choice.clone()),
            others: other_copies_for(&id, choice),
        })
    };
    settle(ask(), ask)
}

/// A test waits (at most 5 s) for the worker's answer; the window never
/// does. A test of the first moment (nothing known yet) asks it not to.
#[cfg(test)]
fn settle(
    mut answer: super::program_facts::Facts,
    ask: impl Fn() -> super::program_facts::Facts,
) -> super::program_facts::Facts {
    if FIRST_MOMENT.get() {
        return answer;
    }
    let started = std::time::Instant::now();
    while answer == super::program_facts::Facts::Checking
        && started.elapsed() < std::time::Duration::from_secs(5)
    {
        std::thread::sleep(std::time::Duration::from_millis(2));
        answer = ask();
    }
    answer
}

#[cfg(not(test))]
fn settle(
    answer: super::program_facts::Facts,
    _ask: impl Fn() -> super::program_facts::Facts,
) -> super::program_facts::Facts {
    answer
}

// Test switch, on this thread only: do not wait for the worker, so the first
// moment (nothing known yet) can be looked at.
#[cfg(test)]
thread_local! {
    pub(crate) static FIRST_MOMENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why a copy's facts are not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    Checking,
    NotAnswering,
    BrokeOff,
}

/// The entries for emulators whose chosen copy has not been looked at yet:
/// "still checking", which holds Play exactly where an unusable copy would,
/// so nothing starts on a guess. `ids` are the choice ids still being looked
/// at; one that already has a usable settings folder is left out.
#[must_use]
pub(crate) fn still_checking(
    profiles: &[StandaloneProfileInput],
    ids: &[(String, Wait)],
    chosen: impl Fn(&str) -> Option<String>,
) -> Vec<Unusable> {
    CHOOSABLE
        .iter()
        .filter(|entry| ids.iter().any(|(id, _)| id == entry.choice_id))
        .filter(|entry| {
            !profiles
                .iter()
                .any(|profile| profile.adapter_id == entry.adapter_id && profile.eligible)
        })
        .filter_map(|entry| {
            // Only a copy the player chose is waited for, except DuckStation:
            // what Play starts for it is worked out off the window, and until
            // that is known no other emulator may start in its place.
            let chosen = chosen(entry.choice_id);
            if chosen.is_none() && entry.choice_id != "DuckStation" {
                return None;
            }
            let wait = ids
                .iter()
                .find(|(id, _)| id == entry.choice_id)
                .map_or(Wait::Checking, |(_, wait)| *wait);
            let name = entry.display_name;
            let sentence = match (&chosen, wait) {
                (Some(chosen), Wait::Checking) => format!(
                    "EmuWiz is still checking the {name} you chose ({chosen}). Play waits until it has."
                ),
                (None, Wait::Checking) => {
                    format!("EmuWiz is still checking which {name} to use. Play waits until it has.")
                }
                (Some(chosen), Wait::NotAnswering) => format!(
                    "The drive with the {name} you chose ({chosen}) is not answering. Nothing starts by itself; you can fix it, play once with another emulator, or choose another."
                ),
                (None, Wait::NotAnswering) => format!(
                    "A drive that holds a {name} is not answering. Nothing starts by itself; you can fix it, play once with another emulator, or choose another."
                ),
                (Some(chosen), Wait::BrokeOff) => format!(
                    "EmuWiz could not look at the {name} you chose ({chosen}) just now. Nothing starts by itself; you can look again, play once with another emulator, or choose another."
                ),
                (None, Wait::BrokeOff) => format!(
                    "EmuWiz could not look for a {name} just now. Nothing starts by itself; you can look again, play once with another emulator, or choose another."
                ),
            };
            Some(Unusable {
                adapter_id: entry.adapter_id,
                sentence,
                choice_id: entry.choice_id,
                display_name: entry.display_name,
                problem: None,
                chosen,
            })
        })
        .collect()
}

/// Drops what is untrue for this game: a chosen Flatpak that Play starts for
/// floppy games only is no refusal on a floppy (ADF) game; Amiberry's own
/// check of the disk says why when it refuses one.
pub(crate) fn keep_true_for_content(found: &mut Vec<Unusable>, content: &LaunchContentRef) {
    let floppy = content
        .resolved_path
        .as_deref()
        .and_then(Path::extension)
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("adf"));
    if !floppy {
        return;
    }
    found.retain(|entry| {
        !(entry.problem == Some(ChosenCopyProblem::FlatpakNotStartable)
            && archivefs_core::emulator_install_choice::FLATPAK_NOT_STARTABLE
                .iter()
                .any(|(id, _, start)| {
                    *id == entry.choice_id && *start == FlatpakStart::FloppyGamesOnly
                }))
    });
}

/// Adds one ineligible entry for such an emulator when no settings folder
/// of it is offered at all, so the card names the reason instead of "no
/// emulator found".
pub(crate) fn add_missing_entries(profiles: &mut Vec<StandaloneProfileInput>, found: &[Unusable]) {
    for entry in found {
        if !profiles.iter().any(|p| p.adapter_id == entry.adapter_id) {
            profiles.push(StandaloneProfileInput {
                adapter_id: entry.adapter_id,
                profile_id: format!("{}{UNUSABLE_ENTRY}", entry.adapter_id),
                profile_path: None,
                eligible: false,
                firmware: FirmwareReadiness::NotRequired,
            });
        }
    }
}

/// Whether `adapter_id` would have been this game's automatic route had its
/// chosen copy been usable: the plan is built again from the same inputs
/// with one usable settings folder of it (a remembered folder of it stays
/// remembered), and that emulator gets the `SoleEligible` or `Remembered`
/// preference (Flycast on Dreamcast by `flycast::prefer_standalone`, as Play
/// does). Also when, with that usable copy, the emulator would be eligible
/// and Play would ask (no route automatic), while without it another route
/// becomes automatic (an unreviewed RetroArch core or the other DS emulator
/// left alone): that route would start the game without a word, so the
/// question is kept. A game another route leads anyway (a reviewed core)
/// is unchanged. Never for an opt-in emulator (Mesen, Amiberry for a floppy,
/// and the others `planning::opt_in_standalone` names), and never for a
/// system the builder doesn't offer it for. Pure: builds a plan in memory.
#[must_use]
pub(crate) fn would_lead(
    identity: &CanonicalIdentityStatus,
    content: &LaunchContentRef,
    profiles: &[StandaloneProfileInput],
    retroarch: &RetroArchEnvironmentReport,
    remembered: &[RememberedPreference],
    adapter_id: &'static str,
) -> bool {
    let profile_id = format!("{adapter_id}:chosen-copy-usable");
    let firmware = profiles
        .iter()
        .find(|profile| profile.adapter_id == adapter_id)
        .map_or(FirmwareReadiness::NotRequired, |profile| profile.firmware);
    let mut usable: Vec<StandaloneProfileInput> = profiles
        .iter()
        .filter(|profile| profile.adapter_id != adapter_id)
        .cloned()
        .collect();
    usable.push(StandaloneProfileInput {
        adapter_id,
        profile_id: profile_id.clone(),
        profile_path: None,
        eligible: true,
        firmware,
    });
    let remembered_today = remembered;
    let remembered: Vec<RememberedPreference> = remembered
        .iter()
        .map(|preference| {
            if preference.adapter_id == adapter_id {
                RememberedPreference {
                    adapter_id: preference.adapter_id.clone(),
                    profile_id: profile_id.clone(),
                }
            } else {
                preference.clone()
            }
        })
        .collect();
    // Dreamcast: an installed standalone Flycast is the automatic route
    // (Play's own promotion, run on both plans here too).
    let plan_of = |profiles: &[StandaloneProfileInput], remembered: &[RememberedPreference]| {
        let mut plan = archivefs_core::launch::build_launch_plan(
            identity, content, profiles, retroarch, remembered,
        );
        crate::launch_readiness_page::flycast::prefer_standalone(&mut plan, &[]);
        plan
    };
    let with_copy = plan_of(&usable, &remembered);
    let is_it = |candidate: &&LaunchCandidate| {
        matches!(&candidate.target, LaunchTarget::Standalone { adapter_id: found, .. } if *found == adapter_id)
            && !archivefs_core::launch::planning::opt_in_standalone(candidate)
    };
    // It would be the automatic route itself.
    let leads = with_copy.candidates.iter().filter(is_it).any(|candidate| {
        matches!(
            candidate.preference,
            CandidatePreference::SoleEligible | CandidatePreference::Remembered
        )
    });
    // Or Play would ask, this emulator being one of the answers, while
    // without it another route becomes automatic and would start the game
    // without a word (an unreviewed RetroArch core left alone): the
    // question is kept instead. A game where another route leads anyway
    // (a reviewed core) is not changed.
    leads
        || (automatic_route(&with_copy).is_none()
            && with_copy
                .candidates
                .iter()
                .filter(is_it)
                .any(|candidate| candidate.readiness != LaunchReadiness::Blocked)
            && automatic_route(&plan_of(profiles, remembered_today)).is_some())
}

/// The route Play starts by itself, if any: not blocked, and the only
/// eligible or the remembered one.
fn automatic_route(plan: &LaunchPlan) -> Option<&LaunchCandidate> {
    plan.candidates.iter().find(|candidate| {
        candidate.readiness != LaunchReadiness::Blocked
            && matches!(
                candidate.preference,
                CandidatePreference::SoleEligible | CandidatePreference::Remembered
            )
    })
}

/// Gives that emulator's "not eligible" refusals the reason, on its own
/// entry. Only when `leads` says the emulator would have been this game's
/// automatic route with a working copy ([`would_lead`]) does every other
/// option wait for the player's choice (a RetroArch core never becomes
/// automatic in its place). Otherwise the game keeps the route it has, and
/// a chosen program that is there but not used for this game says so.
///
/// [`would_lead`] sees the plan before Play's later checks (a zipped
/// cartridge only RetroArch opens, a disc header not read yet, missing
/// firmware, an emulator's own preflight). When one of those also stops
/// that emulator, a working copy would not have started the game either,
/// so nothing is held: the game keeps the route it has, and the emulator's
/// own entry shows both reasons. Unsure means not held.
pub(crate) fn explain(plan: &mut LaunchPlan, found: &[Unusable], leads: impl Fn(&str) -> bool) {
    explain_candidates(&mut plan.candidates, found);
    // Nothing makes a chosen mGBA AppImage usable yet, so it never holds a
    // game another route already starts by itself (the owner's RetroArch
    // for GB and GBA); where nothing else starts it, it holds as before. A
    // saved launch choice naming mGBA is kept by `launch_choice::apply`.
    let another_route_starts = automatic_route(plan).is_some();
    if let Some(entry) = found.iter().find(|entry| {
        (INSTALLATION_CHOICE_ALONE_HOLDS || leads(entry.adapter_id))
            && !(another_route_starts && entry.sentence == MGBA_APPIMAGE_NOT_STARTABLE)
            && only_the_chosen_copy_stops(plan, entry.adapter_id)
    }) {
        archivefs_core::launch::launch_choice::hold_for_new_choice(plan, &entry.sentence);
        return;
    }
    say_not_used(plan, found);
}

/// Whether some route of `adapter_id` is stopped by nothing but its unusable
/// chosen copy (its only blocker is "not eligible"), so a working copy would
/// have started the game.
fn only_the_chosen_copy_stops(plan: &LaunchPlan, adapter_id: &str) -> bool {
    plan.candidates.iter().any(|candidate| {
        matches!(&candidate.target, LaunchTarget::Standalone { adapter_id: found, .. } if *found == adapter_id)
            && candidate
                .blockers
                .iter()
                .all(|blocker| blocker.kind == LaunchBlockerKind::ProfileIneligible)
    })
}

/// [`explain`] for the candidates alone; returns the sentence used when one
/// of them was explained.
pub(crate) fn explain_candidates(
    candidates: &mut [LaunchCandidate],
    found: &[Unusable],
) -> Option<String> {
    let mut used = None;
    for candidate in candidates {
        let adapter_id: &'static str = match candidate.target {
            LaunchTarget::Standalone { adapter_id, .. } => adapter_id,
            LaunchTarget::RetroArchCore { .. } => continue,
        };
        let Some(entry) = found.iter().find(|entry| entry.adapter_id == adapter_id) else {
            continue;
        };
        for blocker in &mut candidate.blockers {
            if blocker.kind == LaunchBlockerKind::ProfileIneligible {
                blocker.detail.clone_from(&entry.sentence);
                used = Some(entry.sentence.clone());
            }
        }
    }
    used
}

/// The route that starts this game by itself, by the name the player knows.
fn route_name(candidate: &LaunchCandidate) -> String {
    match &candidate.target {
        LaunchTarget::RetroArchCore { .. } => "RetroArch".to_owned(),
        LaunchTarget::Standalone { adapter_id, .. } => CHOOSABLE
            .iter()
            .find(|entry| entry.adapter_id == *adapter_id)
            .map_or_else(
                || adapter_id.to_string(),
                |entry| entry.display_name.to_owned(),
            ),
    }
}

/// A chosen program that is there but has no settings folder Play may use
/// for this game, while another emulator starts it: its entry says it isn't
/// used for these games yet and which emulator plays them, instead of
/// "isn't ready to play yet".
fn say_not_used(plan: &mut LaunchPlan, found: &[Unusable]) {
    let Some(route) = plan
        .candidates
        .iter()
        .find(|candidate| {
            candidate.readiness != LaunchReadiness::Blocked
                && matches!(
                    candidate.preference,
                    CandidatePreference::SoleEligible | CandidatePreference::Remembered
                )
        })
        .map(route_name)
    else {
        return;
    };
    for entry in found {
        if entry.problem != Some(ChosenCopyProblem::NotReady) {
            continue;
        }
        let Some(chosen) = entry
            .chosen
            .as_deref()
            .filter(|chosen| !chosen.starts_with("the Flatpak "))
        else {
            continue;
        };
        let what = if chosen.to_ascii_lowercase().ends_with(".appimage") {
            "an AppImage"
        } else {
            chosen
        };
        let said = not_used_sentence(entry.display_name, what, &route);
        for candidate in &mut plan.candidates {
            if !matches!(&candidate.target, LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == entry.adapter_id)
            {
                continue;
            }
            for blocker in &mut candidate.blockers {
                if blocker.kind == LaunchBlockerKind::ProfileIneligible
                    && blocker.detail == entry.sentence
                {
                    blocker.detail.clone_from(&said);
                }
            }
        }
    }
}

/// "Your chosen mGBA (an AppImage) isn't used for these games yet;
/// RetroArch plays them."
#[must_use]
pub(crate) fn not_used_sentence(display_name: &str, what: &str, route: &str) -> String {
    format!("{NOT_USED_START}{display_name} ({what}){NOT_USED_MIDDLE}{route}{NOT_USED_END}")
}

/// Emulator Setup's line for a chosen copy that is there but that Play
/// doesn't use for that emulator's systems: "Play uses RetroArch for these
/// games; your chosen mGBA isn't used for them yet." The per-game card says
/// the same with [`not_used_sentence`].
#[must_use]
pub(crate) fn setup_not_used_sentence(display_name: &str) -> String {
    format!(
        "Play uses RetroArch for these games; your chosen {display_name} isn't used for them yet."
    )
}

/// For Emulator Setup: the [`setup_not_used_sentence`] when `choice` (a copy
/// that is there) is one Play doesn't start for `emulator_id`'s systems.
/// Only mGBA today. Play's mGBA pairs a program only with the settings
/// folder of its own kind (`patch_manager::mgba_local`): `~/.config/mgba`
/// goes with a program named `mgba` found on `PATH`, and a chosen program
/// anywhere else (an AppImage, say) has no folder Play may use, while a
/// chosen Flatpak can't be started yet. `on_path` says whether a program's
/// folder is on `PATH`. Pure: reads nothing.
#[must_use]
pub(crate) fn chosen_not_used_in_setup(
    emulator_id: &str,
    choice: &archivefs_core::emulator_install_choice::Choice,
    on_path: impl Fn(&Path) -> bool,
) -> Option<String> {
    use archivefs_core::emulator_install_choice::Choice;
    let entry = CHOOSABLE
        .iter()
        .find(|entry| entry.choice_id == emulator_id && entry.adapter_id == "mgba")?;
    let used = match choice {
        Choice::Flatpak { .. } => false,
        Choice::Path { path } => {
            path.file_name().is_some_and(|name| name == "mgba") && on_path(path)
        }
    };
    (!used).then(|| setup_not_used_sentence(entry.display_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mGBA chosen as an AppImage, a Flatpak, or a program off `PATH`:
    /// Emulator Setup says Play uses RetroArch for these games. The `mgba`
    /// on `PATH` (which Play pairs with `~/.config/mgba`) gets no line, and
    /// no other emulator does.
    #[test]
    fn a_chosen_mgba_play_does_not_use_is_named_in_emulator_setup() {
        use archivefs_core::emulator_install_choice::Choice;
        const SAID: &str =
            "Play uses RetroArch for these games; your chosen mGBA isn't used for them yet.";
        let on_path = |path: &Path| path.parent() == Some(Path::new("/usr/bin"));
        let appimage = Choice::Path {
            path: PathBuf::from("/home/player/Applications/mGBA/mGBA.AppImage"),
        };
        let flatpak = Choice::Flatpak {
            app_id: "io.mgba.mGBA".into(),
        };
        let off_path = Choice::Path {
            path: PathBuf::from("/opt/mgba/bin/mgba"),
        };
        let qt = Choice::Path {
            path: PathBuf::from("/usr/bin/mgba-qt"),
        };
        let native = Choice::Path {
            path: PathBuf::from("/usr/bin/mgba"),
        };
        for choice in [&appimage, &flatpak, &off_path, &qt] {
            assert_eq!(
                chosen_not_used_in_setup("mGBA", choice, on_path).as_deref(),
                Some(SAID),
                "{choice:?}"
            );
        }
        assert_eq!(chosen_not_used_in_setup("mGBA", &native, on_path), None);
        assert_eq!(chosen_not_used_in_setup("PCSX2", &appimage, on_path), None);
        assert_eq!(chosen_not_used_in_setup("Mesen", &appimage, on_path), None);
    }

    #[test]
    fn a_copy_not_yet_looked_at_holds_play_and_says_it_is_still_checking() {
        let ids = vec![("Cemu".to_owned(), Wait::Checking)];
        let chosen = |_: &str| Some("/apps/Cemu.AppImage".to_owned());
        let held = still_checking(&[input("cemu", false)], &ids, chosen);
        assert_eq!(held.len(), 1);
        assert!(held[0].sentence.contains("still checking the Cemu"));
        assert_eq!(held[0].problem, None);
        // A usable settings folder of it needs no wait; nothing chosen, none.
        assert!(still_checking(&[input("cemu", true)], &ids, chosen).is_empty());
        assert!(still_checking(&[input("cemu", false)], &ids, |_| None).is_empty());
        let stuck = vec![("Cemu".to_owned(), Wait::NotAnswering)];
        let said = still_checking(&[input("cemu", false)], &stuck, chosen);
        assert!(said[0].sentence.contains("is not answering"));
        assert!(!said[0].sentence.contains("still checking"));
        let broke = vec![("Cemu".to_owned(), Wait::BrokeOff)];
        let said = still_checking(&[input("cemu", false)], &broke, chosen);
        assert!(said[0].sentence.contains("could not look"));
        assert!(still_checking(&[input("cemu", false)], &[], chosen).is_empty());
    }

    fn input(adapter_id: &'static str, eligible: bool) -> StandaloneProfileInput {
        StandaloneProfileInput {
            adapter_id,
            profile_id: format!("{adapter_id}:x"),
            profile_path: None,
            eligible,
            firmware: FirmwareReadiness::NotRequired,
        }
    }

    #[test]
    fn only_an_emulator_with_nothing_usable_is_explained_and_an_entry_added_once() {
        let mut profiles = vec![input("ppsspp", false), input("rpcs3", true)];
        let gone = |_: &str| Some(ChosenCopyProblem::Gone);
        let found = unusable(&profiles, gone, |_| None, |_| None);
        // RPCS3 has a usable folder, so its choice explains nothing.
        assert!(found.iter().all(|entry| entry.adapter_id != "rpcs3"));
        add_missing_entries(&mut profiles, &found);
        assert_eq!(
            profiles.iter().filter(|p| p.adapter_id == "ppsspp").count(),
            1
        );
        assert!(
            profiles
                .iter()
                .any(|p| p.adapter_id == "pcsx2" && !p.eligible)
        );
        assert!(unusable(&profiles, |_| None, |_| None, |_| None).is_empty());
    }

    #[test]
    fn an_unplugged_drive_is_not_called_gone() {
        let gone = sentence(
            "PCSX2",
            &ChosenCopyProblem::Gone,
            Some("/opt/pcsx2/pcsx2-qt"),
        );
        assert_eq!(
            gone,
            "The copy of PCSX2 you chose can't be found: EmuWiz looked for /opt/pcsx2/pcsx2-qt and it isn't there. If it's on a drive that isn't connected, connect it and press Look again. Or press Fix PCSX2 to pick another copy."
        );
        let away = sentence(
            "PCSX2",
            &ChosenCopyProblem::PlaceUnavailable {
                folder: "/media/usb/emulators".into(),
            },
            None,
        );
        assert!(away.contains("/media/usb/emulators, which isn't available"));
        assert!(!away.contains("can't be found"));
        assert!(is_refusal(&gone) && is_refusal(&away));
        assert!(is_place_unavailable(&away) && !is_place_unavailable(&gone));
        let unopened = sentence("PCSX2", &ChosenCopyProblem::NotReady, None);
        assert!(is_refusal(&unopened) && is_not_ready(&unopened));
        assert!(!is_not_ready(&gone) && !unopened.contains("can't be found"));
    }

    /// An emulator's own reason replaces the guess, and the held card says
    /// it once, without "never been opened" or who plays "them".
    #[test]
    #[cfg(target_os = "linux")]
    fn an_emulators_own_reason_replaces_the_guess() {
        const WHY: &str = "No profile was found. Save one, then check again.";
        let mut unready = sentence("PCSX2", &ChosenCopyProblem::NotReady, None);
        say_own_reason(&mut unready, WHY);
        assert!(is_refusal(&unready) && is_not_ready(&unready), "{unready}");
        let mut not_used = not_used_sentence("PCSX2", "an AppImage", "RetroArch");
        assert_eq!(
            held_sentence("PCSX2", &not_used),
            "Your chosen PCSX2 can't start this game."
        );
        say_own_reason(&mut not_used, WHY);
        for detail in [&unready, &not_used] {
            assert_eq!(
                held_sentence("PCSX2", detail),
                format!("Your chosen PCSX2 can't start this game: {WHY}")
            );
        }
        // A copy that has gone keeps its own words.
        let gone = sentence("PCSX2", &ChosenCopyProblem::Gone, None);
        let mut same = gone.clone();
        say_own_reason(&mut same, WHY);
        assert_eq!(same, gone);
    }

    #[test]
    fn a_retroarch_core_is_held_when_the_chosen_copy_cannot_be_used() {
        use archivefs_core::emulator_environment::retroarch::{
            ProfileKind, ProfileRef, ProfileScope,
        };
        use archivefs_core::launch::{
            CandidatePreference, LaunchBlocker, LaunchContentRef, LaunchPlanSummary,
            LaunchReadiness, LaunchWarningKind,
        };
        let content = LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: Some("/games/game.iso".into()),
            requires_mount: false,
            provenance: "synthetic".into(),
        };
        let blocked = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "pcsx2",
                profile_id: "pcsx2:chosen-copy-unusable".into(),
                profile_path: None,
            },
            content: content.clone(),
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![LaunchBlocker::new(
                LaunchBlockerKind::ProfileIneligible,
                "the discovered profile is not eligible",
            )],
            warnings: vec![],
            readiness: LaunchReadiness::Blocked,
            preference: CandidatePreference::Undetermined,
        };
        let core = LaunchCandidate {
            target: LaunchTarget::RetroArchCore {
                profile: ProfileRef {
                    profile_kind: ProfileKind::Native,
                    scope: ProfileScope::User,
                },
                core_stem: "pcsx2_libretro".into(),
                platform_id: "PS2",
            },
            content,
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![],
            warnings: vec![],
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        };
        let mut plan = LaunchPlan {
            platform_id: Some("PS2".into()),
            game_key: Some("fixture".into()),
            candidates: vec![blocked, core],
            summary: LaunchPlanSummary {
                candidates: 2,
                ready: 1,
                ready_with_warnings: 0,
                blocked: 1,
            },
            media_topology: None,
        };
        let found = [Unusable {
            adapter_id: "pcsx2",
            sentence: sentence("PCSX2", &ChosenCopyProblem::Gone, None),
            ..Default::default()
        }];
        // PCSX2 would have been the automatic route with a working copy.
        explain(&mut plan, &found, |adapter| adapter == "pcsx2");
        let core = &plan.candidates[1];
        assert_eq!(core.preference, CandidatePreference::Undetermined);
        assert!(
            core.warnings
                .iter()
                .any(|warning| warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable)
        );
        assert_eq!(plan.candidates[0].blockers[0].detail, found[0].sentence);
    }
    /// Emulators EmuWiz can start with a program of their own whose finder
    /// does not yet honour a saved choice of installation, so they are not in
    /// [`CHOOSABLE`]. A listed emulator must be wired (moved into CHOOSABLE)
    /// or stay here with its reason; a new one that is neither fails the test.
    const NOT_CHOOSABLE_YET: &[(&str, &str)] = &[
        (
            "amiga_whdload",
            "it starts through Amiberry or FS-UAE and follows their choices",
        ),
        (
            "dosbox-staging",
            "its finder does not ask for the saved choice yet",
        ),
        ("fbneo", "its finder does not ask for the saved choice yet"),
        (
            "freej2me",
            "its finder does not ask for the saved choice yet",
        ),
        ("fuse", "its finder does not ask for the saved choice yet"),
        ("mame", "its finder does not ask for the saved choice yet"),
        (
            "mame_software",
            "its finder does not ask for the saved choice yet",
        ),
        (
            "pumpkinos",
            "its finder does not ask for the saved choice yet",
        ),
        (
            "ryujinx",
            "its finder does not ask for the saved choice yet",
        ),
        (
            "scummvm",
            "its finder does not ask for the saved choice yet",
        ),
        (
            "tsugaru",
            "its finder does not ask for the saved choice yet",
        ),
        ("xenia", "its finder does not ask for the saved choice yet"),
        ("xroar", "its finder does not ask for the saved choice yet"),
    ];

    /// Every emulator EmuWiz can start with a standalone program is either
    /// offered where the copy is chosen or named here with the reason it is
    /// not: whatever can be started but not chosen can no longer be missed
    /// without anyone saying so.
    #[test]
    fn every_startable_emulator_is_choosable_or_named_with_a_reason() {
        let mut startable: Vec<&str> = archivefs_core::launch::LAUNCH_COMPATIBILITY
            .iter()
            .flat_map(|row| row.standalone_adapters.iter().copied())
            .collect();
        startable.sort_unstable();
        startable.dedup();
        let chosen: Vec<&str> = CHOOSABLE.iter().map(|entry| entry.adapter_id).collect();
        let mut missing: Vec<&str> = startable
            .iter()
            .copied()
            .filter(|adapter| !chosen.contains(adapter))
            .collect();
        let mut named: Vec<&str> = NOT_CHOOSABLE_YET.iter().map(|&(id, _)| id).collect();
        missing.sort_unstable();
        named.sort_unstable();
        assert_eq!(
            missing, named,
            "an emulator that EmuWiz can start is neither choosable nor named in NOT_CHOOSABLE_YET"
        );
        assert!(NOT_CHOOSABLE_YET.iter().all(|&(_, why)| !why.is_empty()));
    }

    /// Every emulator whose finder keeps only the chosen program (the core
    /// list) is explained here too, under the id its choice is saved with.
    #[test]
    fn every_program_choice_emulator_is_explained() {
        let mut ours: Vec<&str> = CHOOSABLE
            .iter()
            .filter(|entry| entry.rule == Rule::Program)
            .map(|entry| entry.choice_id)
            .collect();
        let mut core = archivefs_core::emulator_install_choice::PROGRAM_CHOICE_EMULATORS.to_vec();
        core.sort_unstable();
        ours.sort_unstable();
        assert_eq!(ours, core);
        // A gone choice of each, with nothing of it offered, is explained
        // and names the copy that was looked for.
        let found = unusable(
            &[],
            |_| Some(ChosenCopyProblem::Gone),
            |id| Some(format!("/gone/{id}")),
            |_| None,
        );
        for entry in CHOOSABLE {
            let explained = found
                .iter()
                .find(|unusable| unusable.adapter_id == entry.adapter_id)
                .unwrap_or_else(|| panic!("{} is not explained", entry.display_name));
            assert!(
                explained
                    .sentence
                    .contains(&format!("looked for /gone/{}", entry.choice_id)),
                "{}",
                explained.sentence
            );
            assert!(is_refusal(&explained.sentence));
        }
    }

    /// A program that is there is "not ready" only where this search looked
    /// for that emulator; elsewhere (a WHDLoad-only route, say) it says
    /// nothing, so a working choice never holds another route.
    #[test]
    fn a_program_choice_is_not_called_unready_where_it_was_not_looked_for() {
        let unready = |_: &str| Some(ChosenCopyProblem::NotReady);
        let found = unusable(&[], unready, |_| None, |_| None);
        assert!(found.iter().all(|entry| entry.adapter_id != "fsuae"));
        assert!(found.iter().any(|entry| entry.adapter_id == "pcsx2"));
        let found = unusable(&[input("fsuae", false)], unready, |_| None, |_| None);
        assert!(found.iter().any(|entry| entry.adapter_id == "fsuae"));
    }

    // --- The shared rule: hold other routes only where the chosen emulator
    // would have been the automatic one (review blocker on #1212). ---

    use archivefs_core::emulator_environment::retroarch::{
        ConfigFileFinding, ConfigReadOutcome, CoreFinding, CoreInfoFinding, DirectoryProbeFinding,
        Evidence, ProfileKind, ProfileScope, RetroArchEnvironmentReport,
        RetroArchPlaylistInventory, RetroArchProfile,
    };
    use archivefs_core::emulator_environment::{EncodedPath, FsProbe};
    use archivefs_core::launch::{LaunchWarningKind, ResolvedIdentity};

    /// A native RetroArch with these cores: `(stem, libretro database)`.
    fn retroarch(cores: &[(&str, &str)]) -> RetroArchEnvironmentReport {
        RetroArchEnvironmentReport {
            format_version: 1,
            profiles: vec![RetroArchProfile {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
                evidence: Evidence {
                    executables: Vec::new(),
                    flatpak_metadata_found: false,
                    flatpak_program: None,
                    config_directory_found: true,
                    config_file_found: false,
                },
                config_directory: DirectoryProbeFinding {
                    path: EncodedPath::from_path(&PathBuf::from("/retroarch")),
                    probe: FsProbe::PresentDirectory,
                },
                config_file: ConfigFileFinding {
                    path: EncodedPath::from_path(&PathBuf::from("/retroarch/retroarch.cfg")),
                    probe: FsProbe::Missing,
                    read: ConfigReadOutcome::NotAttempted,
                },
                paths: Vec::new(),
                cores: cores
                    .iter()
                    .map(|(stem, database)| CoreFinding {
                        file_name: EncodedPath::from_path(&PathBuf::from(format!(
                            "{stem}_libretro.so"
                        ))),
                        full_path: EncodedPath::from_path(&PathBuf::from(format!(
                            "/retroarch/cores/{stem}_libretro.so"
                        ))),
                        core_stem: stem.to_string(),
                        info: CoreInfoFinding::Found {
                            display_name: None,
                            display_version: None,
                            system_name: None,
                            supported_extensions: Vec::new(),
                            core_name: Some(stem.to_string()),
                            manufacturer: None,
                            categories: None,
                            database: Some(database.to_string()),
                            firmware: Vec::new(),
                        },
                    })
                    .collect(),
                playlists: RetroArchPlaylistInventory {
                    directory: None,
                    playlists: Vec::new(),
                    diagnostics: Vec::new(),
                    complete: true,
                },
                app_images: Vec::new(),
                save_directories: Vec::new(),
                diagnostics: Vec::new(),
            }],
            diagnostics: Vec::new(),
        }
    }

    fn game(platform: &str, file: &str) -> (CanonicalIdentityStatus, LaunchContentRef) {
        (
            CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: platform.to_string(),
                game_key: "fixture".to_string(),
            }),
            LaunchContentRef {
                kind: None,
                container: None,
                resolved_path: Some(PathBuf::from(file)),
                requires_mount: false,
                provenance: "synthetic".into(),
            },
        )
    }

    /// What readiness_input does with these inputs, without reading the
    /// saved choices: the chosen copy's problem and name are given.
    fn plan_with_choice(
        platform: &str,
        file: &str,
        profiles: &[StandaloneProfileInput],
        environment: &RetroArchEnvironmentReport,
        choice: (&str, ChosenCopyProblem, Option<&str>),
    ) -> (LaunchPlan, Vec<Unusable>) {
        let (identity, content) = game(platform, file);
        let (choice_id, problem, chosen) = choice;
        let mut found = unusable(
            profiles,
            |id| (id == choice_id && offered_for(id, platform)).then(|| problem.clone()),
            |id| chosen.filter(|_| id == choice_id).map(str::to_owned),
            |_| None,
        );
        keep_true_for_content(&mut found, &content);
        let mut profiles = profiles.to_vec();
        add_missing_entries(&mut profiles, &found);
        let mut plan = archivefs_core::launch::build_launch_plan(
            &identity,
            &content,
            &profiles,
            environment,
            &[],
        );
        let leads: Vec<&'static str> = found
            .iter()
            .map(|entry| entry.adapter_id)
            .filter(|&adapter| {
                would_lead(&identity, &content, &profiles, environment, &[], adapter)
            })
            .collect();
        explain(&mut plan, &found, |adapter| leads.contains(&adapter));
        (plan, found)
    }

    /// The same game today, before any choice: what Play starts by itself.
    fn plan_today(
        platform: &str,
        file: &str,
        profiles: &[StandaloneProfileInput],
        environment: &RetroArchEnvironmentReport,
    ) -> LaunchPlan {
        let (identity, content) = game(platform, file);
        archivefs_core::launch::build_launch_plan(&identity, &content, profiles, environment, &[])
    }

    fn automatic(plan: &LaunchPlan) -> Option<&LaunchTarget> {
        plan.candidates
            .iter()
            .find(|candidate| {
                candidate.readiness != LaunchReadiness::Blocked
                    && matches!(
                        candidate.preference,
                        CandidatePreference::SoleEligible | CandidatePreference::Remembered
                    )
            })
            .map(|candidate| &candidate.target)
    }

    fn held(plan: &LaunchPlan) -> bool {
        plan.candidates.iter().any(|candidate| {
            candidate
                .warnings
                .iter()
                .any(|warning| warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable)
        })
    }

    fn detail_of(plan: &LaunchPlan, adapter: &str) -> Option<String> {
        plan.candidates
            .iter()
            .filter(|candidate| {
                matches!(&candidate.target, LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == adapter)
            })
            .flat_map(|candidate| &candidate.blockers)
            .find(|blocker| blocker.kind == LaunchBlockerKind::ProfileIneligible)
            .map(|blocker| blocker.detail.clone())
    }

    fn is_retroarch(target: Option<&LaunchTarget>) -> bool {
        matches!(target, Some(LaunchTarget::RetroArchCore { .. }))
    }

    /// Case 1: Mesen (opt-in) chosen and gone holds no game that RetroArch
    /// plays, on any system Mesen is offered for; Mesen's own entry says
    /// why.
    #[test]
    fn a_gone_mesen_holds_no_game_retroarch_plays() {
        for (platform, file, core, database) in [
            (
                "NES",
                "/g/a.nes",
                "fceumm",
                "Nintendo - Nintendo Entertainment System",
            ),
            (
                "SNES",
                "/g/a.sfc",
                "snes9x",
                "Nintendo - Super Nintendo Entertainment System",
            ),
            ("Game Boy", "/g/a.gb", "gambatte", "Nintendo - Game Boy"),
            (
                "Game Boy Advance",
                "/g/a.gba",
                "mgba",
                "Nintendo - Game Boy Advance",
            ),
        ] {
            let environment = retroarch(&[(core, database)]);
            let (plan, found) = plan_with_choice(
                platform,
                file,
                &[],
                &environment,
                ("Mesen", ChosenCopyProblem::Gone, Some("/apps/Mesen/Mesen")),
            );
            let today = plan_today(platform, file, &[], &environment);
            assert!(!held(&plan), "{platform}: {plan:?}");
            assert!(is_retroarch(automatic(&plan)), "{platform}: {plan:?}");
            assert_eq!(automatic(&plan), automatic(&today), "{platform}");
            assert_eq!(found.len(), 1, "{platform}");
            assert_eq!(
                detail_of(&plan, "mesen"),
                Some(found[0].sentence.clone()),
                "{platform}"
            );
        }
        // Not offered for a system: nothing is asked or said there.
        assert!(!offered_for("Mesen", "N64"));
    }

    /// Case 2, the owner's own setup: mGBA chosen as a present AppImage
    /// (`~/Applications/mGBA/mGBA.AppImage`), its `~/.config/mgba` folder
    /// not usable with it, and a RetroArch core for GBA and GB. Those
    /// games play exactly as today, through RetroArch, held by nothing;
    /// mGBA's entry says it isn't used for them yet, never "not ready".
    #[test]
    fn owner_mgba_appimage_chosen_and_present_keeps_retroarch_for_gba_and_gb_games() {
        const APPIMAGE: &str = "/home/player/Applications/mGBA/mGBA.AppImage";
        let native_folder = StandaloneProfileInput {
            adapter_id: "mgba",
            profile_id: "mgba:/home/player/.config/mgba".into(),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::NotRequired,
        };
        for (platform, file, core, database) in [
            (
                "Game Boy Advance",
                "/g/a.gba",
                "mgba",
                "Nintendo - Game Boy Advance",
            ),
            ("Game Boy", "/g/a.gb", "mgba", "Nintendo - Game Boy"),
            ("Game Boy", "/g/b.gb", "gambatte", "Nintendo - Game Boy"),
        ] {
            let environment = retroarch(&[(core, database)]);
            let profiles = [native_folder.clone()];
            let (plan, _) = plan_with_choice(
                platform,
                file,
                &profiles,
                &environment,
                ("mGBA", ChosenCopyProblem::NotReady, Some(APPIMAGE)),
            );
            let today = plan_today(platform, file, &profiles, &environment);
            assert!(!held(&plan), "{platform} {core}: {plan:?}");
            assert!(
                is_retroarch(automatic(&plan)),
                "{platform} {core}: {plan:?}"
            );
            assert_eq!(automatic(&plan), automatic(&today), "{platform} {core}");
            let said = detail_of(&plan, "mgba").unwrap_or_default();
            assert_eq!(
                said,
                "Your chosen mGBA (an AppImage) isn't used for these games yet; RetroArch plays them."
            );
            assert!(!is_refusal(&said), "{said}");
            // Not the chosen emulator for these games: nothing held, and
            // the card says so in the one shared line.
            assert_eq!(held_choice(&plan), None);
            assert_eq!(
                crate::gui_v2::launch_readiness_summary::chosen_copy_aside(&plan)
                    .map(|aside| aside.line),
                Some(
                    "RetroArch plays this game. The mGBA you picked in Emulator Setup can't start it yet."
                        .to_owned()
                )
            );
        }
    }

    /// Case 3: a chosen mGBA or RMG Flatpak Play can't start yet holds no
    /// GBA, GB or N64 game RetroArch plays; the Flatpak sentence stays on
    /// that emulator's entry.
    #[test]
    fn a_chosen_flatpak_play_cannot_start_holds_no_game_retroarch_plays() {
        for (choice_id, adapter, platform, file, core, database) in [
            (
                "mGBA",
                "mgba",
                "Game Boy Advance",
                "/g/a.gba",
                "mgba",
                "Nintendo - Game Boy Advance",
            ),
            (
                "mGBA",
                "mgba",
                "Game Boy",
                "/g/a.gb",
                "gambatte",
                "Nintendo - Game Boy",
            ),
            (
                "RMG",
                "rmg",
                "N64",
                "/g/a.z64",
                "mupen64plus_next",
                "Nintendo - Nintendo 64",
            ),
        ] {
            let environment = retroarch(&[(core, database)]);
            let (plan, found) = plan_with_choice(
                platform,
                file,
                &[],
                &environment,
                (choice_id, ChosenCopyProblem::FlatpakNotStartable, None),
            );
            assert!(!held(&plan), "{platform}: {plan:?}");
            assert!(is_retroarch(automatic(&plan)), "{platform}: {plan:?}");
            let said = detail_of(&plan, adapter).unwrap_or_default();
            assert_eq!(said, found[0].sentence);
            assert!(flatpak_not_startable(&said).is_some(), "{said}");
        }
    }

    /// Case 4: Amiberry (opt-in for a floppy) chosen and unusable never
    /// holds FS-UAE or RetroArch for a floppy game, and a chosen Amiberry
    /// Flatpak (which Play starts for floppy games) is never called
    /// "can't start" on one.
    #[test]
    fn amiberry_never_holds_a_floppy_game_and_its_flatpak_is_not_called_unstartable_there() {
        let environment = retroarch(&[("puae", "Commodore - Amiga")]);
        let fsuae = StandaloneProfileInput {
            adapter_id: "fsuae",
            profile_id: "fsuae:/home/player/FS-UAE".into(),
            profile_path: None,
            eligible: true,
            firmware: FirmwareReadiness::NotRequired,
        };
        let profiles = [fsuae];
        for problem in [ChosenCopyProblem::Gone, ChosenCopyProblem::NotReady] {
            let (plan, _) = plan_with_choice(
                "Amiga",
                "/g/disk.adf",
                &profiles,
                &environment,
                ("Amiberry", problem.clone(), Some("/usr/bin/amiberry")),
            );
            let today = plan_today("Amiga", "/g/disk.adf", &profiles, &environment);
            assert!(!held(&plan), "{problem:?}: {plan:?}");
            assert_eq!(automatic(&plan), automatic(&today), "{problem:?}");
        }
        let flatpak = || Unusable {
            adapter_id: "amiberry",
            sentence: sentence("Amiberry", &ChosenCopyProblem::FlatpakNotStartable, None),
            choice_id: "Amiberry",
            display_name: "Amiberry",
            problem: Some(ChosenCopyProblem::FlatpakNotStartable),
            chosen: None,
        };
        let (_, floppy) = game("Amiga", "/g/disk.adf");
        let mut found = vec![flatpak()];
        keep_true_for_content(&mut found, &floppy);
        assert!(found.is_empty(), "{found:?}");
        let (_, whdload) = game("Amiga", "/g/game.lha");
        let mut found = vec![flatpak()];
        keep_true_for_content(&mut found, &whdload);
        assert_eq!(found.len(), 1);
    }

    /// DuckStation gone where a RetroArch core was the automatic route
    /// anyway (a reviewed core for a .cue): the game plays through
    /// RetroArch, held by nothing, and DuckStation's entry explains.
    #[test]
    fn a_gone_duckstation_holds_nothing_where_retroarch_was_automatic_anyway() {
        let environment = retroarch(&[("pcsx_rearmed", "Sony - PlayStation")]);
        let (plan, found) = plan_with_choice(
            "PSX",
            "/g/game.cue",
            &[],
            &environment,
            (
                "DuckStation",
                ChosenCopyProblem::Gone,
                Some("/apps/DuckStation.AppImage"),
            ),
        );
        assert!(!held(&plan), "{plan:?}");
        assert!(is_retroarch(automatic(&plan)), "{plan:?}");
        let said = detail_of(&plan, "duckstation").unwrap_or_default();
        assert_eq!(said, found[0].sentence);
        assert!(
            said.contains("looked for /apps/DuckStation.AppImage"),
            "{said}"
        );
    }

    /// DuckStation gone where it was the automatic route (a PlayStation CHD,
    /// which DuckStation reads better than this core): the core is held
    /// until the player chooses, and DuckStation's entry is the refusal
    /// that offers Fix and Look again.
    #[test]
    fn a_gone_duckstation_holds_the_core_where_duckstation_was_automatic() {
        let environment = retroarch(&[("pcsx_rearmed", "Sony - PlayStation")]);
        let (plan, found) = plan_with_choice(
            "PSX",
            "/g/game.chd",
            &[],
            &environment,
            (
                "DuckStation",
                ChosenCopyProblem::Gone,
                Some("/apps/DuckStation.AppImage"),
            ),
        );
        assert!(held(&plan), "{plan:?}");
        assert_eq!(automatic(&plan), None, "{plan:?}");
        let said = detail_of(&plan, "duckstation").unwrap_or_default();
        assert_eq!(said, found[0].sentence);
        // A gone copy (not an unplugged drive, not "not ready"): the card
        // offers Fix and Look again.
        assert!(is_refusal(&said) && !is_not_ready(&said) && !is_place_unavailable(&said));
    }

    /// The same CHD, but a later check also stops DuckStation (here: a
    /// zipped copy only RetroArch opens). A working DuckStation would not
    /// have started it either, so nothing is held; DuckStation's own entry
    /// shows the gone copy and the other reason.
    #[test]
    fn a_gone_duckstation_another_check_also_stops_holds_nothing() {
        const LATER: &str = "only RetroArch opens this zipped copy";
        let environment = retroarch(&[("pcsx_rearmed", "Sony - PlayStation")]);
        let (identity, content) = game("PSX", "/g/game.chd");
        let found = unusable(
            &[],
            |id| (id == "DuckStation").then_some(ChosenCopyProblem::Gone),
            |id| (id == "DuckStation").then(|| "/apps/DuckStation.AppImage".to_owned()),
            |_| None,
        );
        let mut profiles = Vec::new();
        add_missing_entries(&mut profiles, &found);
        assert!(would_lead(
            &identity,
            &content,
            &profiles,
            &environment,
            &[],
            "duckstation"
        ));
        let mut plan = archivefs_core::launch::build_launch_plan(
            &identity,
            &content,
            &profiles,
            &environment,
            &[],
        );
        for candidate in &mut plan.candidates {
            if matches!(
                &candidate.target,
                LaunchTarget::Standalone {
                    adapter_id: "duckstation",
                    ..
                }
            ) {
                candidate.readiness = LaunchReadiness::Blocked;
                candidate
                    .blockers
                    .push(archivefs_core::launch::LaunchBlocker::new(
                        LaunchBlockerKind::ContentNotResolved,
                        LATER,
                    ));
            }
        }
        explain(&mut plan, &found, |adapter| adapter == "duckstation");
        assert!(!held(&plan), "{plan:?}");
        assert_eq!(
            detail_of(&plan, "duckstation"),
            Some(found[0].sentence.clone())
        );
        assert!(
            plan.candidates
                .iter()
                .flat_map(|candidate| &candidate.blockers)
                .any(|blocker| blocker.detail == LATER),
            "{plan:?}"
        );
    }

    /// An AppImage an update renamed: the gone refusal names the one other
    /// copy, its button says "Use … at … instead", and the copy is saved
    /// only when it is still the one shown.
    #[test]
    fn a_renamed_appimage_is_offered_and_saved_only_when_unchanged() {
        let gone = "/apps/RMG/RMG-Portable-Linux64-v0.9.1.AppImage";
        let update = PathBuf::from("/apps/RMG/RMG-Portable-Linux64-v0.9.2.AppImage");
        let found = unusable(
            &[],
            |id| (id == "RMG").then_some(ChosenCopyProblem::Gone),
            |id| (id == "RMG").then(|| gone.to_owned()),
            |id| (id == "RMG").then(|| update.clone()),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        let said = &found[0].sentence;
        assert!(is_refusal(said) && !is_not_ready(said), "{said}");
        assert_eq!(offered_copy(said), Some(("RMG", update.clone())));
        assert_eq!(
            use_other_copy(said),
            Some(("RMG", format!("Use RMG at {} instead", update.display())))
        );
        // The trailing full stop is trimmed on the card; the copy is the same.
        assert_eq!(
            offered_copy(said.trim_end_matches('.')),
            Some(("RMG", update.clone()))
        );
        // At the click: the same copy is saved, a different one never.
        assert_eq!(
            confirm_other_copy(Some(update.as_path()), Some(update.clone())),
            Some(update.clone())
        );
        let newer = PathBuf::from("/apps/RMG/RMG-Portable-Linux64-v0.9.3.AppImage");
        assert_eq!(
            confirm_other_copy(Some(update.as_path()), Some(newer)),
            None
        );
        assert_eq!(confirm_other_copy(Some(update.as_path()), None), None);
        assert_eq!(confirm_other_copy(None, Some(update)), None);
    }

    /// The Dreamcast steps in Play's real order: the chosen copy is
    /// explained first, then `flycast::prefer_standalone` runs. A RetroArch
    /// Flycast core is the game's route today.
    fn dreamcast_after_both_steps(
        profiles: &[StandaloneProfileInput],
        problem: Option<ChosenCopyProblem>,
        other: &[PathBuf],
        reasons: &[(String, String)],
    ) -> (LaunchPlan, LaunchPlan, Vec<Unusable>) {
        const FILE: &str = "/g/game.gdi";
        let environment = retroarch(&[("flycast", "Sega - Dreamcast")]);
        let (identity, content) = game("Dreamcast", FILE);
        let found = unusable(
            profiles,
            |id| problem.clone().filter(|_| id == "Flycast"),
            |id| (id == "Flycast").then(|| "/apps/Flycast/flycast.AppImage".to_owned()),
            |id| {
                if id == "Flycast" {
                    other.to_vec()
                } else {
                    Vec::new()
                }
            },
        );
        let mut with_entries = profiles.to_vec();
        add_missing_entries(&mut with_entries, &found);
        let mut plan = archivefs_core::launch::build_launch_plan(
            &identity,
            &content,
            &with_entries,
            &environment,
            &[],
        );
        let leads: Vec<&'static str> = found
            .iter()
            .map(|entry| entry.adapter_id)
            .filter(|&adapter| {
                would_lead(
                    &identity,
                    &content,
                    &with_entries,
                    &environment,
                    &[],
                    adapter,
                )
            })
            .collect();
        explain(&mut plan, &found, |adapter| leads.contains(&adapter));
        crate::launch_readiness_page::flycast::prefer_standalone(&mut plan, reasons);
        let today = plan_today("Dreamcast", FILE, &[], &environment);
        (plan, today, found)
    }

    use crate::gui_v2::launch_readiness_summary::{
        ReadinessAction, held_choice, play_once_choice, selected_candidate,
    };

    fn is_flycast(target: Option<&LaunchTarget>) -> bool {
        matches!(
            target,
            Some(LaunchTarget::Standalone {
                adapter_id: "flycast",
                ..
            })
        )
    }

    /// (a) The chosen Flycast has gone (or is a Flatpak Play can't start)
    /// and no Flycast settings folder exists: the Dreamcast game RetroArch
    /// would start is held, never started in RetroArch by itself (owner
    /// 2026-12-22). Flycast is still the route Play names, and the card
    /// offers Fix, "Play once using RetroArch" and Choose another emulator.
    #[test]
    fn a_gone_or_flatpak_flycast_holds_the_dreamcast_game_and_offers_three_ways() {
        for problem in [
            ChosenCopyProblem::Gone,
            ChosenCopyProblem::FlatpakNotStartable,
        ] {
            let (plan, today, found) =
                dreamcast_after_both_steps(&[], Some(problem.clone()), &[], &[]);
            assert!(is_retroarch(automatic(&today)), "{problem:?}: {today:?}");
            assert!(held(&plan), "{problem:?}: {plan:?}");
            assert_eq!(automatic(&plan), None, "{problem:?}: {plan:?}");
            // What Play (and everything reading the route) uses is Flycast,
            // never the stand-in.
            assert!(
                is_flycast(selected_candidate(&plan).map(|c| &c.target)),
                "{problem:?}: {plan:?}"
            );
            assert_eq!(detail_of(&plan, "flycast"), Some(found[0].sentence.clone()));
            let card = held_choice(&plan).expect("the game's card is held");
            assert_eq!(
                card.line,
                held_sentence("Flycast", &found[0].sentence),
                "{problem:?}"
            );
            assert!(
                card.line
                    .starts_with("Your chosen Flycast can't start this game: ")
            );
            assert_eq!(
                card.play_once.as_ref().map(|(label, _)| label.as_str()),
                Some("Play once using RetroArch"),
                "{problem:?}"
            );
            match problem {
                // A gone copy: its own fixes.
                ChosenCopyProblem::Gone => {
                    let labels: Vec<&str> =
                        card.fixes.iter().map(|(_, label)| label.as_str()).collect();
                    assert_eq!(labels, ["Fix Flycast", "Look again"]);
                    assert_eq!(card.unfixable, None);
                }
                // A Flatpak EmuWiz can't start, with no other copy: nothing
                // to fix in EmuWiz, so a plain line and no Fix button.
                _ => {
                    assert!(card.fixes.is_empty(), "{:?}", card.fixes);
                    assert_eq!(
                        card.unfixable.as_deref(),
                        Some(
                            "EmuWiz can't start the Flatpak of Flycast yet; install Flycast another way, or play with another emulator."
                        )
                    );
                }
            }
            // Nothing shows the old "RetroArch plays this game" aside.
            assert_eq!(
                crate::gui_v2::launch_readiness_summary::chosen_copy_aside(&plan),
                None
            );
        }
    }

    /// A chosen Flatpak EmuWiz can't start yet says "nothing helps" (no
    /// Fix, the plain line) only when no other copy is installed. With one
    /// other copy the Fix is "Use Flycast at … instead"; with more than one
    /// it is Emulator Setup ("Fix Flycast") to pick one of them.
    #[test]
    fn a_chosen_flatpak_says_nothing_helps_only_with_no_other_copy() {
        let flatpak = || Some(ChosenCopyProblem::FlatpakNotStartable);
        let installed = PathBuf::from("/usr/bin/flycast");
        let several = [
            PathBuf::from("/apps/Flycast/flycast.AppImage"),
            installed.clone(),
        ];

        // No other copy.
        let (plan, _, found) = dreamcast_after_both_steps(&[], flatpak(), &[], &[]);
        assert_eq!(
            found[0].sentence,
            flatpak_without_other_copy("Flycast"),
            "{found:?}"
        );
        let card = held_choice(&plan).expect("held");
        assert!(card.fixes.is_empty(), "{:?}", card.fixes);
        assert!(
            card.unfixable
                .as_deref()
                .is_some_and(|line| line.contains("install Flycast another way")),
            "{card:?}"
        );

        // One other copy: that copy.
        let (plan, _, found) =
            dreamcast_after_both_steps(&[], flatpak(), std::slice::from_ref(&installed), &[]);
        assert_eq!(unfixable_line(&found[0].sentence), None);
        let card = held_choice(&plan).expect("held");
        assert_eq!(card.unfixable, None, "{card:?}");
        assert_eq!(
            card.fixes,
            vec![(
                ReadinessAction::UseOtherCopy("Flycast"),
                "Use Flycast at /usr/bin/flycast instead".to_owned()
            )]
        );

        // More than one other copy: Emulator Setup, never "nothing helps".
        let (plan, _, found) = dreamcast_after_both_steps(&[], flatpak(), &several, &[]);
        let said = &found[0].sentence;
        assert!(flatpak_not_startable(said).is_some(), "{said}");
        assert!(!said.contains(NO_OTHER_COPY), "{said}");
        assert_eq!(use_other_copy(said), None, "{said}");
        assert_eq!(unfixable_line(said), None, "{said}");
        let card = held_choice(&plan).expect("held");
        assert_eq!(card.unfixable, None, "{card:?}");
        assert_eq!(
            card.fixes,
            vec![(ReadinessAction::SetUpEmulator, "Fix Flycast".to_owned())]
        );
        assert!(card.play_once.is_some(), "{card:?}");
    }

    /// (b) The chosen Flycast has gone but its settings folder exists, and
    /// one other copy is installed: Flycast's own "not set up" reason does
    /// not replace the chosen copy's sentence, so "Use Flycast at …
    /// instead" is still the Fix, and the game is held, not given to
    /// RetroArch.
    #[test]
    fn a_gone_flycast_with_a_settings_folder_keeps_its_sentence_and_fix() {
        const FOLDER: &str = "flycast:/home/player/.config/flycast";
        let other = PathBuf::from("/apps/Flycast/flycast-x86_64-2.8.AppImage");
        let folder = StandaloneProfileInput {
            adapter_id: "flycast",
            profile_id: FOLDER.into(),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::NotRequired,
        };
        let reasons = [(
            FOLDER.to_owned(),
            archivefs_core::patch_manager::FLYCAST_NOT_SET_UP.to_owned(),
        )];
        let (plan, _, found) = dreamcast_after_both_steps(
            &[folder],
            Some(ChosenCopyProblem::Gone),
            std::slice::from_ref(&other),
            &reasons,
        );
        let said = detail_of(&plan, "flycast").unwrap_or_default();
        assert_eq!(said, found[0].sentence);
        assert!(is_refusal(&said), "{said}");
        let label = format!("Use Flycast at {} instead", other.display());
        assert_eq!(use_other_copy(&said), Some(("Flycast", label.clone())));
        assert!(held(&plan), "{plan:?}");
        assert_eq!(automatic(&plan), None, "{plan:?}");
        let card = held_choice(&plan).expect("held");
        assert!(
            card.fixes
                .contains(&(ReadinessAction::UseOtherCopy("Flycast"), label)),
            "{:?}",
            card.fixes
        );
        assert!(card.play_once.is_some());
    }

    /// The owner's case: a chosen Flycast AppImage that is there but has no
    /// settings folder Play may use, and a RetroArch Flycast core. The game
    /// is held with the reason; RetroArch never starts it by itself.
    #[test]
    fn owner_dreamcast_chosen_flycast_not_ready_is_held_with_three_ways() {
        const FOLDER: &str = "flycast:/home/player/.config/flycast";
        let folder = StandaloneProfileInput {
            adapter_id: "flycast",
            profile_id: FOLDER.into(),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::NotRequired,
        };
        let reasons = [(
            FOLDER.to_owned(),
            archivefs_core::patch_manager::FLYCAST_NOT_SET_UP.to_owned(),
        )];
        let (plan, today, found) =
            dreamcast_after_both_steps(&[folder], Some(ChosenCopyProblem::NotReady), &[], &reasons);
        assert!(is_retroarch(automatic(&today)), "{today:?}");
        assert!(held(&plan), "{plan:?}");
        assert_eq!(automatic(&plan), None, "{plan:?}");
        let card = held_choice(&plan).expect("held");
        // The chosen copy's reason, then Flycast's own, in its own words.
        assert_eq!(
            card.line,
            format!(
                "{} Flycast's own check: {}.",
                held_sentence("Flycast", &found[0].sentence),
                archivefs_core::patch_manager::FLYCAST_NOT_SET_UP
            )
        );
        assert!(
            card.line.contains("isn't ready to play yet"),
            "{}",
            card.line
        );
        // Flycast's entry still leads with the chosen copy's sentence.
        assert_eq!(detail_of(&plan, "flycast"), Some(found[0].sentence.clone()));
        // Fix: Emulator Setup, where another copy can be chosen.
        assert!(
            card.fixes
                .iter()
                .any(|(fix, _)| *fix == ReadinessAction::SetUpEmulator),
            "{:?}",
            card.fixes
        );
        assert_eq!(card.unfixable, None);
        assert_eq!(
            card.play_once.as_ref().map(|(label, _)| label.as_str()),
            Some("Play once using RetroArch")
        );
        assert_eq!(
            crate::gui_v2::launch_readiness_summary::chosen_copy_aside(&plan),
            None
        );
    }

    /// "Play once using RetroArch" is a one-time choice held in memory only:
    /// it starts RetroArch for that launch, writes nothing (no default, no
    /// installation choice, no remembered profile), and once that launch has
    /// started the next plan is held again, so the next Play asks again.
    #[test]
    fn play_once_saves_nothing_and_the_next_play_asks_again() {
        use crate::launch_readiness_page::launch_choice::{LaunchChoiceAction, LaunchChoiceState};
        use archivefs_core::emulator_install_choice::{self as choices, Choice};
        let chosen = Choice::Path {
            path: PathBuf::from("/apps/Flycast/flycast.AppImage"),
        };
        choices::set_in_memory_for_test("Flycast", Some(chosen.clone()));
        let installation_choices = choices::all();
        let mut state = LaunchChoiceState::default();
        let saved_before = state.preferences.clone();

        let (plan, _, _) = dreamcast_after_both_steps(&[], Some(ChosenCopyProblem::Gone), &[], &[]);
        let once = play_once_choice(&plan, &|_| true).expect("RetroArch can start it once");
        assert!(once.option_id.starts_with("retroarch/"), "{once:?}");
        state.handle(LaunchChoiceAction::UseOnce(once.clone()));
        // Nothing saved: no file, no default, no installation choice.
        assert_eq!(state.path(), None);
        assert_eq!(state.save_error, None);
        assert_eq!(state.preferences, saved_before);
        assert_eq!(choices::all(), installation_choices);
        assert_eq!(choices::get("Flycast"), Some(chosen.clone()));

        // This launch: RetroArch, by the one-time choice.
        let mut this_launch = plan.clone();
        assert!(matches!(
            archivefs_core::launch::launch_choice::apply(&mut this_launch, state.inputs()),
            archivefs_core::launch::launch_choice::LaunchChoiceOutcome::Applied {
                source: archivefs_core::launch::launch_choice::LaunchChoiceSource::Once,
                ..
            }
        ));
        assert!(is_retroarch(automatic(&this_launch)), "{this_launch:?}");

        // The launch started: the one-time choice is used up.
        let claim = crate::launch_readiness_page::launch_choice::UseClaim {
            game_key: state.once.as_ref().unwrap().game_key.clone(),
            option_id: state.once.as_ref().unwrap().option_id.clone(),
        };
        state.used_by_success(&claim);
        assert_eq!(state.once, None);
        assert_eq!(state.preferences, saved_before);
        assert_eq!(choices::get("Flycast"), Some(chosen));

        // The next Play: held again, with the same card.
        let (mut next, _, _) =
            dreamcast_after_both_steps(&[], Some(ChosenCopyProblem::Gone), &[], &[]);
        assert_eq!(
            archivefs_core::launch::launch_choice::apply(&mut next, state.inputs()),
            archivefs_core::launch::launch_choice::LaunchChoiceOutcome::NoChoice
        );
        assert!(held(&next), "{next:?}");
        assert_eq!(automatic(&next), None);
        assert_eq!(held_choice(&next), held_choice(&plan));
        choices::set_in_memory_for_test("Flycast", None);
    }

    /// A held game with no other route that can start it offers no "Play
    /// once": the button is left out, never one that leads nowhere.
    #[test]
    fn no_play_once_without_a_startable_route() {
        let environment = retroarch(&[]);
        let (plan, _) = plan_with_choice(
            "PSX",
            "/g/game.chd",
            &[],
            &environment,
            (
                "DuckStation",
                ChosenCopyProblem::Gone,
                Some("/apps/DuckStation.AppImage"),
            ),
        );
        let card = held_choice(&plan).expect("held");
        assert_eq!(card.play_once, None, "{plan:?}");
        assert_eq!(play_once_choice(&plan, &|_| true), None);
    }

    /// The owner's mGBA AppImage where mGBA would be the game's route (no
    /// RetroArch core for it): held, and since nothing in EmuWiz can make
    /// that AppImage usable yet, no Fix button but the plain line.
    #[test]
    fn a_chosen_mgba_appimage_that_would_lead_is_held_with_the_plain_line() {
        const APPIMAGE: &str = "/home/player/Applications/mGBA/mGBA.AppImage";
        let folder = StandaloneProfileInput {
            adapter_id: "mgba",
            profile_id: "mgba:/home/player/.config/mgba".into(),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::NotRequired,
        };
        let (plan, _) = plan_with_choice(
            "Game Boy Advance",
            "/g/a.gba",
            &[folder],
            &retroarch(&[]),
            ("mGBA", ChosenCopyProblem::NotReady, Some(APPIMAGE)),
        );
        assert_eq!(automatic(&plan), None, "{plan:?}");
        let card = held_choice(&plan).expect("held");
        assert!(card.fixes.is_empty(), "{:?}", card.fixes);
        assert_eq!(card.play_once, None);
        assert_eq!(card.unfixable.as_deref(), Some(MGBA_APPIMAGE_NOT_STARTABLE));
        assert_eq!(
            card.line,
            held_sentence("mGBA", MGBA_APPIMAGE_NOT_STARTABLE)
        );
    }

    use archivefs_core::launch::platform_map::{
        extension_narrows_candidate, platforms_for_standalone_adapter, retroarch_launch_core_hints,
        retroarch_platform_matches,
    };

    /// The route that stands in for a row's chosen emulator.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum StandIn {
        /// The reviewed RetroArch core the platform map names first.
        ReviewedCore,
        /// A RetroArch core whose `.info` names the system but that no
        /// review names (`retroarch_launch_core_hints`): never automatic
        /// beside another eligible route.
        UnreviewedCore,
        /// Another standalone emulator offered for the same system, with a
        /// usable settings folder.
        Standalone(&'static str),
    }

    /// A RetroArch core stem no platform's review names.
    const UNREVIEWED_CORE: &str = "unreviewed_stand_in";

    /// The game each row of the table below plays: a file the platform
    /// registry accepts for one system the emulator is offered for, and the
    /// route that stands in for it. That system, the RetroArch core and the
    /// core's database name all come from the platform map
    /// ([`stand_in_for`]).
    const ROW_GAMES: &[(&str, &str, StandIn)] = &[
        ("duckstation", "/g/game.chd", StandIn::ReviewedCore),
        // A CUE sheet, where the reviewed Beetle PSX core really plays it.
        ("duckstation", "/g/game.cue", StandIn::ReviewedCore),
        ("ppsspp", "/g/a.iso", StandIn::ReviewedCore),
        ("melonds", "/g/a.nds", StandIn::ReviewedCore),
        ("desmume", "/g/a.nds", StandIn::ReviewedCore),
        ("amiberry", "/g/game.lha", StandIn::ReviewedCore),
        ("fsuae", "/g/disk.adf", StandIn::ReviewedCore),
        ("flycast", "/g/game.gdi", StandIn::ReviewedCore),
        ("hatari", "/g/a.st", StandIn::ReviewedCore),
        ("mesen", "/g/a.nes", StandIn::ReviewedCore),
        ("mgba", "/g/a.gba", StandIn::ReviewedCore),
        ("rmg", "/g/a.z64", StandIn::ReviewedCore),
        ("sameboy", "/g/a.gb", StandIn::ReviewedCore),
        ("snes9x", "/g/a.sfc", StandIn::ReviewedCore),
        ("stella", "/g/a.a26", StandIn::ReviewedCore),
        // Opt-in beside RetroArch (never the automatic route): nothing is held.
        ("caprice32", "/g/a.dsk", StandIn::ReviewedCore),
        ("vice", "/g/a.d64", StandIn::ReviewedCore),
        // A working copy and an unreviewed core: Play asks. Gone, the core
        // would be the only route and start silently, so the game is held.
        ("pcsx2", "/g/a.iso", StandIn::UnreviewedCore),
        ("azahar", "/g/a.3ds", StandIn::UnreviewedCore),
        ("openmsx", "/g/a.mx1", StandIn::UnreviewedCore),
        // Atari 8-bit's core is a cheat route only, so it is an unreviewed
        // stand-in for launching; native Atari800 is opt-in: nothing is held.
        ("atari800", "/g/a.atr", StandIn::UnreviewedCore),
        ("snes9x", "/g/a.sfc", StandIn::UnreviewedCore),
        // The same with the other DS emulator and no core at all.
        ("melonds", "/g/a.nds", StandIn::Standalone("desmume")),
        ("desmume", "/g/a.nds", StandIn::Standalone("melonds")),
        // RetroArch's reviewed dolphin core already leads for GameCube, so
        // Dolphin is not the automatic route: a gone Dolphin holds nothing,
        // because the reviewed core is the route Play takes anyway.
        ("dolphin", "/g/game.rvz", StandIn::ReviewedCore),
    ];

    /// A row's name in [`HELD_ROWS`]: the emulator, the stand-in when it
    /// is not the reviewed core, and the game's extension when another row
    /// has the same emulator and stand-in.
    fn row_name(adapter: &str, file: &str, stand_in: StandIn) -> String {
        let name = match stand_in {
            StandIn::ReviewedCore => adapter.to_owned(),
            StandIn::UnreviewedCore => format!("{adapter}+unreviewed core"),
            StandIn::Standalone(other) => format!("{adapter}+{other}"),
        };
        let shared = ROW_GAMES
            .iter()
            .filter(|(other, _, other_stand_in)| *other == adapter && *other_stand_in == stand_in)
            .count()
            > 1;
        match Path::new(file)
            .extension()
            .and_then(|extension| extension.to_str())
        {
            Some(extension) if shared => format!("{name} {extension}"),
            _ => name,
        }
    }

    /// The rows whose game is held: where that emulator is the automatic
    /// route with a working copy (Flycast on Dreamcast, DuckStation on a
    /// PlayStation CHD but not on a CUE sheet the reviewed core plays,
    /// Hatari as the incumbent Atari ST route), and where Play would ask with a working copy but another route would start the
    /// game by itself without it. Every other row plays exactly as with no
    /// choice, in the RetroArch core Play already uses.
    const HELD_ROWS: &[&str] = &[
        "azahar+unreviewed core",
        "desmume+melonds",
        "duckstation chd",
        "flycast",
        "hatari",
        "melonds+desmume",
        "openmsx+unreviewed core",
        "pcsx2+unreviewed core",
        "snes9x+unreviewed core",
    ];

    /// Held rows whose way out cannot build a real launch request here, each
    /// with its reason. Every other held row must offer one through the real
    /// gate; an unnamed row without one fails.
    const NO_REQUEST_IN_UNIT_TEST: &[(&str, &str)] = &[
        (
            "desmume+melonds",
            "melonDS's request needs its settings folder and program rediscovered; that discovery is covered with a fake program in melonds_tests, not started here",
        ),
        (
            "duckstation chd",
            "the only stand-in, the reviewed Beetle PSX core, carries RetroArchChdSupportUnconfirmed on a CHD, so RetroArch builds no Play request for it, held or not; Fix is the way out",
        ),
    ];

    /// The launch input the Launch page and the held card see for `plan`:
    /// its game a real file of the same name, and the RetroArch fixture
    /// given a program to bind (this test binary, only looked at, never
    /// started). Every other emulator context is absent.
    fn real_gate_input(
        plan: &LaunchPlan,
        environment: &RetroArchEnvironmentReport,
        file: &str,
        dir: &Path,
    ) -> crate::launch_readiness_page::LaunchReadinessInput {
        let game = dir.join(Path::new(file).file_name().expect("a file name"));
        std::fs::write(&game, [0_u8; 0x200]).unwrap();
        let mut plan = plan.clone();
        for candidate in &mut plan.candidates {
            candidate.content.resolved_path = Some(game.clone());
            candidate.content.container =
                Some(archivefs_core::launch::LaunchContainerKind::PlainFile);
        }
        let mut environment = environment.clone();
        for profile in &mut environment.profiles {
            profile.evidence.executables =
                vec![EncodedPath::from_path(&std::env::current_exe().unwrap())];
        }
        crate::launch_readiness_page::LaunchReadinessInput::Plan {
            plan,
            retroarch: Some(crate::launch_readiness_page::retroarch_launch_context(
                &environment,
            )),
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

    /// Through the real gate (never `|_| true`): the route "Play once
    /// using …" names on the held card, with the launch request it really
    /// builds once chosen. "Choose another emulator" asks the same gate.
    fn way_out(
        input: &crate::launch_readiness_page::LaunchReadinessInput,
    ) -> Option<(
        LaunchCandidate,
        crate::launch_readiness_page::TypedLaunchRequest,
    )> {
        use crate::gui_v2::launch_readiness_summary::{held_choice_gated, play_once_route};
        use crate::launch_readiness_page::{LaunchReadinessInput, launchable_once, request_once};
        let LaunchReadinessInput::Plan { plan, .. } = input else {
            return None;
        };
        let launchable = |candidate: &LaunchCandidate| launchable_once(input, candidate);
        held_choice_gated(plan, &launchable)?.play_once?;
        let route = play_once_route(plan, &launchable)?;
        Some((route.clone(), request_once(input, route)?))
    }

    /// Systems no RetroArch core plays at all (no libretro core exists for
    /// them), so not even an unreviewed core can stand in there.
    const NO_LIBRETRO_CORE: &[&str] = &[
        "PS3",
        "PS4",
        "WiiU",
        "PlayStation Vita",
        "Xbox",
        "BBC Micro",
    ];

    /// Chosen emulators with no stand-in route of any kind: every system
    /// they play is in [`NO_LIBRETRO_CORE`] and offers no other standalone,
    /// so a held game has no "Play once" to offer.
    const NO_STAND_IN: &[(&str, &str)] = &[
        (
            "shadps4",
            "PS4: no RetroArch core exists, reviewed or not, and no other standalone",
        ),
        (
            "rpcs3",
            "PS3: no RetroArch core exists, reviewed or not, and no other standalone",
        ),
        (
            "cemu",
            "Wii U: no RetroArch core exists, reviewed or not, and no other standalone",
        ),
        (
            "vita3k",
            "PlayStation Vita: no RetroArch core exists, reviewed or not, and no other standalone",
        ),
        (
            "xemu",
            "Xbox: no RetroArch core exists, reviewed or not, and no other standalone",
        ),
        (
            "beebjit",
            "BBC Micro: no RetroArch core is reviewed for it and no other standalone plays it",
        ),
    ];

    /// A core `.info` naming only `database`, as the fixture RetroArch has.
    fn core_info(database: &str) -> CoreInfoFinding {
        CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: None,
            supported_extensions: Vec::new(),
            core_name: None,
            manufacturer: None,
            categories: None,
            database: Some(database.to_owned()),
            firmware: Vec::new(),
        }
    }

    /// Whether some system `adapter` plays has another route: a RetroArch
    /// core, reviewed or not (every system but those in
    /// [`NO_LIBRETRO_CORE`]), or another standalone.
    fn has_stand_in(adapter: &str) -> bool {
        platforms_for_standalone_adapter(adapter)
            .into_iter()
            .any(|platform| {
                !retroarch_launch_core_hints(platform).is_empty()
                    || !NO_LIBRETRO_CORE.contains(&platform)
                    || archivefs_core::launch::launch_compatibility_for_platform(platform)
                        .is_some_and(|row| {
                            row.standalone_adapters
                                .iter()
                                .any(|other| *other != adapter)
                        })
            })
    }

    /// From the platform map: the first system `adapter` is offered for
    /// that accepts `file` and has a RetroArch core of the row's kind
    /// (the reviewed one, or [`UNREVIEWED_CORE`]), that core's stem, and a
    /// database name its `.info` would carry that resolves to the system
    /// (the registry's name, id or a folder alias, checked with
    /// `retroarch_platform_matches`). A standalone stand-in has no core:
    /// the first system that accepts `file` and offers both emulators.
    fn stand_in_for(
        adapter: &str,
        file: &str,
        stand_in: StandIn,
    ) -> Option<(&'static str, Option<(&'static str, String)>)> {
        let extension = Path::new(file).extension()?.to_str()?.to_ascii_lowercase();
        platforms_for_standalone_adapter(adapter)
            .into_iter()
            .find_map(|platform| {
                if !extension_narrows_candidate(&extension, platform) {
                    return None;
                }
                let core = match stand_in {
                    StandIn::ReviewedCore => *retroarch_launch_core_hints(platform).first()?,
                    StandIn::UnreviewedCore => {
                        assert!(
                            !retroarch_launch_core_hints(platform).contains(&UNREVIEWED_CORE),
                            "{platform}"
                        );
                        UNREVIEWED_CORE
                    }
                    StandIn::Standalone(other) => {
                        return platforms_for_standalone_adapter(other)
                            .contains(&platform)
                            .then_some((platform, None));
                    }
                };
                let registry = archivefs_core::platform::platform_by_id(platform)?;
                let database = [registry.display_name, registry.id]
                    .into_iter()
                    .chain(registry.folder_aliases.iter().copied())
                    .find(|name| retroarch_platform_matches(&core_info(name), platform))?;
                Some((platform, Some((core, database.to_owned()))))
            })
    }

    /// The owner's rule for every emulator in [`CHOOSABLE`]: chosen and
    /// gone, where that emulator is the game's automatic route, the game is
    /// held with the three ways on (Fix, Play once using RetroArch, Choose
    /// another emulator); repaired, it starts; where it is not the
    /// automatic route (opt-in, never offered first, or stopped by a later
    /// check too), the game plays exactly as with no choice. Every
    /// emulator is a row that runs, or a named exception with no stand-in;
    /// none skips itself.
    #[test]
    fn every_chosen_emulator_is_held_never_replaced_and_starts_once_repaired() {
        for entry in CHOOSABLE {
            let row = ROW_GAMES
                .iter()
                .any(|(adapter, _, _)| *adapter == entry.adapter_id);
            let exception = NO_STAND_IN
                .iter()
                .find(|(adapter, _)| *adapter == entry.adapter_id);
            assert_ne!(
                row,
                exception.is_some(),
                "{} must be exactly one of a table row or a NO_STAND_IN exception",
                entry.adapter_id
            );
            if let Some((adapter, reason)) = exception {
                assert!(!reason.is_empty(), "{adapter}");
                assert!(
                    !platforms_for_standalone_adapter(adapter).is_empty(),
                    "{adapter} plays no system"
                );
                assert!(
                    !has_stand_in(adapter),
                    "{adapter} has a stand-in route, so it needs a table row, not: {reason}"
                );
            }
        }
        let row_adapters = ROW_GAMES.iter().map(|(adapter, _, _)| adapter);
        for adapter in row_adapters.chain(NO_STAND_IN.iter().map(|(adapter, _)| adapter)) {
            assert!(
                CHOOSABLE.iter().any(|entry| entry.adapter_id == *adapter),
                "{adapter} is not a choosable emulator"
            );
        }

        let mut held_for = Vec::new();
        let mut ran = Vec::new();
        for &(adapter, file, stand_in) in ROW_GAMES {
            let name = row_name(adapter, file, stand_in);
            let entry = CHOOSABLE
                .iter()
                .find(|entry| entry.adapter_id == adapter)
                .unwrap_or_else(|| panic!("{adapter} is not choosable"));
            let (platform, core) = stand_in_for(adapter, file, stand_in)
                .unwrap_or_else(|| panic!("{name}: no system with that stand-in for {file}"));
            assert!(offered_for(entry.choice_id, platform), "{name} {platform}");
            let environment = match core {
                Some((core, database)) => retroarch(&[(core, database.as_str())]),
                None => retroarch(&[]),
            };
            // The other standalone emulator, with a usable settings folder.
            let others: Vec<StandaloneProfileInput> = match stand_in {
                StandIn::Standalone(other) => vec![StandaloneProfileInput {
                    adapter_id: other,
                    profile_id: format!("{other}:usable"),
                    profile_path: None,
                    eligible: true,
                    firmware: FirmwareReadiness::NotRequired,
                }],
                StandIn::ReviewedCore | StandIn::UnreviewedCore => Vec::new(),
            };
            // The stand-in route: what "Play once" would start.
            let is_stand_in = |candidate: &LaunchCandidate| match stand_in {
                StandIn::Standalone(other) => matches!(
                    candidate.target,
                    LaunchTarget::Standalone { adapter_id, .. } if adapter_id == other
                ),
                StandIn::ReviewedCore | StandIn::UnreviewedCore => {
                    matches!(candidate.target, LaunchTarget::RetroArchCore { .. })
                }
            };
            let (identity, content) = game(platform, file);
            let (plan, found) = plan_with_choice(
                platform,
                file,
                &others,
                &environment,
                (entry.choice_id, ChosenCopyProblem::Gone, Some("/apps/gone")),
            );
            assert!(
                found.iter().any(|unusable| unusable.adapter_id == adapter),
                "{adapter} {platform}: the gone choice is explained"
            );
            let mut with_entry = others.clone();
            add_missing_entries(&mut with_entry, &found);
            let leads = would_lead(&identity, &content, &with_entry, &environment, &[], adapter);
            let mut today = plan_today(platform, file, &others, &environment);
            crate::launch_readiness_page::flycast::prefer_standalone(&mut today, &[]);
            if leads && only_the_chosen_copy_stops(&plan, adapter) {
                held_for.push(name.clone());
                assert!(held(&plan), "{name} {platform}: {plan:?}");
                // Nothing starts by itself: no stand-in takes over.
                assert_eq!(automatic(&plan), None, "{name} {platform}: {plan:?}");
                let card = held_choice(&plan).expect("held card");
                assert!(
                    !card.fixes.is_empty() || card.unfixable.is_some(),
                    "{adapter}: {card:?}"
                );
                assert!(
                    card.line.starts_with(&format!(
                        "Your chosen {} can't start this game",
                        entry.display_name
                    )),
                    "{}",
                    card.line
                );
                // The stand-in is offered once only when it can start the
                // game: then "Play once" is offered, never otherwise.
                assert_eq!(
                    card.play_once.is_some(),
                    plan.candidates.iter().any(|candidate| {
                        is_stand_in(candidate)
                            && candidate.readiness != LaunchReadiness::Blocked
                            && candidate.blockers.is_empty()
                    }),
                    "{name}: {card:?}"
                );
                if name == "duckstation chd" {
                    // Beetle PSX may not read a CHD: Fix, never Play once.
                    // `card` offers every unblocked route (`held_choice`
                    // gates nothing); the real gate is checked below.
                    assert!(!card.fixes.is_empty(), "{name}: {card:?}");
                }
                // Repaired: a usable copy, and it is the route again, or
                // (beside an unreviewed core or another emulator) Play asks
                // again exactly as before it went.
                let mut repaired_profiles = others.clone();
                repaired_profiles.push(StandaloneProfileInput {
                    adapter_id: adapter,
                    profile_id: format!("{adapter}:repaired"),
                    profile_path: None,
                    eligible: true,
                    firmware: FirmwareReadiness::NotRequired,
                });
                let mut repaired = plan_today(platform, file, &repaired_profiles, &environment);
                crate::launch_readiness_page::flycast::prefer_standalone(&mut repaired, &[]);
                let own_route = |target: Option<&LaunchTarget>| {
                    matches!(
                        target,
                        Some(LaunchTarget::Standalone { adapter_id, .. }) if *adapter_id == adapter
                    )
                };
                if stand_in == StandIn::ReviewedCore {
                    assert!(
                        own_route(automatic(&repaired)),
                        "{name} {platform}: {repaired:?}"
                    );
                } else {
                    assert_eq!(
                        automatic(&repaired),
                        None,
                        "{name} {platform}: {repaired:?}"
                    );
                    assert!(
                        repaired.candidates.iter().any(|candidate| {
                            own_route(Some(&candidate.target))
                                && candidate.readiness != LaunchReadiness::Blocked
                        }),
                        "{name} {platform}: {repaired:?}"
                    );
                }
                assert_eq!(held_choice(&repaired), None);
                // The real gate: a held game always has a way out that
                // really starts, unless the row is named with its reason.
                let _worker = crate::storage_gate::as_worker();
                let dir = tempfile::tempdir().unwrap();
                let input = real_gate_input(&plan, &environment, file, dir.path());
                if !NO_REQUEST_IN_UNIT_TEST.iter().any(|(row, _)| *row == name) {
                    let (route, _request) = way_out(&input).unwrap_or_else(|| {
                        panic!("{name} {platform}: held with no Play once that builds a request")
                    });
                    assert!(is_stand_in(&route), "{name}: {route:?}");
                }
                if name == "duckstation chd" {
                    // Through the real gate the held card offers no Play
                    // once, and keeps its Fix.
                    use crate::launch_readiness_page::{LaunchReadinessInput, launchable_once};
                    let LaunchReadinessInput::Plan {
                        plan: gate_plan, ..
                    } = &input
                    else {
                        panic!("{name}: a plan input");
                    };
                    let gated = crate::gui_v2::launch_readiness_summary::held_choice_gated(
                        gate_plan,
                        &|candidate| launchable_once(&input, candidate),
                    )
                    .expect("held card");
                    assert!(gated.play_once.is_none(), "{name}: {gated:?}");
                    assert!(!gated.fixes.is_empty(), "{name}: {gated:?}");
                    assert!(way_out(&input).is_none(), "{name}");
                }
            } else {
                // Never the automatic route, or a later check stops it too
                // (see `explain`): nothing is held and nothing changes.
                assert!(!held(&plan), "{name} {platform}: {plan:?}");
                assert_eq!(automatic(&plan), automatic(&today), "{name} {platform}");
            }
            ran.push(name);
        }
        assert_eq!(ran.len(), ROW_GAMES.len(), "{ran:?}");
        // The whole expected list, not a sample: exactly these rows are held.
        held_for.sort_unstable();
        assert_eq!(held_for, HELD_ROWS, "{held_for:?}");
        for (row, reason) in NO_REQUEST_IN_UNIT_TEST {
            assert!(HELD_ROWS.contains(row), "{row} is not held: {reason}");
            assert!(!reason.is_empty(), "{row}");
        }
    }

    /// An unreadable choices file holds a game for an emulator the player may
    /// never have chosen: the held line says the saved choices can't be
    /// read, never that a chosen copy is gone.
    #[test]
    fn an_unreadable_choices_file_holds_with_its_own_words() {
        use archivefs_core::emulator_install_choice::{
            choices_unreadable_sentence, chosen_copy_problem, set_unreadable_for_test,
        };
        let kept = PathBuf::from("/cfg/choices.json.unreadable-1");
        set_unreadable_for_test(Some(kept.clone()));
        let entry = CHOOSABLE
            .iter()
            .find(|entry| entry.adapter_id == "flycast")
            .expect("Flycast is choosable");
        let problem = chosen_copy_problem(entry.choice_id);
        set_unreadable_for_test(None);
        let problem = problem.expect("unreadable choices are a problem");
        assert!(
            matches!(problem, ChosenCopyProblem::ChoicesUnreadable { .. }),
            "{problem:?}"
        );
        let (platform, core) =
            stand_in_for("flycast", "/g/game.gdi", StandIn::ReviewedCore).expect("Dreamcast");
        let (core, database) = core.expect("a reviewed core");
        let (plan, _) = plan_with_choice(
            platform,
            "/g/game.gdi",
            &[],
            &retroarch(&[(core, database.as_str())]),
            (entry.choice_id, problem, None),
        );
        let card = held_choice(&plan).expect("held");
        let said = choices_unreadable_sentence(entry.display_name, &kept);
        assert!(card.line.starts_with(&said), "{}", card.line);
        assert!(!card.line.contains("Your chosen"), "{}", card.line);
        assert!(!card.line.contains("can't be found"), "{}", card.line);
    }

    /// melonDS chosen and gone, DeSmuME working and no RetroArch core: the
    /// held card's "Play once" is offered and really builds a DeSmuME
    /// request, though the hold marks DeSmuME with a warning its own offer
    /// refuses (the offer judges the plan as it would be once chosen).
    #[test]
    fn a_gone_melonds_with_a_working_desmume_plays_once_in_desmume() {
        let platform = "Nintendo DS";
        let file = "/g/a.nds";
        let environment = retroarch(&[]);
        let desmume = [StandaloneProfileInput {
            adapter_id: "desmume",
            profile_id: "desmume:usable".into(),
            profile_path: None,
            eligible: true,
            firmware: FirmwareReadiness::NotRequired,
        }];
        let (plan, _) = plan_with_choice(
            platform,
            file,
            &desmume,
            &environment,
            ("melonDS", ChosenCopyProblem::Gone, Some("/apps/gone")),
        );
        assert!(held(&plan), "{plan:?}");
        let stand_in = plan
            .candidates
            .iter()
            .find(|candidate| {
                matches!(
                    candidate.target,
                    LaunchTarget::Standalone {
                        adapter_id: "desmume",
                        ..
                    }
                )
            })
            .expect("a DeSmuME route");
        // The hold's own warning is what DeSmuME's offer refuses.
        assert!(!stand_in.warnings.is_empty(), "{stand_in:?}");
        let _worker = crate::storage_gate::as_worker();
        let dir = tempfile::tempdir().unwrap();
        let input = real_gate_input(&plan, &environment, file, dir.path());
        let (route, request) = way_out(&input).expect("Play once is offered");
        assert!(
            matches!(
                route.target,
                LaunchTarget::Standalone {
                    adapter_id: "desmume",
                    ..
                }
            ),
            "{route:?}"
        );
        assert!(
            matches!(
                request,
                crate::launch_readiness_page::TypedLaunchRequest::Standalone(
                    crate::launch_readiness_page::StandaloneLaunchRequest::Desmume(_)
                )
            ),
            "DeSmuME is what starts"
        );
    }

    /// Once the chosen Flycast is ready (a usable settings folder, nothing
    /// stopped by the choice), `prefer_standalone` makes it the automatic
    /// route again exactly as on main, and the card says nothing extra.
    #[test]
    fn a_ready_chosen_flycast_is_promoted_over_retroarch_as_before() {
        let folder = StandaloneProfileInput {
            adapter_id: "flycast",
            profile_id: "flycast:/home/player/.config/flycast".into(),
            profile_path: None,
            eligible: true,
            firmware: FirmwareReadiness::NotRequired,
        };
        let (plan, _, found) = dreamcast_after_both_steps(&[folder], None, &[], &[]);
        assert!(found.is_empty(), "{found:?}");
        assert!(
            plan.candidates
                .iter()
                .all(|candidate| !stopped_by_chosen_copy(candidate))
        );
        assert!(
            matches!(
                automatic(&plan),
                Some(LaunchTarget::Standalone {
                    adapter_id: "flycast",
                    ..
                })
            ),
            "{plan:?}"
        );
        assert!(
            plan.candidates
                .iter()
                .filter(|candidate| matches!(candidate.target, LaunchTarget::RetroArchCore { .. }))
                .all(|candidate| candidate.preference != CandidatePreference::SoleEligible),
            "{plan:?}"
        );
        assert_eq!(
            crate::gui_v2::launch_readiness_summary::chosen_copy_aside(&plan),
            None
        );
        assert_eq!(held_choice(&plan), None);
        assert!(!held(&plan));
    }

    /// What later steps leave alone is only this module's own text: an
    /// installed Flycast's "not set up" reason is not one of them, so
    /// `prefer_standalone` still puts it on an entry no chosen copy stops.
    #[test]
    fn only_chosen_copy_text_is_kept_from_later_steps() {
        assert!(is_chosen_copy_text(&sentence(
            "Flycast",
            &ChosenCopyProblem::Gone,
            None
        )));
        assert!(is_chosen_copy_text(&not_used_sentence(
            "mGBA",
            "an AppImage",
            "RetroArch"
        )));
        assert!(is_chosen_copy_text(
            &archivefs_core::emulator_install_choice::choices_unreadable_sentence(
                "Flycast",
                Path::new("/kept/choices.toml")
            )
        ));
        assert!(!is_chosen_copy_text(
            archivefs_core::patch_manager::FLYCAST_NOT_SET_UP
        ));
        assert!(!is_chosen_copy_text(
            "the discovered profile is not eligible"
        ));
    }

    /// Azahar follows the shared rule: its choice is explained like every
    /// other program choice, and only for the 3DS.
    #[test]
    fn azahar_is_explained_like_every_program_choice() {
        assert!(offered_for("Azahar", "Nintendo 3DS"));
        assert!(!offered_for("Azahar", "PSX"));
        let found = unusable(
            &[],
            |id| (id == "Azahar").then_some(ChosenCopyProblem::Gone),
            |id| (id == "Azahar").then(|| "/apps/azahar.AppImage".to_owned()),
            |_| None,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].adapter_id, "azahar");
        assert!(
            found[0]
                .sentence
                .contains("looked for /apps/azahar.AppImage")
        );
    }

    /// Dolphin, chosen as the owner's AppImage and gone, beside a Flatpak
    /// settings folder and a native one that cannot start it: its own entry
    /// says the chosen copy can't be found, and the RetroArch core waits only
    /// when Dolphin would have been the GameCube game's automatic route.
    /// With no choice the game plays exactly as today.
    #[test]
    fn a_gone_dolphin_is_explained_on_its_entry_and_holds_only_where_it_would_lead() {
        const APPIMAGE: &str = "/home/player/Applications/Dolphin/Dolphin.AppImage";
        let folder = |id: &str| StandaloneProfileInput {
            adapter_id: "dolphin",
            profile_id: format!("dolphin:{id}"),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::NotRequired,
        };
        let profiles = [
            folder("/home/player/.config/dolphin-emu"),
            folder("/home/player/.var/app/org.DolphinEmu.dolphin-emu/config/dolphin-emu"),
        ];
        let environment = retroarch(&[("dolphin", "Nintendo - GameCube")]);
        assert!(offered_for("Dolphin", "GameCube") && offered_for("Dolphin", "Wii"));
        let (plan, found) = plan_with_choice(
            "GameCube",
            "/g/game.rvz",
            &profiles,
            &environment,
            ("Dolphin", ChosenCopyProblem::Gone, Some(APPIMAGE)),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        let said = detail_of(&plan, "dolphin").unwrap_or_default();
        assert_eq!(said, found[0].sentence);
        assert!(said.contains(&format!("looked for {APPIMAGE}")), "{said}");
        assert!(is_refusal(&said) && !is_not_ready(&said), "{said}");
        let (identity, content) = game("GameCube", "/g/game.rvz");
        let leads = would_lead(&identity, &content, &profiles, &environment, &[], "dolphin");
        assert_eq!(held(&plan), leads, "{plan:?}");
        if !leads {
            let today = plan_today("GameCube", "/g/game.rvz", &profiles, &environment);
            assert_eq!(automatic(&plan), automatic(&today));
        }
        // No choice: nothing is explained, held or changed.
        let unchosen = unusable(&profiles, |_| None, |_| None, |_| None);
        assert!(unchosen.is_empty(), "{unchosen:?}");
    }

    /// xemu chosen in Emulator Setup and gone (or a chosen Flatpak never
    /// opened, so not ready): the Xbox game is held on its card with the
    /// reason, Fix (or why nothing fixes it) and Choose another; there is
    /// no "Play once" (no other route plays Xbox) and nothing starts by
    /// itself. Repaired, xemu is the route again; with no choice nothing is
    /// explained.
    #[test]
    fn a_gone_or_unready_chosen_xemu_holds_the_xbox_game_and_starts_nothing() {
        const GAME: &str = "/g/game.iso";
        let folder = |eligible| StandaloneProfileInput {
            adapter_id: "xemu",
            profile_id: "xemu:/home/player/.local/share/xemu/xemu".into(),
            profile_path: None,
            eligible,
            firmware: FirmwareReadiness::NotRequired,
        };
        assert!(offered_for("xemu", "Xbox") && !offered_for("xemu", "Xbox360"));
        let environment = retroarch(&[]);
        for (problem, chosen) in [
            (
                ChosenCopyProblem::Gone,
                "/home/player/Applications/xemu-kvm",
            ),
            (ChosenCopyProblem::NotReady, "the Flatpak app.xemu.xemu"),
        ] {
            let (plan, found) = plan_with_choice(
                "Xbox",
                GAME,
                &[folder(false)],
                &environment,
                ("xemu", problem.clone(), Some(chosen)),
            );
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].adapter_id, "xemu");
            // No other route plays Xbox, so nothing carries a "held" warning:
            // the only candidate is the chosen xemu, blocked by its own reason,
            // and the card below comes from that.
            assert!(
                plan.candidates
                    .iter()
                    .all(|candidate| candidate.readiness == LaunchReadiness::Blocked),
                "{problem:?}: {plan:?}"
            );
            assert_eq!(automatic(&plan), None, "{problem:?}: {plan:?}");
            let card = held_choice(&plan).expect("held card");
            assert!(
                card.line
                    .starts_with("Your chosen xemu can't start this game"),
                "{}",
                card.line
            );
            assert!(
                !card.fixes.is_empty() || card.unfixable.is_some(),
                "{card:?}"
            );
            assert!(card.play_once.is_none(), "{card:?}");
        }
        // Repaired: xemu is the route Play starts again.
        let repaired = plan_today("Xbox", GAME, &[folder(true)], &environment);
        assert!(
            matches!(
                automatic(&repaired),
                Some(LaunchTarget::Standalone {
                    adapter_id: "xemu",
                    ..
                })
            ),
            "{repaired:?}"
        );
        assert_eq!(held_choice(&repaired), None);
        // No choice: nothing is explained.
        let unchosen = unusable(&[folder(false)], |_| None, |_| None, |_| None);
        assert!(unchosen.is_empty(), "{unchosen:?}");
    }

    /// Reviewer A point 4: the card's words name the one other xemu that can
    /// play once, and its drive when it differs; several send to Emulator
    /// Setup; the button parses back exactly what the words said.
    #[test]
    fn the_play_once_words_round_trip_and_name_the_other_drive() {
        use archivefs_core::patch_manager::XemuOnce;
        let program = XemuOnce::Program("/home/p/Applications/xemu-kvm".into());
        let said = xemu_once_sentence(std::slice::from_ref(&program), true);
        let (once, label) =
            xemu_once_from(&format!("The copy of xemu you chose can't be found.{said}"))
                .expect("offered");
        assert_eq!(once, program);
        assert!(label.contains("/home/p/Applications/xemu-kvm"), "{label}");
        assert!(label.contains("not the Flatpak's"), "{label}");
        // Both native: the same settings folder, nothing to say about a drive.
        let same = xemu_once_sentence(std::slice::from_ref(&program), false);
        let (_, label) = xemu_once_from(&same).unwrap();
        assert!(!label.contains("drive"), "{label}");
        // The Flatpak: its own drive and saves, named.
        let flatpak = xemu_once_sentence(&[XemuOnce::Flatpak], false);
        let (once, label) = xemu_once_from(&flatpak).unwrap();
        assert_eq!(once, XemuOnce::Flatpak);
        assert!(label.contains("own drive and saves"), "{label}");
        // Several, or none: no button, and the words say where to go.
        assert!(
            xemu_once_from(&xemu_once_sentence(&[XemuOnce::Flatpak, program], false)).is_none()
        );
        assert!(xemu_once_sentence(&[], false).is_empty());
    }
}
