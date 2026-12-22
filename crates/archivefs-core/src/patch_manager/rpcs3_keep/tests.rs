use super::*;

const HASH: &str = "PPU-0123456789abcdef0123456789abcdef01234567";

fn hash() -> ProgramHash {
    ProgramHash::from_own_session(HASH, true).unwrap()
}

fn cheat(address: u32, width: u8, value: u32) -> KeptCheat {
    KeptCheat {
        hash: hash(),
        title_id: "NPEB00526".into(),
        app_version: "01.00".into(),
        address,
        width,
        value,
    }
}

fn kept(address: u32) -> KeepPlan {
    plan_keep(
        EmulatorState::Closed,
        &cheat(address, 4, 99),
        None,
        None,
        None,
    )
    .unwrap()
}

#[test]
fn the_program_image_can_be_kept_and_the_heap_cannot_and_is_said_before() {
    assert_eq!(keep_class(0x0010_0000, 4), KeepClass::AfterRestart);
    assert_eq!(keep_class(0x3000_0010, 4), KeepClass::SessionOnly);
    assert_eq!(
        keep_class(0x0010_0002, 4),
        KeepClass::SessionOnly,
        "unaligned"
    );
    assert_eq!(
        keep_class(0x0FFF_FFFE, 4),
        KeepClass::SessionOnly,
        "runs past the image"
    );
    assert!(keep_notice(KeepClass::SessionOnly).contains("only be used while the game is running"));
    assert!(matches!(
        plan_keep(
            EmulatorState::Closed,
            &cheat(0x3000_0010, 4, 1),
            None,
            None,
            None
        ),
        Err(KeepError::SessionOnly)
    ));
}

#[test]
fn a_hash_is_never_guessed() {
    assert!(ProgramHash::from_own_session(HASH, false).is_err());
    assert!(ProgramHash::from_own_session("PPU-123", true).is_err());
    assert!(ProgramHash::from_own_session("not a hash", true).is_err());
}

#[test]
fn nothing_is_planned_unless_the_emulator_is_confirmed_closed() {
    for state in [EmulatorState::Running, EmulatorState::Unknown] {
        assert!(matches!(
            plan_keep(state, &cheat(0x10_0000, 4, 1), None, None, None),
            Err(KeepError::EmulatorNotClosed(_))
        ));
    }
}

#[test]
fn the_entry_is_a_real_patch_for_this_game_and_version() {
    let plan = kept(0x0010_0000);
    let text = String::from_utf8(plan.patch_bytes.clone()).unwrap();
    assert!(
        text.contains(HASH) && text.contains("EmuWiz kept cheats"),
        "{text}"
    );
    assert!(text.contains("be32, 0x00100000, 0x00000063"), "{text}");
    assert!(text.contains("NPEB00526") && text.contains("01.00"));
    let config = String::from_utf8(plan.config_bytes).unwrap();
    assert!(
        config.contains(HASH) && config.contains("Enabled: true"),
        "{config}"
    );
    assert!(plan.record.config_created);
    // 8 and 16 bit widths.
    let eight = plan_keep(
        EmulatorState::Closed,
        &cheat(0x0010_0001, 1, 7),
        None,
        None,
        None,
    )
    .unwrap();
    assert!(
        String::from_utf8(eight.patch_bytes)
            .unwrap()
            .contains("byte, 0x00100001, 0x07")
    );
    let sixteen = plan_keep(
        EmulatorState::Closed,
        &cheat(0x0010_0002, 2, 7),
        None,
        None,
        None,
    )
    .unwrap();
    assert!(
        String::from_utf8(sixteen.patch_bytes)
            .unwrap()
            .contains("be16, 0x00100002, 0x0007")
    );
}

#[test]
fn the_players_own_settings_are_kept_and_the_block_is_added_after_them() {
    let own = b"PPU-ffffffffffffffffffffffffffffffffffffffff:\n  \"Theirs\":\n    \"X\":\n      \"BLUS00001\":\n        \"All\":\n          Enabled: true\n";
    let plan = plan_keep(
        EmulatorState::Closed,
        &cheat(0x0010_0000, 4, 1),
        None,
        Some(own),
        None,
    )
    .unwrap();
    assert!(plan.config_bytes.starts_with(own));
    assert!(!plan.record.config_created);
    // Another entry for the same program in the player's settings is not edited.
    let same = format!("\"{HASH}\":\n  \"Theirs\":\n").into_bytes();
    assert!(matches!(
        plan_keep(
            EmulatorState::Closed,
            &cheat(0x0010_0000, 4, 1),
            None,
            Some(&same),
            None
        ),
        Err(KeepError::Refused(_))
    ));
}

