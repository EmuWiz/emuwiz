//! The one status as this page makes it, and as it is drawn.
use super::super::*;
use super::{Fixture, rendered_text_contains};
use crate::workflow_status_view::{Identification, StatusPart, StatusUi, show, show_details};
use archivefs_core::dat::workflow_status::{
    GameCounts, HoldReason, Need, Overall, Step, Work, WorkKind, WorkflowStatus,
};

fn draw(status: &WorkflowStatus) -> egui::FullOutput {
    egui::Context::default().run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            let (whole, state) = (StatusPart::Whole, &mut StatusUi::default());
            show(ui, status, state, whole, Default::default());
        });
    })
}

fn counted() -> Identification {
    Identification {
        games: Some(GameCounts {
            games: 1234,
            verified: 1000,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn the_page_counts_on_a_worker_and_shows_no_zero_before_that() {
    let fixture = Fixture::new();
    let mut page = fixture.page();
    let before = page.workflow_status(counted());
    assert_eq!(before.overall, Overall::Counting);
    let drawn = draw(&before);
    assert!(rendered_text_contains(&drawn, "Checking your catalogues"));
    let line = "1,000 of 1,234 games verified.";
    assert!(rendered_text_contains(&drawn, line));

    let begun = Instant::now();
    while !page.poll_status_counts() {
        assert!(begun.elapsed().as_secs() < 30, "never counted");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(page.workflow_status(counted()).catalogues.is_some());
    // The same list is not counted a second time.
    assert!(!page.poll_status_counts());
    assert!(page.status_counts.settled());
}

#[test]
fn a_list_that_cannot_be_read_says_so_and_offers_to_read_again() {
    let mut page = Fixture::new().page();
    page.load_error = Some("denied".into());
    let status = page.workflow_status(counted());
    assert_eq!(status.next_step(), Some(&Step::ReadAgain));
    let drawn = draw(&status);
    assert!(rendered_text_contains(&drawn, "could not be read"));
    assert!(rendered_text_contains(&drawn, "Read them again"));
}

#[test]
fn work_shows_its_numbers_and_a_pause_its_reason_and_button() {
    let page = Fixture::new().page();
    let working = page.workflow_status(Identification {
        work: Some(Work {
            kind: WorkKind::IdentifyingGames,
            done: 5,
            total: Some(20),
            at: None,
            can_cancel: true,
            stopping: false,
        }),
        ..counted()
    });
    let drawn = draw(&working);
    assert!(rendered_text_contains(&drawn, "Identifying games, 5 of 20"));
    assert!(rendered_text_contains(&drawn, "Pause"));

    let paused = page.workflow_status(Identification {
        hold: Some(HoldReason::GameRunning {
            game: "Sonic".into(),
        }),
        ..counted()
    });
    let drawn = draw(&paused);
    assert!(rendered_text_contains(
        &drawn,
        "paused while Sonic is running"
    ));
    assert!(rendered_text_contains(&drawn, "Identify now anyway"));
}

/// Two switched-off entries whose folder is gone, counted.
fn page_with_old_entries(root: &Path) -> DatSourcesPageState {
    let folder = root.join("old");
    std::fs::create_dir_all(&folder).unwrap();
    let mut registry = DatSourceRegistry::default();
    for name in ["Atom", "BBC"] {
        let path = folder.join(format!("{name}.dat"));
        std::fs::write(&path, "<datafile/>").unwrap();
        let mut entry = DatSourceEntry::new(name.into(), name.into(), path, DatSourceKind::File);
        entry.enabled = false;
        registry.add(entry).unwrap();
    }
    let list = root.join("dat_sources.toml");
    archivefs_core::dat::sources::config::save_dat_sources_config_to(&list, &registry.to_config())
        .unwrap();
    std::fs::rename(&folder, root.join("moved")).unwrap();
    open(root)
}

fn open(root: &Path) -> DatSourcesPageState {
    let mut page = DatSourcesPageState::load_with_transaction_dir(
        root.join("dat_sources.toml"),
        Vec::new(),
        TrustedRoots::none(),
        root.join("journal"),
    );
    settle(&mut page);
    page
}

fn settle(page: &mut DatSourcesPageState) {
    let begun = Instant::now();
    loop {
        page.poll();
        if !page.is_busy() && page.status_counts.settled() {
            return;
        }
        assert!(begun.elapsed().as_secs() < 30, "never settled");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn old_entries(page: &DatSourcesPageState) -> Option<(Step, Option<Step>)> {
    page.workflow_status(counted())
        .needs
        .into_iter()
        .find(|need| matches!(need.step, Step::RemoveOldEntries { .. }))
        .map(|need| (need.step, need.or))
}

#[test]
fn old_entries_leave_the_list_and_come_back_and_no_file_is_touched() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let mut page = page_with_old_entries(&root);
    let (remove, _) = old_entries(&page).unwrap();
    assert!(matches!(&remove, Step::RemoveOldEntries { count: 2, .. }));
    let before = page.saved.clone();

    assert!(page.take_status_step(&remove));
    settle(&mut page);
    assert!(page.saved.entries().is_empty());
    assert_eq!(old_entries(&page), None);
    let (batch, count) = page.just_removed().unwrap();
    assert_eq!(count, 2);
    assert!(page.view().put_back.is_empty(), "one Undo, not two");
    assert!(root.join("moved/Atom.dat").is_file());

    // EmuWiz is closed and opened again, and another catalogue is added.
    let mut page = open(&root);
    assert_eq!(page.just_removed(), None);
    let new = root.join("new.dat");
    std::fs::write(&new, "<datafile/>").unwrap();
    let added = DatSourceEntry::new("Atom".into(), "New".into(), new, DatSourceKind::File);
    let mut saved = page.saved.clone();
    saved.add(added.clone()).unwrap();
    assert!(page.save_registry(saved.clone(), &[]));
    page.draft = saved;
    settle(&mut page);

    let removals = page.removals();
    assert_eq!(removals.len(), 1);
    assert_eq!(removals[0].batch, batch);
    assert_eq!(removals[0].names, ["Atom", "BBC"]);
    page.undo_removal(&batch);
    settle(&mut page);
    let said = page.status_said().unwrap();
    assert!(said.starts_with("2 put back"), "{said}");
    assert!(page.removals().is_empty());
    assert!(!page.is_dirty());
    assert_eq!(page.saved.entries().len(), 3);
    assert_eq!(page.saved.get("Atom").unwrap().path, added.path);
    for entry in before.entries() {
        let mut same = page
            .saved
            .entries()
            .iter()
            .filter(|now| now.path == entry.path);
        assert!(!same.next().unwrap().enabled);
    }
    assert!(old_entries(&page).is_some());
}

#[test]
fn a_folder_chosen_again_brings_its_old_entries_back_into_use() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let mut page = page_with_old_entries(&root);
    let (_, again) = old_entries(&page).unwrap();
    let Some(Step::ChooseFolderAgain { folder }) = again else {
        panic!("{again:?}")
    };
    page.use_folder(folder.clone(), root.join("nowhere"));
    settle(&mut page);
    assert!(page.status_said().unwrap().starts_with("0 of 2 found"));
    assert!(page.saved.entries().iter().all(|entry| !entry.enabled));

    page.use_folder(folder, root.join("moved"));
    settle(&mut page);
    assert!(page.status_said().unwrap().starts_with("2 of 2 found"));
    let atom = page.saved.get("Atom").unwrap();
    assert!(atom.enabled);
    assert_eq!(atom.path, root.join("moved/Atom.dat"));
    assert_eq!(old_entries(&page), None);
}

#[test]
fn a_catalogue_removed_by_hand_can_be_put_back_after_a_restart_too() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let file = root.join("gb.dat");
    std::fs::write(&file, "<datafile/>").unwrap();
    let mut registry = DatSourceRegistry::default();
    let entry = DatSourceEntry::new("gb".into(), "GB".into(), file, DatSourceKind::File);
    registry.add(entry.clone()).unwrap();
    archivefs_core::dat::sources::config::save_dat_sources_config_to(
        root.join("dat_sources.toml"),
        &registry.to_config(),
    )
    .unwrap();
    let remove = || DatSourcesPageAction::Remove { id: "gb".into() };

    // Put back at once: nothing is left to undo.
    let mut page = open(&root);
    page.apply(remove());
    let next = page.draft.clone();
    assert!(page.save_registry(next, &[]));
    assert_eq!(page.removals().len(), 1);
    page.apply(DatSourcesPageAction::PutBackCatalogues);
    assert!(page.is_busy(), "the file is looked at on a worker");
    assert_eq!(page.status_said(), Some("Putting them back\u{2026}"));
    settle(&mut page);
    assert!(page.saved.get("gb").is_some());
    assert!(page.removals().is_empty());
    assert!(!page.is_dirty());

    page.apply(remove());
    let next = page.draft.clone();
    assert!(page.save_registry(next, &[]));
    let mut page = open(&root);
    assert!(page.saved.is_empty());
    let removals = page.removals();
    assert_eq!((removals[0].names.len(), removals[0].switched_on), (1, 1));
    page.undo_removal(&removals[0].batch);
    settle(&mut page);
    let back = page.saved.get("gb").unwrap();
    assert_eq!((&back.path, back.enabled), (&entry.path, true));
}

/// Imports a pack of one catalogue, not ticked yet.
fn page_with_pack(fixture: &Fixture) -> (DatSourcesPageState, String, TosecSelectionKey) {
    let root = fixture.dir("ready-pack");
    fixture.write(
        "ready-pack/Amiga - Games - Floppy (TOSEC-v2021-01-09).dat",
        super::TOSEC_AMIGA_FLOPPY,
    );
    let mut page = fixture.page();
    page.start_pack_folder_import(root);
    page.wait_tosec_job();
    let pack = &page.view().tosec_packs[0];
    let (id, key) = (pack.pack_id.clone(), pack.groups[0].key.clone());
    (page, id, key)
}

fn use_step(page: &DatSourcesPageState) -> Option<Step> {
    let status = page.workflow_status(counted());
    let need = status
        .needs
        .iter()
        .find(|need| matches!(need.step, Step::UseImported { .. }))?;
    assert!(!need.in_details());
    Some(need.step.clone())
}

#[test]
fn an_imported_pack_says_it_is_not_in_use_and_one_press_uses_it() {
    let fixture = Fixture::new();
    let (mut page, pack_id, key) = page_with_pack(&fixture);
    assert_eq!(use_step(&page), None, "nothing is ticked");
    page.apply(DatSourcesPageAction::SetTosecSelection {
        pack_id: pack_id.clone(),
        key,
        enabled: true,
    });
    let step = use_step(&page).expect("offered");
    assert!(page.view().rows.is_empty());

    assert!(page.take_status_step(&step));
    // Prepares them, then starts using them.
    page.wait_tosec_job();
    assert_eq!(page.view().rows.len(), 1, "{:?}", page.tosec_action_error);
    assert_eq!(use_step(&page), None, "they are in use");
    assert_eq!(use_step(&fixture.page()), None, "also after a restart");
}

#[test]
fn ticks_changed_after_preparing_are_never_ignored() {
    let fixture = Fixture::new();
    let (mut page, pack_id, key) = page_with_pack(&fixture);
    let tick = |page: &mut DatSourcesPageState, enabled| {
        page.apply(DatSourcesPageAction::SetTosecSelection {
            pack_id: pack_id.clone(),
            key: key.clone(),
            enabled,
        });
    };
    tick(&mut page, true);
    page.apply(DatSourcesPageAction::ApplyTosecSelection {
        pack_id: pack_id.clone(),
    });
    page.wait_tosec_job();
    let step = use_step(&page).expect("prepared");
    tick(&mut page, false);
    assert_eq!(use_step(&page), None, "nothing is ticked any more");
    assert!(page.take_status_step(&step));
    assert!(page.tosec_job.is_none());
    assert!(page.view().rows.is_empty(), "the old choice was not used");
}

fn import_amiga(fixture: &Fixture, page: &mut DatSourcesPageState, by_itself: bool) {
    page.adds_by_itself = by_itself;
    start_import_amiga(fixture, page);
    page.wait_tosec_job();
}

fn start_import_amiga(fixture: &Fixture, page: &mut DatSourcesPageState) {
    let root = fixture.dir("only-adds");
    fixture.write(
        "only-adds/Commodore Amiga - Games - [ADF] (TOSEC-v2021-01-09_CM).dat",
        super::TOSEC_AMIGA_FLOPPY,
    );
    let inventory = archivefs_core::dat::tosec_release_pack::inventory_release_pack(&root).unwrap();
    let registered = page
        .register_inventory(inventory, &Default::default())
        .expect("a new pack");
    let owned = ["Commodore Amiga".to_string()].into();
    page.finish_pack_import(registered, owned, &Default::default(), true);
}

/// "Rollback" read and registered the whole pack on the window's thread, and
/// nothing read the catalogues that came back.
#[test]
fn going_back_to_an_earlier_release_works_beside_the_window_and_checks_its_catalogues() {
    let fixture = Fixture::new();
    let mut page = fixture.page();
    import_amiga(&fixture, &mut page, true);
    let first = page.view().tosec_managed;
    let hash = first.active_sha256.clone().expect("in use");
    let root = fixture.dir("second");
    fixture.write(
        "second/Commodore Amiga - Demos - [ADF] (TOSEC-v2022-01-09_CM).dat",
        &super::TOSEC_AMIGA_FLOPPY
            .replace("Example", "Another")
            .replace("2021-01-09", "2022-01-09"),
    );
    let inventory = archivefs_core::dat::tosec_release_pack::inventory_release_pack(&root).unwrap();
    let registered = page
        .register_inventory(inventory, &Default::default())
        .expect("a second pack");
    page.adds_by_itself = false;
    page.finish_pack_import(registered, Default::default(), &Default::default(), true);
    page.wait_tosec_job();
    // Demos are never ticked by themselves.
    let packs = page.view().tosec_packs;
    let pack = packs
        .iter()
        .find(|pack| Some(&pack.pack_id) != first.active_pack_id.as_ref())
        .expect("the second pack");
    let pack_id = pack.pack_id.clone();
    for group in pack.groups.iter() {
        page.apply(DatSourcesPageAction::SetTosecSelection {
            pack_id: pack_id.clone(),
            key: group.key.clone(),
            enabled: true,
        });
    }
    page.apply(DatSourcesPageAction::ApplyTosecSelection {
        pack_id: pack_id.clone(),
    });
    page.wait_tosec_job();
    page.apply(DatSourcesPageAction::ActivateTosecSnapshot { pack_id });
    page.wait_tosec_job();
    assert_eq!(page.tosec_action_error, None);
    let second = page.view().tosec_managed;
    assert_ne!(second.active_sha256, first.active_sha256);
    assert_eq!(second.history_sha256, [hash.clone()]);

    let signalled = page.identity_enrichment_generation;
    page.catalogue_check = None;
    page.apply(DatSourcesPageAction::RollbackTosecSnapshot { hash });
    assert!(page.is_busy(), "not on the window's thread");
    page.wait_tosec_job();
    assert_eq!(page.tosec_action_error, None);
    let back = page.view().tosec_managed;
    assert_eq!(back.active_sha256, first.active_sha256);
    assert_eq!(back.active_pack_id, first.active_pack_id);
    assert!(page.identity_enrichment_generation > signalled);
    assert!(page.catalogue_check.is_some(), "what came back is read");
}

/// The shape of the owner's list: 59 entries of two earlier packs whose import
/// records are gone, 54 of them exactly the same as in the new pack. The page
/// promised 54 replacements and none was made.
#[test]
fn what_the_page_says_is_replaced_is_replaced_and_undo_gives_the_same_list_back() {
    use archivefs_core::dat::sources::DatSourceOwnership;
    use archivefs_core::dat::tosec_release_pack::TosecDatProvenance;
    use sha2::Digest;
    let fixture = Fixture::new();
    let root = fixture.dir("new-pack");
    let mut registry = DatSourceRegistry::default();
    let mut add = |n: usize, date: &str, text: &str, noted: bool| {
        let name = format!("Commodore Amiga - Part {n:02} (TOSEC-v{date}_CM)");
        let file = format!("{name}.dat");
        let pack_id = if n < 36 { "gone-one" } else { "gone-two" }.to_string();
        let digest: String = sha2::Sha256::digest(text)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let provenance = TosecDatProvenance {
            pack_id: pack_id.clone(),
            relative_path: file.clone().into(),
            content_sha256: noted.then_some(digest),
            tosec_header_name: "Amiga".into(),
            tosec_version: None,
        };
        let path = fixture.write(&format!("earlier/{pack_id}/{file}"), text);
        let mut entry =
            DatSourceEntry::new(format!("earlier-{n:02}"), name, path, DatSourceKind::File);
        entry.ownership = DatSourceOwnership::ImportedTosecReleasePack {
            pack_id,
            relative_path: file.into(),
        };
        entry.origin = Some(provenance.summary());
        entry.enabled = n != 7;
        entry.priority = 50 + u32::try_from(n).unwrap();
        registry.add(entry).unwrap();
    };
    let day = "2023-06-10";
    for n in 0..59 {
        add(n, day, super::TOSEC_AMIGA_FLOPPY, true);
        if ![5, 11, 23, 35, 47].contains(&n) {
            let file = format!("new-pack/Commodore Amiga - Part {n:02} (TOSEC-v{day}_CM).dat");
            fixture.write(&file, super::TOSEC_AMIGA_FLOPPY);
        }
    }
    // In doubt they stay: the same day with another or an unknown content.
    let other = super::TOSEC_AMIGA_FLOPPY.replace("Example", "Another");
    add(60, day, &other, true);
    add(61, day, super::TOSEC_AMIGA_FLOPPY, false);
    // A really older one goes, whatever is known of its content.
    add(62, "2020-01-01", &other, false);
    for n in [60, 61, 62, 63] {
        let file = format!("new-pack/Commodore Amiga - Part {n:02} (TOSEC-v{day}_CM).dat");
        fixture.write(&file, super::TOSEC_AMIGA_FLOPPY);
    }
    // The person's own file of the same name, with another content.
    let name = format!("Commodore Amiga - Part 63 (TOSEC-v{day}_CM)");
    let own = fixture.write(&format!("own/{name}.dat"), &other);
    let own = DatSourceEntry::new("own".into(), name, own, DatSourceKind::File);
    registry.add(own).unwrap();
    // A real TOSEC file whose header does not say so is left out, and named.
    let unsigned = super::TOSEC_AMIGA_FLOPPY
        .replace("<author>TOSEC</author>", "")
        .replace(" (TOSEC-v2021-01-09)", "");
    fixture.write(
        "new-pack/Altos - Systems (TOSEC-v2017-07-05_CM).dat",
        &unsigned,
    );
    assert!(fixture.page().save_registry(registry, &[]));
    let mut page = fixture.page();
    let limits = page.limits;
    archivefs_core::dat::sources::auto_validate::check_catalogues(
        &fixture.config_path,
        limits,
        &std::sync::atomic::AtomicBool::new(false),
        &mut |_, _, _| {},
    )
    .unwrap();
    page.reload_setup();
    let before = std::fs::read(&fixture.config_path).unwrap();

    page.start_pack_folder_import(root);
    page.wait_tosec_job();
    let pack = page.view().tosec_packs[0].clone();
    for group in pack.groups.iter() {
        page.apply(DatSourcesPageAction::SetTosecSelection {
            pack_id: pack.pack_id.clone(),
            key: group.key.clone(),
            enabled: true,
        });
    }
    let change = page.pack_change(&pack.pack_id).unwrap();
    assert_eq!((change.added, change.newer, change.same), (4, 1, 54));
    // Prepared, the one that cannot be used is known and not promised.
    page.apply(DatSourcesPageAction::ApplyTosecSelection {
        pack_id: pack.pack_id.clone(),
    });
    page.wait_tosec_job();
    let change = page.pack_change(&pack.pack_id).unwrap();
    assert_eq!((change.added, change.newer, change.same), (3, 1, 54));
    let step = use_step(&page).expect("offered");
    assert!(page.take_status_step(&step));
    page.wait_tosec_job();

    let said = page.status_said().unwrap();
    for part in [
        "58 catalogues of the pack were added. 1 is switched off, the rest are being read now.",
        "55 took the place of the same or older ones",
        "1 was not added: EmuWiz does not recognise it",
    ] {
        assert!(said.contains(part), "{said}");
    }
    assert!(page.not_added()[0].contains("Altos - Systems"));
    // A new catalogue that took an older one's place carries its id now, so
    // what stayed is told by who the entry belongs to, not by its id.
    let stay: Vec<&str> = page
        .saved
        .entries()
        .iter()
        .filter(|entry| {
            entry
                .ownership
                .imported_tosec_release_pack()
                .is_none_or(|(owner, _)| owner != pack.pack_id)
        })
        .map(|entry| entry.id.as_str())
        .filter(|id| id.starts_with("earlier") || *id == "own")
        .collect();
    let expected = [
        "earlier-05",
        "earlier-11",
        "earlier-23",
        "earlier-35",
        "earlier-47",
        // In the order of priority: 100, 110 and 111.
        "own",
        "earlier-60",
        "earlier-61",
    ];
    assert_eq!(stay, expected);
    let new = |n: usize| {
        let part = format!("Part {n:02} ");
        page.saved
            .entries()
            .iter()
            .find(|entry| {
                let owner = entry.ownership.imported_tosec_release_pack();
                owner.is_some_and(|(owner, _)| owner == pack.pack_id)
                    && entry.display_name.contains(&part)
            })
            .unwrap()
    };
    assert_eq!((new(7).enabled, new(7).priority), (false, 57));
    assert_eq!((new(8).enabled, new(8).priority), (true, 58));
    assert!(
        fixture
            .root
            .join("earlier/gone-one")
            .read_dir()
            .unwrap()
            .count()
            == 36,
        "no file goes"
    );

    wait_catalogue_check(&mut page);
    page.undo_tosec_pack_update();
    let after = std::fs::read(&fixture.config_path).unwrap();
    assert!(before == after, "Undo gives exactly the list from before");
}

/// Lets the page go on until the new catalogues were read.
fn wait_catalogue_check(page: &mut DatSourcesPageState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.catalogue_check.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the check never ended"
        );
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The whole way, without a restart: a pack is taken into use, its catalogue
/// gets its system, identification is told, and the game is verified. On the
/// owner's list 2,789 new catalogues stayed without a system, so nothing was
/// checked with them.
#[test]
fn a_pack_taken_into_use_verifies_a_game_without_a_restart() {
    use archivefs_core::dat::auto_identify::{
        AutoPassInputs, AutoPassLimits, FIRST_RUN_BACKUP_PURPOSE, run_background_pass,
    };
    use archivefs_core::dat::catalogue_selection::{
        CatalogueInventoryInputs, resolve_catalogue_for_platform,
    };
    use archivefs_core::dat::configured_catalogues::{
        configured_catalogues, resolve_configured_catalogue,
    };
    let fixture = Fixture::new();
    let games = fixture.dir("collection");
    let game = fixture.write("collection/Amiga/Synthetic (1990).adf", &"game".repeat(500));
    let mounts = fixture.dir("mounts");
    let config = fixture.write(
        "config/config.toml",
        &format!(
            "source_folders = []\nmount_root = \"{}\"\n",
            mounts.display()
        ),
    );
    let database = fixture.root.join("config/library.sqlite3");
    archivefs_core::add_source_folder_at(&config, &database, &games).unwrap();
    archivefs_core::scan_source_folder_at(&config, &database, &games, "test").unwrap();
    let hashes = archivefs_core::identity_source::hashing::hash_file_reporting(
        &game,
        &TrustedRoots::none(),
        None,
        &|_| {},
    )
    .unwrap();
    fixture.write(
        "pack/TOSEC/Commodore Amiga - Games - [ADF] (TOSEC-v2021-01-09_CM).dat",
        &format!(
            "<?xml version=\"1.0\"?><datafile><header>\
             <name>Commodore Amiga - Games - [ADF]</name>\
             <description>Commodore Amiga - Games - [ADF] (TOSEC-v2021-01-09)</description>\
             <category>TOSEC</category><version>2021-01-09</version><author>TOSEC</author>\
             <homepage>TOSEC</homepage></header><game name=\"Synthetic (1990)\">\
             <description>Synthetic (1990)</description>\
             <rom name=\"Synthetic (1990).adf\" size=\"2000\" crc=\"{}\" sha1=\"{}\"/>\
             </game></datafile>",
            hashes.crc32, hashes.sha1
        ),
    );
    fixture.write("config/auto_catalogues.json", "{\"enabled\": true}");

    let mut page = fixture.page().with_database_path(Some(database.clone()));
    let root = fixture.root.join("pack");
    page.start_pack_folder_import(root);
    page.wait_tosec_job();
    let pack = page.view().tosec_packs[0].clone();
    page.apply(DatSourcesPageAction::SetTosecSelection {
        pack_id: pack.pack_id.clone(),
        key: pack.groups[0].key.clone(),
        enabled: true,
    });
    let step = use_step(&page).expect("offered");
    assert!(page.take_status_step(&step));
    page.wait_tosec_job();
    let told = page.identity_enrichment_generation();
    wait_catalogue_check(&mut page);

    let entry = &page.saved.entries()[0];
    assert_eq!(entry.platform.as_deref(), Some("Amiga"));
    assert!(page.identity_enrichment_generation() > told);
    // What identification does when it is told so.
    let managed = Default::default();
    let managed_root = fixture.dir("managed-dats");
    let inputs = CatalogueInventoryInputs {
        local_registry: &page.saved,
        managed_sources: &managed,
        managed_root: &managed_root,
        limits: page.limits,
    };
    let configured = configured_catalogues(inputs);
    let report = run_background_pass(
        &database,
        &AutoPassInputs {
            configured: &configured,
            for_platform: &|platform| resolve_catalogue_for_platform(platform, inputs),
            resolve: &|id| resolve_configured_catalogue(id, inputs),
            trusted: &TrustedRoots::none(),
            gate: &|| Ok(()),
            make_backup: &|path| {
                archivefs_core::create_verified_library_backup(path, FIRST_RUN_BACKUP_PURPOSE)
            },
            busy: &|| false,
            include_remote: false,
            include_local_archives: true,
            planning_stop: None,
        },
        AutoPassLimits::default(),
        &std::sync::atomic::AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let first = report.first_match.expect("a game was checked");
    assert_eq!(first.verified, 1, "verified without a restart: {first:?}");
}

/// The file of the pack in use holds every catalogue of it. Read on the
/// window's thread it froze the window for up to 18 seconds.
#[test]
fn the_pack_in_use_is_read_beside_the_window_and_none_is_offered_meanwhile() {
    let fixture = Fixture::new();
    let mut page = fixture.page();
    import_amiga(&fixture, &mut page, true);
    let known = page.view().tosec_managed;
    assert_eq!(known.active_dat_count, 1);
    assert!(known.active_release.is_some());

    // Not read before, as after a start: nothing is waited for.
    page.tosec_managed_view = TosecManagedLifecycleView::empty();
    page.start_reading_managed_view();
    assert_eq!(page.view().tosec_managed.active_dat_count, 0);
    assert_eq!(
        use_step(&page),
        None,
        "not offered as if it were not in use"
    );
    assert!(!page.is_busy(), "the page stays usable");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.tosec_managed_reading.is_some() {
        assert!(std::time::Instant::now() < deadline, "never read");
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(page.view().tosec_managed, known);
    // The same pack is not read whole again, and says the same.
    page.refresh_tosec_managed_view();
    assert_eq!(page.view().tosec_managed, known);
}

/// EmuWiz was closed while it read a new pack: the next start reads the rest,
/// and that also gives them their systems.
#[test]
fn what_the_next_start_reads_gets_its_system_too() {
    let fixture = Fixture::new();
    let mut registry = DatSourceRegistry::default();
    // Only a header with TOSEC's homepage makes the system certain.
    let signed = super::TOSEC_AMIGA_FLOPPY.replace(
        "<author>TOSEC</author>",
        "<author>TOSEC</author><homepage>TOSEC</homepage>",
    );
    let signed = signed.replace("Amiga - Games - Floppy", "Commodore Amiga - Games - [ADF]");
    let file = fixture.write("a.dat", &signed);
    let entry = DatSourceEntry::new("a".into(), "a".into(), file, DatSourceKind::File);
    registry.add(entry).unwrap();
    assert!(fixture.page().save_registry(registry, &[]));
    fixture.write("config/auto_catalogues.json", "{\"enabled\": true}");

    // The page is there before the check at the start is done.
    let mut page = fixture.page();
    let told = page.identity_enrichment_generation();
    let checked = crate::dat_catalogue_picker::check_unchecked_catalogues_in(
        &fixture.config_path,
        &std::sync::atomic::AtomicBool::new(false),
        &mut |_| {},
    );
    assert_eq!(checked.unwrap().now_ready, 1);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.saved.entries()[0].platform.is_none() {
        assert!(std::time::Instant::now() < deadline, "no system was set");
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(page.saved.entries()[0].platform.as_deref(), Some("Amiga"));
    assert!(page.identity_enrichment_generation() > told);
}

/// A download's check is still open when a pack is taken into use: the pack's
/// catalogues are read after it, not forgotten.
#[test]
fn a_check_asked_for_during_another_one_follows_it() {
    let fixture = Fixture::new();
    let mut registry = DatSourceRegistry::default();
    let add = |registry: &mut DatSourceRegistry, id: &str| {
        let file = fixture.write(&format!("{id}.dat"), super::TOSEC_AMIGA_FLOPPY);
        let entry = DatSourceEntry::new(id.into(), id.into(), file, DatSourceKind::File);
        registry.add(entry).unwrap();
    };
    add(&mut registry, "download");
    let mut page = fixture.page();
    assert!(page.save_registry(registry, &[]));
    page.reload_setup();
    page.start_catalogue_check();
    // It saves what it read before the pack comes to the list.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let listed = || fixture.page().saved.clone();
    while listed().entries()[0].health.current_header().is_none() {
        assert!(std::time::Instant::now() < deadline, "nothing was saved");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    page.reload_setup();
    let mut registry = page.saved.clone();
    add(&mut registry, "pack");
    assert!(page.save_registry(registry, &[]));
    page.reload_setup();
    page.start_catalogue_check();
    wait_catalogue_check(&mut page);
    let pack = page.saved.get("pack").unwrap();
    assert!(
        pack.health.current_header().is_some(),
        "read after the other"
    );
}

/// Stopping the check loses nothing: it says what is still to be read, and
/// the next check reads the rest. One that cannot be read holds up no other.
#[test]
fn a_stopped_check_of_new_catalogues_is_finished_by_the_next_one() {
    use archivefs_core::dat::sources::auto_validate::check_catalogues;
    use std::sync::atomic::{AtomicBool, Ordering};
    let fixture = Fixture::new();
    let mut registry = DatSourceRegistry::default();
    for (id, text) in [
        ("a", super::TOSEC_AMIGA_FLOPPY),
        ("b", "not a catalogue"),
        ("c", super::TOSEC_AMIGA_FLOPPY),
    ] {
        let file = fixture.write(&format!("{id}.dat"), text);
        let entry = DatSourceEntry::new(id.into(), id.into(), file, DatSourceKind::File);
        registry.add(entry).unwrap();
    }
    let mut page = fixture.page();
    assert!(page.save_registry(registry, &[]));
    let stop = AtomicBool::new(false);
    let first = check_catalogues(&fixture.config_path, page.limits, &stop, &mut |_, _, _| {
        stop.store(true, Ordering::Relaxed);
    })
    .unwrap();
    assert_eq!((first.now_ready, first.failed.len()), (1, 0));

    page.reload_setup();
    page.start_catalogue_check();
    assert!(page.background_activity().unwrap().cancel.is_some());
    assert!(!page.is_busy(), "the page stays usable");
    wait_catalogue_check(&mut page);
    let ready = |id: &str| {
        page.saved
            .get(id)
            .unwrap()
            .health
            .current_header()
            .is_some()
    };
    assert!(ready("a") && ready("c") && !ready("b"));
}

#[test]
fn a_pack_that_only_adds_is_used_by_itself_and_can_be_undone() {
    let fixture = Fixture::new();
    // Switched off: it waits for the button.
    let mut page = fixture.page();
    import_amiga(&fixture, &mut page, false);
    assert!(page.view().rows.is_empty());
    assert!(use_step(&page).is_some(), "{:?}", page.tosec_action_error);

    let fixture = Fixture::new();
    let mut page = fixture.page();
    import_amiga(&fixture, &mut page, true);
    assert_eq!(page.view().rows.len(), 1, "{:?}", page.tosec_action_error);
    assert!(
        page.status_said()
            .unwrap()
            .starts_with("1 catalogue of the pack was added")
    );
    assert!(page.pack_just_used());
    // The check of the new catalogue saves its verdicts into the same list on
    // its own thread; Undo reads and saves that list, and one that lands in
    // between makes it change nothing ("changed elsewhere"). So the check
    // ends and is taken up first.
    wait_catalogue_check(&mut page);
    page.apply(DatSourcesPageAction::UndoTosecPackUpdate);
    assert!(
        page.view().rows.is_empty(),
        "as before: {:?}",
        page.tosec_action_error
    );
    assert!(!page.pack_just_used());
    // Not brought up again, but it can still be used, also after a restart.
    for page in [page, fixture.page()] {
        assert!(use_step(&page).is_some());
        assert_eq!(page.workflow_status(counted()).next_step(), None);
    }
    let mut page = fixture.page();
    let step = use_step(&page).unwrap();
    assert!(page.take_status_step(&step));
    page.wait_tosec_job();
    assert_eq!(page.view().rows.len(), 1, "{:?}", page.tosec_action_error);
    assert_eq!(use_step(&page), None);
}

/// The last ones of a row got what was left of it: their words were broken
/// into letters, with an empty gap below all of them.
#[test]
fn every_number_is_whole_and_inside_the_window() {
    const WIDTH: f32 = 520.0;
    let fixture = Fixture::new();
    let status = fixture.page().workflow_status(Identification {
        games: Some(GameCounts {
            games: 100_000,
            verified: 60_000,
            checked_without_match: 8_000,
            to_check: 1_000,
            waiting: 10_000,
            need_choice: 50,
            arcade_sets: 20_900,
            arcade_complete: 19_000,
            matched_before: 30,
            installed: 20,
            ..Default::default()
        }),
        ..Default::default()
    });
    let context = egui::Context::default();
    let draw = || {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH, 900.0),
            )),
            ..Default::default()
        };
        context.run(input, |context| {
            egui::CentralPanel::default().show(context, |ui| {
                show_details(ui, &status, &mut StatusUi::default());
            });
        })
    };
    draw();
    let mut found = 0;
    for clipped in draw().shapes {
        if let egui::Shape::Text(text) = clipped.shape {
            let says = text.galley.text();
            let bounds = egui::Rect::from_min_size(text.pos, text.galley.size());
            assert!(bounds.right() <= WIDTH, "{bounds:?}: {says}");
            assert!(bounds.bottom() < 500.0, "{bounds:?}: {says}");
            if ["Matched before", "For you to choose", "Arcade files"].contains(&says) {
                assert_eq!(text.galley.rows.len(), 1, "{says}");
                found += 1;
            }
        }
    }
    assert_eq!(found, 3);
}

/// The catalogues that check no game are counted in one line, with the button
/// beside it, and never a second time with another number.
#[test]
fn the_catalogues_that_check_no_game_are_said_once() {
    use archivefs_core::dat::catalogue_overview::CatalogueOverview;
    use archivefs_core::dat::workflow_status::StatusFacts;
    let status = WorkflowStatus::new(StatusFacts {
        catalogues: Some(CatalogueOverview {
            in_list: 10,
            switched_on: 9,
            with_system: 4,
            in_use: 4,
            without_system: 5,
            ..Default::default()
        }),
        games: counted().games,
        ..Default::default()
    });
    let output = egui::Context::default().run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            show_details(ui, &status, &mut StatusUi::default());
        });
    });
    let said: Vec<String> = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(text.galley.text().to_string()),
            _ => None,
        })
        .filter(|text| text.contains("not needed"))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(rendered_text_contains(
        &output,
        "Show those without a system"
    ));
}

