use super::*;
use archivefs_core::dat::tosec_release_pack::progress::PackProgress;

fn page(root: &Path) -> DatSourcesPageState {
    let journal = root.join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    DatSourcesPageState::load_with_transaction_dir(
        root.join("dat_sources.toml"),
        Vec::new(),
        TrustedRoots::none(),
        journal,
    )
}

#[test]
fn a_failed_download_link_reads_as_plain_english_with_retry_and_import() {
    let (text, failed) = plain_result(&Ok(ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::InvalidResponse,
        detail: "the Redump download page does not list a BIOS catalogue for Microsoft Xbox".into(),
    }));
    assert!(failed);
    assert!(text.contains("Retry"), "{text}");
    assert!(text.contains("Import"), "{text}");
    assert!(text.contains("current copy was kept"), "{text}");
    assert!(!text.contains("InvalidResponse"));
}

#[test]
fn successes_are_not_failures() {
    for outcome in [
        ManagedDatUpdateOutcome::UpToDate {
            upstream_revision: None,
        },
        ManagedDatUpdateOutcome::Updated {
            upstream_revision: "2026-12-01".into(),
            sha256: "a".repeat(64),
        },
    ] {
        assert!(!plain_result(&Ok(outcome)).1);
    }
    assert!(plain_result(&Ok(ManagedDatUpdateOutcome::Offline)).1);
}

#[test]
fn the_weekly_switch_and_counts_cover_every_configured_source() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.managed_sources
        .add_redump_bios(
            archivefs_core::dat::updates::RedumpBiosSystem::Xbox,
            ManagedDatUpdatePolicy::Manual,
        )
        .unwrap();
    page.managed_sources
        .add_redump_bios(
            archivefs_core::dat::updates::RedumpBiosSystem::PlayStation,
            ManagedDatUpdatePolicy::Manual,
        )
        .unwrap();
    let view = page.view();
    let counts = count_catalogues(view.redump_bios_rows.iter());
    assert_eq!(counts.missing, 2, "{counts:?}");
    assert_eq!(counts.failed, 0);

    // An installed catalogue that was never checked is "not checked yet",
    // never "up to date": currency is unknown until a provider check says so.
    let mut installed = view.redump_bios_rows[0].clone();
    installed.configured = true;
    installed.installed = true;
    installed.status = ManagedDatStatusView::Idle;
    let counts = count_catalogues([&installed]);
    assert_eq!(counts.installed, 1);
    assert_eq!(counts.unchecked, 1, "{counts:?}");
    assert_eq!(counts.up_to_date, 0, "{counts:?}");
    installed.status = ManagedDatStatusView::UpToDate;
    let counts = count_catalogues([&installed]);
    assert_eq!((counts.up_to_date, counts.unchecked), (1, 0));

    page.set_all_update_policy(true);
    let view = page.view();
    assert!(
        view.redump_bios_rows
            .iter()
            .filter(|row| row.configured)
            .all(|row| row.update_policy == ManagedDatUpdatePolicy::Automatic)
    );
    page.set_all_update_policy(false);
    assert!(
        page.view()
            .redump_bios_rows
            .iter()
            .filter(|row| row.configured)
            .all(|row| row.update_policy == ManagedDatUpdatePolicy::Manual)
    );
}

#[test]
fn a_failed_pack_import_removes_what_it_unpacked_so_a_retry_works() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let zip_path = temp.path().join("TOSEC-pack.zip");
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
    writer
        .start_file(
            "TOSEC/Acorn Archimedes/Acorn Archimedes - Games - [ADF] (TOSEC-v2025-01-01_CM).dat",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    writer.write_all(b"<datafile/>").unwrap();
    writer.finish().unwrap();
    let parent = temp.path().join("unpacked");
    std::fs::create_dir_all(&parent).unwrap();

    let mut page = page(temp.path());
    page.tosec_load_error = Some("unreadable".into());
    page.import_pack_one_step_in(zip_path.clone(), Some(&parent));
    assert!(page.tosec_packs.is_empty());
    assert!(
        std::fs::read_dir(&parent).unwrap().next().is_none(),
        "the failed import's unpacked folder is removed"
    );
    // The retry is not refused as "already imported".
    page.tosec_load_error = None;
    page.tosec_action_error = None;
    page.import_pack_one_step_in(zip_path, Some(&parent));
    assert!(
        page.tosec_action_error.is_none()
            || !page
                .tosec_action_error
                .as_ref()
                .unwrap()
                .contains("already imported")
    );
}

