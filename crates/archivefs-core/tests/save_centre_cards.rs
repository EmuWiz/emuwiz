//! The Save Centre must list the memory cards the Memory cards page finds.
archivefs_core::install_test_environment!();

use archivefs_core::memory_card_manager::discovery::{card_state_roots, find_cards_in};
use archivefs_core::persistent_state_inventory::{
    PersistentStateRoot, PersistentStateType, StateEmulator, inventory_persistent_state,
};
use std::fs;

/// A raw PS1 card image: 128 KiB, "MC" at the start.
fn write_ps1_card(path: &std::path::Path) {
    let mut bytes = vec![0u8; 128 * 1024];
    bytes[0] = b'M';
    bytes[1] = b'C';
    fs::write(path, bytes).unwrap();
}

fn card_records(roots: &[PersistentStateRoot]) -> Vec<std::path::PathBuf> {
    inventory_persistent_state(roots)
        .records
        .into_iter()
        .filter(|record| record.state_type == PersistentStateType::MemoryCard)
        .map(|record| record.path)
        .collect()
}

#[test]
fn every_card_the_memory_cards_page_finds_is_a_card_in_the_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let saves = temp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    write_ps1_card(&saves.join("Game One.srm"));
    write_ps1_card(&saves.join("Game Two.srm"));
    fs::write(saves.join("notes.txt"), b"not a card").unwrap();

    let found = find_cards_in(&saves, Some("RetroArch"));
    assert_eq!(
        found.len(),
        2,
        "the Memory cards page lists both: {found:?}"
    );
    assert!(
        card_records(&[]).is_empty(),
        "with no roots the inventory lists no card (the defect)"
    );

    let roots = card_state_roots(&found, &[]);
    assert_eq!(roots.len(), 2);
    assert!(
        roots
            .iter()
            .all(|root| root.emulator == StateEmulator::RetroArch)
    );
    let mut listed = card_records(&roots);
    listed.sort();
    let mut expected: Vec<_> = found.iter().map(|card| card.path.clone()).collect();
    expected.sort();
    assert_eq!(listed, expected, "the same cards, no more, no fewer");
}

#[test]
fn a_card_inside_a_broader_root_is_one_card_not_a_save_and_a_card() {
    let temp = tempfile::tempdir().unwrap();
    let saves = temp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    write_ps1_card(&saves.join("Covered.srm"));

    let found = find_cards_in(&saves, Some("RetroArch"));
    // A saves folder root with no type hint, as a remembered root would be.
    let broad = vec![PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        &saves,
        None,
    )];
    let before = inventory_persistent_state(&broad);
    assert!(
        before
            .records
            .iter()
            .all(|record| record.state_type != PersistentStateType::MemoryCard),
        "the broad root alone lists no card (what the Save Centre showed)"
    );
    let mut roots = broad.clone();
    roots.extend(card_state_roots(&found, &broad));
    assert_eq!(
        roots.len(),
        2,
        "the card is added even under a broader root"
    );
    let mut inventory = inventory_persistent_state(&roots);
    inventory.keep_cards_as_cards();
    let at_path: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| record.path.ends_with("Covered.srm"))
        .collect();
    assert_eq!(at_path.len(), 1, "one entry for the file: {at_path:?}");
    assert_eq!(at_path[0].state_type, PersistentStateType::MemoryCard);
}

#[test]
fn a_card_that_is_already_its_own_root_is_not_added_again() {
    let temp = tempfile::tempdir().unwrap();
    write_ps1_card(&temp.path().join("One.srm"));
    let found = find_cards_in(temp.path(), Some("RetroArch"));
    let own = vec![PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        &found[0].path,
        Some(PersistentStateType::MemoryCard),
    )];
    assert!(card_state_roots(&found, &own).is_empty());
}

#[test]
fn a_card_a_broader_root_already_recognises_is_not_counted_twice() {
    let temp = tempfile::tempdir().unwrap();
    let saves = temp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    // `.mcr` is recognised as a card by either root.
    write_ps1_card(&saves.join("Both.mcr"));
    let found = find_cards_in(&saves, Some("RetroArch"));
    assert_eq!(found.len(), 1);
    let broad = vec![PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        &saves,
        None,
    )];
    let mut roots = broad.clone();
    roots.extend(card_state_roots(&found, &broad));
    let mut inventory = inventory_persistent_state(&roots);
    let both_roots = inventory
        .records
        .iter()
        .filter(|record| record.state_type == PersistentStateType::MemoryCard)
        .count();
    assert_eq!(both_roots, 2, "two roots reach the card: the scenario");
    inventory.keep_cards_as_cards();
    let cards: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| record.state_type == PersistentStateType::MemoryCard)
        .collect();
    assert_eq!(cards.len(), 1, "the card is counted once: {cards:?}");
}

#[test]
fn a_populated_srm_card_lists_the_save_inside_it() {
    let temp = tempfile::tempdir().unwrap();
    let saves = temp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    let path = saves.join("Filled.srm");
    write_ps1_card(&path);
    // Directory frame 1: a one-block save, with its XOR checksum.
    let mut bytes = fs::read(&path).unwrap();
    let frame = &mut bytes[128..256];
    frame[0] = 0x51;
    frame[4..8].copy_from_slice(&8192u32.to_le_bytes());
    frame[10..22].copy_from_slice(b"BASCUS-94163");
    frame[127] = frame[..127].iter().fold(0, |sum, value| sum ^ value);
    bytes[8192..8194].copy_from_slice(b"SC");
    fs::write(&path, bytes).unwrap();

    let found = find_cards_in(&saves, Some("RetroArch"));
    let broad = vec![PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        &saves,
        None,
    )];
    let mut roots = broad.clone();
    roots.extend(card_state_roots(&found, &broad));
    let mut inventory = inventory_persistent_state(&roots);
    inventory.keep_cards_as_cards();
    let inside: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| record.container_path.as_deref() == Some(path.as_path()))
        .collect();
    assert_eq!(inside.len(), 1, "the card's one save: {inventory:?}");
    assert_eq!(inside[0].state_type, PersistentStateType::NativeSave);
    assert_eq!(card_records(&roots).len(), 1);
}