/// The row with the most in it went past the right edge at 1280 points.
fn no_row_is_wider_than_the_window(view: &DatSourcesPageView) {
    const WIDTH: f32 = 640.0;
    let context = egui::Context::default();
    let draw = || {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH, 900.0),
            )),
            ..Default::default()
        };
        context.run(input, |context| {
            egui::CentralPanel::default().show(context, |ui| {
                front::show(ui, view, &mut DatSourcesPageUi::default());
            });
        })
    };
    draw();
    let mut offered = false;
    for clipped in draw().shapes {
        if let egui::Shape::Text(text) = clipped.shape {
            let right = text.pos.x + text.galley.size().x;
            assert!(right <= WIDTH, "{right}: {}", text.galley.text());
            offered |= text.galley.text() == "Use it";
        }
    }
    assert!(offered);
}

/// Closing EmuWiz between the two steps of "use" left the pack unused for good.
#[test]
fn a_pack_that_is_active_but_not_in_the_list_is_offered_again() {
    let fixture = Fixture::new();
    let mut page = fixture.page();
    import_amiga(&fixture, &mut page, false);
    let candidate = page.tosec_managed_staged.clone().expect("prepared");
    let store = page.tosec_managed_store().unwrap();
    store.activate(&candidate, None).unwrap();

    let mut page = fixture.page();
    let step = use_step(&page).expect("offered");
    assert!(page.view().ready_pack.is_some(), "beside TOSEC too");
    let summary = front::summary(&page.view());
    assert!(
        summary
            .needs_you
            .iter()
            .any(|line| line.contains("ready to use")),
        "{:?}",
        summary.needs_you
    );
    no_row_is_wider_than_the_window(&page.view());
    assert!(page.take_status_step(&step));
    page.wait_tosec_job();
    assert_eq!(page.view().rows.len(), 1, "{:?}", page.tosec_action_error);
    assert_eq!(use_step(&page), None);
    assert_eq!(use_step(&fixture.page()), None);
}