#[test]
fn a_source_with_no_automatic_download_is_add_manually_not_failed() {
    let outcome = ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
        detail: String::new(),
    };
    let (text, failed) = plain_result(&Ok(outcome.clone()));
    assert!(!failed, "{text}");
    assert!(text.contains("Import"));
    assert_eq!(
        managed_dat_status_from_outcome(outcome),
        ManagedDatStatusView::ManualOnly
    );
    assert!(
        managed_dat_status_presentation(&ManagedDatStatusView::ManualOnly)
            .0
            .starts_with("Add manually")
    );
}

#[test]
fn recommended_setup_changes_nothing_until_confirmed() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    let before = page.managed_sources.clone();
    page.apply(DatSourcesPageAction::PreviewRecommendedCatalogues);
    assert!(page.view().recommended_preview);
    assert_eq!(
        page.managed_sources.descriptors().unwrap().len(),
        before.descriptors().unwrap().len()
    );
    page.apply(DatSourcesPageAction::CancelRecommendedCatalogues);
    assert!(!page.view().recommended_preview);
}

#[test]
fn the_libretro_route_is_a_labelled_browser_download_never_an_automatic_source() {
    assert!(LIBRETRO_NOTE.contains("CC-BY-SA-4.0"));
    assert!(LIBRETRO_NOTE.contains("not Redump-verified"));
    assert!(LIBRETRO_NOTE.contains("download"));
    assert!(LIBRETRO_NOTE.contains("Add the libretro lists"));
    assert!(LIBRETRO_REDUMP_LINK.starts_with("https://github.com/libretro/libretro-database/"));
}

#[test]
fn recommended_setup_never_adds_the_optional_libretro_lists() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.set_up_recommended(None);
    let managed = format!("{:?}", page.managed_sources.descriptors().unwrap());
    assert!(!managed.to_lowercase().contains("libretro"), "{managed}");
    assert!(!temp.path().join("custom_dat_sources.json").exists());
}

#[test]
fn the_validation_summary_counts_unknown_as_unchecked_and_lists_failures() {
    let base = DatSourceRowView {
        enabled: true,
        ..Default::default()
    };
    let row = |state: DatHealthState, stale: bool| {
        let mut row = base.clone();
        row.catalogue_use = CatalogueUse::InUse;
        row.health_state = state;
        row.health_stale = stale;
        row.health_detail = Some("detail".into());
        row
    };
    let rows = vec![
        row(DatHealthState::Valid, false),
        row(DatHealthState::Valid, true),
        row(DatHealthState::NotChecked, false),
        row(DatHealthState::ValidWithWarnings, false),
        row(DatHealthState::Unreadable, false),
    ];
    let summary = validation_summary(&rows);
    assert_eq!(
        (
            summary.in_use,
            summary.in_use_with_notes,
            summary.need_attention,
            summary.not_checked
        ),
        (1, 1, 1, 2)
    );
    assert_eq!(summary.attention.len(), 1);
    assert!(summary.attention[0].technical.contains("detail"));
}

