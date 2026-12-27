//! Focused tests for TOSEC release-pack inventory, classification, selection,
//! persistence and registration. Every fixture is a small synthetic pack in a
//! temporary directory; nothing network-facing exists in this module.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::*;
use crate::dat::sources::DatSourceOwnership;

const AMIGA_GAMES_FLOPPY_DAT: &str = r#"<?xml version="1.0"?>
<datafile>
  <header>
    <name>Amiga - Games - Floppy</name>
    <description>Amiga - Games - Floppy (TOSEC-v2021-01-09)</description>
    <version>2021-01-09</version>
    <author>TOSEC</author>
    <homepage>https://www.tosecdev.org/</homepage>
  </header>
  <game name="Test Game (Europe)">
    <rom name="Test Game (Europe).adf" size="4" crc="00000001" md5="00000000000000000000000000000001" sha1="0000000000000000000000000000000000000001"/>
  </game>
  <game name="Another Game (Europe)">
    <rom name="Another Game (Europe).adf" size="4" crc="00000002" md5="00000000000000000000000000000002" sha1="0000000000000000000000000000000000000002"/>
  </game>
</datafile>
"#;

fn dat_xml(name: &str, description: &str, version: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<datafile>
  <header>
    <name>{name}</name>
    <description>{description}</description>
    <version>{version}</version>
    <author>TOSEC</author>
    <homepage>https://www.tosecdev.org/</homepage>
  </header>
  <game name="Test Entry (Europe)">
    <rom name="Test Entry (Europe).bin" size="4" crc="0000000a" md5="0000000000000000000000000000000a" sha1="000000000000000000000000000000000000000a"/>
  </game>
</datafile>
"#
    )
}

struct PackFixture {
    _root: tempfile::TempDir,
    pack_root: PathBuf,
}

impl PackFixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let pack_root = root.path().join("TOSEC_pack_2021");
        std::fs::create_dir_all(&pack_root).unwrap();
        Self {
            _root: root,
            pack_root,
        }
    }

    fn write_dat(&self, relative: &[&str], contents: &str) -> PathBuf {
        let mut path = self.pack_root.clone();
        for segment in relative {
            path.push(segment);
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// A representative synthetic official-style pack.
    fn standard() -> Self {
        let fixture = Self::new();
        fixture.write_dat(
            &["Amiga", "Amiga - Games - Floppy (TOSEC-v2021-01-09).dat"],
            AMIGA_GAMES_FLOPPY_DAT,
        );
        fixture.write_dat(
            &[
                "ZX Spectrum",
                "ZX Spectrum - Games - Tape (TOSEC-v2021-01-09).dat",
            ],
            &dat_xml(
                "ZX Spectrum - Games - Tape",
                "ZX Spectrum - Games - Tape (TOSEC-v2021-01-09)",
                "2021-01-09",
            ),
        );
        fixture.write_dat(
            &[
                "ZX Spectrum",
                "ZX Spectrum - Firmware (TOSEC-v2021-01-09).dat",
            ],
            &dat_xml(
                "ZX Spectrum - Firmware",
                "ZX Spectrum - Firmware (TOSEC-v2021-01-09)",
                "2021-01-09",
            ),
        );
        fixture.write_dat(
            &["ZX Spectrum", "ZX Spectrum - Demos (TOSEC-v2021-01-09).dat"],
            &dat_xml(
                "ZX Spectrum - Demos",
                "ZX Spectrum - Demos (TOSEC-v2021-01-09)",
                "2021-01-09",
            ),
        );
        // An unclassifiable catalogue: stays Everything Else.
        fixture.write_dat(
            &[
                "Mystery System",
                "Mystery System - Weird Stuff (TOSEC-v2021-01-09).dat",
            ],
            &dat_xml(
                "Mystery System - Weird Stuff",
                "Mystery System - Weird Stuff (TOSEC-v2021-01-09)",
                "2021-01-09",
            ),
        );
        // Non-DAT junk that must never enter the inventory.
        std::fs::write(fixture.pack_root.join("readme.txt"), "not a dat").unwrap();
        std::fs::write(
            fixture.pack_root.join("cover.png"),
            [0_u8, 1, 2, 3].as_slice(),
        )
        .unwrap();
        fixture
    }
}

fn find_dat<'a>(inventory: &'a TosecPackInventory, leaf: &str) -> &'a TosecPackDat {
    inventory
        .dats
        .iter()
        .find(|dat| dat.relative_path.to_string_lossy().contains(leaf))
        .unwrap_or_else(|| panic!("{leaf} missing from inventory"))
}

fn managed_fixture() -> (PackFixture, TosecPackInventory, BTreeSet<TosecSelectionKey>) {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut selections = BTreeSet::new();
    selections.insert(find_dat(&inventory, "Amiga - Games - Floppy").selection_key());
    (fixture, inventory, selections)
}

fn managed_store() -> (tempfile::TempDir, TosecManagedSnapshotStore) {
    let root = tempfile::tempdir().unwrap();
    let store = TosecManagedSnapshotStore::new(root.path().join("tosec-snapshots")).unwrap();
    (root, store)
}

#[test]
fn managed_snapshot_stages_without_activation_and_keeps_hashes() {
    let (_fixture, inventory, selections) = managed_fixture();
    let (_store_root, store) = managed_store();
    let candidate = store
        .stage_release_pack(&inventory, &selections, 123)
        .unwrap();
    assert!(store.active_snapshot().unwrap().is_none());
    assert_eq!(candidate.snapshot.dats.len(), 1);
    assert_eq!(candidate.snapshot.imported_unix_seconds, 123);
    assert_eq!(candidate.snapshot.dats[0].0.content_sha256.len(), 64);
    assert_eq!(candidate.validated.snapshot.sha256.len(), 64);
    let preview = store.preview_activation(&candidate).unwrap();
    assert_eq!(preview.dat_count, 1);
    assert_eq!(preview.selected_group_count, 1);
    assert!(preview.differs_from_active);
}

/// "Use this pack?" is answered once for a pack. Preparing the pack in use
/// again (a start that carries on an import, or the same pack imported once
/// more) stores another time of preparing and so another digest, but it is
/// the same pack with the same catalogues: it does not differ from the one in
/// use, also after a restart, so it is not offered again. Other ticks, a
/// changed catalogue or another pack still differ and are still asked.
#[test]
fn the_pack_in_use_prepared_again_does_not_differ_from_the_one_in_use() {
    let (fixture, inventory, selections) = managed_fixture();
    let (store_root, store) = managed_store();
    let first = store
        .stage_release_pack(&inventory, &selections, 123)
        .unwrap();
    // Nothing is in use yet: it differs, and the question is asked.
    assert!(
        store
            .preview_activation(&first)
            .unwrap()
            .differs_from_active
    );
    let in_use = store.activate(&first, None).unwrap().active.sha256;

    // The same pack with the same ticks, prepared again later.
    let again = store
        .stage_release_pack(&inventory, &selections, 456)
        .unwrap();
    assert_ne!(
        again.validated.snapshot.sha256, in_use,
        "the time of preparing gives it another digest"
    );
    assert!(again.snapshot.holds_the_same_as(&first.snapshot));
    assert!(
        !store
            .preview_activation(&again)
            .unwrap()
            .differs_from_active,
        "the pack in use is not offered again"
    );

    // After a restart: the store is opened again from its folder.
    drop(store);
    let store = TosecManagedSnapshotStore::new(store_root.path().join("tosec-snapshots")).unwrap();
    let after_restart = store
        .stage_release_pack(&inventory, &selections, 789)
        .unwrap();
    assert!(
        !store
            .preview_activation(&after_restart)
            .unwrap()
            .differs_from_active,
        "nor after a restart"
    );

    // More catalogues ticked: that is something new to use.
    let mut more = selections.clone();
    more.insert(find_dat(&inventory, "ZX Spectrum - Demos").selection_key());
    let wider = store.stage_release_pack(&inventory, &more, 790).unwrap();
    assert!(!wider.snapshot.holds_the_same_as(&first.snapshot));
    assert!(
        store
            .preview_activation(&wider)
            .unwrap()
            .differs_from_active
    );

    // A catalogue whose content changed is new as well.
    std::fs::write(
        fixture
            .pack_root
            .join("Amiga/Amiga - Games - Floppy (TOSEC-v2021-01-09).dat"),
        AMIGA_GAMES_FLOPPY_DAT.replace("Another Game", "Changed Game"),
    )
    .unwrap();
    let changed_inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let changed = store
        .stage_release_pack(&changed_inventory, &selections, 791)
        .unwrap();
    assert!(
        store
            .preview_activation(&changed)
            .unwrap()
            .differs_from_active
    );

    // Another pack with the very same catalogue is still another pack.
    let (_other_fixture, other_inventory, other_selections) = managed_fixture();
    assert_ne!(other_inventory.pack_id, inventory.pack_id);
    let other = store
        .stage_release_pack(&other_inventory, &other_selections, 792)
        .unwrap();
    assert!(!other.snapshot.holds_the_same_as(&first.snapshot));
    assert!(
        store
            .preview_activation(&other)
            .unwrap()
            .differs_from_active
    );
}

#[test]
fn managed_snapshot_activation_history_rollback_and_offline_load_work() {
    let (fixture, inventory, selections) = managed_fixture();
    let (_store_root, store) = managed_store();
    let first = store
        .stage_release_pack(&inventory, &selections, 123)
        .unwrap();
    let first_result = store.activate(&first, None).unwrap();
    assert_eq!(
        first_result.change.freshness,
        VerificationFreshness::NeedsRecheck
    );
    let first_hash = first_result.active.sha256.clone();

    std::fs::write(
        fixture
            .pack_root
            .join("Amiga/Amiga - Games - Floppy (TOSEC-v2021-01-09).dat"),
        AMIGA_GAMES_FLOPPY_DAT.replace("Another Game", "Changed Game"),
    )
    .unwrap();
    let second_inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let second = store
        .stage_release_pack(&second_inventory, &selections, 124)
        .unwrap();
    let second_result = store.activate(&second, Some(&first_hash)).unwrap();
    assert_eq!(
        second_result.change.freshness,
        VerificationFreshness::NeedsRecheck
    );
    assert!(store.store().list_snapshots().unwrap().len() >= 2);
    assert_eq!(
        store.freshness_for(Some(&first_hash)).unwrap(),
        VerificationFreshness::NeedsRecheck
    );

    std::fs::remove_dir_all(&fixture.pack_root).unwrap();
    let offline = store.active_snapshot().unwrap().unwrap();
    assert_eq!(offline.dats.len(), 1);
    assert_eq!(
        offline.dats[0].1,
        AMIGA_GAMES_FLOPPY_DAT
            .replace("Another Game", "Changed Game")
            .as_bytes()
    );
    let rollback = store.rollback(&first_hash).unwrap();
    assert_eq!(rollback.active.sha256, first_hash);
    assert_eq!(
        rollback.change.freshness,
        VerificationFreshness::NeedsRecheck
    );
    assert!(store.store().list_snapshots().unwrap().len() >= 2);
}

#[test]
fn managed_preview_compares_first_install_newer_same_older_and_unknown_release() {
    let (fixture, inventory, selections) = managed_fixture();
    let (_store_root, store) = managed_store();

    let first = store
        .stage_release_pack(&inventory, &selections, 123)
        .unwrap();
    assert_eq!(
        store
            .preview_activation(&first)
            .unwrap()
            .revision_comparison,
        TosecRevisionComparison::NoActiveRelease
    );
    store.activate(&first, None).unwrap();

    let dat_path = fixture
        .pack_root
        .join("Amiga/Amiga - Games - Floppy (TOSEC-v2021-01-09).dat");
    let newer_contents = AMIGA_GAMES_FLOPPY_DAT
        .replace("2021-01-09", "2022-01-09")
        .replace("Another Game", "Newer Game");
    std::fs::write(&dat_path, &newer_contents).unwrap();
    let newer_inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let newer = store
        .stage_release_pack(&newer_inventory, &selections, 124)
        .unwrap();
    assert_eq!(
        store
            .preview_activation(&newer)
            .unwrap()
            .revision_comparison,
        TosecRevisionComparison::Newer
    );
    let active_hash = store.active_record().unwrap().unwrap().sha256;
    store.activate(&newer, Some(&active_hash)).unwrap();

    let same_inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let same = store
        .stage_release_pack(&same_inventory, &selections, 125)
        .unwrap();
    assert_eq!(
        store.preview_activation(&same).unwrap().revision_comparison,
        TosecRevisionComparison::Same
    );

    let older_contents = newer_contents.replace("2022-01-09", "2020-01-09");
    std::fs::write(&dat_path, &older_contents).unwrap();
    let older_inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let older = store
        .stage_release_pack(&older_inventory, &selections, 126)
        .unwrap();
    assert_eq!(
        store
            .preview_activation(&older)
            .unwrap()
            .revision_comparison,
        TosecRevisionComparison::Older
    );

    let unknown_contents = older_contents.replace("2020-01-09", "release-a");
    std::fs::write(&dat_path, &unknown_contents).unwrap();
    let unknown_inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let unknown = store
        .stage_release_pack(&unknown_inventory, &selections, 127)
        .unwrap();
    assert_eq!(
        store
            .preview_activation(&unknown)
            .unwrap()
            .revision_comparison,
        TosecRevisionComparison::Unknown
    );
}

#[test]
fn managed_snapshot_registration_uses_immutable_materialized_bytes_after_source_disappears() {
    let (fixture, inventory, selections) = managed_fixture();
    let (store_root, store) = managed_store();
    let candidate = store
        .stage_release_pack(&inventory, &selections, 123)
        .unwrap();
    store.activate(&candidate, None).unwrap();
    let registry_path = store_root.path().join("dat-sources.toml");

    std::fs::remove_dir_all(&fixture.pack_root).unwrap();
    let outcome = store
        .register_active_snapshot_to_registry(&registry_path, 124)
        .unwrap();
    assert_eq!(outcome.registered.len(), 1);
    let config = crate::dat::sources::load_dat_sources_config_from(&registry_path).unwrap();
    let entry = config.sources.unwrap().into_iter().next().unwrap();
    assert!(entry.path.contains("materialized"));
    assert!(Path::new(&entry.path).is_file());
    assert!(!entry.path.contains("TOSEC_pack_2021"));
}