#[test]
fn an_edit_made_while_a_pack_is_prepared_or_taken_into_use_is_never_lost() {
    let fixture = Fixture::new();
    let mut page = fixture.page();
    page.adds_by_itself = true;
    let own = fixture.write("own.dat", "<datafile/>");
    let mut registry = DatSourceRegistry::default();
    let entry = DatSourceEntry::new("own".into(), "Own".into(), own, DatSourceKind::File);
    registry.add(entry).unwrap();
    assert!(page.save_registry(registry.clone(), &[]));
    page.draft = registry;
    let switch = |enabled| DatSourcesPageAction::SetEnabled {
        id: "own".into(),
        enabled,
    };
    let is_on = |page: &DatSourcesPageState| page.draft.get("own").unwrap().enabled;

    start_import_amiga(&fixture, &mut page);
    page.apply(switch(false));
    page.wait_tosec_job();
    assert!(!is_on(&page) && page.is_dirty(), "not switched on again");
    assert_eq!(page.saved.entries().len(), 1, "not used by itself");
    let step = use_step(&page).expect("offered instead");
    assert!(page.take_status_step(&step));
    assert!(page.tosec_job.is_none());
    assert!(page.status_said().unwrap().starts_with("Save or revert"));

    page.apply(DatSourcesPageAction::Save);
    assert!(page.take_status_step(&step));
    assert!(page.takes_pack_into_use());
    page.apply(switch(true));
    assert!(!is_on(&page), "refused, with the reason");
    assert!(page.action_error.is_some());
    page.wait_tosec_job();
    assert_eq!(
        page.saved.entries().len(),
        2,
        "{:?}",
        page.tosec_action_error
    );
    assert!(!is_on(&page) && !page.is_dirty());
}