#[test]
fn a_catalogue_no_system_uses_is_never_counted_as_in_use() {
    let row = |name: &str, catalogue_use: CatalogueUse| DatSourceRowView {
        display_name: name.into(),
        health_state: DatHealthState::Valid,
        platform_display: Some("Game Boy".into()),
        catalogue_use,
        ..Default::default()
    };
    let rows = vec![
        row("used", CatalogueUse::InUse),
        row("no system", CatalogueUse::NoSystem),
        row(
            "refused",
            CatalogueUse::Refused {
                says: "Sega Game Gear games".into(),
            },
        ),
        row("off", CatalogueUse::SwitchedOff),
        row("no checksums", CatalogueUse::NoChecksums),
        DatSourceRowView {
            use_unsaved: true,
            ..row("not saved yet", CatalogueUse::InUse)
        },
    ];
    let summary = validation_summary(&rows);
    assert_eq!(
        (
            summary.in_use,
            summary.not_used,
            summary.switched_off,
            summary.unsaved
        ),
        (1, 3, 1, 1)
    );
    assert_eq!(summary.unused[0].name, "no system");
    assert!(summary.unused[0].reason.contains("Choose its system"));
    assert!(
        summary.unused[1].reason.contains("Sega Game Gear games"),
        "{:?}",
        summary.unused[1]
    );
}

/// Those without a system are counted at the top of Details. Listed here is
/// only what cannot be used although it has one.
#[test]
fn only_catalogues_that_cannot_be_used_are_listed_with_their_reason() {
    let row = |name: &str, catalogue_use: CatalogueUse| DatSourceRowView {
        display_name: name.into(),
        health_state: DatHealthState::Valid,
        catalogue_use,
        ..Default::default()
    };
    let headings = |rows: &[DatSourceRowView]| {
        let summary = validation_summary(rows);
        let output = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show_unused(ui, &summary));
        });
        super::super::tests::rendered_text_contains(&output, "cannot be used, and why")
    };
    let without = row("no system", CatalogueUse::NoSystem);
    assert!(!headings(std::slice::from_ref(&without)));
    assert!(headings(&[
        without,
        row("no checksums", CatalogueUse::NoChecksums)
    ]));
}

fn coverage_text(page: &DatSourcesPageState) -> String {
    let view = page.view();
    let output = egui::Context::default().run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            crate::dat_sources_page::your_systems::show(ui, &view, &mut Default::default())
        });
    });
    let mut text = String::new();
    for shape in &output.shapes {
        if let egui::Shape::Text(shape) = &shape.shape {
            text.push_str(shape.galley.text());
            text.push('\n');
        }
    }
    text
}

fn wait_for_coverage(page: &mut DatSourcesPageState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.coverage_loading() {
        assert!(
            std::time::Instant::now() < deadline,
            "the count never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(!page.poll_update_all(), "no catalogue changed");
    }
}

/// "No systems yet" stood there while the library was still to be counted.
#[test]
fn a_library_still_to_be_counted_is_not_said_to_be_empty() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.database_path = Some(temp.path().join("library.sqlite3"));
    let before = coverage_text(&page);
    assert!(before.contains("Counting"), "{before}");
    assert!(!before.contains("No systems yet"), "{before}");

    page.update_all.coverage_loaded = true;
    page.read_coverage_with(|| Some(Vec::new()));
    wait_for_coverage(&mut page);
    let empty = coverage_text(&page);
    assert!(empty.contains("No systems yet"), "{empty}");
}

/// Counting the library read its whole index on the window thread.
#[test]
fn counting_the_library_runs_on_a_worker_and_the_page_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.update_all.coverage_loaded = true;
    let before = coverage_text(&page);
    assert!(before.contains("No systems yet"), "{before}");
    assert!(!before.contains("Counting"), "{before}");

    let (thread, counted_on) = std::sync::mpsc::channel();
    let (answer, wait) = std::sync::mpsc::channel::<()>();
    page.read_coverage_with(move || {
        thread.send(std::thread::current().id()).unwrap();
        let _ = wait.recv_timeout(std::time::Duration::from_secs(30));
        Some(vec![CoverageRow {
            games: 2,
            support: platform_catalogue_support("NES", &Default::default(), &Default::default()),
            needed: None,
            lists: Default::default(),
            matched: Default::default(),
            unmatched: Default::default(),
        }])
    });
    assert_ne!(counted_on.recv().unwrap(), std::thread::current().id());
    assert!(!page.poll_update_all());
    assert!(page.coverage_loading(), "the page did not wait for it");
    assert!(!page.is_busy(), "the page's buttons keep working");
    assert!(coverage_text(&page).contains("Counting your library"));

    answer.send(()).unwrap();
    wait_for_coverage(&mut page);
    assert_eq!(page.update_all.coverage.len(), 1);
    let text = coverage_text(&page);
    assert!(text.contains("Your systems"), "{text}");
    assert!(!text.contains("Counting"), "{text}");
}