#[test]
fn managed_snapshot_rejects_path_traversal_and_symlink_escape() {
    let (fixture, mut inventory, selections) = managed_fixture();
    let (_store_root, store) = managed_store();
    inventory.dats[0].relative_path = PathBuf::from("../outside.dat");
    assert!(
        store
            .stage_release_pack(&inventory, &selections, 1)
            .is_err()
    );

    #[cfg(unix)]
    {
        let outside = fixture._root.path().join("outside.dat");
        std::fs::write(&outside, AMIGA_GAMES_FLOPPY_DAT).unwrap();
        let link = fixture.pack_root.join("link.dat");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        inventory.dats[0].relative_path = PathBuf::from("link.dat");
        assert!(
            store
                .stage_release_pack(&inventory, &selections, 1)
                .is_err()
        );
    }
}

#[test]
fn managed_snapshot_refuses_oversized_dat_before_import() {
    let root = tempfile::tempdir().unwrap();
    let pack = root.path().join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let path = pack.join("Amiga - Games - Floppy.dat");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(crate::dat::limits::DEFAULT_MAX_FILE_SIZE + 1)
        .unwrap();
    let inventory = TosecPackInventory {
        pack_root: pack,
        pack_id: "oversized".to_string(),
        dats: vec![TosecPackDat {
            relative_path: PathBuf::from("Amiga - Games - Floppy.dat"),
            raw_catalogue_name: "Amiga - Games - Floppy".to_string(),
            system: "Amiga".to_string(),
            category: TosecFriendlyCategory::Games,
            media: TosecMediaType::FloppyDisk,
            raw_category_label: "Games".to_string(),
            classification_confident: true,
            content_sha256: Some("0".repeat(64)),
        }],
        skipped: Vec::new(),
        scan_complete: true,
        unreadable: Vec::new(),
        unreadable_dats: Vec::new(),
    };
    let (_store_root, store) = managed_store();
    let mut selections = BTreeSet::new();
    selections.insert(inventory.dats[0].selection_key());
    assert!(
        store
            .stage_release_pack(&inventory, &selections, 1)
            .is_err()
    );
}

#[test]
fn managed_snapshot_active_does_not_mean_current() {
    let (_fixture, inventory, selections) = managed_fixture();
    let (_store_root, store) = managed_store();
    let candidate = store
        .stage_release_pack(&inventory, &selections, 1)
        .unwrap();
    store.activate(&candidate, None).unwrap();
    assert_eq!(
        store.freshness_for(None).unwrap(),
        VerificationFreshness::NeedsRecheck
    );
    assert_eq!(
        store
            .freshness_for(Some(&candidate.validated.snapshot.sha256))
            .unwrap(),
        VerificationFreshness::Current
    );
}

#[test]
fn managed_snapshot_rejects_conflicting_duplicate_catalogue_names() {
    let fixture = PackFixture::new();
    let first = fixture.write_dat(
        &["one", "Amiga - Games - Floppy (TOSEC-v2021-01-09).dat"],
        AMIGA_GAMES_FLOPPY_DAT,
    );
    fixture.write_dat(
        &["two", "Amiga - Games - Floppy (TOSEC-v2021-01-09).dat"],
        &AMIGA_GAMES_FLOPPY_DAT.replace("Another Game", "Different Game"),
    );
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert_eq!(inventory.dats.len(), 2);
    assert_ne!(
        inventory.dats[0].content_sha256,
        inventory.dats[1].content_sha256
    );
    let mut selections = BTreeSet::new();
    selections.insert(inventory.dats[0].selection_key());
    let (_store_root, store) = managed_store();
    assert!(
        store
            .stage_release_pack(&inventory, &selections, 1)
            .is_err()
    );
    assert!(first.exists());
}

#[test]
fn managed_snapshot_rejects_excessive_selected_member_count() {
    let (_fixture, mut inventory, selections) = managed_fixture();
    let template = inventory.dats[0].clone();
    let target_len = MAX_TOSEC_SNAPSHOT_MEMBERS + inventory.dats.len();
    inventory.dats.resize(target_len, template);
    let (_store_root, store) = managed_store();
    assert!(
        store
            .stage_release_pack(&inventory, &selections, 1)
            .is_err()
    );
}

#[test]
fn a_complete_official_size_release_is_inventoried_in_full() {
    // The 2025 complete release ships 4,743 DATs; a flat 3,111-file TOSEC
    // folder was once cut at 2,000 without the user being told.
    const _: () = assert!(MAX_PACK_DATS >= 4_743);
    let fixture = PackFixture::new();
    for index in 0..3_111 {
        fixture.write_dat(
            &[&format!(
                "System {index:04} - Games (TOSEC-v2025-01-01_CM).dat"
            )],
            "x",
        );
    }
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert!(inventory.scan_complete);
    assert_eq!(inventory.dats.len(), 3_111);
}

#[test]
fn a_release_beyond_the_dat_bound_is_reported_partial() {
    let fixture = PackFixture::new();
    for index in 0..=MAX_PACK_DATS {
        fixture.write_dat(&[&format!("D{index:05} - Games (TOSEC).dat")], "x");
    }
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert!(!inventory.scan_complete);
    assert_eq!(inventory.dats.len(), MAX_PACK_DATS);
}

#[test]
fn a_small_synthetic_release_directory_is_inventoried() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert!(inventory.scan_complete);
    assert_eq!(inventory.dats.len(), 5);
    assert!(!inventory.pack_id.is_empty());
}

#[test]
fn non_dat_junk_is_ignored() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert!(
        !inventory
            .dats
            .iter()
            .any(|dat| dat.relative_path.to_string_lossy().contains("readme"))
    );
    assert!(
        !inventory
            .dats
            .iter()
            .any(|dat| dat.relative_path.to_string_lossy().contains("cover.png"))
    );
}

#[test]
fn a_symlink_inside_the_pack_is_never_followed() {
    let fixture = PackFixture::new();
    fixture.write_dat(
        &["Amiga", "Amiga - Games - Floppy (TOSEC-v2021-01-09).dat"],
        AMIGA_GAMES_FLOPPY_DAT,
    );
    // A link that points OUTSIDE the pack, disguised as a DAT and as a folder.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd.dat", fixture.pack_root.join("evil.dat")).unwrap();
        std::os::unix::fs::symlink("/etc", fixture.pack_root.join("escape-dir")).unwrap();
    }
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    // Only the real regular-file DAT is inventoried.
    assert_eq!(inventory.dats.len(), 1);
    assert!(
        inventory
            .skipped
            .iter()
            .any(|skipped| skipped.reason.contains("symbolic link"))
    );
}

#[test]
fn original_relative_paths_are_preserved_verbatim() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let amiga = find_dat(&inventory, "Amiga - Games - Floppy");
    assert_eq!(
        amiga.relative_path,
        PathBuf::from("Amiga").join("Amiga - Games - Floppy (TOSEC-v2021-01-09).dat")
    );
}

#[test]
fn raw_tosec_names_and_categories_are_preserved() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    for dat in &inventory.dats {
        assert!(!dat.raw_catalogue_name.is_empty());
        assert!(!dat.raw_category_label.is_empty());
    }
    let mystery = find_dat(&inventory, "Mystery System");
    assert_eq!(
        mystery.raw_catalogue_name,
        "Mystery System - Weird Stuff (TOSEC-v2021-01-09)"
    );
    assert_eq!(mystery.raw_category_label, "Weird Stuff");
}

#[test]
fn systems_come_from_the_catalogue_name_not_guesses() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert_eq!(find_dat(&inventory, "Games - Floppy").system, "Amiga");
    assert_eq!(
        find_dat(&inventory, "ZX Spectrum - Games - Tape").system,
        "ZX Spectrum"
    );
    assert_eq!(
        find_dat(&inventory, "Mystery System").system,
        "Mystery System"
    );
}

#[test]
fn games_tape_and_floppy_are_classified() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let tape = find_dat(&inventory, "ZX Spectrum - Games - Tape");
    assert_eq!(tape.category, TosecFriendlyCategory::Games);
    assert_eq!(tape.media, TosecMediaType::Tape);
    assert!(tape.classification_confident);

    let floppy = find_dat(&inventory, "Amiga - Games - Floppy");
    assert_eq!(floppy.category, TosecFriendlyCategory::Games);
    assert_eq!(floppy.media, TosecMediaType::FloppyDisk);
}

#[test]
fn firmware_and_demos_are_classified() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let firmware = find_dat(&inventory, "ZX Spectrum - Firmware");
    assert_eq!(
        firmware.category,
        TosecFriendlyCategory::FirmwareSystemSoftware
    );
    assert_eq!(firmware.media, TosecMediaType::Firmware);

    let demos = find_dat(&inventory, "ZX Spectrum - Demos");
    assert_eq!(demos.category, TosecFriendlyCategory::DemosScene);
}

#[test]
fn an_uncertain_category_stays_everything_else() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mystery = find_dat(&inventory, "Mystery System");
    assert_eq!(mystery.category, TosecFriendlyCategory::EverythingElse);
    assert!(!mystery.classification_confident);
}

#[test]
fn the_raw_advanced_projection_remains_available() {
    // The raw name and raw category are retained for EVERY entry, so an
    // advanced view can always group by the original TOSEC taxonomy.
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let raw_groups: BTreeSet<String> = inventory
        .dats
        .iter()
        .map(|dat| dat.raw_category_label.clone())
        .collect();
    assert!(raw_groups.contains("Games"));
    assert!(raw_groups.contains("Firmware"));
    assert!(raw_groups.contains("Weird Stuff"));
}

fn persisted_from_inventory(inventory: &TosecPackInventory) -> PersistedTosecPack {
    PersistedTosecPack {
        pack_id: inventory.pack_id.clone(),
        root_path: inventory.pack_root.clone(),
        imported_unix_seconds: 1_700_000_000,
        // Conservative default: importing enables nothing.
        selections: BTreeSet::new(),
        ticked_dats: Default::default(),
        away_dats: Default::default(),
        news: Vec::new(),
        dats: inventory.dats.clone(),
    }
}

fn local_source(id: &str, path: &str) -> DatSourceConfigEntry {
    DatSourceConfigEntry {
        id: id.to_string(),
        display_name: "My own DAT".to_string(),
        path: path.to_string(),
        kind: DatSourceKind::File,
        ownership: DatSourceOwnership::UserLocal,
        enabled: Some(true),
        priority: Some(100),
        platform: None,
        platform_recognised_from_header: None,
        platform_recognised_batch: None,
        platform_recognised_platform: None,
        platform_set_by: None,
        platform_set_from: None,
        platform_automatic_declined: None,
        origin: None,
        added_unix_seconds: None,
        health_state: None,
        health_last_validated_unix_seconds: None,
        health_detail: None,
        health_entry_count: None,
        health_rom_count: None,
        health_file_count: None,
        health_formats: None,
        health_observed_size_bytes: None,
        health_observed_modified_unix_seconds: None,
        health_observed_modified_subsec_nanos: None,
        health_arcade_catalogue_revisions: None,
        health_header_name: None,
        health_header_ecosystem: None,
        health_header_observed: None,
        health_comparable_checksums: None,
        unknown_fields: toml::Table::new(),
    }
}

fn select_amiga_floppy(pack: &mut PersistedTosecPack) {
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
}

#[test]
fn a_user_can_enable_one_system_category_media_subset() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "ZX Spectrum".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::Tape,
    });
    let selected: Vec<&TosecPackDat> = pack.selected_dats().collect();
    assert_eq!(selected.len(), 1);
    assert!(
        selected[0]
            .relative_path
            .to_string_lossy()
            .contains("Games - Tape")
    );
}

#[test]
fn unselected_dats_are_never_registered() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert_eq!(outcome.registered.len(), 1);
    assert_eq!(outcome.failed.len(), 0);
    assert!(
        outcome.registered[0]
            .entry
            .display_name
            .contains("Amiga - Games - Floppy")
    );
}

#[test]
fn selected_release_pack_dat_gets_typed_ownership_that_survives_registry_reload() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    select_amiga_floppy(&mut pack);
    let registry = fixture._root.path().join("dat_sources.toml");

    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert_eq!(outcome.registered.len(), 1);
    assert!(matches!(
        outcome.registered[0].entry.ownership,
        DatSourceOwnership::ImportedTosecReleasePack {
            ref pack_id,
            ref relative_path,
        } if pack_id == &pack.pack_id && relative_path == &outcome.registered[0].provenance.relative_path
    ));

    let reloaded = load_dat_sources_config_from(&registry).unwrap();
    let entry = &reloaded.sources.unwrap()[0];
    assert_eq!(entry.ownership, outcome.registered[0].entry.ownership);
}

const AMIGA_LEAF: &str = "Amiga - Games - Floppy (TOSEC-v2021-01-09).dat";

/// Writes a one-entry registry naming `path` (a file or folder) and returns it.
fn registry_with(fixture: &PackFixture, kind: &str, path: &Path, enabled: bool) -> PathBuf {
    let registry = fixture._root.path().join("dat_sources.toml");
    std::fs::write(
        &registry,
        format!(
            "[[sources]]\nid = \"mine\"\ndisplay_name = \"Mine\"\npath = \"{}\"\nkind = \"{kind}\"\nenabled = {enabled}\n",
            path.display()
        ),
    )
    .unwrap();
    registry
}

fn amiga_pack(fixture: &PackFixture) -> PersistedTosecPack {
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    select_amiga_floppy(&mut pack);
    pack
}

fn registered_ids(registry: &Path) -> Vec<String> {
    load_dat_sources_config_from(registry)
        .unwrap()
        .sources
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.id)
        .collect()
}

#[test]
fn identical_bytes_already_registered_elsewhere_are_not_registered_twice() {
    let fixture = PackFixture::standard();
    let own = fixture._root.path().join("own");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join(AMIGA_LEAF), AMIGA_GAMES_FLOPPY_DAT).unwrap();
    let registry = registry_with(&fixture, "file", &own.join(AMIGA_LEAF), true);

    let outcome = apply_selection_to_registry(&amiga_pack(&fixture), &registry, 42).unwrap();
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.already_registered.len(), 1);
    assert_eq!(registered_ids(&registry), vec!["mine".to_string()]);
}

