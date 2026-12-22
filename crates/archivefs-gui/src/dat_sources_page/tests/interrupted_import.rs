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
                "<?xml version=\"1.0\"?><datafile><header><name>{name}</name></header></datafile>"
            )
            .unwrap();
        }
        writer.finish().unwrap();
    }
    DetectedPack {
        size_bytes: path.metadata().unwrap().len(),
        path,
        kind: DetectedPackKind::Tosec,
        dat_count: 3,
        modified_unix_seconds: 7,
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
    let again = attempts::due_at_start(&page.tosec_packs_path, |path| path.exists());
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
    let key = |mut pack: DetectedPack| {
        let meta = pack.path.metadata().unwrap();
        pack.size_bytes = meta.len();
        pack.modified_unix_seconds = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        pack
    };

    // Damaged: said once, and left alone until the file changes.
    std::fs::write(&zip, "this is no ZIP file").unwrap();
    let damaged = key(download(root));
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
    let pack = key(download(root));
    let packs_path = page.tosec_packs_path.clone();
    let ends = |page: &mut DatSourcesPageState, result| {
        attempts::begin(&packs_path, &zip, true, false).unwrap();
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
            start(&mut page, &pack);
            assert_eq!(
                page.tosec_packs.len(),
                1,
                "(a) the download is never tried again"
            );
            assert!(!page.is_busy(), "and not a second time");
            assert!(page.view().unfinished_imports.is_empty());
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
fn an_import_that_did_not_finish_stays_visible_with_its_reason() {
    let temp = profile();
    run(&temp.root, "other endings").unwrap();
}