#[test]
fn a_switched_off_catalogue_is_switched_on_and_an_unsaved_edit_stays() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let mut registry = DatSourceRegistry::default();
    for name in ["Atom", "BBC"] {
        let path = root.join(format!("{name}.dat"));
        std::fs::write(&path, "<datafile/>").unwrap();
        let mut entry = DatSourceEntry::new(name.into(), name.into(), path, DatSourceKind::File);
        entry.enabled = false;
        registry.add(entry).unwrap();
    }
    archivefs_core::dat::sources::config::save_dat_sources_config_to(
        root.join("dat_sources.toml"),
        &registry.to_config(),
    )
    .unwrap();
    let mut page = open(&root);
    page.draft.get_mut("BBC").unwrap().display_name = "Being edited".into();

    assert!(page.take_status_step(&Step::SwitchOn {
        ids: vec!["Atom".into()],
    }));
    assert_eq!(page.status_said(), Some("1 catalogue is switched on."));
    settle(&mut page);
    assert!(page.saved.get("Atom").unwrap().enabled);
    assert!(!page.saved.get("BBC").unwrap().enabled);
    assert_eq!(page.saved.get("BBC").unwrap().display_name, "BBC");
    assert_eq!(page.draft.get("BBC").unwrap().display_name, "Being edited");
    assert!(open(&root).saved.get("Atom").unwrap().enabled, "saved");

    assert!(page.take_status_step(&Step::SwitchOn {
        ids: vec!["gone".into()],
    }));
    assert_eq!(page.status_said(), Some("It is not in your list any more."));
}