#[test]
fn a_copy_the_verifier_may_not_read_never_satisfies_a_selected_dat() {
    // A folder source is read with its own caps and order, so a same-named
    // copy inside one is not proof of coverage: register the pack DAT.
    let fixture = PackFixture::standard();
    let own = fixture._root.path().join("own-folder");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join(AMIGA_LEAF), AMIGA_GAMES_FLOPPY_DAT).unwrap();
    let registry = registry_with(&fixture, "folder", &own, true);
    let outcome = apply_selection_to_registry(&amiga_pack(&fixture), &registry, 42).unwrap();
    assert_eq!(outcome.registered.len(), 1, "folder copy must not count");

    // A file source behind a symlinked parent is refused by the verifier.
    #[cfg(unix)]
    {
        let fixture = PackFixture::standard();
        let real = fixture._root.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join(AMIGA_LEAF), AMIGA_GAMES_FLOPPY_DAT).unwrap();
        let link = fixture._root.path().join("linked");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let registry = registry_with(&fixture, "file", &link.join(AMIGA_LEAF), true);
        let outcome = apply_selection_to_registry(&amiga_pack(&fixture), &registry, 42).unwrap();
        assert_eq!(outcome.registered.len(), 1, "symlinked copy must not count");
    }

    // A file source with an invalid ID is dropped by the registry loader.
    let fixture = PackFixture::standard();
    let own = fixture._root.path().join("own");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join(AMIGA_LEAF), AMIGA_GAMES_FLOPPY_DAT).unwrap();
    let registry = fixture._root.path().join("dat_sources.toml");
    std::fs::write(
        &registry,
        format!(
            "[[sources]]\nid = \"has space\"\ndisplay_name = \"Mine\"\npath = \"{}\"\nkind = \"file\"\n",
            own.join(AMIGA_LEAF).display()
        ),
    )
    .unwrap();
    let outcome = apply_selection_to_registry(&amiga_pack(&fixture), &registry, 42).unwrap();
    assert_eq!(
        outcome.registered.len(),
        1,
        "an ignored entry must not count"
    );
}

#[test]
fn a_pack_saved_with_an_incomplete_list_cannot_be_staged() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let complete = persisted_from_inventory(&inventory);
    assert!(verify_persisted_pack_is_complete(&complete).is_ok());

    // As saved by the old importer: the walk stopped before the last DATs.
    let mut truncated = complete.clone();
    truncated.dats.pop();
    let error = verify_persisted_pack_is_complete(&truncated).unwrap_err();
    assert!(
        error.contains("Remove the pack and import it again"),
        "{error}"
    );

    // A DAT added to the folder after import also invalidates the saved list.
    fixture.write_dat(&["Extra - Games (TOSEC-v2021-01-09).dat"], "x");
    assert!(verify_persisted_pack_is_complete(&complete).is_err());
}

#[test]
fn a_disabled_or_different_same_named_dat_does_not_block_registration() {
    for (bytes, enabled) in [
        (AMIGA_GAMES_FLOPPY_DAT.to_string(), false),
        (
            AMIGA_GAMES_FLOPPY_DAT.replace("Another Game", "Other Game"),
            true,
        ),
    ] {
        let fixture = PackFixture::standard();
        let own = fixture._root.path().join("own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(AMIGA_LEAF), bytes).unwrap();
        let registry = registry_with(&fixture, "file", &own.join(AMIGA_LEAF), enabled);

        let outcome = apply_selection_to_registry(&amiga_pack(&fixture), &registry, 42).unwrap();
        assert_eq!(outcome.registered.len(), 1, "enabled={enabled}");
        assert_eq!(registered_ids(&registry).len(), 2);
    }
}

#[test]
fn activating_another_pack_keeps_the_previous_release_entries_files_and_rollback() {
    let (store_root, store) = managed_store();
    let registry = store_root.path().join("dat-sources.toml");

    // Release A: a ZX Spectrum pack, active and registered first.
    let spectrum = PackFixture::standard();
    let spectrum_inventory = inventory_release_pack(&spectrum.pack_root).unwrap();
    let spectrum_key = find_dat(&spectrum_inventory, "ZX Spectrum - Games - Tape").selection_key();
    let a = store
        .stage_release_pack(&spectrum_inventory, &BTreeSet::from([spectrum_key]), 1)
        .unwrap();
    let a_hash = store.activate(&a, None).unwrap().active.sha256;
    let a_outcome = store
        .register_active_snapshot_to_registry(&registry, 2)
        .unwrap();
    assert_eq!(a_outcome.registered.len(), 1);
    let a_entry = a_outcome.registered[0].entry.clone();
    let a_bytes = std::fs::read(&a_entry.path).unwrap();

    // Release B: a different pack folder; its Amiga DAT duplicates a user DAT.
    let amiga = PackFixture::standard();
    let own = amiga._root.path().join(AMIGA_LEAF);
    std::fs::write(&own, AMIGA_GAMES_FLOPPY_DAT).unwrap();
    let mut config = load_dat_sources_config_from(&registry).unwrap();
    let mut mine = local_source("mine", &own.to_string_lossy());
    mine.enabled = Some(true);
    config.sources.get_or_insert_with(Vec::new).push(mine);
    crate::dat::sources::save_dat_sources_config_to(&registry, &config).unwrap();

    let amiga_inventory = inventory_release_pack(&amiga.pack_root).unwrap();
    let amiga_key = find_dat(&amiga_inventory, "Amiga - Games - Floppy").selection_key();
    let b = store
        .stage_release_pack(&amiga_inventory, &BTreeSet::from([amiga_key]), 3)
        .unwrap();
    store.activate(&b, Some(&a_hash)).unwrap();
    let b_outcome = store
        .register_active_snapshot_to_registry(&registry, 4)
        .unwrap();

    assert!(
        b_outcome.registered.is_empty(),
        "B duplicates the user's DAT"
    );
    assert_eq!(b_outcome.already_registered.len(), 1);
    assert!(
        b_outcome.removed.is_empty(),
        "release A entries are never removed"
    );
    let ids = registered_ids(&registry);
    assert!(ids.contains(&a_entry.id) && ids.contains(&"mine".to_string()));
    assert_eq!(ids.len(), 2);
    assert_eq!(std::fs::read(&a_entry.path).unwrap(), a_bytes);

    // Rolling back to release A and registering it again restores exactly A's
    // entry (same path, same bytes) and removes nothing.
    assert_eq!(store.rollback(&a_hash).unwrap().active.sha256, a_hash);
    let again = store
        .register_active_snapshot_to_registry(&registry, 5)
        .unwrap();
    assert!(again.removed.is_empty());
    assert_eq!(again.already_registered.len(), 1);
    let after = load_dat_sources_config_from(&registry).unwrap();
    let a_after = after
        .sources
        .unwrap()
        .into_iter()
        .find(|entry| entry.id == a_entry.id)
        .unwrap();
    assert_eq!(a_after.path, a_entry.path);
    assert_eq!(std::fs::read(&a_after.path).unwrap(), a_bytes);
}

#[test]
fn old_dat_source_config_without_ownership_stays_user_local() {
    let fixture = PackFixture::new();
    let registry = fixture._root.path().join("dat_sources.toml");
    std::fs::write(
        &registry,
        r#"[[sources]]
id = "old-local"
display_name = "Old local DAT"
path = "/tmp/old.dat"
kind = "file"
origin = "TOSEC release pack whatever"
"#,
    )
    .unwrap();
    let config = load_dat_sources_config_from(&registry).unwrap();
    assert_eq!(
        config.sources.unwrap()[0].ownership,
        DatSourceOwnership::UserLocal
    );
}

#[test]
fn deselecting_a_group_removes_only_entries_owned_by_that_exact_pack() {
    let first = PackFixture::standard();
    let first_inventory = inventory_release_pack(&first.pack_root).unwrap();
    let mut first_pack = persisted_from_inventory(&first_inventory);
    select_amiga_floppy(&mut first_pack);

    let second = PackFixture::standard();
    let second_inventory = inventory_release_pack(&second.pack_root).unwrap();
    let mut pack_of = persisted_from_inventory(&second_inventory);
    select_amiga_floppy(&mut pack_of);

    let registry = first._root.path().join("dat_sources.toml");
    apply_selection_to_registry(&first_pack, &registry, 42).unwrap();
    apply_selection_to_registry(&pack_of, &registry, 43).unwrap();

    let mut config = load_dat_sources_config_from(&registry).unwrap();
    let local = local_source("manual-tosec", "/manual/tosec.dat");
    let mut managed = local_source("managed-mame", "/managed/mame.dat");
    managed.ownership = DatSourceOwnership::EmuWizManaged;
    config.sources.as_mut().unwrap().extend([local, managed]);
    save_dat_sources_config_to(&registry, &config).unwrap();

    first_pack.selections.clear();
    let outcome = apply_selection_to_registry(&first_pack, &registry, 44).unwrap();
    assert_eq!(outcome.removed.len(), 1);
    let after = load_dat_sources_config_from(&registry).unwrap();
    let entries = after.sources.unwrap();
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().any(|entry| {
        matches!(
            &entry.ownership,
            DatSourceOwnership::ImportedTosecReleasePack { pack_id, .. }
                if pack_id == &pack_of.pack_id
        )
    }));
    assert!(entries.iter().any(|entry| entry.id == "manual-tosec"));
    assert!(entries.iter().any(|entry| entry.id == "managed-mame"));
}

#[test]
fn a_deselected_release_pack_group_can_be_reselected() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    select_amiga_floppy(&mut pack);
    let registry = fixture._root.path().join("dat_sources.toml");
    let first = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    let first_id = first.registered[0].entry.id.clone();

    pack.selections.clear();
    let removed = apply_selection_to_registry(&pack, &registry, 43).unwrap();
    assert_eq!(removed.removed.len(), 1);

    select_amiga_floppy(&mut pack);
    let reselected = apply_selection_to_registry(&pack, &registry, 44).unwrap();
    assert_eq!(reselected.registered[0].entry.id, first_id);
    let entries = load_dat_sources_config_from(&registry)
        .unwrap()
        .sources
        .unwrap();
    assert_eq!(entries.len(), 1);
}

#[test]
fn selections_survive_persistence_and_reload() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "ZX Spectrum".to_string(),
        category: TosecFriendlyCategory::FirmwareSystemSoftware,
        media: TosecMediaType::Firmware,
    });
    let path = fixture._root.path().join("tosec_release_packs.json");
    save_tosec_packs(&path, &[pack.clone()]).unwrap();
    let reloaded = load_tosec_packs(&path).unwrap();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0], pack);
    assert_eq!(reloaded[0].selections.len(), 1);
}

#[test]
fn exact_provenance_is_retained_for_registered_dats() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    let registered = &outcome.registered[0];
    assert_eq!(registered.provenance.pack_id, pack.pack_id);
    assert_eq!(
        registered.provenance.tosec_header_name,
        "Amiga - Games - Floppy"
    );
    assert_eq!(
        registered.provenance.tosec_version.as_deref(),
        Some("2021-01-09")
    );
    assert!(registered.provenance.content_sha256.is_some());
    // The registered origin line carries the same provenance.
    let origin = registered.entry.origin.clone().unwrap();
    assert!(origin.contains("TOSEC release pack"));
    assert!(origin.contains(registered.provenance.content_sha256.as_deref().unwrap()));
}

#[test]
fn a_selected_dat_feeds_the_existing_tosec_parser_and_evidence_path() {
    // Registration validates through import_tosec_dat: the bounded parser,
    // the internal TOSEC ecosystem gate and the DatIndex. Prove the selected
    // DAT passes that exact existing path with real parsed content.
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let amiga = find_dat(&inventory, "Amiga - Games - Floppy");
    let imported = crate::identity_source::tosec::import_tosec_dat(
        &fixture.pack_root.join(&amiga.relative_path),
    )
    .unwrap();
    assert_eq!(imported.system_name, "Amiga - Games - Floppy");
    assert!(!imported.index.by_crc32.is_empty());
    assert!(imported.index.lookup_crc32("00000001").len() == 1);
}

#[test]
fn the_pack_is_never_modified_by_inventory_or_registration() {
    let fixture = PackFixture::standard();
    let before: BTreeSet<(PathBuf, Vec<u8>)> = {
        let mut set = BTreeSet::new();
        fn collect(dir: &Path, set: &mut BTreeSet<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, set);
                } else {
                    set.insert((path.clone(), std::fs::read(&path).unwrap()));
                }
            }
        }
        collect(&fixture.pack_root, &mut set);
        set
    };

    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    let registry = fixture._root.path().join("dat_sources.toml");
    apply_selection_to_registry(&pack, &registry, 42).unwrap();

    let after: BTreeSet<(PathBuf, Vec<u8>)> = {
        let mut set = BTreeSet::new();
        fn collect(dir: &Path, set: &mut BTreeSet<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, set);
                } else {
                    set.insert((path.clone(), std::fs::read(&path).unwrap()));
                }
            }
        }
        collect(&fixture.pack_root, &mut set);
        set
    };
    assert_eq!(before, after, "the pack must be byte-identical after use");
}

#[test]
fn a_missing_pack_after_restart_is_reported_not_deleted() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    // Persist, then simulate the pack disappearing.
    let packs_path = fixture._root.path().join("tosec_release_packs.json");
    save_tosec_packs(&packs_path, &[pack.clone()]).unwrap();
    std::fs::remove_dir_all(&fixture.pack_root).unwrap();

    let reloaded = load_tosec_packs(&packs_path).unwrap();
    assert_eq!(
        reloaded.len(),
        1,
        "the configuration is never silently deleted"
    );
    assert_eq!(reloaded[0].availability(), PackAvailability::Missing);

    // A registration attempt against the missing pack fails honestly and
    // registers nothing.
    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&reloaded[0], &registry, 42).unwrap();
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.failed.len(), 1);
    assert!(outcome.failed[0].1.contains("no longer available"));
}

#[test]
fn importing_a_pack_enables_nothing_by_default() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let pack = persisted_from_inventory(&inventory);
    assert!(pack.selections.is_empty());
    assert_eq!(pack.selected_dats().count(), 0);
    // And a registration run with no selections touches no registry entries.
    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert!(outcome.registered.is_empty());
}

#[test]
fn existing_local_dat_sources_are_preserved_when_a_tosec_pack_registers() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    // Pre-existing user-local source in the same registry.
    let registry = fixture._root.path().join("dat_sources.toml");
    let mut sources = load_dat_sources_config_from(&registry).unwrap_or_default();
    sources
        .sources
        .get_or_insert_with(Vec::new)
        .push(local_source("user-dat", "/somewhere/user.dat"));
    save_dat_sources_config_to(&registry, &sources).unwrap();

    apply_selection_to_registry(&pack, &registry, 42).unwrap();
    let after = load_dat_sources_config_from(&registry).unwrap();
    let list = after.sources.unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().any(|entry| entry.id == "user-dat"));
    assert!(list.iter().any(|entry| entry.id.starts_with("tosec-")));
}

