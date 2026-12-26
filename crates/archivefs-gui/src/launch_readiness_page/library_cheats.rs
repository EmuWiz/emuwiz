//! Stage B: Play uses the cheats a person turned on for this game in EmuWiz's
//! own cheat library (Game Details), with no RetroArch menus. The cheats go
//! through the same canonical cheat launch as a ticked `.cht` file
//! (`retroarch_cheats::launch`): the person's own RetroArch settings (copied
//! whole, overrides and per-game options still applied), real saves backed
//! up first, the launch-owned cheat file applied on load, every check
//! repeated just before RetroArch starts.
//!
//! Plain Play is never slowed or changed for a game without cheats: the
//! library is only consulted for a cartridge-sized file whose core has an
//! EmuWiz cheat rule, outside any archive.

use super::retroarch_cheats::{self, Choice, Row};
use archivefs_core::cheat_finder::cheat_store::{CheatStore, GameKey};
use archivefs_core::cheat_finder::native_export;
use archivefs_core::cheat_finder::play_cheats::{self, PlayCheats, WhenNoneOn};
use archivefs_core::cheat_finder::retroarch_stdin::{build_check, flatpak::own_program};
use archivefs_core::cheat_finder::verified_builds::VerifiedBuilds;
use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::emulator_environment::retroarch::DiscoveryEnvironment;
use archivefs_core::game_identity::{
    IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
};
use archivefs_core::launch::cheat_runtime_retroarch::RetroArchCheatLaunch;
use archivefs_core::launch::libretro_probe::ProbeLauncher;
use archivefs_core::launch::retroarch_cheat_candidates::retroarch_launch_candidates;
use archivefs_core::launch::{
    Pcsx2LaunchRequest, RetroArchLaunchRequest, preflight_retroarch_cheat_launch,
};
use archivefs_core::patch_manager::{
    CheatApplicabilityIssue, CheatApplicabilityMatch, CheatApplicabilityReport,
    CheatApplicabilityState, CheatPackAssociation, CheatPackCatalogueGame,
    CheatPackIdentityRequirement, CheatPackLimits, UserCheatLibraryGame, preview_cheat_pack,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The largest game file looked at for cheats at Play (the cartridge
/// machines with cheat rules are all far smaller).
const MAX_GAME_BYTES: u64 = 8 * 1024 * 1024;

/// Whether this launch should go through the cheat launch: the core has an
/// EmuWiz cheat rule, the file is a plain cartridge-sized file outside any
/// archive, and a cheat is saved for exactly this file. With none turned on
/// they start off and can be switched on while the game runs (owner
/// 2026-12-13). Reads the file only when the first checks pass. Any doubt is
/// `false` (plain Play).
pub(crate) fn has_cheats(request: &RetroArchLaunchRequest) -> bool {
    saved_cheats(request).unwrap_or(false)
}

/// `None` where it cannot be told.
fn saved_cheats(request: &RetroArchLaunchRequest) -> Option<bool> {
    let content = &request.selected_content_path;
    if !native_export::has_rule_for_core(&request.core_stem)
        || archivefs_core::archive_mount_stage::is_staged_request(
            content,
            &request.expected_platform_id,
        )
    {
        return None;
    }
    let size = std::fs::symlink_metadata(content)
        .ok()
        .filter(|m| m.file_type().is_file() && m.len() <= MAX_GAME_BYTES)
        .map(|m| m.len())?;
    let root = CheatStore::default_root().ok()?;
    // Opening runs the store's recovery; a store that cannot be opened has
    // no usable cheats.
    let store = CheatStore::open(&root).ok()?;
    // Only a file the size of a game with cheats is read at all.
    if !store.game_sizes().is_ok_and(|sizes| sizes.contains(&size)) {
        return None;
    }
    let cheats = store.list(&GameKey::of_file(content).ok()?).ok()?;
    Some(!cheats.is_empty())
}

/// Said when a game whose cheats are all off could not be started with them
/// ready, and was started as usual.
pub(super) const NOT_READY: &str =
    "This game's cheats cannot be switched on while it runs this time: ";

/// Whether a PCSX2 Play should use the cheats turned on for this PlayStation
/// 2 disc in Game Details. Reads the disc's identity only when a game with
/// saved cheats has exactly its size. Any doubt is `false` (plain Play).
pub(crate) fn has_ps2_cheats_on(request: &Pcsx2LaunchRequest) -> bool {
    let Ok(root) = CheatStore::default_root() else {
        return false;
    };
    let Ok(store) = CheatStore::open(&root) else {
        return false;
    };
    play_cheats::ps2_key_if_saved(&store, &request.selected_content_path).is_some_and(|key| {
        store
            .list(&key)
            .is_ok_and(|cheats| cheats.iter().any(|c| c.enabled))
    })
}

/// Whether a PlayStation 2 disc of exactly `size` bytes may have cheats turned
/// on in Game Details: a game with saved cheats has exactly that size. Known
/// before a disc in a ZIP is unpacked (the size is in the ZIP's directory); a
/// size that matches is treated as "may", and the exact check follows unpacking.
pub(crate) fn ps2_cheats_may_be_on_for_size(size: u64) -> bool {
    let Ok(root) = CheatStore::default_root() else {
        return false;
    };
    let Ok(store) = CheatStore::open(&root) else {
        return false;
    };
    store
        .all_games()
        .is_ok_and(|games| cheat_size_matches(games.iter().map(|(key, _)| key.size), size))
}

/// The decision, without a store: a disc of `size` bytes may have cheats when a
/// game with saved cheats has exactly that size.
pub(crate) fn cheat_size_matches(
    sizes_with_cheats: impl IntoIterator<Item = u64>,
    size: u64,
) -> bool {
    sizes_with_cheats.into_iter().any(|have| have == size)
}

#[cfg(test)]
mod size_tests {
    use super::cheat_size_matches;

    #[test]
    fn a_disc_is_refused_only_when_a_game_with_cheats_has_its_size() {
        let sizes = [4_700_000_000_u64, 1_000_000_000];
        assert!(cheat_size_matches(sizes, 4_700_000_000));
        assert!(!cheat_size_matches(sizes, 4_700_000_001));
        assert!(!cheat_size_matches([], 4_700_000_000));
    }
}

/// Start the same game again without one cheat (owner 2026-12-13: an Off
/// that cannot be live is a controlled restart).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestartWithout {
    /// The cheat turned off, in the library too.
    pub(crate) off: String,
    /// The others that were on in the game, and stay on.
    pub(crate) keep: Vec<String>,
}

/// The worker's half: decides the cheats against the exact core RetroArch
/// will load, then starts the canonical cheat launch (or a plain one when
/// none can be used, after saying why on the page). With no cheat turned on
/// nothing about the cheats ever stops the game: it then starts as usual.
/// The second value is what the page says about cheats left out.
pub(super) fn launch(
    request: &RetroArchLaunchRequest,
    probe: &dyn ProbeLauncher,
    environment: &DiscoveryEnvironment,
    restart: Option<&RestartWithout>,
) -> Result<(RetroArchCheatLaunch, Option<String>), String> {
    let refuse = |why: String| format!("RetroArch was not started: {why}");
    let command = preflight_retroarch_cheat_launch(request, &HostReadOnlyFilesystem, environment)
        .map_err(|e| refuse(format!("{e:?}")))?;
    let root = CheatStore::default_root().map_err(refuse)?;
    let store = CheatStore::open(&root).map_err(refuse)?;
    // After an update of the core, before the game starts: the cheats saved
    // with the old one stay usable when the check passes.
    if let (Ok(on), Ok(retroarch)) = (
        GameKey::of_file(&request.selected_content_path).and_then(|k| store.list(&k)),
        own_program(&command.executable),
    ) {
        build_check::before_play(
            &on,
            &retroarch,
            &command.selection.core_library,
            request.expected_configuration_file.as_deref(),
            &VerifiedBuilds::at(&root),
        );
    }
    if let Some(restart) = restart {
        GameKey::of_file(&request.selected_content_path)
            .and_then(|key| store.set_enabled(&key, &restart.off, false))
            .map_err(refuse)?;
    }
    let play = play_cheats::prepare_with(
        &store,
        &root,
        &request.selected_content_path,
        &request.core_stem,
        &command.selection.core_library,
        restart.map(|r| r.keep.as_slice()),
        WhenNoneOn::Ready,
    )
    .map_err(refuse)?;
    let plain = || {
        retroarch_cheats::launch_selection(
            request,
            retroarch_cheats::empty_selection(),
            probe,
            environment,
        )
    };
    // The cheats were deleted just now.
    let Some(play) = play else {
        return Ok((plain()?, None));
    };
    let none_on = play.included.is_empty() && play.left_out.is_empty();
    let Some(source) = &play.source else {
        // None usable with this core: plain Play, and the page shows which
        // turned-on ones and why (never silently).
        return Ok((plain()?, left_out_note(&play)));
    };
    let with_cheats = from_library(request, source, &play)
        .and_then(|choice| retroarch_cheats::launch(request, &choice, probe, environment));
    match with_cheats {
        Ok(launched) => Ok((launched, left_out_note(&play))),
        Err(why) if none_on => {
            let why = why
                .strip_prefix("RetroArch was not started: ")
                .unwrap_or(&why);
            Ok((plain()?, Some(format!("{NOT_READY}{why}"))))
        }
        Err(why) => Err(why),
    }
}

/// What Game Details says when Play left out some turned-on cheats: the
/// summary and each cheat with its reason. `None` when none were left out.
pub(super) fn left_out_note(play: &PlayCheats) -> Option<String> {
    if play.left_out.is_empty() {
        return None;
    }
    let reasons: Vec<String> = play
        .left_out
        .iter()
        .map(|(cheat, why)| format!("\u{201c}{}\u{201d}: {why}", cheat.name))
        .collect();
    Some(format!(
        "{} Not used: {}.",
        play.summary(),
        reasons.join("; ")
    ))
}

fn fact(kind: IdentityKind, value: &str, content: &Path) -> IdentityEvidence {
    IdentityEvidence {
        kind,
        status: IdentityStatus::Verified,
        value: Some(value.into()),
        confidence: IdentityConfidence::StructuredMetadata,
        provenance: IdentityProvenance {
            archive_path: content.to_path_buf(),
            member_path: None,
            member_index: None,
            method: "SHA-256 read at Play from the game file EmuWiz's cheats are saved for".into(),
        },
        diagnostic: String::new(),
    }
}

/// A choice of exactly the library's cheats for this game, every one
/// ticked. The game's SHA-256 was read from the file just now and names the
/// cheats' store file, so the cheats are matched by content, not by title.
fn from_library(
    request: &RetroArchLaunchRequest,
    source: &Path,
    play: &PlayCheats,
) -> Result<Choice, String> {
    let name = source
        .file_name()
        .map(PathBuf::from)
        .ok_or("the cheats for Play have no file name")?;
    let title = request
        .selected_content_path
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let catalogue = [CheatPackCatalogueGame {
        game: UserCheatLibraryGame {
            game_id: request.expected_game_key.clone(),
            title: title.clone(),
            platform: Some(request.expected_platform_id.clone()),
            ..UserCheatLibraryGame::default()
        },
        facts: vec![fact(
            IdentityKind::LooseRomSha256,
            &play.game_sha256,
            &request.selected_content_path,
        )],
        revision: None,
    }];
    let association = CheatPackAssociation {
        title: Some(title),
        platform: Some(request.expected_platform_id.clone()),
        identities: vec![CheatPackIdentityRequirement {
            kind: IdentityKind::LooseRomSha256,
            value: play.game_sha256.clone(),
        }],
        ..CheatPackAssociation::default()
    };
    let preview = preview_cheat_pack(
        source,
        &catalogue,
        &BTreeMap::from([(name, association)]),
        &BTreeSet::new(),
        &CheatPackLimits::default(),
    )
    .map_err(|e| format!("RetroArch was not started: the cheats could not be prepared: {e}"))?;
    let game = preview
        .games
        .first()
        .ok_or("RetroArch was not started: the cheats did not match this game")?;
    let found = retroarch_launch_candidates(&preview, &game.key.clone());
    if found.candidates.len() != play.live.len() {
        return Err(format!(
            "RetroArch was not started: {} of {} cheats could be prepared",
            found.candidates.len(),
            play.live.len()
        ));
    }
    let mut choice = Choice::ticked(
        request,
        source,
        found
            .candidates
            .into_iter()
            .map(|candidate| {
                // Ticking the cheat on this game's own card is the review,
                // but only for a cheat matched to this exact file by content.
                let acknowledged = candidate
                    .variants
                    .iter()
                    .all(|v| reviewed_on_the_card(&v.applicability));
                Row {
                    candidate,
                    ticked: true,
                    variant: None,
                    acknowledged,
                }
            })
            .collect(),
        found.excluded,
    );
    // Turned on by the launch only after its memory-map check.
    choice.gb_bank1_wires = play.gb_bank1_wires.clone();
    choice.live = play.live.clone();
    Ok(choice)
}

/// Whether the person's tick on this game's Game Details card stands in for
/// the launch's "I reviewed this cheat for this game". Only when the cheat is
/// tied to this exact game file by its SHA-256 (read at Play) and the one
/// thing left unproven is whether the emulator, format or cheat engine
/// supports it, which no RetroArch cheat file can prove. Any identity doubt,
/// weaker match or other issue still needs the review on the launch page.
pub(super) fn reviewed_on_the_card(report: &CheatApplicabilityReport) -> bool {
    use CheatApplicabilityIssue as I;
    report.identity_match == CheatApplicabilityMatch::ExactHash
        && report.state == CheatApplicabilityState::NeedsReview
        && report.warnings.iter().all(|w| !w.is_hard_refusal())
        && report.blockers.iter().all(|b| {
            matches!(
                b,
                I::EmulatorCapabilityUnknown
                    | I::FormatCapabilityUnknown
                    | I::EngineCapabilityUnknown
            )
        })
}

#[cfg(test)]
mod tests;