/// What follows the press is said as identification is now.
#[test]
fn using_them_all_says_when_their_games_are_checked() {
    let page = Fixture::new().page();
    let said = |hold: Option<HoldReason>| {
        let mut status = page.workflow_status(counted());
        status.hold = hold;
        status.needs = vec![Need {
            sentence: "2 catalogues wait.".into(),
            step: Step::UseForNamedSystems {
                choices: vec![
                    ("a".into(), "GameBoy".into()),
                    ("b".into(), "GameBoy".into()),
                ],
                others: false,
            },
            or: Some(Step::ChooseSystems),
            needed: false,
        }];
        let drawn = draw(&status);
        assert!(rendered_text_contains(&drawn, "Use all 2"));
        ["by itself", "when you ask", "once you resume"]
            .map(|words| rendered_text_contains(&drawn, words))
    };
    assert_eq!(said(None), [true, false, false]);
    assert_eq!(
        said(Some(HoldReason::OtherLibraryWork)),
        [true, false, false]
    );
    assert_eq!(said(Some(HoldReason::SwitchedOff)), [false, true, false]);
    assert_eq!(said(Some(HoldReason::PausedByYou)), [false, false, true]);
}

/// The list of systems without a catalogue is no dead end: a pack that waits
/// is offered where it has catalogues for the system, and the rest is told
/// what can be done.
#[test]
fn a_system_without_a_catalogue_has_a_way_on() {
    use archivefs_core::dat::tosec_release_pack::change::PackChange;
    use archivefs_core::dat::workflow_status::{ReadyPack, StatusFacts, SystemWithoutCatalogue};
    let waits = |system: &str, games| SystemWithoutCatalogue {
        system: system.into(),
        games,
        ..Default::default()
    };
    let status = WorkflowStatus::new(StatusFacts {
        catalogues: Some(Default::default()),
        games: Some(Default::default()),
        systems_without_catalogue: vec![
            waits("Sharp X68000", 1234),
            waits("GameCube", 7),
            waits("ScummVM", 5),
            SystemWithoutCatalogue {
                has_normal_list: true,
                ..waits("Amiga", 3)
            },
        ],
        ready_pack: Some(ReadyPack {
            pack_id: "pack".into(),
            catalogues: 1,
            change: PackChange {
                added: 1,
                systems: vec!["Sharp X68000"],
                ..Default::default()
            },
        }),
        ..Default::default()
    });
    let mut state = StatusUi {
        open: Some(Step::GetCatalogues),
        ..Default::default()
    };
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 2000.0),
        )),
        ..Default::default()
    };
    let drawn = egui::Context::default().run(input, |context| {
        egui::CentralPanel::default().show(context, |ui| {
            show(
                ui,
                &status,
                &mut state,
                StatusPart::Whole,
                Default::default(),
            );
        });
    });
    for words in [
        "1,249 games in 4 systems have no normal game list that covers them yet.",
        "1,234 games",
        "The TOSEC pack that is ready has more catalogues for it.",
        "Its normal game list comes from Redump.",
        "Open its download page",
        "The game list in use does not name this kind of file.",
        "The games can be played without it",
    ] {
        assert!(rendered_text_contains(&drawn, words), "{words}");
    }
}