#[test]
fn an_unrelated_local_source_with_a_tosec_id_collision_is_not_replaced() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    let selected = find_dat(&inventory, "Amiga - Games - Floppy");
    let selection = selected.selection_key();
    let generated_id = registration_id(&pack, selected);
    pack.selections.insert(selection);

    let mut sources = DatSourcesConfig::default();
    sources
        .sources
        .get_or_insert_with(Vec::new)
        .push(local_source(&generated_id, "/unrelated/user.dat"));
    let outcome = register_selected_tosec_dats(&pack, &mut sources, 42);
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.conflicts.len(), 1);
    assert!(outcome.conflicts[0].1.contains("source ID"));
    assert_eq!(sources.sources.unwrap()[0].path, "/unrelated/user.dat");
}

#[test]
fn a_tosec_looking_filename_with_non_tosec_contents_is_rejected_at_registration() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    let selected = find_dat(&inventory, "Amiga - Games - Floppy");
    std::fs::write(
        fixture.pack_root.join(&selected.relative_path),
        "<datafile><header><name>Not TOSEC</name></header></datafile>",
    )
    .unwrap();

    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.failed.len(), 1);
    assert!(
        outcome.failed[0]
            .1
            .contains("does not identify itself as TOSEC")
    );
}

#[test]
fn deferred_tosec_iso_catalogues_remain_in_inventory_but_are_not_registered() {
    let fixture = PackFixture::new();
    fixture.write_dat(
        &["TOSEC-ISO - PC.dat"],
        &dat_xml("TOSEC-ISO - PC", "TOSEC-ISO - PC", "2021-01-09"),
    );
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert_eq!(inventory.dats.len(), 1, "inventory is read-only projection");
    let mut pack = persisted_from_inventory(&inventory);
    let selection = pack.dats[0].selection_key();
    pack.selections.insert(selection);

    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.deferred.len(), 1);
    assert!(
        outcome.deferred[0]
            .1
            .contains("deferred TOSEC ISO catalogue")
    );
}

#[test]
fn registration_revalidates_changed_selected_bytes_and_replaces_its_own_entry() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.selections.insert(TosecSelectionKey {
        system: "Amiga".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::FloppyDisk,
    });
    let selected = find_dat(&inventory, "Amiga - Games - Floppy");
    let inventory_digest = selected.content_sha256.clone().unwrap();
    std::fs::write(
        fixture.pack_root.join(&selected.relative_path),
        dat_xml(
            "Amiga - Games - Floppy",
            "Amiga - Games - Floppy (TOSEC-v2022-02-02)",
            "2022-02-02",
        ),
    )
    .unwrap();

    let registry = fixture._root.path().join("dat_sources.toml");
    let first = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert_eq!(first.registered.len(), 1, "failed: {:?}", first.failed);
    assert_ne!(
        first.registered[0].provenance.content_sha256.as_deref(),
        Some(inventory_digest.as_str()),
        "registration provenance must describe the bytes it actually parsed"
    );
    let first_id = first.registered[0].entry.id.clone();

    let second = apply_selection_to_registry(&pack, &registry, 43).unwrap();
    assert_eq!(second.registered.len(), 0);
    assert_eq!(second.already_registered.len(), 1);
    assert_eq!(
        load_dat_sources_config_from(&registry)
            .unwrap()
            .sources
            .unwrap()[0]
            .id,
        first_id
    );
    let saved = load_dat_sources_config_from(&registry).unwrap();
    assert_eq!(
        saved.sources.unwrap().len(),
        1,
        "a changed pack DAT must replace this pack/path's entry, not leave stale provenance"
    );
}

#[test]
fn an_exact_user_local_pack_path_is_already_satisfied_without_duplication() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    select_amiga_floppy(&mut pack);
    let selected = find_dat(&inventory, "Amiga - Games - Floppy");
    let selected_path = fixture.pack_root.join(&selected.relative_path);
    let mut sources = DatSourcesConfig {
        sources: Some(vec![local_source(
            "manual-amiga",
            selected_path.to_str().unwrap(),
        )]),
        ..Default::default()
    };

    let outcome = register_selected_tosec_dats(&pack, &mut sources, 42);
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.already_registered.len(), 1);
    assert!(outcome.conflicts.is_empty());
    assert_eq!(sources.sources.unwrap().len(), 1);
}

#[test]
fn a_mixed_selection_reports_registered_already_deferred_and_conflict_separately() {
    let fixture = PackFixture::standard();
    fixture.write_dat(
        &["TOSEC-ISO - PC.dat"],
        &dat_xml("TOSEC-ISO - PC", "TOSEC-ISO - PC", "2021-01-09"),
    );
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    select_amiga_floppy(&mut pack);
    let iso = find_dat(&inventory, "TOSEC-ISO - PC");
    pack.selections.insert(iso.selection_key());
    let selected = find_dat(&inventory, "Amiga - Games - Floppy");
    let generated_id = registration_id(&pack, selected);
    pack.selections.insert(TosecSelectionKey {
        system: "ZX Spectrum".to_string(),
        category: TosecFriendlyCategory::Games,
        media: TosecMediaType::Tape,
    });
    let mut sources = DatSourcesConfig {
        sources: Some(vec![local_source(&generated_id, "/unrelated/user.dat")]),
        ..Default::default()
    };

    let outcome = register_selected_tosec_dats(&pack, &mut sources, 42);
    assert_eq!(outcome.registered.len(), 1);
    assert_eq!(outcome.already_registered.len(), 0);
    assert_eq!(outcome.deferred.len(), 1);
    assert_eq!(outcome.conflicts.len(), 1);
    assert!(outcome.failed.is_empty());
}

#[test]
fn malicious_persisted_relative_path_cannot_register_outside_the_pack() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    pack.dats[0].relative_path = PathBuf::from("..").join("outside.dat");
    let selection = pack.dats[0].selection_key();
    pack.selections.insert(selection);

    let registry = fixture._root.path().join("dat_sources.toml");
    let outcome = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert!(outcome.registered.is_empty());
    assert_eq!(outcome.failed.len(), 1);
    assert!(outcome.failed[0].1.contains("safe relative path"));
}

#[test]
fn malformed_persisted_pack_config_is_reported_not_silently_forgotten() {
    let fixture = PackFixture::new();
    let config = fixture._root.path().join("tosec_release_packs.json");
    std::fs::write(&config, "{ definitely not json").unwrap();
    assert!(load_tosec_packs(&config).is_err());
}

// ---------------------------------------------------------------------------
// Compilations qualifier + bracketed media tokens. Names are representative
// strings copied from the real TOSEC pack's filenames (no DAT content).
// ---------------------------------------------------------------------------

fn class(name: &str) -> TosecClassification {
    classify_tosec_catalogue_name(name)
}

#[test]
fn ordinary_system_category_media_names_are_unchanged() {
    let c = class("Commodore Amiga - Games - Floppy (TOSEC-v2021-01-09)");
    assert_eq!(c.system, "Commodore Amiga");
    assert_eq!(c.category, TosecFriendlyCategory::Games);
    assert_eq!(c.media, TosecMediaType::FloppyDisk);
    assert_eq!(c.qualifier, None);
    assert_eq!(c.raw_category_label, "Games");
    assert!(c.confident);
}

#[test]
fn compilations_is_a_qualifier_not_part_of_the_system() {
    for (name, system, category, media) in [
        (
            "Sinclair ZX Spectrum - Compilations - Games - [TZX] (TOSEC-v2020-02-18_CM)",
            "Sinclair ZX Spectrum",
            TosecFriendlyCategory::Games,
            TosecMediaType::Tape,
        ),
        (
            "Commodore C64 - Compilations - Games - [D64] (TOSEC-v2021-01-01_CM)",
            "Commodore C64",
            TosecFriendlyCategory::Games,
            TosecMediaType::FloppyDisk,
        ),
        (
            "Apple II - Compilations - Games - [DSK] (TOSEC-v2024-07-03_CM)",
            "Apple II",
            TosecFriendlyCategory::Games,
            TosecMediaType::FloppyDisk,
        ),
        (
            "Atari ST - Compilations - Games - [ST] (TOSEC-v2023-11-07_CM)",
            "Atari ST",
            TosecFriendlyCategory::Games,
            TosecMediaType::FloppyDisk,
        ),
        (
            "Amstrad CPC - Compilations - Games - [CDT] (TOSEC-v2025-01-15_CM)",
            "Amstrad CPC",
            TosecFriendlyCategory::Games,
            TosecMediaType::Tape,
        ),
        (
            "Apple II - Compilations - Educational - [WOZ] (TOSEC-v2024-01-15_CM)",
            "Apple II",
            TosecFriendlyCategory::EducationalProductivity,
            TosecMediaType::FloppyDisk,
        ),
    ] {
        let c = class(name);
        assert_eq!(c.system, system, "{name}");
        assert_eq!(c.category, category, "{name}");
        assert_eq!(c.media, media, "{name}");
        assert_eq!(c.qualifier.as_deref(), Some("Compilations"), "{name}");
        // The raw label keeps the qualifier verbatim.
        assert!(
            c.raw_category_label.starts_with("Compilations - "),
            "{name}"
        );
        assert!(c.confident, "{name}");
        // A compilation DAT and an ordinary one share the same system group key.
        let plain = class(&name.replace(" - Compilations", ""));
        assert_eq!(plain.system, c.system, "{name}");
    }
}

#[test]
fn compilations_without_a_category_keeps_the_system_clean_and_records_the_qualifier() {
    for name in [
        "Atari 2600 & VCS - Compilations (TOSEC-v2022-12-21_CM)",
        "Acorn BBC - Compilations - [SSD] (TOSEC-v2013-10-16_CM)",
        "Commodore Amiga - Compilations - Various (TOSEC-v2023-06-12_CM)",
    ] {
        let c = class(name);
        assert!(!c.system.contains("Compilations"), "{name}: {}", c.system);
        assert_eq!(c.qualifier.as_deref(), Some("Compilations"), "{name}");
        assert!(!c.confident, "{name}");
        assert_eq!(c.category, TosecFriendlyCategory::EverythingElse);
    }
}

#[test]
fn raw_catalogue_name_stays_byte_identical_for_compilation_dats() {
    let raw = "Sinclair ZX Spectrum - Compilations - Games - [TZX] (TOSEC-v2020-02-18_CM)";
    let fixture = PackFixture::new();
    fixture.write_dat(
        &["ZX", &format!("{raw}.dat")],
        &dat_xml(raw, raw, "2020-02-18"),
    );
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let dat = &inventory.dats[0];
    assert_eq!(dat.raw_catalogue_name, raw);
    assert_eq!(dat.system, "Sinclair ZX Spectrum");
    assert_eq!(dat.raw_category_label, "Compilations - Games");
    assert_eq!(dat.media, TosecMediaType::Tape);
}

#[test]
fn compilations_in_any_other_position_is_not_guessed() {
    for (name, system) in [
        // Not adjacent to the category: nothing is stripped.
        (
            "Sinclair ZX Spectrum - Compilations - Extras - Games (TOSEC-v1)",
            "Sinclair ZX Spectrum - Compilations - Extras",
        ),
        // Compilations as the leading (system) segment.
        ("Compilations - Games (TOSEC-v1)", "Compilations"),
        // Only the exact qualifier segment; a word inside a longer name is not it.
        ("Foo Compilations - Games (TOSEC-v1)", "Foo Compilations"),
        // Exact spelling only: no case folding.
        (
            "Commodore C64 - compilations - Games (TOSEC-v1)",
            "Commodore C64 - compilations",
        ),
        (
            "Commodore C64 - Compilation - Games (TOSEC-v1)",
            "Commodore C64 - Compilation",
        ),
    ] {
        let c = class(name);
        assert_eq!(c.system, system, "{name}");
        assert_eq!(c.qualifier, None, "{name}");
    }
}

#[test]
fn a_neighbouring_unknown_branch_is_not_stripped_with_compilations() {
    let c = class("Apple II - Hard Disks - Games (TOSEC-v2023-08-29_CM)");
    assert_eq!(c.system, "Apple II - Hard Disks");
    assert_eq!(c.qualifier, None);
    let c = class("Apple II - Hard Disks - Compilations - Games - [HDV] (TOSEC-v2025-01-15_CM)");
    // Only the exact qualifier goes; the unknown branch stays in the system.
    assert_eq!(c.system, "Apple II - Hard Disks");
    assert_eq!(c.qualifier.as_deref(), Some("Compilations"));
    assert_eq!(c.media, TosecMediaType::HardDisk);
}

#[test]
fn reviewed_bracketed_media_tokens_map_to_existing_media_types() {
    for (name, media) in [
        (
            "Commodore C64 - Games - [D64] (TOSEC-v1)",
            TosecMediaType::FloppyDisk,
        ),
        (
            "Atari 8bit - Games - [ATR] (TOSEC-v1)",
            TosecMediaType::FloppyDisk,
        ),
        (
            "Apple II - Games - [WOZ] (TOSEC-v1)",
            TosecMediaType::FloppyDisk,
        ),
        (
            "Sinclair ZX Spectrum - Games - [TZX] (TOSEC-v1)",
            TosecMediaType::Tape,
        ),
        (
            "Commodore C64 - Games - [TAP] (TOSEC-v1)",
            TosecMediaType::Tape,
        ),
        (
            "Amstrad CPC - Games - [CDT] (TOSEC-v1)",
            TosecMediaType::Tape,
        ),
        (
            "Apple II - Hard Disks - Applications - [HDV] (TOSEC-v1)",
            TosecMediaType::HardDisk,
        ),
        (
            "Atari 8bit - Games - [CAR] (TOSEC-v1)",
            TosecMediaType::Cartridge,
        ),
        (
            "Sinclair ZX Spectrum - Games - [Z80] (TOSEC-v1)",
            TosecMediaType::Snapshot,
        ),
        (
            "Amstrad CPC - Games - [ROM] (TOSEC-v1)",
            TosecMediaType::Rom,
        ),
        // Shapes where something sits between the category and the token.
        (
            "Apple II - Games - Save Disks - [DSK] (TOSEC-v1)",
            TosecMediaType::FloppyDisk,
        ),
        // No recognised category: the token still names the medium.
        (
            "Acorn BBC - Operating Systems - [SSD] (TOSEC-v1)",
            TosecMediaType::FloppyDisk,
        ),
        // ASCII case-insensitive, like the existing keyword matching.
        (
            "Commodore C64 - Games - [d64] (TOSEC-v1)",
            TosecMediaType::FloppyDisk,
        ),
    ] {
        assert_eq!(class(name).media, media, "{name}");
    }
}