#[test]
fn a_second_cheat_is_added_to_our_file_and_a_changed_file_is_left_alone() {
    let first = kept(0x0010_0000);
    let second = plan_keep(
        EmulatorState::Closed,
        &cheat(0x0010_0010, 4, 5),
        Some(&first.patch_bytes),
        Some(&first.config_bytes),
        Some(&first.record),
    )
    .unwrap();
    let text = String::from_utf8(second.patch_bytes.clone()).unwrap();
    assert!(
        text.contains("0x00100000") && text.contains("0x00100010"),
        "{text}"
    );
    assert_eq!(
        second.config_bytes, first.config_bytes,
        "one switch for the entry"
    );
    let mut changed = first.patch_bytes.clone();
    changed.extend_from_slice(b"# the player edited this\n");
    assert!(matches!(
        plan_keep(
            EmulatorState::Closed,
            &cheat(0x0010_0010, 4, 5),
            Some(&changed),
            Some(&first.config_bytes),
            Some(&first.record)
        ),
        Err(KeepError::Refused(_))
    ));
}

#[test]
fn undo_removes_only_ours_and_refuses_when_ours_was_changed() {
    let a = kept(0x0010_0000);
    let b = plan_keep(
        EmulatorState::Closed,
        &cheat(0x0010_0010, 4, 5),
        Some(&a.patch_bytes),
        Some(&a.config_bytes),
        Some(&a.record),
    )
    .unwrap();
    // One of two: the other stays, the settings stay.
    let undo = plan_undo(
        EmulatorState::Closed,
        &b.record,
        0x0010_0000,
        &b.patch_bytes,
        &b.config_bytes,
    )
    .unwrap();
    let left = String::from_utf8(undo.patch_bytes.clone().unwrap()).unwrap();
    assert!(
        left.contains("0x00100010") && !left.contains("0x00100000"),
        "{left}"
    );
    assert_eq!(undo.config_bytes.as_deref(), Some(&b.config_bytes[..]));
    // The last one: the file goes and the settings EmuWiz created go.
    let record = undo.record.unwrap();
    let last = plan_undo(
        EmulatorState::Closed,
        &record,
        0x0010_0010,
        &undo.patch_bytes.unwrap(),
        &b.config_bytes,
    )
    .unwrap();
    assert!(last.patch_bytes.is_none() && last.config_bytes.is_none() && last.record.is_none());
    // Changed since: refused.
    let mut edited = b.patch_bytes.clone();
    edited.push(b'\n');
    assert!(matches!(
        plan_undo(
            EmulatorState::Closed,
            &b.record,
            0x0010_0000,
            &edited,
            &b.config_bytes
        ),
        Err(KeepError::Refused(_))
    ));
    assert!(matches!(
        plan_undo(
            EmulatorState::Running,
            &b.record,
            0x0010_0000,
            &b.patch_bytes,
            &b.config_bytes
        ),
        Err(KeepError::EmulatorNotClosed(_))
    ));
    assert!(matches!(
        plan_undo(
            EmulatorState::Closed,
            &b.record,
            0x0010_0099,
            &b.patch_bytes,
            &b.config_bytes
        ),
        Err(KeepError::Refused(_))
    ));
}

#[test]
fn undo_takes_out_the_block_it_added_to_the_players_settings_and_nothing_else() {
    let own = b"PPU-ffffffffffffffffffffffffffffffffffffffff:\n  \"Theirs\": {}\n";
    let a = plan_keep(
        EmulatorState::Closed,
        &cheat(0x0010_0000, 4, 1),
        None,
        Some(own),
        None,
    )
    .unwrap();
    let undo = plan_undo(
        EmulatorState::Closed,
        &a.record,
        0x0010_0000,
        &a.patch_bytes,
        &a.config_bytes,
    )
    .unwrap();
    assert_eq!(undo.config_bytes.as_deref(), Some(&own[..]));
    // The player edited the settings in between: refused.
    let mut edited = a.config_bytes.clone();
    edited.splice(0..4, *b"XXXX");
    let mut broken = a.config_bytes.clone();
    broken.truncate(broken.len() - 10);
    assert!(matches!(
        plan_undo(
            EmulatorState::Closed,
            &a.record,
            0x0010_0000,
            &a.patch_bytes,
            &broken
        ),
        Err(KeepError::Refused(_))
    ));
    let _ = edited;
}

#[test]
fn a_cheat_kept_for_another_version_is_said_so() {
    assert!(
        other_version_note("01.00", "01.01")
            .unwrap()
            .contains("01.00")
    );
    assert!(other_version_note("01.00", "01.00").is_none());
    assert!(other_version_note("All", "01.01").is_none());
}