/// The real count, of a library that cannot be read: it is started, not
/// waited for, and its failure is said instead of the section being absent.
#[test]
fn a_library_that_cannot_be_counted_is_said_and_keeps_the_earlier_figures() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.database_path = Some(temp.path().join("missing.sqlite3"));
    page.poll_update_all();
    assert!(page.update_all.coverage_loaded);
    wait_for_coverage(&mut page);
    assert!(coverage_text(&page).contains("could not be read"));

    let earlier = CoverageRow {
        games: 1,
        support: platform_catalogue_support("NES", &Default::default(), &Default::default()),
        needed: None,
        lists: Default::default(),
        matched: Default::default(),
        unmatched: Default::default(),
    };
    page.update_all.coverage = vec![earlier.clone()];
    page.refresh_catalogue_coverage();
    assert!(
        page.coverage_loading(),
        "the answer is only taken by a poll"
    );
    wait_for_coverage(&mut page);
    assert_eq!(page.update_all.coverage, vec![earlier]);
    assert!(coverage_text(&page).contains("figures from before"));
}

/// "Your systems" kept the lists from before an import and after its Undo.
#[test]
fn a_changed_catalogue_list_has_the_systems_read_again() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.database_path = Some(temp.path().join("missing.sqlite3"));
    page.poll_update_all();
    wait_for_coverage(&mut page);
    page.poll_update_all();
    wait_for_coverage(&mut page);
    page.poll_update_all();
    assert!(!page.coverage_loading(), "nothing changed, nothing is read");

    page.take_saved(page.saved.clone());
    page.native_verification_busy = true;
    page.poll_update_all();
    assert!(!page.coverage_loading(), "the import is still at work");
    page.native_verification_busy = false;
    page.poll_update_all();
    assert!(page.coverage_loading());
    wait_for_coverage(&mut page);
    page.poll_update_all();
    assert!(!page.coverage_loading(), "read once");
}

/// "Your library could not be read just now" stood until the next start when
/// the results of an import were being saved at that moment.
#[test]
fn a_library_that_was_busy_is_read_again_by_itself() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.database_path = Some(temp.path().join("missing.sqlite3"));
    page.poll_update_all();
    wait_for_coverage(&mut page);
    page.poll_update_all();
    assert!(!page.coverage_loading(), "not at once");
    let now = std::time::Instant::now();
    assert!(page.update_all.coverage_retry.is_some_and(|at| at > now));

    page.update_all.coverage_retry = Some(now);
    let moved = page.results_move_for_test();
    page.poll_update_all();
    assert!(!page.coverage_loading(), "results are still being saved");
    moved.send(Ok(())).unwrap();
    page.poll_marking_stale();
    page.poll_update_all();
    assert!(page.coverage_loading());

    page.read_coverage_with(|| Some(Vec::new()));
    wait_for_coverage(&mut page);
    assert!(!page.update_all.coverage_unreadable);
    assert!(page.update_all.coverage_retry.is_none());
}