#[test]
fn unreviewed_ambiguous_and_malformed_tokens_stay_other() {
    for token in [
        // Not a reviewed medium: program files, archives, ambiguous containers.
        "[PRG]",
        "[BIN]",
        "[P00]",
        "[LNX]",
        "[Z64]",
        "[2MG]",
        "[PO]",
        "[WAV]",
        "[IMG]",
        "[CRT]",
        "[SFX]",
        "[Multipart]",
        "[RAW]",
        "[XYZZY]",
        // Optical tokens belong to the deferred TOSEC-ISO catalogues.
        "[ISO]",
        "[CUE]",
        "[BIN-CUE]",
        "[CDI]",
        // Malformed bracket syntax.
        "[D64",
        "D64]",
        "[D64]x",
        "x[D64]",
        "[]",
        "[[D64]]",
        "[D64][D64]",
        "[ D64 ]",
        "( D64 )",
    ] {
        let name = format!("Commodore C64 - Games - {token} (TOSEC-v1)");
        assert_eq!(class(&name).media, TosecMediaType::Other, "{token}");
    }
    // Conflicting tokens fail closed.
    assert_eq!(
        class("X - Games - [D64] - [TZX] (TOSEC-v1)").media,
        TosecMediaType::Other
    );
}

#[test]
fn bracket_tokens_never_assign_a_platform_or_change_the_system() {
    // The system is only ever the catalogue name's own system text.
    for (name, system) in [
        ("Nintendo 3DS - Games - [D64] (TOSEC-v1)", "Nintendo 3DS"),
        (
            "Sinclair ZX Spectrum - Games - [D64] (TOSEC-v1)",
            "Sinclair ZX Spectrum",
        ),
        ("Commodore C64 - Games - [TZX] (TOSEC-v1)", "Commodore C64"),
    ] {
        let c = class(name);
        assert_eq!(c.system, system, "{name}");
    }
}

#[test]
fn media_keywords_and_tokens_must_agree_and_unknown_formats_stay_other() {
    // Agreeing keyword and token: unchanged.
    assert_eq!(
        class("Sinclair ZX Spectrum - Games - Tape - [TZX] (TOSEC-v1)").media,
        TosecMediaType::Tape
    );
    // A keyword that disagrees with the token is conflicting evidence: Other.
    assert_eq!(
        class("Commodore C64 - Games - Tape - [D64] (TOSEC-v1)").media,
        TosecMediaType::Other
    );
    // An explicit unreviewed format prevents guessing from the Firmware category.
    assert_eq!(
        class("Acorn BBC - Firmware - [BIN] (TOSEC-v1)").media,
        TosecMediaType::Other
    );
}

#[test]
fn bracket_media_tokens_agree_with_the_content_registry() {
    use crate::ingestion::content_registry::{ContentKind, content_kind_for_extension};
    for (tokens, media) in BRACKET_MEDIA_TOKENS {
        for token in *tokens {
            let Some(kind) = content_kind_for_extension(&token.to_ascii_lowercase()) else {
                continue; // not registered: nothing to contradict
            };
            let ok = match media {
                TosecMediaType::FloppyDisk => {
                    matches!(kind, ContentKind::ComputerDisk | ContentKind::AmigaImage)
                }
                TosecMediaType::Tape => kind == ContentKind::TapeImage,
                TosecMediaType::Snapshot => kind == ContentKind::MachineSnapshot,
                TosecMediaType::Cartridge => kind == ContentKind::RomCartridge,
                TosecMediaType::HardDisk => kind == ContentKind::ComputerDisk,
                TosecMediaType::Rom => kind == ContentKind::RomCartridge,
                other => panic!("unexpected mapped media {other:?}"),
            };
            assert!(
                ok,
                "[{token}] -> {media:?} contradicts the registry ({kind:?})"
            );
        }
    }
    // A mapped token must not be an optical-disc format.
    for (tokens, _) in BRACKET_MEDIA_TOKENS {
        for token in *tokens {
            if let Some(kind) = content_kind_for_extension(&token.to_ascii_lowercase()) {
                assert_ne!(kind, ContentKind::DiscImage, "[{token}]");
            }
        }
    }
}

#[test]
fn deferred_tosec_iso_and_pix_names_are_not_reinterpreted_by_the_new_rules() {
    // TOSEC-ISO catalogue shapes: optical tokens stay Other; nothing optical is mapped.
    for name in [
        "3DO 3DO Interactive Multiplayer - Applications - [IMG] (TOSEC-v2017-09-15_CM)",
        "Sony PlayStation - Games - [ISO] (TOSEC-v2012-07-05_CM)",
        "Sega Dreamcast - Games - [GDI] (TOSEC-v2012-07-05_CM)",
    ] {
        assert_eq!(class(name).media, TosecMediaType::Other, "{name}");
    }
    // The deferral itself is by catalogue kind, covered by
    // `deferred_tosec_iso_catalogues_remain_in_inventory_but_are_not_registered`.
}

/// Representative real-pack shapes with their expected projection, captured
/// from the 1,449-DAT pack's filenames. Source-controlled so the normal suite
/// never depends on the private pack path.
#[test]
fn captured_real_pack_shapes_project_as_expected() {
    use TosecFriendlyCategory as C;
    use TosecMediaType as M;
    let cases: &[(&str, &str, C, M, Option<&str>)] = &[
        (
            "Commodore C64 - Games - [D64] (TOSEC-v2025-01-15_CM)",
            "Commodore C64",
            C::Games,
            M::FloppyDisk,
            None,
        ),
        (
            "Commodore C64 - Compilations - Games - [TAP] (TOSEC-v2021-01-01_CM)",
            "Commodore C64",
            C::Games,
            M::Tape,
            Some("Compilations"),
        ),
        (
            "Apple II - Compilations - Applications - [DSK] (TOSEC-v2024-07-03_CM)",
            "Apple II",
            C::EducationalProductivity,
            M::FloppyDisk,
            Some("Compilations"),
        ),
        (
            "Apple IIGS - Hard Disks - Compilations - Games - [HDV] (TOSEC-v2023-08-29_CM)",
            "Apple IIGS - Hard Disks",
            C::Games,
            M::HardDisk,
            Some("Compilations"),
        ),
        (
            "Atari 8bit - Games - [CAR] (TOSEC-v2025-01-15_CM)",
            "Atari 8bit",
            C::Games,
            M::Cartridge,
            None,
        ),
        (
            "Sinclair ZX Spectrum - Games - [SNA] (TOSEC-v2020-02-18_CM)",
            "Sinclair ZX Spectrum",
            C::Games,
            M::Snapshot,
            None,
        ),
        (
            "Commodore C64 - Games - [PRG] (TOSEC-v2025-01-15_CM)",
            "Commodore C64",
            C::Games,
            M::Other,
            None,
        ),
        (
            "Atari Jaguar - Homebrew - Games (TOSEC-v2025-01-15_CM)",
            "Atari Jaguar - Homebrew",
            C::Games,
            M::Other,
            None,
        ),
    ];
    for (name, system, category, media, qualifier) in cases {
        let c = class(name);
        assert_eq!(&c.system, system, "{name}");
        assert_eq!(&c.category, category, "{name}");
        assert_eq!(&c.media, media, "{name}");
        assert_eq!(c.qualifier.as_deref(), *qualifier, "{name}");
    }
}