/// "N things need you" is the number of lines counted under it: a catalogue
/// that only waits to be put to use is an offer and says so.
#[test]
fn the_number_in_the_headline_is_the_number_of_lines_under_it() {
    let page = Fixture::new().page();
    let mut status = page.workflow_status(counted());
    status.headline = "2 things need you.".into();
    status.needs = vec![
        Need {
            sentence: "3 catalogues can\u{2019}t be used: missing.".into(),
            step: Step::ShowCatalogueProblems,
            or: None,
            needed: true,
        },
        Need {
            sentence: "2 games need you to say which title is yours.".into(),
            step: Step::ChooseMatches,
            or: None,
            needed: true,
        },
        Need {
            sentence: "4 catalogues for games you have are not in use yet.".into(),
            step: Step::UseForNamedSystems {
                choices: vec![
                    ("a".into(), "GameBoy".into()),
                    ("b".into(), "GameBoy".into()),
                ],
                others: false,
            },
            or: Some(Step::ChooseSystems),
            needed: false,
        },
    ];
    let drawn = egui::Context::default().run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            let state = &mut StatusUi::default();
            show(ui, &status, state, StatusPart::Top, Default::default());
        });
    });
    assert!(rendered_text_contains(&drawn, "2 things need you"));
    assert!(
        rendered_text_contains(&drawn, "You can also"),
        "the offer is not one of the two things that need you"
    );
}

