//! Stage B real-game defect (2026-12-02, Phantasy Star): Play with cheats
//! from Game Details refused the library's own cheat as "not proven to belong
//! to this game" and asked for a tick that page does not show. Every RetroArch
//! cheat file leaves emulator, format and engine support unproven, so every
//! ticked cheat was refused.

use super::*;
use archivefs_core::launch::cheat_launch_plan::{ApplicabilityVerdict, applicability_verdict};

const SHA: &str = "e3da6c99a309929100ffffa8a460f2ac6d174e1f2ea26b7e8c334d26e4b72f43";

const MEMORY: &str = "cheats = 1\n\
    cheat0_desc = \"Lots of meseta\"\ncheat0_code = \"\"\ncheat0_enable = \"false\"\n\
    cheat0_handler = \"1\"\ncheat0_memory_search_size = \"3\"\ncheat0_cheat_type = \"1\"\n\
    cheat0_value = \"39\"\ncheat0_address = \"1249\"\ncheat0_address_bit_position = \"0\"\n";

/// The reports Play builds, for a cheat file associated with the game either
/// by the file's SHA-256 (`exact`) or by title alone.
fn reports(exact: bool) -> Vec<CheatApplicabilityReport> {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join(format!("{SHA}.cht"));
    std::fs::write(&source, MEMORY).unwrap();
    let content = root.path().join("ps.sms");
    let catalogue = [CheatPackCatalogueGame {
        game: UserCheatLibraryGame {
            game_id: "ps".into(),
            title: "ps".into(),
            platform: Some("MasterSystem".into()),
            ..UserCheatLibraryGame::default()
        },
        facts: vec![fact(IdentityKind::LooseRomSha256, SHA, &content)],
        revision: None,
    }];
    let association = CheatPackAssociation {
        title: Some("ps".into()),
        platform: Some("MasterSystem".into()),
        identities: if exact {
            vec![CheatPackIdentityRequirement {
                kind: IdentityKind::LooseRomSha256,
                value: SHA.into(),
            }]
        } else {
            Vec::new()
        },
        ..CheatPackAssociation::default()
    };
    let name = PathBuf::from(source.file_name().unwrap());
    let preview = preview_cheat_pack(
        &source,
        &catalogue,
        &BTreeMap::from([(name, association)]),
        &BTreeSet::new(),
        &CheatPackLimits::default(),
    )
    .unwrap();
    let game = preview.games.first().unwrap();
    let found = retroarch_launch_candidates(&preview, &game.key.clone());
    assert_eq!(found.candidates.len(), 1, "{:?}", found.excluded);
    found.candidates[0]
        .variants
        .iter()
        .map(|v| v.applicability.clone())
        .collect()
}

#[test]
fn a_cheat_tied_to_this_exact_file_is_reviewed_by_ticking_it_on_the_card() {
    for report in reports(true) {
        // The launch still calls it unproven (support is unknowable)...
        assert_eq!(
            applicability_verdict(&report),
            ApplicabilityVerdict::ReviewRequired
        );
        // ...and the card's tick is the review, for this exact file only.
        assert!(reviewed_on_the_card(&report), "{report:?}");
    }
}

#[test]
fn a_cheat_matched_only_by_title_still_needs_the_launch_page_review() {
    for report in reports(false) {
        assert_ne!(report.identity_match, CheatApplicabilityMatch::ExactHash);
        assert!(!reviewed_on_the_card(&report), "{report:?}");
    }
}

#[test]
fn identity_doubt_or_any_other_issue_is_never_reviewed_by_the_card() {
    let report = reports(true).remove(0);
    let mut conflicting = report.clone();
    conflicting
        .blockers
        .push(CheatApplicabilityIssue::ConflictingIdentity);
    assert!(!reviewed_on_the_card(&conflicting));
    let mut weaker = report.clone();
    weaker.identity_match = CheatApplicabilityMatch::VerifiedIdentifier;
    assert!(!reviewed_on_the_card(&weaker));
    let mut other_state = report;
    other_state.state = CheatApplicabilityState::MissingRequiredEvidence;
    assert!(!reviewed_on_the_card(&other_state));
}