/// Read-only, filename-only probe of a real extracted TOSEC pack. Never part of
/// the normal suite: set `EMUWIZ_TOSEC_PACK_PROBE` to the pack's `TOSEC` folder
/// and run with `--ignored --nocapture`. Reads directory entries only (no DAT
/// contents, no hashing) and prints classification metrics.
#[test]
#[ignore = "reads a private real TOSEC pack; set EMUWIZ_TOSEC_PACK_PROBE"]
fn real_pack_filename_probe() {
    use std::collections::BTreeMap;
    let Ok(root) = std::env::var("EMUWIZ_TOSEC_PACK_PROBE") else {
        return;
    };
    fn collect(dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()) {
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                collect(&path, out);
            } else if file_type.is_file() && path.extension().is_some_and(|e| e == "dat") {
                out.push(path.file_stem().unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let mut names: Vec<String> = Vec::new();
    collect(Path::new(&root), &mut names);
    names.sort();
    let mut other_dats = 0;
    let mut groups: BTreeSet<TosecSelectionKey> = BTreeSet::new();
    let mut other_groups: BTreeSet<TosecSelectionKey> = BTreeSet::new();
    let mut tokens: BTreeMap<String, (usize, BTreeSet<&'static str>)> = BTreeMap::new();
    let mut shapes: BTreeMap<String, usize> = BTreeMap::new();
    let mut swallowed = 0;
    let mut unconfident = 0;
    for name in &names {
        let class = classify_tosec_catalogue_name(name);
        let key = TosecSelectionKey {
            system: class.system.clone(),
            category: class.category,
            media: class.media,
        };
        if class.media == TosecMediaType::Other {
            other_dats += 1;
            other_groups.insert(key.clone());
        }
        if class.system.contains(" - ") || class.system.to_ascii_lowercase().contains("compilation")
        {
            swallowed += 1;
        }
        if !class.confident {
            unconfident += 1;
        }
        groups.insert(key);
        let cleaned = strip_tosec_version_marker(name);
        let mut shape = Vec::new();
        for (i, seg) in cleaned.split(" - ").map(str::trim).enumerate() {
            let label = if i == 0 {
                "SYS"
            } else if seg == "Compilations" {
                "COMP"
            } else if category_match(seg).is_some() {
                "CAT"
            } else if seg.starts_with('[') && seg.ends_with(']') {
                let entry = tokens.entry(seg.to_string()).or_default();
                entry.0 += 1;
                entry.1.insert(class.media.label());
                "[TOKEN]"
            } else if keyword_match(seg, MEDIA_KEYWORDS).is_some() {
                "MEDIAWORD"
            } else {
                "OTHER"
            };
            shape.push(label);
        }
        *shapes.entry(shape.join(" - ")).or_default() += 1;
    }
    let mut systems: BTreeMap<String, usize> = BTreeMap::new();
    let mut other_causes: BTreeMap<String, usize> = BTreeMap::new();
    for name in &names {
        let class = classify_tosec_catalogue_name(name);
        *systems.entry(class.system.clone()).or_default() += 1;
        if class.media == TosecMediaType::Other {
            let cleaned = strip_tosec_version_marker(name);
            let cause = cleaned
                .split(" - ")
                .map(str::trim)
                .find_map(|seg| bracket_token(seg).map(|t| format!("unmapped token [{t}]")))
                .unwrap_or_else(|| "no bracket token".to_string());
            *other_causes.entry(cause).or_default() += 1;
        }
    }
    eprintln!("PROBE distinct_systems={}", systems.len());
    for (system, count) in &systems {
        if system.contains(" - ") {
            eprintln!("PROBE branch_system {count:>4}  {system}");
        }
    }
    let mut causes: Vec<_> = other_causes.iter().collect();
    causes.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    for (cause, count) in causes.iter().take(25) {
        eprintln!("PROBE other_cause {count:>4}  {cause}");
    }
    eprintln!("PROBE total_dats={}", names.len());
    eprintln!("PROBE distinct_groups={}", groups.len());
    eprintln!("PROBE other_media_dats={other_dats}");
    eprintln!("PROBE other_media_groups={}", other_groups.len());
    eprintln!("PROBE system_swallowed_or_compilation_dats={swallowed}");
    eprintln!("PROBE unconfident_dats={unconfident}");
    for (shape, count) in &shapes {
        eprintln!("PROBE shape {count:>5}  {shape}");
    }
    let mut ordered: Vec<_> = tokens.iter().collect();
    ordered.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
    for (token, (count, media)) in ordered {
        eprintln!("PROBE token {count:>5}  {token}  -> {media:?}");
    }
}

#[test]
fn every_explicit_media_signal_must_agree_before_category_fallback() {
    for suffix in [
        "[D64] - [TZX]",
        "Tape - Disk - [TAP]",
        "Tape - Disk",
        "[D64] - [XYZZY]",
        "[XYZZY] - [D64]",
        "[D64] - [D64",
        "[D64][TAP]",
    ] {
        for category in ["Games", "Firmware", "Unrecognised Category"] {
            let raw = format!("Commodore C64 - {category} - {suffix} (TOSEC-v1)");
            assert_eq!(class(&raw).media, TosecMediaType::Other, "{raw}");
        }
    }
    for (suffix, media) in [
        ("[D64] - [D71]", TosecMediaType::FloppyDisk),
        ("Disk - [ADF] - Floppy", TosecMediaType::FloppyDisk),
        ("[TAP] - [TZX] - Tape", TosecMediaType::Tape),
    ] {
        let raw = format!("Any System - Games - {suffix} (TOSEC-v1)");
        assert_eq!(class(&raw).media, media, "{raw}");
    }
}

#[test]
fn invalid_or_ambiguous_system_text_never_becomes_platform_authority() {
    use crate::dat::tosec_system_projection::{PlatformForTosecSystem, platform_for_tosec_system};
    for raw in [
        "",
        "Games - [D64]",
        " - Games - [D64]",
        " - Compilations - Games - [D64]",
    ] {
        let c = class(raw);
        assert!(!c.confident, "{raw:?}");
        assert_eq!(
            platform_for_tosec_system(&c.system),
            PlatformForTosecSystem::Unknown
        );
        assert_eq!(c.qualifier, None);
    }
    for system in [
        "Acorn",
        "Commodore",
        "Commodore C64DTV",
        "Foo Compilations",
        "Unknown System",
    ] {
        let raw = format!("{system} - Compilations - Games - [D64]");
        let c = class(&raw);
        assert_eq!(c.system, system);
        assert_eq!(
            platform_for_tosec_system(&c.system),
            PlatformForTosecSystem::Unknown
        );
    }
}

#[test]
fn shared_media_formats_preserve_each_reviewed_parent_platform() {
    use crate::dat::tosec_system_projection::{PlatformForTosecSystem, platform_for_tosec_system};
    for (system, format, platform) in [
        ("Commodore C64", "D64", "Commodore 64"),
        ("Commodore VIC20", "D64", "VIC-20"),
        ("Acorn BBC", "SSD", "BBC Micro"),
        ("Acorn Electron", "SSD", "Acorn Electron"),
        ("Amstrad CPC", "DSK", "Amstrad CPC"),
        ("Apple II", "DSK", "Apple II"),
    ] {
        let c = class(&format!(
            "{system} - Compilations - Games - [{format}] (TOSEC-v1)"
        ));
        assert_eq!(c.system, system);
        assert_eq!(c.media, TosecMediaType::FloppyDisk);
        assert_eq!(
            platform_for_tosec_system(&c.system),
            PlatformForTosecSystem::Platform(platform)
        );
    }
}

#[test]
fn a_corrected_inventory_does_not_rewrite_persisted_classification_or_evidence() {
    let fixture = PackFixture::new();
    let raw = "Commodore C64 - Compilations - Games - [D64] (TOSEC-v2021-01-01_CM)";
    let bytes = dat_xml(raw, raw, "2021-01-01");
    let path = fixture.write_dat(&[&format!("{raw}.dat")], &bytes);
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut legacy = persisted_from_inventory(&inventory);
    legacy.dats[0].system = "Commodore C64 - Compilations".into();
    legacy.dats[0].media = TosecMediaType::Other;
    legacy.dats[0].raw_category_label = "Games".into();
    legacy.selections.insert(legacy.dats[0].selection_key());
    let config = fixture._root.path().join("packs.json");
    save_tosec_packs(&config, &[legacy.clone()]).unwrap();
    let config_bytes = std::fs::read(&config).unwrap();
    let fresh = inventory_release_pack(&fixture.pack_root).unwrap();
    assert_eq!(fresh.dats[0].system, "Commodore C64");
    assert_eq!(fresh.dats[0].media, TosecMediaType::FloppyDisk);
    assert_eq!(fresh.dats[0].raw_catalogue_name, raw);
    assert_eq!(fresh.dats[0].relative_path, legacy.dats[0].relative_path);
    assert_eq!(fresh.dats[0].content_sha256, legacy.dats[0].content_sha256);
    assert_eq!(std::fs::read(path).unwrap(), bytes.as_bytes());
    assert_eq!(load_tosec_packs(&config).unwrap(), vec![legacy]);
    assert_eq!(std::fs::read(config).unwrap(), config_bytes);
}

mod pack_offers {
    use super::*;
    use crate::dat::tosec_release_pack::suggest::{
        catalogue_coverage, catalogue_format, new_offers,
    };

    fn dat_named(name: &str) -> TosecPackDat {
        let class = classify_tosec_catalogue_name(name);
        TosecPackDat {
            relative_path: PathBuf::from(format!("{name}.dat")),
            raw_catalogue_name: name.to_string(),
            system: class.system,
            category: class.category,
            media: class.media,
            raw_category_label: class.raw_category_label,
            classification_confident: class.confident,
            content_sha256: None,
        }
    }

    fn pack(
        dats: Vec<TosecPackDat>,
        selections: BTreeSet<TosecSelectionKey>,
    ) -> PersistedTosecPack {
        PersistedTosecPack {
            pack_id: "TOSEC-test".into(),
            root_path: PathBuf::from("/nowhere"),
            imported_unix_seconds: 0,
            selections,
            ticked_dats: Default::default(),
            away_dats: Default::default(),
            news: Vec::new(),
            dats,
        }
    }

    #[test]
    fn the_format_is_the_bracketed_part_of_the_catalogue_name() {
        assert_eq!(
            catalogue_format("Sharp X68000 - Games - [DIM] (TOSEC-v2014-05-13_CM)").as_deref(),
            Some("DIM")
        );
        assert_eq!(
            catalogue_format("Dragon Data Dragon - Games - [CAS] (TOSEC-v2024-01-15_CM)")
                .as_deref(),
            Some("CAS")
        );
        assert_eq!(
            catalogue_format("Sharp X68000 - Demos (TOSEC-v2024-01-15_CM)"),
            None
        );
    }

    /// The saved list was taken before the pack folder grew (the owner's was
    /// cut off at 2,000 of 3,111 DATs and so never held the X68000 DIM list).
    /// Re-reading the folder offers the games of the systems in the library
    /// that the saved list did not know, never ones it already had, and never
    /// ones for systems the person does not own.
    #[test]
    fn a_re_read_pack_offers_only_new_game_catalogues_for_owned_systems() {
        let flux = dat_named("Sharp X68000 - Games - [HFE] (TOSEC-v2023-06-14_CM)");
        let dim = dat_named("Sharp X68000 - Games - [DIM] (TOSEC-v2014-05-13_CM)");
        let dragon = dat_named("Dragon Data Dragon - Games - [CAS] (TOSEC-v2024-01-15_CM)");
        let apps = dat_named("Sharp X68000 - Applications (TOSEC-v2014-05-13_CM)");
        let other = dat_named("Sinclair ZX Spectrum - Games - [TAP] (TOSEC-v2020-01-01_CM)");
        let saved = pack(vec![flux.clone()], BTreeSet::from([flux.selection_key()]));
        let fresh = vec![
            flux.clone(),
            dim.clone(),
            dragon.clone(),
            apps.clone(),
            other.clone(),
        ];
        let owned: BTreeSet<String> = ["Sharp X68000", "Dragon / Tandy CoCo"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        let offers = new_offers(&saved, &fresh, &owned);
        let names: Vec<(&str, Option<&str>, bool)> = offers
            .iter()
            .map(|o| (o.system.as_str(), o.format.as_deref(), o.already_ticked))
            .collect();
        // Only what the saved list did not know, only owned systems, games
        // only; "already ticked" says whether the group was already chosen.
        assert_eq!(
            names,
            vec![
                (
                    "Dragon Data Dragon",
                    Some("CAS"),
                    saved.selections.contains(&dragon.selection_key())
                ),
                (
                    "Sharp X68000",
                    Some("DIM"),
                    saved.selections.contains(&dim.selection_key())
                ),
            ]
        );
        // Nothing owned: nothing offered.
        assert!(new_offers(&saved, &fresh, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn coverage_counts_entries_and_the_formats_they_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x68k.dat");
        std::fs::write(
            &path,
            "clrmamepro (\n\tname \"Sharp - X68000\"\n\tversion \"1\"\n)\n\
             game (\n\tname \"A\"\n\trom ( name \"A.dim\" size 4 crc 00000001 sha1 0000000000000000000000000000000000000001 )\n)\n\
             game (\n\tname \"B\"\n\trom ( name \"B.dim\" size 4 crc 00000002 sha1 0000000000000000000000000000000000000002 )\n)\n\
             game (\n\tname \"C\"\n\trom ( name \"C.img\" size 4 crc 00000003 sha1 0000000000000000000000000000000000000003 )\n)\n",
        )
        .unwrap();
        let coverage = catalogue_coverage(&path).expect("readable");
        assert_eq!(coverage.entries, 3);
        assert_eq!(coverage.formats_text(5), ".dim x 2, .img x 1");
        assert!(catalogue_coverage(&dir.path().join("missing.dat")).is_none());
    }
}

#[test]
fn an_offer_says_what_it_can_verify_and_how_to_use_it() {
    use crate::dat::tosec_release_pack::suggest::{CatalogueCoverage, PackOffer, offer_summary};
    let offer = PackOffer {
        system: "Sharp X68000".into(),
        catalogue: "Sharp X68000 - Games - [DIM] (TOSEC-v2014-05-13_CM)".into(),
        format: Some("DIM".into()),
        relative_path: PathBuf::from("x.dat"),
        already_ticked: false,
    };
    let coverage = CatalogueCoverage {
        entries: 3_150,
        files_by_format: [("dim".to_string(), 3_026), ("img".to_string(), 24)].into(),
    };
    let line = offer_summary(&offer, Some(&coverage));
    assert!(line.contains("Sharp X68000 games [DIM]"), "{line}");
    assert!(
        line.contains("3150 entries (.dim x 3026, .img x 24)"),
        "{line}"
    );
    assert!(
        line.contains("only files of those formats can be verified"),
        "{line}"
    );
    assert!(line.contains("tick its group below"), "{line}");
    assert!(offer_summary(&offer, None).contains("entry counts unavailable"));
}

mod background_check {
    use super::*;
    use crate::dat::tosec_release_pack::background::{
        apply_refreshes_to_file, check_registered_packs,
    };

    const X68K: &str = "Sharp X68000 - Games - [DIM] (TOSEC-v2014-05-13_CM)";

    fn saved_from(fixture: &PackFixture) -> PersistedTosecPack {
        let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
        PersistedTosecPack {
            pack_id: inventory.pack_id,
            root_path: inventory.pack_root,
            imported_unix_seconds: 0,
            selections: BTreeSet::new(),
            ticked_dats: Default::default(),
            away_dats: Default::default(),
            news: Vec::new(),
            dats: inventory.dats,
        }
    }

    fn owned_x68k() -> BTreeSet<String> {
        BTreeSet::from(["Sharp X68000".to_string()])
    }

    /// A pack saved before it was complete (the old 2,000 cap) is re-read and
    /// the X68000 catalogue it was missing is offered, once; the second
    /// check finds the stamp unchanged and reads nothing.
    #[test]
    fn a_pack_saved_short_is_completed_and_offers_the_missing_catalogue_once() {
        let fixture = PackFixture::standard();
        let saved = saved_from(&fixture);
        let short = saved.dats.len();
        fixture.write_dat(
            &["Sharp X68000", &format!("{X68K}.dat")],
            &dat_xml("Sharp X68000 - Games - [DIM]", X68K, "2014-05-13"),
        );
        let stamps = fixture.pack_root.parent().unwrap().join("stamps.json");

        let first = check_registered_packs(std::slice::from_ref(&saved), &stamps, &owned_x68k());
        assert_eq!(first.refreshes.len(), 1);
        assert_eq!(first.refreshes[0].after, short + 1);
        assert_eq!(first.offers.len(), 1);
        assert_eq!(first.offers[0].1[0].format.as_deref(), Some("DIM"));

        // The list was adopted: nothing is left to refresh or offer, and the
        // folder is not read again.
        let adopted = first.refreshes[0].pack.clone();
        let second = check_registered_packs(std::slice::from_ref(&adopted), &stamps, &owned_x68k());
        assert!(second.is_quiet(), "{second:?}");
        assert_eq!(second.unchanged, 1);
    }

    /// Selections the person ticked survive, and a list changed meanwhile is
    /// not overwritten by the stale check.
    #[test]
    fn applying_keeps_selections_and_never_overwrites_a_list_changed_meanwhile() {
        let fixture = PackFixture::standard();
        let mut saved = saved_from(&fixture);
        let ticked = saved.dats[0].selection_key();
        saved.selections.insert(ticked.clone());
        fixture.write_dat(
            &["Sharp X68000", &format!("{X68K}.dat")],
            &dat_xml("Sharp X68000 - Games - [DIM]", X68K, "2014-05-13"),
        );
        let stamps = fixture.pack_root.parent().unwrap().join("stamps.json");
        let report = check_registered_packs(std::slice::from_ref(&saved), &stamps, &owned_x68k());
        let packs_file = fixture.pack_root.parent().unwrap().join("packs.json");

        save_tosec_packs(&packs_file, std::slice::from_ref(&saved)).unwrap();
        assert_eq!(
            apply_refreshes_to_file(&packs_file, &report.refreshes).unwrap(),
            1
        );
        let after = load_tosec_packs(&packs_file).unwrap();
        assert_eq!(after[0].dats.len(), saved.dats.len() + 1);
        assert!(after[0].selections.contains(&ticked));

        // The file now holds a different list than the check started from.
        assert_eq!(
            apply_refreshes_to_file(&packs_file, &report.refreshes).unwrap(),
            0
        );
    }

    #[test]
    fn a_missing_folder_is_left_alone() {
        let fixture = PackFixture::standard();
        let mut saved = saved_from(&fixture);
        saved.root_path = PathBuf::from("/nowhere/not-mounted");
        let stamps = fixture.pack_root.parent().unwrap().join("stamps.json");
        let report = check_registered_packs(&[saved], &stamps, &owned_x68k());
        assert!(report.is_quiet());
    }
}

#[test]
fn an_updated_pack_replaces_the_older_packs_registrations_and_keeps_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("dat_sources.toml");
    let entry = |id: &str, name: &str, pack: &str, enabled: bool| {
        format!(
            "[[sources]]\nid = \"{id}\"\ndisplay_name = \"{name}\"\npath = \"/x/{id}.dat\"\nkind = \"file\"\nenabled = {enabled}\npriority = 77\nplatform = \"Apple II\"\n\n[sources.ownership.imported_tosec_release_pack]\npack_id = \"{pack}\"\nrelative_path = \"{id}.dat\"\n\n"
        )
    };
    let user = "[[sources]]\nid = \"mine\"\ndisplay_name = \"Apple II - Games (TOSEC-v2020-01-01_CM)\"\npath = \"/y/mine.dat\"\nkind = \"file\"\nenabled = true\n\n";
    let text = format!(
        "{}{}{}{}{}",
        entry(
            "old-a",
            "Apple II - Games - [DSK] (TOSEC-v2020-01-01_CM)",
            "old",
            false
        ),
        entry(
            "old-b",
            "Apple II - Utilities (TOSEC-v2020-01-01_CM)",
            "old",
            true
        ),
        entry(
            "new-a",
            "Apple II - Games - [DSK] (TOSEC-v2025-03-13_CM)",
            "new",
            true
        ),
        entry(
            "other",
            "Apple II - Games - [DSK] (TOSEC-v2025-03-13_CM)",
            "unrelated",
            true
        ),
        user,
    );
    std::fs::write(&registry, text).unwrap();
    let outcome = supersede_in_registry(&registry, "new", 42).unwrap();
    assert_eq!((outcome.replaced, outcome.kept), (1, 2), "{outcome:?}");
    assert!(outcome.emptied.is_empty(), "each still has an entry");
    let backup = outcome.backup.expect("a copy is kept for Undo");
    assert!(std::fs::read_to_string(&backup).unwrap().contains("old-a"));
    let (after, _) = crate::dat::sources::load_dat_sources_config_with_revision(&registry).unwrap();
    let ids: Vec<&str> = after
        .sources
        .iter()
        .flatten()
        .map(|e| e.id.as_str())
        .collect();
    // The matching older entry is gone and the newer one took over its id,
    // so matches saved with it still name a catalogue in the list; the one
    // the new pack lacks, one of the same day whose content is not known,
    // and the user's own stay.
    assert_eq!(ids, ["old-b", "old-a", "other", "mine"]);
    let new_a = after
        .sources
        .iter()
        .flatten()
        .find(|e| e.id == "old-a")
        .unwrap();
    assert_eq!(
        new_a
            .ownership
            .imported_tosec_release_pack()
            .map(|(pack, _)| pack),
        Some("new"),
        "the entry is the new pack's, under the older id"
    );
    assert_eq!(
        new_a.enabled,
        Some(false),
        "the user's off switch carries over"
    );
    assert_eq!(new_a.priority, Some(77));
}

#[test]
fn undoing_a_pack_update_restores_the_old_entries_and_their_choices() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("dat_sources.toml");
    let entry = |id: &str, name: &str, pack: &str, enabled: bool| {
        format!(
            "[[sources]]\nid = \"{id}\"\ndisplay_name = \"{name}\"\npath = \"/x/{id}.dat\"\nkind = \"file\"\nenabled = {enabled}\npriority = 77\n\n[sources.ownership.imported_tosec_release_pack]\npack_id = \"{pack}\"\nrelative_path = \"{id}.dat\"\n\n"
        )
    };
    let user = "[[sources]]\nid = \"mine\"\ndisplay_name = \"Mine\"\npath = \"/y/mine.dat\"\nkind = \"file\"\nenabled = true\n\n";
    std::fs::write(
        &registry,
        format!(
            "{}{}{}",
            entry(
                "old-a",
                "Apple II - Games (TOSEC-v2020-01-01_CM)",
                "old",
                false
            ),
            entry(
                "new-a",
                "Apple II - Games (TOSEC-v2025-03-13_CM)",
                "new",
                true
            ),
            user
        ),
    )
    .unwrap();
    let outcome = supersede_in_registry(&registry, "new", 42).unwrap();
    let copy = outcome.backup.unwrap();
    let journal = PackUpdateJournal {
        new_pack_id: "new".into(),
        older_packs: Vec::new(),
        registry_copy: copy,
        created_unix_seconds: 42,
        copied_first: false,
        taken: None,
    };
    write_pack_update_journal(&journal).unwrap();
    // The user adds an unrelated source after the update; undo must keep it.
    let mut text = std::fs::read_to_string(&registry).unwrap();
    text.push_str("[[sources]]\nid = \"later\"\ndisplay_name = \"Later\"\npath = \"/z/later.dat\"\nkind = \"file\"\nenabled = true\n\n");
    std::fs::write(&registry, text).unwrap();

    let (path, found) = latest_pack_update_journal(&registry).expect("journal found");
    assert_eq!(found.new_pack_id, "new");
    let undo = undo_pack_update(&registry, &path, 99).unwrap();
    assert_eq!((undo.restored_entries, undo.removed_entries), (1, 1));
    let (after, _) = crate::dat::sources::load_dat_sources_config_with_revision(&registry).unwrap();
    let ids: Vec<&str> = after
        .sources
        .iter()
        .flatten()
        .map(|e| e.id.as_str())
        .collect();
    assert!(ids.contains(&"old-a") && ids.contains(&"mine") && ids.contains(&"later"));
    assert!(!ids.contains(&"new-a"));
    let old_a = after
        .sources
        .iter()
        .flatten()
        .find(|e| e.id == "old-a")
        .unwrap();
    assert_eq!(old_a.enabled, Some(false), "the old choice comes back");
    assert!(
        latest_pack_update_journal(&registry).is_none(),
        "a used journal is not offered again"
    );
}

/// Exactly the fields dev.10.3 (c37d91c2) reads, with its derive: it must read
/// a file written now, and a file it wrote must be read now.
#[test]
fn the_saved_pack_file_is_read_by_the_version_before_and_after_single_ticks() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Dev103Pack {
        pack_id: String,
        root_path: PathBuf,
        imported_unix_seconds: u64,
        selections: BTreeSet<TosecSelectionKey>,
        dats: Vec<TosecPackDat>,
    }
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tosec_release_packs.json");
    let mut pack = PersistedTosecPack {
        pack_id: "TOSEC-1".into(),
        root_path: temp.path().to_path_buf(),
        imported_unix_seconds: 1,
        selections: BTreeSet::new(),
        ticked_dats: BTreeSet::new(),
        away_dats: Default::default(),
        news: Vec::new(),
        dats: Vec::new(),
    };
    save_tosec_packs(&path, std::slice::from_ref(&pack)).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("ticked_dats") && !text.contains("away_dats"));
    let older: Vec<Dev103Pack> = serde_json::from_str(&text).unwrap();
    std::fs::write(&path, serde_json::to_string(&older).unwrap()).unwrap();
    assert_eq!(load_tosec_packs(&path).unwrap(), vec![pack.clone()]);

    // A tick for a catalogue that is not in the list loads with the rest.
    pack.ticked_dats = [PathBuf::from("TOSEC/one.dat")].into();
    pack.away_dats = vec![AwayDat {
        dat: TosecPackDat {
            relative_path: PathBuf::from("TOSEC/two.dat"),
            raw_catalogue_name: "two".into(),
            system: "two".into(),
            category: TosecFriendlyCategory::Games,
            media: TosecMediaType::Other,
            raw_category_label: String::new(),
            classification_confident: false,
            content_sha256: None,
        },
        on: true,
    }];
    save_tosec_packs(&path, std::slice::from_ref(&pack)).unwrap();
    assert_eq!(load_tosec_packs(&path).unwrap(), vec![pack]);
    let text = std::fs::read_to_string(&path).unwrap();
    let older: Vec<Dev103Pack> = serde_json::from_str(&text).unwrap();
    assert_eq!(older[0].pack_id, "TOSEC-1");
}

/// A catalogue ticked by itself is staged, activated and registered; the one
/// left off in the same pack is not.
#[test]
fn a_single_tick_reaches_the_active_snapshot() {
    let (fixture, inventory, _) = managed_fixture();
    let ticked = find_dat(&inventory, "Amiga - Games - Floppy");
    let pack = PersistedTosecPack {
        pack_id: inventory.pack_id.clone(),
        root_path: inventory.pack_root.clone(),
        imported_unix_seconds: 1,
        selections: BTreeSet::new(),
        ticked_dats: [ticked.relative_path.clone()].into(),
        away_dats: Vec::new(),
        news: Vec::new(),
        dats: inventory.dats.clone(),
    };
    let (_store_root, store) = managed_store();
    let candidate = store.stage_saved_pack(&pack, 123).unwrap();
    store.activate(&candidate, None).unwrap();
    let active = store.active_snapshot().unwrap().unwrap();
    let names: Vec<_> = active.dats.iter().map(|dat| &dat.0.relative_path).collect();
    assert_eq!(names, [&ticked.relative_path]);
    let registry = fixture.pack_root.parent().unwrap().join("dat_sources.toml");
    let outcome = store
        .register_active_snapshot_to_registry(&registry, 124)
        .unwrap();
    assert_eq!(outcome.registered.len(), 1);
}

/// One DAT that is not a DAT is left out by name; the rest is staged.
#[test]
fn a_malformed_catalogue_does_not_block_the_rest_of_the_pack() {
    let fixture = PackFixture::standard();
    let bad = "Amiga - Games - Broken (TOSEC-v2021-01-09).dat";
    std::fs::write(fixture.pack_root.join(bad), "not a DAT at all").unwrap();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    assert_eq!(inventory.incomplete_reason(), None);
    let group = |leaf: &str| find_dat(&inventory, leaf).selection_key();
    let (_store_root, store) = managed_store();
    let both = [group("Amiga - Games - Floppy"), group("Broken")].into();
    let candidate = store.stage_release_pack(&inventory, &both, 1).unwrap();
    assert_eq!(candidate.unusable.len(), 1);
    assert_eq!(candidate.unusable[0].relative_path, Path::new(bad));
    assert!(candidate.unusable[0].text().contains("left out"));
    assert!(!candidate.snapshot.dats.is_empty());
    let named = |dat: &(TosecManagedDat, Vec<u8>)| dat.0.relative_path == Path::new(bad);
    assert!(!candidate.snapshot.dats.iter().any(named));
}

/// A catalogue in use whose new file is damaged: its working copy stays in
/// use. One whose entry points at the damaged file itself is announced first.
#[test]
fn a_damaged_new_file_does_not_drop_the_working_version_in_use() {
    let (fixture, inventory, selections) = managed_fixture();
    let (_store_root, store) = managed_store();
    let registry = fixture.pack_root.parent().unwrap().join("dat_sources.toml");
    let first = store
        .stage_release_pack(&inventory, &selections, 1)
        .unwrap();
    store.activate(&first, None).unwrap();
    store
        .register_active_snapshot_to_registry(&registry, 2)
        .unwrap();
    let entries = || {
        crate::dat::sources::load_dat_sources_config_with_revision(&registry)
            .unwrap()
            .0
            .sources
            .unwrap_or_default()
    };
    let in_use = entries();
    assert_eq!(in_use.len(), 1);

    // Its file is damaged, and another catalogue is ticked as well.
    let floppy = find_dat(&inventory, "Amiga - Games - Floppy")
        .relative_path
        .clone();
    std::fs::write(fixture.pack_root.join(&floppy), "damaged").unwrap();
    let mut both = selections.clone();
    both.insert(find_dat(&inventory, "ZX Spectrum - Demos").selection_key());
    let fresh = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut second = store.stage_release_pack(&fresh, &both, 3).unwrap();
    second.look_up_catalogues_in_use(&registry).unwrap();
    assert_eq!(second.unusable[0].in_use, InUse::Working);
    let text = second.unusable[0].text();
    assert!(text.contains("kept the previous version"), "{text}");
    let active = store.active_record().unwrap().unwrap().sha256;
    store.activate(&second, Some(&active)).unwrap();
    let outcome = store
        .register_active_snapshot_keeping(&registry, 4, &second.unusable)
        .unwrap();
    assert!(outcome.removed.is_empty());
    let now = entries();
    assert_eq!(now.len(), 2);
    assert!(now.contains(&in_use[0]), "the working entry is unchanged");

    // The copy in use is damaged too: nothing to keep, and it is said.
    std::fs::write(&in_use[0].path, "damaged").unwrap();
    second.look_up_catalogues_in_use(&registry).unwrap();
    assert_eq!(second.unusable[0].in_use, InUse::Damaged);
    assert!(
        second.unusable[0]
            .text()
            .contains("no working version to keep")
    );
    // However many others there are, the one that is removed is named, first.
    let mut many = second.clone();
    for n in 0..12 {
        many.unusable.insert(
            0,
            UnusableDat {
                relative_path: PathBuf::from(format!("other{n}.dat")),
                reason: "damaged".into(),
                in_use: InUse::No,
                not_recognised: false,
            },
        );
    }
    let text = many.unusable_text();
    assert!(text.contains("no working version to keep"), "{text}");
    assert!(text.find("Amiga") < text.find("other"), "{text}");
    assert!(text.contains("; and 2 more"), "{text}");

    // Unticked by the person: it goes, whatever its file is like.
    let outcome = store
        .register_active_snapshot_keeping(&registry, 5, &[])
        .unwrap();
    assert_eq!(outcome.removed.len(), 1);
}

/// Acceptance harness, never run by CI: runs the startup pack check on a COPY
/// of a saved pack file (`EMUWIZ_ACCEPTANCE_PACKS`) against the real folders
/// and compares, catalogue by catalogue, what was on and off with what is
/// after: as saved, and with every third group turned off first, since a pack
/// that is all on cannot show something wrongly turned on. Also a start with
/// the pack's folder empty. Reads only; it writes in a temporary folder.
#[test]
#[ignore = "acceptance harness: run by hand against a copy"]
fn acceptance_ticks_after_the_startup_check() {
    let Ok(path) = std::env::var("EMUWIZ_ACCEPTANCE_PACKS") else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let empty = temp.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let stamps = temp.path().join("stamps.json");
    let start = |pack: &PersistedTosecPack| {
        let _ = std::fs::remove_file(&stamps);
        let owned = BTreeSet::new();
        background::check_registered_packs(std::slice::from_ref(pack), &stamps, &owned)
    };
    let paths = |pack: &PersistedTosecPack, on: bool| -> BTreeSet<PathBuf> {
        pack.dats
            .iter()
            .filter(|dat| pack.is_ticked(dat) == on)
            .map(|dat| dat.relative_path.clone())
            .collect()
    };
    for saved in load_tosec_packs(Path::new(&path)).unwrap() {
        let mut some_off = saved.clone();
        for key in saved.selections.iter().step_by(3) {
            some_off.set_group(key, false);
        }
        for (what, before) in [("AS SAVED", saved), ("EVERY THIRD GROUP OFF", some_off)] {
            let mut offline = before.clone();
            offline.root_path = empty.clone();
            let report = start(&offline);
            assert!(report.refreshes.is_empty() && report.problems.len() == 1);
            println!("{what}\tempty folder\trefused, nothing changed");

            let report = start(&before);
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            let mut after = before.clone();
            for done in &report.refreshes {
                assert!(done.apply_to(&mut after));
            }
            let after_notes: Vec<String> = report
                .refreshes
                .iter()
                .flat_map(|r| r.ticks.notes())
                .collect();
            let present: BTreeSet<PathBuf> =
                after.dats.iter().map(|d| d.relative_path.clone()).collect();
            let here = |set: BTreeSet<PathBuf>| -> BTreeSet<PathBuf> {
                set.intersection(&present).cloned().collect()
            };
            let (was_on, was_off) = (here(paths(&before, true)), here(paths(&before, false)));
            let now = paths(&after, true);
            // The rule up to dev.10.3 and main 57084872: a tick lived by its
            // group's name.
            let old_rule: BTreeSet<PathBuf> = after
                .dats
                .iter()
                .filter(|d| before.selections.contains(&d.selection_key()))
                .map(|d| d.relative_path.clone())
                .collect();
            println!(
                "{what}\tfirst start\t{}\tcatalogues {} -> {}\twere on {}\tstill on {}\tLOST {}\twere off {}\tTURNED ON {}\tnew and on {}\told rule: lost {}, turned on {}\tgroups partly on {}",
                before.pack_id,
                before.dats.len(),
                after.dats.len(),
                was_on.len(),
                was_on.intersection(&now).count(),
                was_on.difference(&now).count(),
                was_off.len(),
                was_off.intersection(&now).count(),
                now.difference(&was_on).count(),
                was_on.difference(&old_rule).count(),
                was_off.intersection(&old_rule).count(),
                report
                    .refreshes
                    .iter()
                    .map(|r| r.ticks.mixed.len())
                    .sum::<usize>(),
            );
            let bytes = |set: &BTreeSet<PathBuf>| -> u64 {
                let size =
                    |path: &PathBuf| std::fs::metadata(after.root_path.join(path)).unwrap().len();
                set.iter().map(size).sum()
            };
            println!(
                "{what}\tstaging size\tbefore {}\tnow {} in {} catalogues\tlimit {MAX_TOSEC_SNAPSHOT_DAT_BYTES}",
                bytes(&was_on),
                bytes(&now),
                now.len()
            );
            for ticks in report.refreshes.iter().map(|r| &r.ticks) {
                println!(
                    "{what}\tnew\tticked {}\tof them in a group ticked under another name {}\tnot ticked {}\tbeside partly-on {}",
                    ticks.new_on.values().sum::<usize>(),
                    ticks.new_on_regrouped,
                    ticks.new_off,
                    ticks.new_beside.len()
                );
            }
            assert!(was_on.is_subset(&now), "every ticked catalogue stays on");
            assert!(was_off.is_disjoint(&now), "nothing left off is turned on");

            let report = start(&after);
            assert!(report.refreshes.is_empty() && report.problems.is_empty());
            println!("{what}\tsecond start\tno change");
            for note in after_notes {
                println!("{what}\tSAID\t{note}");
            }
        }
    }
}

#[test]
fn undoing_a_pack_that_only_added_leaves_the_list_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("dat_sources.toml");
    let entry = |id: &str, pack: &str| {
        format!(
            "[[sources]]\nid = \"{id}\"\ndisplay_name = \"{id}\"\npath = \"/x/{id}.dat\"\nkind = \"file\"\nenabled = true\n\n[sources.ownership.imported_tosec_release_pack]\npack_id = \"{pack}\"\nrelative_path = \"{id}.dat\"\n\n"
        )
    };
    // One catalogue of the same pack was used before; two more are added.
    std::fs::write(&registry, entry("first", "new")).unwrap();
    let journal = prepare_undo(&registry, "new", Vec::new(), 42).unwrap();
    std::fs::write(
        &registry,
        entry("first", "new") + &entry("second", "new") + &entry("third", "new"),
    )
    .unwrap();
    assert_eq!(
        latest_pack_update_journal(&registry).map(|(path, _)| path),
        Some(journal.clone())
    );
    undo_pack_update(&registry, &journal, 99).unwrap();
    let (after, _) = crate::dat::sources::load_dat_sources_config_with_revision(&registry).unwrap();
    let ids: Vec<&str> = after
        .sources
        .iter()
        .flatten()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(ids, ["first"]);

    // No list yet: the very first pack can be undone too.
    let fresh = dir.path().join("fresh.toml");
    let journal = prepare_undo(&fresh, "new", Vec::new(), 43).unwrap();
    std::fs::write(&fresh, entry("first", "new")).unwrap();
    assert_eq!(
        undo_pack_update(&fresh, &journal, 99)
            .unwrap()
            .removed_entries,
        1
    );
}

#[test]
fn undoing_a_pack_keeps_what_the_person_chose_since() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("dat_sources.toml");
    let entry = |id: &str, pack: &str, name: &str, version: &str, more: &str| {
        format!(
            "[[sources]]\nid = \"{id}\"\ndisplay_name = \"{name} (TOSEC-v{version}_CM)\"\npath = \"/x/{id}.dat\"\nkind = \"file\"\n{more}\n[sources.ownership.imported_tosec_release_pack]\npack_id = \"{pack}\"\nrelative_path = \"{id}.dat\"\n\n"
        )
    };
    let on = "enabled = true\npriority = 100\n";
    let old = |id: &str, name: &str| entry(id, "old", name, "2020-01-01", on);
    let new = |id: &str, name: &str, more: &str| entry(id, "new", name, "2025-01-01", more);
    let first = old("a-old", "A") + &old("b-old", "B") + &old("c-old", "C") + &old("d-old", "D");
    // Of the new pack, one catalogue was in use already.
    std::fs::write(&registry, first + &new("kept", "K", on)).unwrap();
    let journal = prepare_undo(&registry, "new", Vec::new(), 42).unwrap();
    assert_eq!(
        last_pack_use(&registry),
        Some(("new".to_string(), PackUse::Unfinished))
    );
    // Closed halfway: going on keeps the copy from before the first start.
    assert_eq!(
        prepare_undo(&registry, "new", Vec::new(), 43).unwrap(),
        journal
    );

    // A, B and C have a newer version; D has none and stays.
    let used = |a: &str, more: &str| {
        old("d-old", "D") + &new("kept", "K", more) + &new("a-new", "A", a) + &new("b-new", "B", on)
    };
    std::fs::write(&registry, used(on, on) + &new("c-new", "C", on)).unwrap();
    finish_undo_record(&registry, &journal).unwrap();
    assert_eq!(
        last_pack_use(&registry),
        Some(("new".to_string(), PackUse::Finished))
    );

    // Later the person switches two off, sets a system, and removes C and D.
    let chosen =
        "enabled = false\npriority = 7\nplatform = \"amiga\"\nplatform_set_by = \"person\"\n";
    let after = used(chosen, "enabled = false\npriority = 100\n");
    std::fs::write(&registry, after.replace(&old("d-old", "D"), "")).unwrap();
    let undone = undo_pack_update(&registry, &journal, 99).unwrap();
    assert_eq!((undone.restored_entries, undone.removed_entries), (2, 2));
    assert_eq!(
        last_pack_use(&registry),
        Some(("new".to_string(), PackUse::Undone))
    );
    let (now, _) = crate::dat::sources::load_dat_sources_config_with_revision(&registry).unwrap();
    let now = now.sources.unwrap();
    let ids: Vec<&str> = now.iter().map(|entry| entry.id.as_str()).collect();
    // In the order from before the pack.
    assert_eq!(ids, ["a-old", "b-old", "kept"], "C and D stay removed");
    assert_eq!((now[0].enabled, now[0].priority), (Some(false), Some(7)));
    assert_eq!(now[0].platform.as_deref(), Some("amiga"));
    assert_eq!((now[1].enabled, now[1].priority), (Some(true), Some(100)));
    assert_eq!(now[2].enabled, Some(false));
}

