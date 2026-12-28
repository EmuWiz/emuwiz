use super::*;
use archivefs_core::dat::updates::{ManagedDatUpdateFailureKind, RedumpBiosSystem};

fn id() -> ManagedDatSourceId {
    ManagedDatSourceId::redump_bios(RedumpBiosSystem::PlayStation)
}

#[test]
fn an_updated_catalogue_is_reported_and_reloads_the_library() {
    let (text, technical, changed) = summary(&Ok(vec![
        (
            id(),
            Ok(ManagedDatUpdateOutcome::Updated {
                upstream_revision: "r2".into(),
                sha256: String::new(),
            }),
        ),
        (
            ManagedDatSourceId::redump_bios(RedumpBiosSystem::Xbox),
            Ok(ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: None,
            }),
        ),
    ]));
    assert_eq!(text, "1 DAT catalogues updated, 1 already up to date.");
    assert!(technical.is_none());
    assert!(changed);
}

#[test]
fn failures_are_explained_and_change_nothing() {
    let (text, technical, changed) = summary(&Ok(vec![(
        id(),
        Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::Network,
            detail: "no route".into(),
        }),
    )]));
    assert!(text.contains("1 could not be updated now"), "{text}");
    assert!(technical.unwrap().contains("no route"));
    assert!(!changed);
    let (text, _, changed) = summary(&Ok(Vec::new()));
    assert_eq!(text, "No DAT catalogue was due an update.");
    assert!(!changed);
}

/// The run starts once per session when the library is ready, shows in
/// Activity while it runs, and a changed catalogue asks for a reload.
#[test]
fn it_runs_once_per_session_and_a_changed_catalogue_reloads() {
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.start_dat_auto_update(move || {
        Ok(vec![(
            id(),
            Ok(ManagedDatUpdateOutcome::Updated {
                upstream_revision: "r2".into(),
                sha256: String::new(),
            }),
        )])
    });
    let job = app.dat_auto_update.job.expect("shown in Activity");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut changed = false;
    while app.dat_auto_update.receiver.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the run never finished"
        );
        changed |= app.poll_dat_auto_update(&context);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(changed);
    assert!(!app.activity.jobs[&job].active());
}

fn updated() -> archivefs_core::Result<ManagedDatUpdateOutcome> {
    Ok(ManagedDatUpdateOutcome::Updated {
        upstream_revision: "r2".into(),
        sha256: String::new(),
    })
}