fn saved(name: &str) -> archivefs_core::cheat_finder::cheat_store::SavedCheat {
    use archivefs_core::cheat_finder::cheat_store::{KIND_FREEZE, SavedCheat, Stage};
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "seen here".into(),
        profile: "sms".into(),
        region: "RAM".into(),
        address: 0xc4e1,
        ty: "u8".into(),
        value: 39,
        kind: KIND_FREEZE.into(),
        enabled: true,
        core_sha256: "ab".repeat(32),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

/// Codex P2 on #626: a turned-on cheat Play could not use is named on Game
/// Details with its reason, never dropped silently.
#[test]
fn play_names_every_turned_on_cheat_it_left_out_and_why() {
    let mut play = PlayCheats {
        game_sha256: SHA.into(),
        source: None,
        included: Vec::new(),
        ready: Vec::new(),
        left_out: Vec::new(),
        gb_bank1_wires: Vec::new(),
        live: Vec::new(),
    };
    assert_eq!(left_out_note(&play), None);
    play.left_out = vec![
        (
            saved("Lots of meseta"),
            "it was found with a different emulator".into(),
        ),
        (saved("Max level"), "it changes the value once".into()),
    ];
    let note = left_out_note(&play).unwrap();
    assert!(
        note.starts_with("2 cheats on, but none can be used with this emulator."),
        "{note}"
    );
    assert!(
        note.contains("\u{201c}Lots of meseta\u{201d}: it was found with a different emulator"),
        "{note}"
    );
    assert!(
        note.contains("\u{201c}Max level\u{201d}: it changes the value once"),
        "{note}"
    );
    play.included = vec![saved("Infinite lives")];
    assert!(
        left_out_note(&play)
            .unwrap()
            .starts_with("Plays with 1 cheat on; 2 cannot be used")
    );
}

/// Owner 2026-12-03: three outcomes. Verified says nothing; unsupported
/// tracking is neutral information; tracking that applies but could not be
/// verified is a warning that needs attention and, while the game runs, says
/// the game is fine.
#[test]
fn an_unwitnessed_cheat_session_is_explained_and_a_witnessed_one_is_quiet() {
    use crate::launch_readiness_page::cheat_tracking_warning;
    use archivefs_core::sram_provenance::{
        CHEAT_TRACKING_UNSUPPORTED, CHEAT_TRACKING_UNVERIFIED, CheatTracking,
    };
    assert_eq!(cheat_tracking_warning(&CheatTracking::Verified, true), None);
    assert_eq!(
        cheat_tracking_warning(&CheatTracking::Verified, false),
        None
    );
    let why = format!("{CHEAT_TRACKING_UNVERIFIED}the game file's fingerprint could not be read.");
    let failed = CheatTracking::Failed(why.clone());
    let running = cheat_tracking_warning(&failed, true).unwrap();
    assert!(running.attention);
    assert!(
        running.text.starts_with(CHEAT_TRACKING_UNVERIFIED),
        "{running:?}"
    );
    assert!(
        running.text.ends_with("The game is running normally."),
        "{running:?}"
    );
    let ended = cheat_tracking_warning(&failed, false).unwrap();
    assert!(ended.attention);
    assert_eq!(ended.text, why);
    let unsupported = CheatTracking::Unsupported(CHEAT_TRACKING_UNSUPPORTED.into());
    for running in [true, false] {
        let note = cheat_tracking_warning(&unsupported, running).unwrap();
        assert!(
            !note.attention,
            "unsupported tracking never needs attention"
        );
        assert_eq!(note.text, CHEAT_TRACKING_UNSUPPORTED);
    }
}

/// Owner 2026-12-03 release: a cheat session on a save made before EmuWiz
/// tracked it is neutral information on Game Details and never an Activity
/// item; any other unverified session stays a warning.
#[test]
fn a_save_made_before_tracking_is_a_neutral_note() {
    use crate::launch_readiness_page::cheat_tracking_warning;
    use archivefs_core::sram_provenance::{
        CHEAT_TRACKING_BEFORE_TRACKING, CHEAT_TRACKING_UNVERIFIED, CheatTracking,
    };
    let before = CheatTracking::Failed(CHEAT_TRACKING_BEFORE_TRACKING.into());
    assert!(before.is_made_before_tracking());
    for running in [true, false] {
        let note = cheat_tracking_warning(&before, running).unwrap();
        assert!(
            !note.attention,
            "made before tracking never needs attention"
        );
        assert_eq!(note.text, CHEAT_TRACKING_BEFORE_TRACKING);
    }
    let failed = CheatTracking::Failed(format!("{CHEAT_TRACKING_UNVERIFIED}the save changed."));
    assert!(!failed.is_made_before_tracking());
    assert!(cheat_tracking_warning(&failed, false).unwrap().attention);
}