#[test]
fn a_pack_that_could_not_be_used_leaves_no_undo_behind() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("dat_sources.toml");
    let journal = prepare_undo(&registry, "new", Vec::new(), 42).unwrap();
    std::fs::write(&registry, "# changed\n").unwrap();
    drop_unused_undo_record(&registry, &journal);
    assert!(journal.is_file(), "the list was changed");
    std::fs::remove_file(&registry).unwrap();
    drop_unused_undo_record(&registry, &journal);
    assert!(!journal.is_file());
}

/// How TOSEC is updated: new files over the same folder.
#[test]
fn new_files_over_the_same_pack_folder_replace_the_ones_in_use() {
    let fixture = PackFixture::standard();
    let registry = fixture.pack_root.parent().unwrap().join("dat_sources.toml");
    let folder = fixture.pack_root.join("Amiga");
    let (_store_root, store) = managed_store();
    let use_the_folder = |at: u64| {
        let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
        let ticked = ["Amiga - Games - Floppy", "ZX Spectrum - Demos"]
            .map(|leaf| find_dat(&inventory, leaf).selection_key());
        let staged = store
            .stage_release_pack(&inventory, &ticked.into(), at)
            .unwrap();
        let active = store.active_record().unwrap().map(|record| record.sha256);
        store.activate(&staged, active.as_deref()).unwrap();
        store
            .register_active_snapshot_to_registry(&registry, at)
            .unwrap()
    };
    let load = || {
        let config = load_dat_sources_config_from(&registry).unwrap();
        config.sources.unwrap()
    };
    let amiga = || {
        let mut list = load();
        list.retain(|entry| entry.display_name.starts_with("Amiga"));
        assert_eq!(list.len(), 1);
        list.remove(0)
    };
    assert_eq!(use_the_folder(1).registered.len(), 2);
    // Closed before it ended, and prepared again: they are there already.
    let again = use_the_folder(1);
    assert!(again.conflicts.is_empty() && again.registered.is_empty());
    assert_eq!(again.already_registered.len(), 2);
    let mut config = load_dat_sources_config_from(&registry).unwrap();
    for entry in config.sources.iter_mut().flatten() {
        entry.enabled = Some(false);
        entry.priority = Some(7);
        entry.platform = Some("amiga".into());
        entry.platform_set_by = Some("person".into());
    }
    save_dat_sources_config_to(&registry, &config).unwrap();
    let chosen = |entry: &DatSourceConfigEntry| {
        entry.enabled == Some(false)
            && entry.priority == Some(7)
            && entry.platform_set_by.as_deref() == Some("person")
    };
    let before = load();

    // The same file name with other contents; the other one is untouched.
    let changed = AMIGA_GAMES_FLOPPY_DAT.replace("Another Game", "Newer Game");
    let first = amiga();
    std::fs::write(folder.join(AMIGA_LEAF), &changed).unwrap();
    let outcome = use_the_folder(2);
    assert!(outcome.conflicts.is_empty(), "{:?}", outcome.conflicts);
    assert_eq!(
        (outcome.registered.len(), outcome.already_registered.len()),
        (1, 1)
    );
    let second = amiga();
    assert_eq!(second.id, first.id);
    assert_eq!(std::fs::read_to_string(&second.path).unwrap(), changed);
    assert!(chosen(&second), "{second:?}");
    let kept = |list: &[DatSourceConfigEntry]| {
        list.iter()
            .find(|entry| entry.id != first.id)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        kept(&load()),
        kept(&before),
        "unchanged: nothing to recheck"
    );

    // A newer version comes under another file name, and Undo knows the way.
    let newer = AMIGA_LEAF.replace("2021-01-09", "2025-03-13");
    assert_ne!(newer, AMIGA_LEAF);
    std::fs::rename(folder.join(AMIGA_LEAF), folder.join(&newer)).unwrap();
    let undo = prepare_undo(&registry, &pack_of(&second), Vec::new(), 3).unwrap();
    let outcome = use_the_folder(3);
    finish_undo_record(&registry, &undo).unwrap();
    assert!(outcome.conflicts.is_empty(), "{:?}", outcome.conflicts);
    let third = amiga();
    assert!(third.display_name.contains("2025-03-13"));
    assert!(chosen(&third), "{third:?}");
    undo_pack_update(&registry, &undo, 4).unwrap();
    assert_eq!(amiga(), second);

    // Copied beside the old file, which stays in the folder.
    use_the_folder(5);
    let newest = AMIGA_LEAF.replace("2021-01-09", "2026-01-01");
    std::fs::write(folder.join(&newest), AMIGA_GAMES_FLOPPY_DAT).unwrap();
    use_the_folder(6);
    let mut list = load();
    list.retain(|entry| entry.display_name.starts_with("Amiga"));
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(chosen), "{list:?}");
}

