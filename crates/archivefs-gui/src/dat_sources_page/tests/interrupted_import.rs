//! A pack import that ends with the program, half done.
//!
//! Each step is a process of its own with a disposable profile, so closing
//! EmuWiz in the middle is a real end of the process.
use super::super::*;
use archivefs_core::dat::auto_catalogues::{AutoState, default_state_path};
use archivefs_core::dat::pack_detect::{DetectedPack, DetectedPackKind};
use archivefs_core::dat::tosec_release_pack::TosecPackError;
use archivefs_core::dat::tosec_release_pack::attempts::{self, AttemptState, ImportAttempt};
use std::process::Command;

const STEP: &str = "EMUWIZ_TEST_IMPORT_STEP";
const ROOT: &str = "EMUWIZ_TEST_IMPORT_ROOT";

fn download(root: &Path) -> DetectedPack {
    use std::io::Write;
    let path = root.join("pack.zip");
    if !path.exists() {
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for name in ["Games - [ADF]", "Demos - [ADF]", "Applications - [ADF]"] {
            writer
                .start_file(
                    format!("TOSEC/Acorn Archimedes - {name} (TOSEC-v2025-01-01_CM).dat"),
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            write!(
                writer,
                r#"<?xml version="1.0"?><datafile><header><name>Acorn Archimedes - {name}</name><category>TOSEC</category><version>2025-01-01</version><author>TOSEC</author><homepage>https://www.tosecdev.org/</homepage></header><game name="{name}"><rom name="{name}.adf" size="3" crc="12345678"/></game></datafile>"#
            )
            .unwrap();
        }
        writer.finish().unwrap();
    }
    // Size and time as they are, as the look at Downloads reads them.
    let meta = path.metadata().unwrap();
    let modified = meta.modified().unwrap();
    DetectedPack {
        size_bytes: meta.len(),
        path,
        kind: DetectedPackKind::Tosec,
        dat_count: 3,
        dat_names: ["Games - [ADF]", "Demos - [ADF]", "Applications - [ADF]"]
            .map(|name| format!("Acorn Archimedes - {name} (TOSEC-v2025-01-01_CM).dat"))
            .into(),
        modified_unix_seconds: modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    }
}

fn copies() -> Vec<PathBuf> {
    let parent = archivefs_core::app_dirs::data_path("tosec_pack_zips").unwrap();
    std::fs::read_dir(parent)
        .map(|read| read.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

/// What a start does with a download that is still there.
fn start(page: &mut DatSourcesPageState, pack: &DetectedPack) {
    let automatic = AutoState::load(&default_state_path().unwrap())
        .unwrap()
        .enabled;
    let again = attempts::due_at_start(&page.tosec_packs_path, automatic, |path| path.exists());
    page.import_again(again);
    if page.is_busy() {
        page.wait_tosec_job();
    }
    page.act_on_detected_packs(vec![pack.clone()]);
}

fn only_unfinished(page: &DatSourcesPageState) -> ImportAttempt {
    let mut all = page.view().unfinished_imports;
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

/// Every other way an import can end without the pack: each stays visible
/// with its reason, and each start does what suits that reason.
fn other_endings(page: &mut DatSourcesPageState, root: &Path) {
    let zip = root.join("pack.zip");
    let good = std::fs::read(&zip).unwrap();

    // Damaged: said once, and left alone until the file changes.
    std::fs::write(&zip, "this is no ZIP file").unwrap();
    let damaged = download(root);
    page.act_on_detected_packs(vec![damaged.clone()]);
    page.wait_tosec_job();
    let one = only_unfinished(page);
    assert_eq!(one.state, AttemptState::Damaged, "{}", one.reason);
    assert!(one.text().contains("not a readable ZIP"), "{}", one.text());
    start(page, &damaged);
    assert!(!page.is_busy(), "the same damaged file again");
    assert!(copies().is_empty());

    // The file is a good one now, and something outside it stops the import.
    std::fs::write(&zip, &good).unwrap();
    let pack = download(root);
    let packs_path = page.tosec_packs_path.clone();
    let ends = |page: &mut DatSourcesPageState, result| {
        attempts::begin(&packs_path, &zip, attempts::file_key(&zip), true, false).unwrap();
        page.update_all.importing = Some(zip.clone());
        page.apply_tosec_job_result(result);
        only_unfinished(page)
    };
    let full = TosecPackError::Unreadable("the disk is full".into());
    let one = ends(page, tosec_job::refused(full));
    assert_eq!(one.state, AttemptState::Stopped);
    assert_eq!(one.button(), "Try again");
    page.act_on_detected_packs(vec![pack.clone()]);
    assert!(!page.is_busy(), "not a second time in one start");

    // Cancelled: it waits for the person.
    let one = ends(page, tosec_job::TosecJobResult::Cancelled);
    assert_eq!(one.button(), "Import now");
    start(page, &pack);
    assert!(!page.is_busy(), "a cancelled import started by itself");
    only_unfinished(page);

    // Stopped once more; the next start imports it, and the note goes.
    let gone = TosecPackError::Unreadable("the drive is missing".into());
    ends(page, tosec_job::refused(gone));
    start(page, &pack);
    assert_eq!(page.tosec_action_error, None);
    assert_eq!(page.tosec_packs.len(), 1);
    assert!(page.view().unfinished_imports.is_empty());

    // Taking a note off the page touches no file.
    let one = ends(page, tosec_job::TosecJobResult::Cancelled);
    page.apply(DatSourcesPageAction::ForgetImport { source: one.source });
    assert!(page.view().unfinished_imports.is_empty());
    assert_eq!(std::fs::read(&zip).unwrap(), good);
}

/// A pack that is registered and ticked, and whose catalogues are still to be
/// prepared.
fn registered_with_note(page: &mut DatSourcesPageState, pack: &DetectedPack) -> String {
    page.start_pack_import(pack.path.clone());
    page.wait_tosec_job();
    let mut packs = page.tosec_packs.to_vec();
    let ticked = packs[0].dats[0].selection_key();
    packs[0].selections.insert(ticked);
    archivefs_core::dat::tosec_release_pack::save_tosec_packs(&page.tosec_packs_path, &packs)
        .unwrap();
    let id = packs[0].pack_id.clone();
    page.tosec_packs = packs.into();
    let key = attempts::file_key(&pack.path);
    attempts::begin(&page.tosec_packs_path, &pack.path, key, true, true).unwrap();
    attempts::registered(&page.tosec_packs_path, &pack.path, &id).unwrap();
    page.update_all.attempts = attempts::load(&page.tosec_packs_path);
    id
}

/// dev.10.4 noted a download as dealt with when it began with it, and kept no
/// note of an import that did not finish.
fn begun_by_dev_10_4(page: &mut DatSourcesPageState, state: &Path, pack: &DetectedPack) {
    let key = pack.seen_key();
    AutoState::update(state, |state| state.packs_seen.push(key)).unwrap();
    let found = std::slice::from_ref(pack);
    let look = |page: &mut DatSourcesPageState| {
        pack_autodetect::note_not_imported(state, &page.tosec_packs_path, found);
        page.update_all.attempts = attempts::load(&page.tosec_packs_path);
        start(page, pack);
    };
    look(page);
    assert!(page.tosec_packs.is_empty(), "only the person decides");
    let shown = only_unfinished(page);
    assert_eq!(shown.button(), "Import now");
    assert!(shown.text().starts_with("Not imported yet."));

    // Taken off the page: it is not brought up again.
    page.apply(DatSourcesPageAction::ForgetImport {
        source: pack.path.clone(),
    });
    look(page);
    assert!(page.view().unfinished_imports.is_empty());

    AutoState::update(state, |state| state.packs_settled.clear()).unwrap();
    look(page);
    page.apply(DatSourcesPageAction::TryImportAgain {
        source: pack.path.clone(),
    });
    page.wait_tosec_job();
    assert_eq!(page.tosec_packs.len(), 1, "{:?}", page.tosec_action_error);
    // One that is imported is none of these.
    AutoState::update(state, |state| state.packs_settled.clear()).unwrap();
    look(page);
    assert!(page.view().unfinished_imports.is_empty());
}

/// Closed after the pack was registered, before its catalogues were ready;
/// and the unpacked copy deleted by hand.
fn registered_only(page: &mut DatSourcesPageState, pack: DetectedPack) {
    let id = registered_with_note(page, &pack);
    let ticked = page.tosec_packs[0].dats[0].selection_key();
    assert_eq!(page.tosec_packs[0].pack_id, id);
    assert!(only_unfinished(page).text().starts_with("Imported, but"));
    assert!(page.tosec_managed_staged.is_none());
    start(page, &pack);
    assert_eq!(page.tosec_action_error, None);
    assert!(page.tosec_managed_staged.is_some(), "still not prepared");
    assert!(!page.is_busy(), "the finished download is read again");
    assert!(page.view().unfinished_imports.is_empty());

    for copy in copies() {
        std::fs::remove_dir_all(copy).unwrap();
    }
    page.start_pack_import(pack.path);
    page.wait_tosec_job();
    assert_eq!(page.tosec_action_error, None, "refused");
    assert_eq!(page.tosec_packs.len(), 1);
    assert!(page.tosec_packs[0].root_path.exists());
    assert!(page.tosec_packs[0].selections.contains(&ticked));
}

fn files_in(folder: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        if entry.path().is_dir() {
            found.extend(files_in(&entry.path()));
        } else {
            found.insert(entry.path(), std::fs::read(entry.path()).unwrap());
        }
    }
    found
}

fn catalogues_in(folder: &Path) -> usize {
    std::fs::read_dir(folder.join("TOSEC")).map_or(0, |read| read.count())
}

/// What one run of the program does. Does nothing unless a test below
/// started it.
#[test]
fn step() {
    let Ok(step) = std::env::var(STEP) else {
        return;
    };
    let root = PathBuf::from(std::env::var(ROOT).unwrap());
    // Fail closed: never the real profile.
    let state = default_state_path().unwrap();
    assert!(state.starts_with(&root), "{}", state.display());
    let data = archivefs_core::app_dirs::data_path("x").unwrap();
    assert!(data.starts_with(&root), "{}", data.display());
    let journal = root.join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let mut page = DatSourcesPageState::load_with_transaction_dir(
        root.join("dat_sources.toml"),
        Vec::new(),
        TrustedRoots::none(),
        journal,
    );
    let pack = download(&root);
    match step.as_str() {
        // Unpacked, and closed before the page could take it over.
        "close midway" => {
            assert!(page.act_on_detected_packs(vec![pack]));
            let begun = Instant::now();
            while copies().first().map_or(0, |copy| catalogues_in(copy)) < 3 {
                assert!(begun.elapsed().as_secs() < 60, "nothing was unpacked");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        "start again" => {
            assert_eq!(attempts::file_key(&pack.path), Some(pack.seen_key()));
            start(&mut page, &pack);
            assert_eq!(
                page.tosec_packs.len(),
                1,
                "(a) the download is never tried again"
            );
            assert!(!page.is_busy(), "and not a second time");
            assert!(page.view().unfinished_imports.is_empty());
        }
        // Automatic catalogues were switched off after it was closed midway.
        "switched off" => {
            AutoState::update(&state, |state| state.enabled = false).unwrap();
            start(&mut page, &pack);
            assert!(!page.is_busy(), "off, and imported all the same");
            assert!(page.tosec_packs.is_empty());
            assert_eq!(only_unfinished(&page).button(), "Try again");
            page.apply(DatSourcesPageAction::TryImportAgain {
                source: pack.path.clone(),
            });
            page.wait_tosec_job();
            assert_eq!(page.tosec_packs.len(), 1, "{:?}", page.tosec_action_error);
            println!("step done");
            std::process::exit(0);
        }
        "import by hand" => {
            page.start_pack_import(pack.path);
            page.wait_tosec_job();
        }
        // As dev.10.4 left it: a copy without a marker, that nothing uses.
        "leftover without a marker" => {
            let old = copies().remove(0);
            for file in files_in(&old).keys() {
                if file.extension().is_none_or(|kind| kind != "dat") {
                    std::fs::remove_file(file).unwrap();
                }
            }
            let before = files_in(&old);
            assert_eq!(before.len(), 3);
            page.start_pack_import(pack.path);
            page.wait_tosec_job();
            assert_eq!(page.tosec_action_error, None);
            assert_eq!(files_in(&old), before, "the old copy was changed");
            assert_eq!(copies().len(), 2, "the import has a folder of its own");
            let used = &page.tosec_packs[0].root_path;
            assert!(!used.starts_with(std::fs::canonicalize(&old).unwrap()));
            assert_eq!(catalogues_in(used), 3);
            println!("step done");
            std::process::exit(0);
        }
        // Taken off the page while its ZIP is still in Downloads.
        "dismissed" => {
            attempts::begin(
                &page.tosec_packs_path,
                &pack.path,
                attempts::file_key(&pack.path),
                true,
                true,
            )
            .unwrap();
            page.update_all.importing = Some(pack.path.clone());
            let full = TosecPackError::Unreadable("the disk is full".into());
            page.apply_tosec_job_result(tosec_job::refused(full));
            only_unfinished(&page);
            page.apply(DatSourcesPageAction::ForgetImport {
                source: pack.path.clone(),
            });
            println!("step done");
            std::process::exit(0);
        }
        "after dismissing" => {
            start(&mut page, &pack);
            assert!(!page.is_busy(), "dismissed, and imported all the same");
            assert!(page.tosec_packs.is_empty());
            println!("step done");
            std::process::exit(0);
        }
        "cancel and close" => {
            assert!(page.act_on_detected_packs(vec![pack]));
            page.apply(DatSourcesPageAction::CancelJob);
            println!("step done");
            std::process::exit(0);
        }
        "after the cancel" => {
            assert_eq!(only_unfinished(&page).state, AttemptState::Cancelled);
            start(&mut page, &pack);
            assert!(!page.is_busy(), "cancelled, and imported all the same");
            assert!(page.tosec_packs.is_empty());
            println!("step done");
            std::process::exit(0);
        }
        "removed" => {
            let id = registered_with_note(&mut page, &pack);
            page.apply(DatSourcesPageAction::RemoveTosecReleasePack { pack_id: id });
            assert!(page.tosec_packs.is_empty());
            assert!(page.view().unfinished_imports.is_empty());
            println!("step done");
            std::process::exit(0);
        }
        "after removing" => {
            assert!(attempts::load(&page.tosec_packs_path).is_empty());
            start(&mut page, &pack);
            assert!(!page.is_busy(), "removed, and imported all the same");
            assert!(page.tosec_packs.is_empty());
            println!("step done");
            std::process::exit(0);
        }
        "prepared by hand" => {
            let id = registered_with_note(&mut page, &pack);
            page.start_tosec_stage(&id, false, false);
            page.wait_tosec_job();
            assert!(
                page.tosec_managed_staged.is_some(),
                "{:?}",
                page.tosec_managed_error
            );
            assert!(page.view().unfinished_imports.is_empty());
            start(&mut page, &pack);
            assert!(!page.is_busy(), "prepared a second time");
            println!("step done");
            std::process::exit(0);
        }
        "begun by dev.10.4" => {
            begun_by_dev_10_4(&mut page, &state, &pack);
            println!("step done");
            std::process::exit(0);
        }
        "registered only" => {
            registered_only(&mut page, pack);
            println!("step done");
            std::process::exit(0);
        }
        "other endings" => {
            other_endings(&mut page, &root);
            println!("step done");
            std::process::exit(0);
        }
        other => panic!("{other}"),
    }
    let seen = || AutoState::load(&state).unwrap().packs_seen;
    if step == "close midway" {
        assert!(seen().is_empty(), "not finished yet");
    } else {
        assert_eq!(page.tosec_action_error, None, "(b) refused");
        assert_eq!(page.tosec_packs.len(), 1);
        assert_eq!(seen().len(), usize::from(step == "start again"));
        let copies = copies();
        assert_eq!(copies.len(), 1, "the interrupted copy is gone: {copies:?}");
        let used = &page.tosec_packs[0].root_path;
        assert_eq!(used, &std::fs::canonicalize(&copies[0]).unwrap());
        // The next start leaves the registered pack alone.
        tosec_job::clear_interrupted_imports(&page.tosec_packs_path);
        assert_eq!(catalogues_in(used), 3);
        page.start_pack_import(root.join("pack.zip"));
        page.wait_tosec_job();
        assert_eq!(page.tosec_action_error, None);
        assert_eq!((page.tosec_packs.len(), self::copies().len()), (1, 1));
    }
    println!("step done");
    // As closing the program does: no thread is waited for.
    std::process::exit(0);
}

fn run(root: &Path, step: &str) -> Result<(), String> {
    let name = concat!(module_path!(), "::step");
    let name = name.split_once("::").unwrap().1;
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(STEP, step)
        .env(ROOT, root)
        // Every test program isolates itself; this makes it use the profile
        // made here instead of one of its own.
        .env(archivefs_core::test_environment::ADOPT_ENVIRONMENT, root)
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success() && said.contains("step done"))
        .then_some(())
        .ok_or(said)
}

/// A disposable profile in the layout a test program accepts from its parent.
struct Profile {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

fn profile() -> Profile {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path())
        .unwrap()
        .join("emuwiz-test-env/profile");
    for folder in ["home", "run"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    Profile { _temp: temp, root }
}

fn closed_midway() -> Profile {
    let profile = profile();
    run(&profile.root, "close midway").unwrap();
    profile
}

#[test]
fn an_import_closed_midway_is_finished_at_the_next_start() {
    let temp = closed_midway();
    run(&temp.root, "start again").unwrap();
}

#[test]
fn an_import_closed_midway_waits_for_the_person_once_automatic_catalogues_are_off() {
    let temp = closed_midway();
    run(&temp.root, "switched off").unwrap();
}

#[test]
fn an_import_closed_midway_can_be_done_again_by_hand() {
    let temp = closed_midway();
    run(&temp.root, "import by hand").unwrap();
}

#[test]
fn a_leftover_copy_without_a_marker_is_never_touched() {
    let temp = closed_midway();
    run(&temp.root, "leftover without a marker").unwrap();
}

#[test]
fn a_dismissed_import_does_not_come_back_at_the_next_start() {
    let temp = profile();
    run(&temp.root, "dismissed").unwrap();
    run(&temp.root, "after dismissing").unwrap();
}

#[test]
fn a_cancelled_import_does_not_start_again_after_closing_at_once() {
    let temp = profile();
    run(&temp.root, "cancel and close").unwrap();
    run(&temp.root, "after the cancel").unwrap();
}

#[test]
fn a_registered_pack_is_prepared_at_the_next_start_and_a_deleted_copy_made_again() {
    let temp = profile();
    run(&temp.root, "registered only").unwrap();
}

#[test]
fn an_import_that_did_not_finish_stays_visible_with_its_reason() {
    let temp = profile();
    run(&temp.root, "other endings").unwrap();
}

#[test]
fn a_removed_pack_does_not_come_back_at_the_next_start() {
    let temp = profile();
    run(&temp.root, "removed").unwrap();
    run(&temp.root, "after removing").unwrap();
}

#[test]
fn a_pack_prepared_by_hand_is_not_prepared_again_at_the_next_start() {
    let temp = profile();
    run(&temp.root, "prepared by hand").unwrap();
}

#[test]
fn a_download_dev_10_4_began_with_is_shown_as_not_imported_yet() {
    let temp = profile();
    run(&temp.root, "begun by dev.10.4").unwrap();
}

/// Found in the window: whoever stayed on Home had nothing taken in, because
/// the page that does it is only made when one opens it. What waits for it is
/// told from the files alone.
#[test]
fn what_waits_to_be_taken_in_is_known_without_the_page() {
    use crate::dat_sources_page::pack_autodetect::has_something_to_take_in;
    use archivefs_core::dat::pack_detect::detect_packs;
    use archivefs_core::dat::sources::save_dat_sources_config_to;
    let dir = tempfile::tempdir().unwrap();
    let (state, list) = (dir.path().join("auto.json"), dir.path().join("list.toml"));
    let (downloads, folder) = (dir.path().join("Downloads"), dir.path().join("lists"));
    std::fs::create_dir(&downloads).unwrap();
    std::fs::create_dir(&folder).unwrap();
    let switch = |on: bool| AutoState::update(&state, |state| state.enabled = on).unwrap();
    let waits = || has_something_to_take_in(&state, &list, Some(&downloads));
    let register = |enabled: bool| {
        let mut entry = DatSourceEntry::new(
            "lists".into(),
            "My lists".into(),
            folder.clone(),
            DatSourceKind::Folder,
        );
        entry.enabled = enabled;
        let mut registry = DatSourceRegistry::new();
        registry.add(entry).unwrap();
        save_dat_sources_config_to(&list, &registry.to_config()).unwrap();
    };
    switch(true);
    assert!(!waits(), "nothing is there");
    register(true);
    assert!(waits(), "a folder registered as one entry");
    switch(false);
    assert!(!waits(), "nothing starts by itself when that is off");
    // Except what was begun: results still on their way to saved lists.
    let note = list.with_file_name("suggested_systems.json");
    std::fs::write(&note, r#"{"still_to_carry":["lists"]}"#).unwrap();
    assert!(waits());
    std::fs::remove_file(&note).unwrap();
    switch(true);
    // Taken in, its entry is off.
    register(false);
    assert!(!waits());

    let mut zip =
        zip::ZipWriter::new(std::fs::File::create(downloads.join("No-Intro Pack.zip")).unwrap());
    // As large as a real one: a small ZIP is never taken for a pack.
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for number in 0..60 {
        let list = format!("No-Intro/List {number} (20270101-000000).dat");
        zip.start_file(list, stored).unwrap();
        std::io::Write::write_all(&mut zip, &[b' '; 20 * 1024]).unwrap();
    }
    zip.finish().unwrap();
    let found = detect_packs(&downloads);
    assert_eq!(found.len(), 1);
    assert!(waits(), "a pack nobody acted on");
    AutoState::update(&state, |state| state.packs_seen.push(found[0].seen_key())).unwrap();
    assert!(!waits());
}