/// With no family row working, the first summary line must not say that no
/// catalogue is in use while the list holds one that is valid, on and set to
/// a system.
#[test]
fn the_summary_does_not_deny_a_catalogue_that_is_in_use() {
    use front::in_use_line;
    assert_eq!(
        in_use_line(true, 0).as_deref(),
        Some("No catalogue is in use yet.")
    );
    assert_eq!(
        in_use_line(true, 1).as_deref(),
        Some("1 catalogue is in use (see the list of catalogues below).")
    );
    assert_eq!(
        in_use_line(true, 3).as_deref(),
        Some("3 catalogues are in use (see the list of catalogues below).")
    );
    assert_eq!(in_use_line(false, 2), None, "a working row says it itself");
}

/// A list that a background check changed is read on another thread, and what
/// was read never replaces newer work of the page: it is read again instead.
#[test]
fn a_changed_list_is_read_away_from_the_page_and_taken_only_when_it_fits() {
    let fixture = Fixture::new();
    let entry = |id: &str| {
        let file = fixture.write(&format!("{id}.dat"), super::TOSEC_AMIGA_FLOPPY);
        DatSourceEntry::new(id.into(), id.into(), file, DatSourceKind::File)
    };
    let save_elsewhere = |id: &str| {
        let mut other = fixture.page();
        let mut registry = other.saved.clone();
        registry.add(entry(id)).unwrap();
        assert!(other.save_registry(registry, &[]));
    };
    let mut page = fixture.page();
    save_elsewhere("first");
    page.start_list_reading(7);
    assert!(page.saved.get("first").is_none(), "not taken yet");
    page.wait_list_reading();

    // The person began to edit: their edit stays, the check still counts.
    page.draft.add(entry("mine")).unwrap();
    assert!(!page.poll_list_reading());
    assert!(page.list_reading.is_none());
    assert!(page.saved.get("first").is_none());
    assert!(page.draft.get("mine").is_some());
    assert_ne!(page.seen_check_generation, 7);

    // Read again once the edit is gone.
    page.draft = page.saved.clone();
    page.start_list_reading(7);
    page.wait_list_reading();
    assert!(page.poll_list_reading());
    assert!(page.saved.get("first").is_some() && page.draft.get("first").is_some());
    assert_eq!(page.seen_check_generation, 7);

    // The page took a newer list itself meanwhile: the older answer is dropped.
    page.start_list_reading(8);
    page.wait_list_reading();
    save_elsewhere("second");
    page.reload_setup();
    assert!(!page.poll_list_reading());
    assert!(page.saved.get("second").is_some(), "nothing newer is lost");
    assert_eq!(page.seen_check_generation, 7, "it is read again");
    crate::dat_catalogue_picker::note_check_finished(&fixture.config_path);
    assert!(page.take_up_background_check());
    assert!(page.saved.get("second").is_some());
    assert!(!page.take_up_background_check(), "taken up once");
}

