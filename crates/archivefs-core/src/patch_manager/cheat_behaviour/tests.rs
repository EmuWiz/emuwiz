use super::*;

const GAMBATTE_SYSTEM: &str = "5427caf053dc4e4fb2b3da004d45e738bd36e011442f38c87b2a8fe8d653fd13";
const GAMBATTE_FLATPAK: &str = "b8fba61ecbb840723a7c64d771196b37931c50ba4d98874cccedfd69a8aa27a6";
const MGBA_SYSTEM: &str = "50a9a4c53a5ea8c9a308c6c67d5d945deabac4365b8c4d82f4b7cee325a8c334";
const NESTOPIA_FLATPAK: &str = "17b4dac19959b198253504286e31ef2b5d41ec7defd6027a6e6f11d5d2d1adf3";

fn ask(sha: Option<&str>, format: CodeFormat) -> CheatBehaviour {
    cheat_behaviour(&CheatQuestion {
        core_sha256: sha,
        format,
        kind: CodeKind::Continuous,
        multi_part: false,
        probed_off: None,
    })
}

#[test]
fn the_packaged_gambatte_keeps_a_gameshark_code_on_and_no_restart_is_offered() {
    let b = ask(Some(GAMBATTE_SYSTEM), CodeFormat::Memory);
    assert_eq!(b.support, CheatSupport::KnownFaulty);
    assert_eq!(b.off, OffBehaviour::AfterRestart);
    assert!(!b.restart_offered);
    assert!(b.fault.is_some());
}

#[test]
fn the_flatpak_gambatte_releases_both_kinds_live() {
    for f in [CodeFormat::Memory, CodeFormat::Patch] {
        let b = ask(Some(GAMBATTE_FLATPAK), f);
        assert_eq!(b.off, OffBehaviour::Live);
        assert_eq!(b.off_method, OffMethod::ResetAndResend);
    }
}

#[test]
fn mgba_releases_memory_codes_but_not_game_boy_game_genie() {
    assert_eq!(
        ask(Some(MGBA_SYSTEM), CodeFormat::Memory).off,
        OffBehaviour::Live
    );
    assert_eq!(
        ask(Some(MGBA_SYSTEM), CodeFormat::Patch).support,
        CheatSupport::KnownFaulty
    );
}

#[test]
fn an_unknown_build_or_disagreeing_games_are_untested_never_off() {
    assert_eq!(ask(None, CodeFormat::Memory).off, OffBehaviour::Untested);
    assert_eq!(
        ask(Some("00"), CodeFormat::Memory).off,
        OffBehaviour::Untested
    );
    // Nestopia's Game Genie results disagreed between games: not claimed.
    assert_eq!(
        ask(Some(NESTOPIA_FLATPAK), CodeFormat::Patch).off,
        OffBehaviour::Untested
    );
}

#[test]
fn a_one_time_code_has_nothing_to_switch_off_and_says_what_stays() {
    let b = cheat_behaviour(&CheatQuestion {
        core_sha256: Some(GAMBATTE_FLATPAK),
        format: CodeFormat::Memory,
        kind: CodeKind::OneTime,
        multi_part: false,
        probed_off: None,
    });
    assert_eq!(b.off, OffBehaviour::OneTime);
    assert!(b.reversal_note.is_some());
}

#[test]
fn nothing_is_claimed_for_switching_on_live_yet() {
    assert_eq!(
        ask(Some(GAMBATTE_FLATPAK), CodeFormat::Memory).turn_on_live,
        OffBehaviour::Untested
    );
}

#[test]
fn every_measured_row_is_a_unique_lower_case_sha256() {
    for (i, r) in MEASURED.iter().enumerate() {
        assert_eq!(r.0.len(), 64, "{}", r.1);
        assert!(
            r.0.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert!(
            MEASURED[..i].iter().all(|o| o.0 != r.0),
            "duplicate {}",
            r.1
        );
    }
}

#[test]
fn a_new_core_is_answered_by_its_own_check_and_a_check_outranks_the_table() {
    let probed = |sha, probed_off| {
        cheat_behaviour(&CheatQuestion {
            core_sha256: Some(sha),
            format: CodeFormat::Memory,
            kind: CodeKind::Continuous,
            multi_part: false,
            probed_off,
        })
    };
    // Never seen in the table.
    let b = probed("unknown-new-build", Some(ProbeAnswer::Works));
    assert_eq!(b.off, OffBehaviour::Live);
    // Table says faulty, this machine's check says it releases.
    let b = probed(GAMBATTE_SYSTEM, Some(ProbeAnswer::Works));
    assert_eq!(b.support, CheatSupport::Working);
    let b = probed(GAMBATTE_FLATPAK, Some(ProbeAnswer::Fails("It stayed on.")));
    assert_eq!(b.support, CheatSupport::KnownFaulty);
    assert_eq!(b.fault.as_deref(), Some("It stayed on."));
}
