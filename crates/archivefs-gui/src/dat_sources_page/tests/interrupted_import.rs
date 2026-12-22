//! A pack import that ends with the program, half done.
//!
//! Each step is a process of its own with a disposable profile, so closing
//! EmuWiz in the middle is a real end of the process.
use super::super::*;
use archivefs_core::dat::auto_catalogues::{AutoState, default_state_path};
use archivefs_core::dat::pack_detect::{DetectedPack, DetectedPackKind};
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
            page.act_on_detected_packs(vec![pack]);
            assert!(page.is_busy(), "(a) the download is never tried again");
            page.wait_tosec_job();
        }
        "import by hand" => {
            page.start_pack_import(pack.path);
            page.wait_tosec_job();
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
        .env("HOME", root)
        .env("EMUWIZ_DATA_HOME", root.join("data"))
        .env("EMUWIZ_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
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

fn closed_midway() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join("data")).unwrap();
    std::fs::create_dir_all(temp.path().join("config")).unwrap();
    run(temp.path(), "close midway").unwrap();
    temp
}

#[test]
fn an_import_closed_midway_is_finished_at_the_next_start() {
    let temp = closed_midway();
    run(temp.path(), "start again").unwrap();
}

#[test]
fn an_import_closed_midway_can_be_done_again_by_hand() {
    let temp = closed_midway();
    run(temp.path(), "import by hand").unwrap();
}