/// Every source's result goes through the stale-marking step; one that
/// fails keeps its "updated" (the library still reloads) and the error is
/// shown beside it. A source whose own update failed is reported, while
/// another source's update still counts.
#[test]
fn replaced_catalogues_have_old_results_marked_stale_and_failures_are_kept_apart() {
    let xbox = ManagedDatSourceId::redump_bios(RedumpBiosSystem::Xbox);
    let mut marked = Vec::new();
    let reported = with_old_results_marked_stale(
        vec![
            (id(), updated()),
            (
                xbox.clone(),
                Err(archivefs_core::ArchiveFsError::Config(
                    "bad state file".into(),
                )),
            ),
        ],
        |source, result| {
            marked.push((source.clone(), result.is_ok()));
            if *source == id() {
                Err("database is locked".into())
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(marked, [(id(), true), (xbox.clone(), false)]);
    assert_eq!(reported.len(), 3);
    let (text, technical, changed) = summary(&Ok(reported));
    assert!(changed, "the installed update still reloads the library");
    assert!(text.starts_with("1 DAT catalogues updated"), "{text}");
    let technical = technical.unwrap();
    assert!(technical.contains("could not be marked stale: database is locked"));
    assert!(technical.contains("bad state file"));
}

/// The real marking step opens the library only for an installed update.
#[test]
fn the_real_marking_step_runs_only_for_an_installed_update() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite3");
    let up_to_date = Ok(ManagedDatUpdateOutcome::UpToDate {
        upstream_revision: None,
    });
    crate::dat_sources_page::mark_stale_after_managed_update(&database, &id(), &up_to_date)
        .unwrap();
    assert!(!database.exists());
    crate::dat_sources_page::mark_stale_after_managed_update(&database, &id(), &updated()).unwrap();
    assert!(database.exists());
}

#[test]
fn a_pack_check_says_what_it_ticked_or_why_it_could_not() {
    use archivefs_core::dat::tosec_release_pack::background::check_registered_packs;
    use archivefs_core::dat::tosec_release_pack::{PersistedTosecPack, inventory_release_pack};
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("pack");
    std::fs::create_dir(&folder).unwrap();
    let put = |name: &str| {
        let file = format!("Commodore C64 - Games - {name} (TOSEC-v2021-01-01_CM).dat");
        std::fs::write(folder.join(file), name).unwrap();
    };
    put("A");
    let inventory = inventory_release_pack(&folder).unwrap();
    let pack = PersistedTosecPack {
        pack_id: inventory.pack_id,
        root_path: inventory.pack_root,
        imported_unix_seconds: 1,
        selections: [inventory.dats[0].selection_key()].into(),
        ticked_dats: Default::default(),
        away_dats: Default::default(),
        news: Vec::new(),
        dats: inventory.dats,
    };
    put("B");
    let owned = ["Commodore 64".to_string()].into();
    let report = check_registered_packs(&[pack], &temp.path().join("stamps"), &owned);
    let text = pack_check_summary(&report, &Ok(1));
    assert!(text.contains("1 new catalogue(s) are ticked"), "{text}");
    assert!(!text.contains("to see what each can verify"), "{text}");
    let text = pack_check_summary(&report, &Err("the disk is full".into()));
    assert!(
        text.contains("could not be updated (the disk is full)"),
        "{text}"
    );
    assert!(!text.contains("are ticked"), "{text}");
    let nothing = pack_check_summary(&Default::default(), &Ok(0));
    assert!(nothing.len() > 20, "never a bare full stop: {nothing}");
}

/// A downloaded list recorded in a journal, beside an empty catalogue list.
fn downloaded_list(directory: &std::path::Path, listed: Option<bool>) -> (Files, AutoAdded) {
    let files = Files {
        list: directory.join("dat_sources.toml"),
        journal: directory.join("auto_catalogues.json"),
    };
    let objects = directory.join("store/objects");
    std::fs::create_dir_all(&objects).unwrap();
    let text = "clrmamepro (\n\tname \"Sharp - X68000\"\n)\n\ngame (\n\tname \"One\"\n\trom ( name \"One.dim\" size 4 crc CDECC90F )\n)\n";
    let name: String = <sha2::Sha256 as sha2::Digest>::digest(text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dat_path = objects.join(name);
    std::fs::write(&dat_path, text).unwrap();
    let added = AutoAdded {
        list_key: "metadat/tosec/Sharp - X68000.dat".into(),
        label: "Sharp - X68000".into(),
        provider: "TOSEC".into(),
        source_id: "libretro-x68000".into(),
        dat_path,
        formats: vec!["dim".into()],
        entries: 1,
        added_unix: 1,
        undone: false,
        listed,
    };
    AutoState {
        added: vec![added.clone()],
        ..AutoState::default()
    }
    .save(&files.journal)
    .unwrap();
    (files, added)
}

fn in_the_saved_list(files: &Files, added: &AutoAdded) -> bool {
    archivefs_core::dat::sources::load_dat_sources_config_from(&files.list)
        .unwrap()
        .sources
        .iter()
        .flatten()
        .any(|entry| std::path::Path::new(&entry.path) == added.dat_path)
}

fn activity_says(app: &super::super::App, text: &str) -> bool {
    app.activity
        .jobs
        .values()
        .any(|job| job.summary.contains(text))
}

fn hand_over(app: &mut super::super::App, context: &eframe::egui::Context, report: CatalogueRun) {
    let (sender, receiver) = mpsc::channel();
    sender.send(report).unwrap();
    app.dat_auto_update.catalogues = Some(receiver);
    settle(app, context);
}

/// Polls until the workers have put the lists in, or the lists wait for the
/// page. Says whether the library was asked to look again.
fn settle(app: &mut super::super::App, context: &eframe::egui::Context) -> bool {
    let start = std::time::Instant::now();
    let mut again = false;
    loop {
        again |= app.poll_dat_auto_update(context);
        let state = &app.dat_auto_update;
        if state.step.is_none() && (state.steps.is_empty() || !app.catalogue_page_is_free()) {
            return again;
        }
        assert!(start.elapsed().as_secs() < 30);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// The catalogue page has a change that is not saved when a download ends.
/// That change is not saved with the new list, nor refused because of it.
#[test]
fn a_list_waits_for_unsaved_changes_on_the_page_and_does_not_save_them() {
    use crate::dat_sources_page::DatSourcesPageAction;
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    let directory = tempfile::tempdir().unwrap();
    let (files, added) = downloaded_list(directory.path(), Some(false));
    app.dat_auto_update.files = Some(files.clone());
    let own = directory.path().join("own.dat");
    std::fs::copy(&added.dat_path, &own).unwrap();
    let mut workflows = Box::new(super::super::native_workflows::NativeWorkflows::new(
        context.clone(),
    ));
    workflows.app.load_dat_sources_page(files.list.clone());
    app.native_workflows = Some(workflows);
    fn on_page(app: &mut super::super::App, action: DatSourcesPageAction) {
        let workflows = app.native_workflows.as_mut().unwrap();
        let page = workflows.app.sources_ui.dat_sources_page.as_mut().unwrap();
        page.apply(action);
    }
    on_page(
        &mut app,
        DatSourcesPageAction::AddFile { path: own.clone() },
    );
    hand_over(
        &mut app,
        &context,
        Ok(auto_catalogues::RunReport {
            added: vec![added.clone()],
            ..Default::default()
        }),
    );
    assert!(!files.list.exists(), "neither change was saved");
    on_page(&mut app, DatSourcesPageAction::Save);
    let told = page(&mut app).identity_enrichment_generation();
    settle(&mut app, &context);
    let now = page(&mut app).identity_enrichment_generation();
    assert_eq!(now, told + 1, "identification looks again");
    assert!(in_the_saved_list(&files, &added));
    let mut mine = added.clone();
    mine.dat_path = own;
    assert!(in_the_saved_list(&files, &mine));
    // The page, which read the list before, has it too and can undo it.
    let workflows = app.native_workflows.as_mut().unwrap();
    let page = workflows.app.sources_ui.dat_sources_page.as_mut().unwrap();
    assert!(page.knows(&added.dat_path));
    let said = page.undo_auto_added(&files.journal, &added.list_key);
    assert!(said.contains("was removed"), "{said}");
    assert!(!page.knows(&added.dat_path));
    assert!(!in_the_saved_list(&files, &added));
    assert!(in_the_saved_list(&files, &mine));
}

type Page = crate::dat_sources_page::DatSourcesPageState;

/// An app with the DATs page open on an empty list, and a downloaded list
/// that is not in it yet.
fn with_open_page(
    context: &eframe::egui::Context,
    directory: &std::path::Path,
) -> (super::super::App, Files, AutoAdded, AutoAdded) {
    let mut app = super::super::tests::fixture(context);
    let (files, added) = downloaded_list(directory, Some(false));
    app.dat_auto_update.files = Some(files.clone());
    let mut mine = added.clone();
    mine.dat_path = directory.join("own.dat");
    std::fs::copy(&added.dat_path, &mine.dat_path).unwrap();
    let mut workflows = Box::new(super::super::native_workflows::NativeWorkflows::new(
        context.clone(),
    ));
    workflows.app.load_dat_sources_page(files.list.clone());
    app.native_workflows = Some(workflows);
    (app, files, added, mine)
}

fn page(app: &mut super::super::App) -> &mut Page {
    app.catalogue_page().unwrap()
}

/// The list is in the file, and the run, busy with the next one, has not said
/// so. Undo takes it out of the file, and says so only then. The page's own
/// edit is neither saved with it nor lost.
#[test]
fn undo_works_for_a_list_the_open_page_has_not_heard_of() {
    use crate::dat_sources_page::DatSourcesPageAction;
    let context = eframe::egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, files, added, mine) = with_open_page(&context, directory.path());
    let path = mine.dat_path.clone();
    page(&mut app).apply(DatSourcesPageAction::AddFile { path });
    let entered = auto_catalogues::enter_in_list(&files.journal, &files.list, &added, Wish::Nobody);
    let Entered::Added(entered) = entered else {
        panic!("{entered:?}");
    };
    assert!(!page(&mut app).knows(&added.dat_path));

    // While the saved list cannot be read, nothing is called removed.
    let good = std::fs::read(&files.list).unwrap();
    std::fs::write(&files.list, "not = [toml").unwrap();
    let said = page(&mut app).undo_auto_added(&files.journal, &added.list_key);
    assert!(said.contains("did not finish"), "{said}");
    std::fs::write(&files.list, good).unwrap();

    let said = page(&mut app).undo_auto_added(&files.journal, &added.list_key);
    assert!(said.contains("was removed"), "{said}");
    assert!(!in_the_saved_list(&files, &added));
    assert!(!in_the_saved_list(&files, &mine), "that edit is not saved");

    // The run's news comes after that of the Undo, though it was first.
    page(&mut app).hand_over_change(entered);
    assert!(!page(&mut app).knows(&added.dat_path));
    page(&mut app).apply(DatSourcesPageAction::Save);
    assert!(in_the_saved_list(&files, &mine));
    assert!(!in_the_saved_list(&files, &added));
}

/// However many lists a run adds, the library is read again once: a large one
/// takes long. With the page open the page asks for it, otherwise the run.
#[test]
fn many_added_lists_ask_for_one_library_reload() {
    for open in [true, false] {
        let context = eframe::egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let (mut app, files, added, _) = with_open_page(&context, directory.path());
        if !open {
            app.native_workflows = None;
        }
        let mut lists = vec![added.clone()];
        for number in 2..5 {
            let mut other = added.clone();
            other.list_key = format!("{} {number}", added.list_key);
            let folder = directory.path().join(format!("store{number}/objects"));
            std::fs::create_dir_all(&folder).unwrap();
            other.dat_path = folder.join(added.dat_path.file_name().unwrap());
            std::fs::copy(&added.dat_path, &other.dat_path).unwrap();
            lists.push(other);
        }
        AutoState::update(&files.journal, |state| state.added = lists.clone()).unwrap();
        let told = open.then(|| page(&mut app).identity_enrichment_generation());
        let (sender, receiver) = mpsc::channel();
        let report = auto_catalogues::RunReport {
            unlisted: auto_catalogues::Unlisted {
                lost: lists.split_off(2),
                ..Default::default()
            },
            added: lists.clone(),
            ..Default::default()
        };
        let lost = report.unlisted.lost.clone();
        sender.send(Ok(report)).unwrap();
        app.dat_auto_update.catalogues = Some(receiver);
        let start = std::time::Instant::now();
        let mut reloads = 0;
        loop {
            reloads += u64::from(app.poll_dat_auto_update(&context));
            let state = &app.dat_auto_update;
            if state.step.is_none() && state.steps.is_empty() {
                break;
            }
            assert!(start.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        for list in lists.iter().chain(&lost) {
            assert!(in_the_saved_list(&files, list), "{}", list.list_key);
        }
        if let Some(told) = told {
            assert_eq!(reloads, 0, "the page asks");
            reloads = page(&mut app).identity_enrichment_generation() - told;
        }
        assert_eq!(reloads, 1, "page open: {open}");
    }
}

/// The DATs page is opened after the list was saved and before the run says
/// so: the page sees no change, so the run asks for the reload itself.
#[test]
fn a_page_opened_halfway_does_not_lose_the_library_reload() {
    let context = eframe::egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, files, added, _) = with_open_page(&context, directory.path());
    app.native_workflows = None;
    let (sender, receiver) = mpsc::channel();
    let report = auto_catalogues::RunReport {
        added: vec![added.clone()],
        ..Default::default()
    };
    sender.send(Ok(report)).unwrap();
    app.dat_auto_update.catalogues = Some(receiver);
    assert!(!app.poll_dat_auto_update(&context), "the worker has begun");
    let start = std::time::Instant::now();
    while !in_the_saved_list(&files, &added) {
        assert!(start.elapsed().as_secs() < 30);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let mut workflows = Box::new(super::super::native_workflows::NativeWorkflows::new(
        context.clone(),
    ));
    workflows.app.load_dat_sources_page(files.list.clone());
    app.native_workflows = Some(workflows);
    assert!(page(&mut app).knows(&added.dat_path));
    let told = page(&mut app).identity_enrichment_generation();
    let by_run = settle(&mut app, &context);
    let by_page = page(&mut app).identity_enrichment_generation() - told;
    assert_eq!(u64::from(by_run) + by_page, 1);
}

/// A catalogue that verified a game is kept for the system its header names:
/// saved by a worker, as EmuWiz's finding, with the page open or not.
#[test]
fn a_catalogue_that_verified_a_game_is_kept_for_its_system() {
    use archivefs_core::dat::sources::{
        DatSourceEntry, DatSourceKind, DatSourceRegistry, PlatformProvenance,
        load_dat_sources_config_from, save_dat_sources_config_to, validation::validate_dat_source,
    };
    for open in [true, false] {
        let context = eframe::egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let (mut app, files, ..) = with_open_page(&context, directory.path());
        let dat = directory.path().join("gbc.dat");
        std::fs::write(
            &dat,
            "<?xml version=\"1.0\"?><datafile><header><name>Nintendo - Game Boy Color</name>\
             <version>1</version><author>No-Intro</author></header><game name=\"One\">\
             <rom name=\"One.gbc\" size=\"4\" crc=\"0c7e7fd8\" \
             sha1=\"a94a8fe5ccb19ba61c4c0873d391e987982fbbd3\"/></game></datafile>",
        )
        .unwrap();
        let mut entry =
            DatSourceEntry::new("gbc".into(), "GBC list".into(), dat, DatSourceKind::File);
        let (report, _) = validate_dat_source(&entry, Default::default());
        entry.health = report.to_health(&entry.path, entry.kind);
        let mut registry = DatSourceRegistry::new();
        registry.add(entry).unwrap();
        save_dat_sources_config_to(&files.list, &registry.to_config()).unwrap();
        app.native_workflows = None;
        if open {
            let mut workflows = Box::new(super::super::native_workflows::NativeWorkflows::new(
                context.clone(),
            ));
            workflows.app.load_dat_sources_page(files.list.clone());
            app.native_workflows = Some(workflows);
        }
        let told = open.then(|| page(&mut app).identity_enrichment_generation());
        app.use_catalogue_for("gbc".into(), "Game Boy Color".into(), "GBC list".into());
        let mut reloads = u64::from(settle(&mut app, &context));
        if let Some(told) = told {
            reloads += page(&mut app).identity_enrichment_generation() - told;
            assert!(!page(&mut app).is_dirty(), "the page knows it as saved");
        }
        assert_eq!(reloads, 1, "page open: {open}");
        let saved = load_dat_sources_config_from(&files.list).unwrap();
        let (saved, _) = DatSourceRegistry::from_config(&saved);
        let entry = saved.get("gbc").unwrap();
        assert_eq!(entry.platform.as_deref(), Some("Game Boy Color"));
        assert_eq!(
            entry.platform_provenance(),
            PlatformProvenance::AppliedFromRecognition
        );
        assert!(activity_says(&app, "GBC list is used for Game Boy Color"));
    }
}

/// An edit made on the page while the worker adds a list: both are kept.
#[test]
fn an_edit_made_while_a_list_is_added_can_still_be_saved() {
    use crate::dat_sources_page::DatSourcesPageAction;
    let context = eframe::egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, files, added, mine) = with_open_page(&context, directory.path());
    let (sender, receiver) = mpsc::channel();
    let report = auto_catalogues::RunReport {
        added: vec![added.clone()],
        ..Default::default()
    };
    sender.send(Ok(report)).unwrap();
    app.dat_auto_update.catalogues = Some(receiver);
    app.poll_dat_auto_update(&context);
    assert!(app.dat_auto_update.step.is_some(), "the worker has begun");
    let path = mine.dat_path.clone();
    page(&mut app).apply(DatSourcesPageAction::AddFile { path });
    settle(&mut app, &context);
    assert!(in_the_saved_list(&files, &added));
    assert!(!in_the_saved_list(&files, &mine), "nobody saved it yet");
    page(&mut app).apply(DatSourcesPageAction::Save);
    assert!(in_the_saved_list(&files, &added));
    assert!(in_the_saved_list(&files, &mine));
}

/// Activity promises another try only where there is one.
#[test]
fn what_activity_promises_after_a_failure_is_true() {
    let directory = tempfile::tempdir().unwrap();
    for (listed, outcome, promise) in [
        (
            Some(false),
            Entered::Failed("busy".into()),
            Some("tries again"),
        ),
        (None, Entered::Failed("busy".into()), Some("asks again")),
        (Some(false), Entered::Refused("gone".into()), None),
    ] {
        let (_, added) = downloaded_list(directory.path(), listed);
        let (_, text) = entered_note(&added, Why::Lost, outcome).unwrap();
        for words in ["tries again", "asks again"] {
            assert_eq!(text.contains(words), promise == Some(words), "{text}");
        }
    }
}

/// The player stays on Home: no page has made the workflows yet when the
/// download ends. The list must still reach the saved catalogue list.
#[test]
fn a_list_downloaded_before_any_page_was_opened_reaches_the_catalogue_list() {
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    let directory = tempfile::tempdir().unwrap();
    let (files, added) = downloaded_list(directory.path(), Some(false));
    app.dat_auto_update.files = Some(files.clone());
    assert!(app.native_workflows.is_none(), "still on Home");
    hand_over(
        &mut app,
        &context,
        Ok(auto_catalogues::RunReport {
            added: vec![added.clone()],
            ..Default::default()
        }),
    );
    assert!(in_the_saved_list(&files, &added));
    assert!(activity_says(&app, "Added the Sharp - X68000 catalogue"));
    let journal = AutoState::load(&files.journal).unwrap();
    assert_eq!(journal.added[0].listed, Some(true));
}

/// A list an earlier start lost is put back; one undone meanwhile is not.
#[test]
fn a_list_lost_earlier_is_put_back_unless_it_was_undone() {
    for undone in [false, true] {
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        let directory = tempfile::tempdir().unwrap();
        let (files, added) = downloaded_list(directory.path(), Some(false));
        app.dat_auto_update.files = Some(files.clone());
        let unlisted = auto_catalogues::unlisted(&files.journal, &files.list).unwrap();
        assert_eq!(unlisted.lost, [added.clone()]);
        if undone {
            AutoState::update(&files.journal, |state| state.mark_undone(&added.list_key)).unwrap();
        }
        hand_over(
            &mut app,
            &context,
            Ok(auto_catalogues::RunReport {
                unlisted,
                ..Default::default()
            }),
        );
        assert_eq!(in_the_saved_list(&files, &added), !undone);
        assert_eq!(activity_says(&app, "It is there now"), !undone);
    }
}

/// An old record does not say whether the person took the list out: nothing
/// is added, Activity asks, and either answer is the last one.
#[test]
fn an_old_record_is_asked_about_in_activity_and_the_answer_is_kept() {
    for add in [true, false] {
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        let directory = tempfile::tempdir().unwrap();
        let (files, added) = downloaded_list(directory.path(), None);
        app.dat_auto_update.files = Some(files.clone());
        let unlisted = auto_catalogues::unlisted(&files.journal, &files.list).unwrap();
        assert_eq!(unlisted.unsure, [added.clone()]);
        hand_over(
            &mut app,
            &context,
            Ok(auto_catalogues::RunReport {
                unlisted,
                ..Default::default()
            }),
        );
        assert!(!in_the_saved_list(&files, &added), "never by itself");
        let output = context.run(Default::default(), |context| {
            eframe::egui::CentralPanel::default()
                .show(context, |ui| app.show_unlisted_catalogues(ui));
        });
        let shown = super::super::tests::text(&output);
        for expected in [
            "EmuWiz downloaded the Sharp - X68000 catalogue, but it isn't in your list.",
            "Add",
            "Leave it out",
        ] {
            assert!(shown.iter().any(|line| line == expected), "{shown:?}");
        }
        app.answer_unlisted_catalogue(0, add);
        settle(&mut app, &context);
        assert_eq!(in_the_saved_list(&files, &added), add);
        let later = auto_catalogues::unlisted(&files.journal, &files.list).unwrap();
        assert_eq!(later, Default::default(), "not asked again");
    }
}

/// The button on a game's page: its download joins the catalogue list, and
/// the page hears when it could not.
#[test]
fn a_catalogue_asked_for_on_a_games_page_reaches_the_list_or_says_why_not() {
    for damaged in [false, true] {
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        let directory = tempfile::tempdir().unwrap();
        let (files, added) = downloaded_list(directory.path(), Some(false));
        app.dat_auto_update.files = Some(files.clone());
        if damaged {
            std::fs::write(&added.dat_path, "something else").unwrap();
        }
        let report = auto_catalogues::RunReport {
            added: vec![added.clone()],
            ..Default::default()
        };
        // A game the library no longer has, so no check follows.
        let game = 999_999;
        app.start_get_catalogue(game, move || Ok(report));
        let start = std::time::Instant::now();
        while app.review.get_catalogue.working() {
            assert!(start.elapsed().as_secs() < 30);
            app.poll_get_catalogue(&context);
            app.poll_dat_auto_update(&context);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(in_the_saved_list(&files, &added), !damaged);
        let note = app.review.get_catalogue.said(game).unwrap_or_default();
        assert_eq!(note.contains("not as EmuWiz saved it"), damaged, "{note}");
    }
}

/// A page hears whether the list it asked for is new, so that a list that was
/// there before is not offered again and again.
#[test]
fn a_games_page_hears_whether_its_list_was_there_before() {
    let directory = tempfile::tempdir().unwrap();
    let (files, added) = downloaded_list(directory.path(), Some(false));
    for expected in [InList::New, InList::Before] {
        let heard = std::cell::RefCell::new(Vec::new());
        Step::Enter(vec![added.clone()], Why::ForGame(7)).run(&files, false, |news| {
            heard.borrow_mut().extend(news.for_game);
        });
        assert_eq!(heard.into_inner(), [(7, Ok(expected))]);
    }
}

/// The session's one run did nothing while the switch was off.
#[test]
fn turning_automatic_catalogues_on_starts_their_run_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    let folder = tempfile::tempdir().unwrap();
    let mut workflows = super::super::native_workflows::NativeWorkflows::new(context.clone());
    workflows
        .app
        .load_dat_sources_page(folder.path().join("dat_sources.toml"));
    app.native_workflows = Some(Box::new(workflows));
    app.dat_auto_update.started = true;
    let runs = Arc::new(AtomicUsize::new(0));
    let ask = |app: &mut crate::gui_v2::App| {
        let ran = runs.clone();
        app.start_auto_catalogues_when_turned_on(
            move || {
                ran.fetch_add(1, Ordering::Relaxed);
                Ok(Default::default())
            },
            &context,
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.dat_auto_update.catalogues.is_some() {
            assert!(std::time::Instant::now() < deadline, "never ended");
            app.poll_dat_auto_update(&context);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    ask(&mut app);
    assert_eq!(runs.load(Ordering::Relaxed), 0, "not turned on");
    app.catalogue_page().unwrap().turn_automatic_for_test(true);
    ask(&mut app);
    ask(&mut app);
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    app.catalogue_page().unwrap().turn_automatic_for_test(false);
    ask(&mut app);
    assert_eq!(runs.load(Ordering::Relaxed), 1);
}

/// The DAT page says which list was added and why, then what became of it.
#[test]
fn a_list_added_for_the_library_says_what_became_of_it() {
    let said = "Added the Amstrad GX4000 catalogue, because you have 12 Amstrad GX4000 games.";
    let added = [Added {
        list: "gx4000".into(),
        said: said.into(),
    }];
    let line = |outcomes: Option<&Outcomes>| added_lines(&added, outcomes).remove(0);
    let fetched = |result| Ok(vec![(id(), updated_text()), (gx4000(), result)]);
    assert_eq!(line(None), format!("{said} It is being downloaded now."));
    assert_eq!(
        line(Some(&fetched(updated_text()))),
        format!("{said} It is ready.")
    );
    let not_yet = format!("{said} It could not be downloaded yet. EmuWiz tries again by itself.");
    assert_eq!(
        line(Some(&fetched(Ok(ManagedDatUpdateOutcome::Offline)))),
        not_yet
    );
    // Another catalogue's success is not this one's.
    assert_eq!(line(Some(&Ok(vec![(id(), updated_text())]))), not_yet);
    assert_eq!(line(Some(&Err("stopped".into()))), not_yet);
}

fn gx4000() -> ManagedDatSourceId {
    ManagedDatSourceId::mame_software_list("gx4000".to_string()).unwrap()
}

fn updated_text() -> Result<ManagedDatUpdateOutcome, String> {
    updated().map_err(|error| error.to_string())
}

/// A page opened after the run shows the line too.
#[test]
fn the_line_about_an_added_list_reaches_a_page_opened_later() {
    let context = eframe::egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, ..) = with_open_page(&context, directory.path());
    let line = "Added a catalogue. It is ready.".to_string();
    app.dat_auto_update.added_lines = vec![line.clone()];
    app.show_added_lists();
    assert_eq!(page(&mut app).added_lists(), [line.clone()]);
    assert_eq!(app.dat_auto_update.added_lines, [line], "kept for the next");
}

/// A list that joins the catalogue list is looked at and set up by the run
/// itself when no page has the list open (nothing depends on a page); with a
/// page open the page does it for the lists it is shown.
#[test]
fn a_downloaded_list_is_checked_by_the_run_only_when_no_page_has_the_list_open() {
    let health_known = |files: &Files| {
        archivefs_core::dat::sources::load_dat_sources_config_from(&files.list)
            .unwrap()
            .sources
            .iter()
            .flatten()
            .any(|entry| entry.health_state.is_some())
    };
    for page_open in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let (files, added) = downloaded_list(directory.path(), Some(false));
        let rewritten = std::cell::Cell::new(false);
        Step::Enter(vec![added.clone()], Why::Downloaded).run(&files, page_open, |news| {
            rewritten.set(rewritten.get() || news.list_rewritten);
        });
        assert!(in_the_saved_list(&files, &added), "page open: {page_open}");
        assert_eq!(health_known(&files), !page_open, "page open: {page_open}");
        assert_eq!(rewritten.get(), !page_open, "page open: {page_open}");
    }
}