fn pack_of(entry: &DatSourceConfigEntry) -> String {
    let (pack, _) = entry.ownership.imported_tosec_release_pack().unwrap();
    pack.to_string()
}

/// A pack's catalogue entries; `other` is one the catalogue check of the pack
/// taken into use saves into the same list on its own thread.
fn undo_race_list(dir: &Path) -> (PathBuf, PathBuf) {
    let registry = dir.join("dat_sources.toml");
    let entry = |id: &str| {
        format!(
            "[[sources]]\nid = \"{id}\"\ndisplay_name = \"{id}\"\npath = \"/x/{id}.dat\"\nkind = \"file\"\nenabled = true\n\n[sources.ownership.imported_tosec_release_pack]\npack_id = \"new\"\nrelative_path = \"{id}.dat\"\n\n"
        )
    };
    std::fs::write(&registry, entry("first")).unwrap();
    let journal = prepare_undo(&registry, "new", Vec::new(), 42).unwrap();
    std::fs::write(&registry, entry("first") + &entry("second")).unwrap();
    (registry, journal)
}

/// What the catalogue check would save meanwhile: the list as it is now
/// with one more entry, under a new revision.
fn saved_meanwhile(registry: &Path, id: &str) {
    let text = std::fs::read_to_string(registry).unwrap();
    std::fs::write(
        registry,
        format!("{text}[[sources]]\nid = \"{id}\"\ndisplay_name = \"{id}\"\npath = \"/x/{id}.dat\"\nkind = \"file\"\nenabled = true\n\n"),
    )
    .unwrap();
}

fn ids_in(registry: &Path) -> Vec<String> {
    let (list, _) = crate::dat::sources::load_dat_sources_config_with_revision(registry).unwrap();
    list.sources
        .iter()
        .flatten()
        .map(|entry| entry.id.clone())
        .collect()
}

#[test]
fn undo_of_a_pack_update_tries_again_when_the_catalogue_check_saved_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, journal) = undo_race_list(dir.path());
    let mut saves = 0;
    let undone = undo_pack_update_between(&registry, &journal, 99, &mut || {
        if saves == 0 {
            saved_meanwhile(&registry, "checked");
        }
        saves += 1;
    })
    .expect("Undo reads the list again and finishes");
    assert_eq!(saves, 2, "read again once");
    assert_eq!(undone.removed_entries, 1);
    // The pack's addition is gone; what the check saved meanwhile stays.
    assert_eq!(ids_in(&registry), ["first", "checked"]);
    assert!(!journal.exists(), "the update is marked undone");
}

#[test]
fn undo_of_a_pack_update_still_changes_nothing_when_the_list_keeps_changing() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, journal) = undo_race_list(dir.path());
    let mut saves = 0;
    let error = undo_pack_update_between(&registry, &journal, 99, &mut || {
        saves += 1;
        saved_meanwhile(&registry, &format!("checked{saves}"));
    })
    .expect_err("every try met another save");
    assert_eq!(saves, UNDO_TRIES, "tried a bounded number of times");
    assert!(
        error
            .to_string()
            .contains(&crate::dat::sources::DatSourcesSaveError::ChangedElsewhere.to_string()),
        "says why: {error}"
    );
    // Nothing of the undo was saved and it can be tried again.
    assert_eq!(
        ids_in(&registry),
        ["first", "second", "checked1", "checked2", "checked3"]
    );
    assert!(journal.exists(), "the update is still there to undo");
}

#[test]
fn a_pack_entry_that_took_over_an_older_id_keeps_it_when_the_pack_is_used_again() {
    let fixture = PackFixture::standard();
    let inventory = inventory_release_pack(&fixture.pack_root).unwrap();
    let mut pack = persisted_from_inventory(&inventory);
    select_amiga_floppy(&mut pack);
    let registry = fixture._root.path().join("dat_sources.toml");
    let first = apply_selection_to_registry(&pack, &registry, 42).unwrap();
    assert_eq!(first.registered.len(), 1);
    // As after an update: the entry carries the id of the catalogue it
    // replaced, which saved matches name.
    let text = std::fs::read_to_string(&registry).unwrap();
    let own = &first.registered[0].entry.id;
    std::fs::write(
        &registry,
        text.replace(&format!("id = \"{own}\""), "id = \"tosec-pack-older\""),
    )
    .unwrap();

    let again = apply_selection_to_registry(&pack, &registry, 43).unwrap();
    assert!(again.conflicts.is_empty(), "{:?}", again.conflicts);
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    assert!(again.registered.is_empty(), "{:?}", again.registered);
    assert_eq!(again.already_registered.len(), 1);
    let reloaded = load_dat_sources_config_from(&registry).unwrap();
    let ids: Vec<String> = reloaded
        .sources
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(ids, ["tosec-pack-older"]);
}