/// The checks of an import are saved on another thread. Meanwhile the page is
/// busy, an edit made then stays, and a Save pressed then follows that one.
#[test]
fn checks_are_saved_away_from_the_page_and_a_save_pressed_meanwhile_follows() {
    let fixture = Fixture::new();
    let entry = |id: &str| {
        let file = fixture.write(&format!("{id}.dat"), super::TOSEC_AMIGA_FLOPPY);
        DatSourceEntry::new(id.into(), id.into(), file, DatSourceKind::File)
    };
    let mut page = fixture.page();
    page.draft.add(entry("imported")).unwrap();
    let told = page.identity_enrichment_generation;
    page.start_list_saving();
    assert!(page.is_busy());
    page.draft.add(entry("mine")).unwrap();
    page.save();
    assert!(!page.is_busy() && !page.is_dirty());
    assert!(page.identity_enrichment_generation > told);
    let on_disk = fixture.page().saved.clone();
    assert!(on_disk.get("imported").is_some() && on_disk.get("mine").is_some());

    // The file was changed elsewhere: nothing of that is overwritten.
    let mut other = fixture.page();
    let mut registry = other.saved.clone();
    registry.add(entry("other")).unwrap();
    assert!(other.save_registry(registry, &[]));
    page.draft.add(entry("late")).unwrap();
    page.start_list_saving();
    page.end_list_saving();
    assert!(matches!(page.save_state, DatSaveState::Failed(_)));
    assert!(page.is_dirty(), "the edit is still there");
    let on_disk = fixture.page().saved.clone();
    assert!(on_disk.get("other").is_some() && on_disk.get("late").is_none());
}

/// A worker that changed the list hands over what it read. When the page saved
/// meanwhile, that is older than the page's list and is not taken.
#[test]
fn a_list_read_by_a_worker_never_replaces_a_newer_one() {
    let fixture = Fixture::new();
    let entry = |id: &str| {
        let file = fixture.write(&format!("{id}.dat"), super::TOSEC_AMIGA_FLOPPY);
        DatSourceEntry::new(id.into(), id.into(), file, DatSourceKind::File)
    };
    let mut page = fixture.page();
    let read = page.list_known().read_now(&fixture.config_path);
    page.draft.add(entry("newer")).unwrap();
    page.save();
    page.take_list_of_worker(Some(read));
    assert!(page.saved.get("newer").is_some());

    let read = page.list_known().read_now(&fixture.config_path);
    page.take_list_of_worker(Some(read));
    assert!(page.saved.get("newer").is_some() && page.draft.get("newer").is_some());
}