/// Each import left hundreds of MB behind that the program no longer used.
#[test]
fn an_import_that_ends_asks_to_give_its_free_memory_back() {
    let asked = || crate::gui_v2::free_later::ASKED.with(std::cell::Cell::get);
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    let run = |page: &mut DatSourcesPageState, work: Box<dyn FnOnce() + Send>| {
        let before = asked();
        page.start_tosec_worker("Reading", move || {
            work();
            tosec_job::TosecJobResult::ListsRead {
                path: "lists".into(),
                read: Box::new(Err("not readable".into())),
            }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !page.poll_tosec_job() {
            assert!(std::time::Instant::now() < deadline, "it never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        asked() - before
    };
    assert_eq!(run(&mut page, Box::new(|| {})), 1, "nothing was added");
    let stops = Box::new(|| panic!("the work stops"));
    assert_eq!(run(&mut page, stops), 1, "stopped");

    // The last step, once it is known which lists are used.
    let before = asked();
    let (sender, receiver) = std::sync::mpsc::channel();
    page.update_all.import_use = Some(receiver);
    assert!(!page.poll_import_use());
    assert_eq!(asked(), before, "still at work");
    sender.send(Default::default()).unwrap();
    assert!(page.poll_import_use());
    assert_eq!(asked(), before + 1);
}

/// A pack ZIP of three catalogues; `mark` makes their contents differ.
fn pack_zip(path: &std::path::Path, folder: &str, mark: &str) {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for name in ["Games - [ADF]", "Demos - [ADF]", "Applications - [ADF]"] {
        writer
            .start_file(
                format!(
                    "{folder}Acorn Archimedes/Acorn Archimedes - {name} (TOSEC-v2025-01-01_CM).dat"
                ),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        write!(
            writer,
            "<?xml version=\"1.0\"?><datafile><header><name>{name}</name></header><!-- {mark} --></datafile>"
        )
        .unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn cancelling_an_import_keeps_nothing_of_it() {
    let temp = tempfile::tempdir().unwrap();
    let zip_path = temp.path().join("pack.zip");
    pack_zip(&zip_path, "TOSEC/", "1");
    let parent = temp.path().join("unpacked");
    std::fs::create_dir_all(&parent).unwrap();
    let cancel = Arc::new(AtomicBool::new(true));
    let result = tosec_job::prepare_pack(
        zip_path.clone(),
        Some(parent.clone()),
        &[],
        None,
        true,
        &PackProgress::new(cancel),
    );
    assert!(matches!(result, tosec_job::TosecJobResult::Cancelled));
    assert!(std::fs::read_dir(&parent).unwrap().next().is_none());
    assert!(zip_path.is_file(), "the download stays");

    // Through the page: the card offers Cancel and says when it is stopping.
    let folder = temp.path().join("TOSEC");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("A - Games - [ADF] (TOSEC-v2025-01-01_CM).dat"),
        "x",
    )
    .unwrap();
    let mut page = page(temp.path());
    page.start_pack_folder_import(folder);
    let work = page.view().catalogue_work.expect("shown while it runs");
    assert!(work.cancellable && !work.cancellation_requested);
    page.apply(DatSourcesPageAction::CancelJob);
    let work = page.view().catalogue_work.expect("until it has stopped");
    assert!(work.cancellation_requested);
}

/// The pack imported from a folder, and the same release downloaded again as
/// a ZIP that puts everything under one more folder.
#[test]
fn the_same_pack_again_is_said_at_once_and_its_copy_is_removed() {
    use archivefs_core::dat::tosec_release_pack::suggest::extract_pack_zip;
    let temp = tempfile::tempdir().unwrap();
    let first_zip = temp.path().join("first.zip");
    pack_zip(&first_zip, "", "1");
    let folder = extract_pack_zip(&first_zip, temp.path()).unwrap();
    let mut page = page(temp.path());
    page.start_pack_folder_import(folder.clone());
    page.wait_tosec_job();
    assert_eq!(page.tosec_packs.len(), 1, "{:?}", page.tosec_action_error);
    let before = std::fs::read(&page.tosec_packs_path).unwrap();

    let again = temp.path().join("again.zip");
    pack_zip(&again, "TOSEC/", "1");
    let parent = temp.path().join("unpacked");
    std::fs::create_dir_all(&parent).unwrap();
    let import = |zip: &Path, installed: &[PersistedTosecPack]| {
        tosec_job::prepare_pack(
            zip.to_path_buf(),
            Some(parent.clone()),
            installed,
            Some(temp.path().join("no-such-library.sqlite")),
            true,
            &PackProgress::default(),
        )
    };
    let result = import(&again, &page.tosec_packs);
    assert!(
        matches!(
            result,
            tosec_job::TosecJobResult::AlreadyHave { catalogues: 3, .. }
        ),
        "recognised by its contents"
    );
    assert!(
        std::fs::read_dir(&parent).unwrap().next().is_none(),
        "the copy this import unpacked is gone"
    );
    assert!(folder.is_dir() && again.is_file(), "nothing else is");
    page.apply_tosec_job_result(result);
    let notice = page.view().pack_notice.unwrap();
    assert!(
        notice.starts_with("You already have this pack. Nothing to import."),
        "{notice}"
    );
    assert_eq!(page.take_activity_notes(), [notice]);
    assert_eq!(page.tosec_action_error, None);
    assert_eq!(std::fs::read(&page.tosec_packs_path).unwrap(), before);
    // The folder itself, chosen once more, is the same answer.
    page.start_pack_folder_import(folder.clone());
    page.wait_tosec_job();
    assert_eq!(page.tosec_action_error, None);
    assert!(folder.is_dir());

    // One changed catalogue makes it an update, not the same pack.
    let changed = temp.path().join("changed.zip");
    pack_zip(&changed, "", "2");
    assert!(matches!(
        import(&changed, &page.tosec_packs),
        tosec_job::TosecJobResult::Prepared(prepared) if prepared.is_ok()
    ));

    // The pack's own folder is gone: the same release is needed again, and
    // the choices made for it are kept.
    let mut ticked = page.tosec_packs.to_vec();
    let games = ticked[0].dats[0].selection_key();
    ticked[0].selections.insert(games);
    let chosen = ticked[0].selected_dats().count();
    assert!(chosen > 0);
    page.tosec_packs = ticked.into();
    std::fs::rename(&folder, temp.path().join("elsewhere")).unwrap();
    let result = import(&again, &page.tosec_packs);
    let tosec_job::TosecJobResult::Prepared(prepared) = result else {
        panic!("not prepared")
    };
    let prepared = prepared.unwrap_or_else(|error| panic!("{error}"));
    let registered = page
        .register_inventory(prepared.inventory, &prepared.gone)
        .expect("imported again");
    let new = page
        .tosec_packs
        .iter()
        .find(|pack| pack.pack_id == registered.pack_id)
        .unwrap();
    assert_eq!(new.selected_dats().count(), chosen);
    let note = registered.update_note.unwrap();
    assert!(note.contains("folder is no longer there"), "{note}");
}

/// The worker looks for the file, never the window: its drive may hang.
#[test]
fn a_pack_whose_drive_is_away_is_looked_for_by_the_worker_and_keeps_its_reason() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    let source = temp.path().join("away/TOSEC-pack.zip");
    page.start_pack_import(source.clone());
    assert!(page.tosec_job.is_some(), "the worker finds that out");
    page.wait_tosec_job();
    let error = page.tosec_action_error.clone().unwrap();
    assert!(error.contains("it is not there now"), "{error}");
    let unfinished = page.view().unfinished_imports;
    assert_eq!(unfinished.len(), 1);
    assert_eq!(unfinished[0].source, source);
}

/// A drive that never answers: only the worker waits for it, the window goes
/// on and Cancel is taken at once.
#[cfg(unix)]
/// A drive whose reader never answers, given up on after `deadline`.
fn hanging_drive(
    deadline: std::time::Duration,
) -> archivefs_core::source_availability::StorageWatch {
    use archivefs_core::save_library::storage::{Place, Storage};
    use archivefs_core::source_availability::{SourceProber, StorageWatch};
    let mut reader =
        SourceProber::new("/bin/sh".into(), vec!["-c".into(), "exec sleep 600".into()])
            .with_own_ledger();
    reader.deadline = deadline;
    StorageWatch::new(
        reader,
        Arc::new(|_: &Path| Place {
            storage: Storage::Remote,
            mount_id: Some(7),
            absent: false,
            through_link: false,
        }),
    )
}

#[test]
fn a_drive_that_never_answers_holds_up_the_worker_and_not_the_window() {
    use archivefs_core::dat::tosec_release_pack::attempts;
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    // There, so that anything asking the file directly would find it.
    let source = temp.path().join("TOSEC-pack.zip");
    std::fs::write(&source, b"not a ZIP").unwrap();

    let wait = Duration::from_secs(8);
    page.storage = hanging_drive(wait);
    let pressed = Instant::now();
    page.start_pack_import(source.clone());
    while page.storage.readers() == 0 {
        assert!(pressed.elapsed() < wait, "the drive was never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The worker is waiting now. Everything the window does goes on.
    page.poll_tosec_job();
    let _ = page.view();
    page.apply(DatSourcesPageAction::CancelJob);
    assert!(page.tosec_job.is_some(), "still waiting for the drive");
    assert!(pressed.elapsed() < wait, "the window waited for the drive");
    page.wait_tosec_job();

    // Once the wait is over, the reason is given and the import stays.
    let mut page = self::page(temp.path());
    page.storage = hanging_drive(Duration::from_millis(200));
    page.start_pack_import(source.clone());
    page.wait_tosec_job();
    let error = page.tosec_action_error.clone().unwrap();
    assert!(error.contains("does not answer"), "{error}");
    assert_eq!(page.view().unfinished_imports[0].source, source);
    assert!(attempts::attempts_path(&page.tosec_packs_path).is_file());
}

#[test]
fn an_import_that_cannot_be_noted_starts_only_when_asked() {
    use archivefs_core::dat::tosec_release_pack::attempts;
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    let folder = temp.path().join("pack");
    std::fs::create_dir(&folder).unwrap();
    // A folder in its place: the note cannot be written.
    std::fs::create_dir(attempts::attempts_path(&page.tosec_packs_path)).unwrap();
    page.start_pack_read(folder.clone(), true, true);
    page.wait_tosec_job();
    let error = page.tosec_action_error.clone().unwrap();
    assert!(error.contains("could not save a note"), "{error}");

    page.start_pack_read(folder, true, false);
    page.wait_tosec_job();
    let error = page.tosec_action_error.clone().unwrap_or_default();
    assert!(!error.contains("could not save a note"), "{error}");

    // The same for a pack that is registered and still to be prepared.
    let again = attempts::ImportAttempt {
        source: temp.path().join("pack.zip"),
        file_key: None,
        one_step: true,
        state: attempts::AttemptState::Running,
        reason: String::new(),
        interruptions: 1,
        pack_id: Some("pack".into()),
        asked: true,
    };
    page.tosec_action_error = None;
    assert!(!page.import_again(Some(again)));
    assert!(!page.is_busy(), "started without a note");
    let error = page.tosec_action_error.clone().unwrap();
    assert!(error.contains("could not save a note"), "{error}");
}

/// The page draws rows for catalogues on a drive that hangs, and for a chosen
/// No-Intro ZIP on it.
#[test]
fn a_page_with_files_on_a_drive_that_never_answers_is_drawn_at_once() {
    use archivefs_core::dat::sources::{DatSourceEntry, DatSourceKind};
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    // Changed since it was checked: a direct look would see that.
    let list = temp.path().join("MAME.dat");
    std::fs::write(&list, b"changed").unwrap();
    let mut entry = DatSourceEntry::new(
        "mame".into(),
        "MAME".into(),
        list.clone(),
        DatSourceKind::File,
    );
    entry.health.observed_size_bytes = Some(1);
    page.draft.put_back(entry).unwrap();
    page.no_intro_selected_pack = Some(list);
    let row = |page: &DatSourcesPageState| {
        let view = page.view();
        let row = view.rows.iter().find(|row| row.id == "mame").unwrap();
        (row.health_stale, view.no_intro_selected_pack.is_some())
    };
    assert_eq!(row(&page), (true, true), "its drive answers");

    let wait = Duration::from_secs(8);
    page.storage = hanging_drive(wait);
    let begun = Instant::now();
    assert_eq!(row(&page), (false, false), "not known yet, so not said");
    while page.storage.readers() == 0 {
        assert!(begun.elapsed() < wait, "the drive was never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..20 {
        let _ = page.view();
    }
    assert!(begun.elapsed() < wait, "the window waited for the drive");
}
