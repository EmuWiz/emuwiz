//! Play of a game installed on an Amiga hard-disk image: one listed under
//! Amiga CD32 is started exactly like one listed under Amiga.
use super::*;

const CHILD: &str = "gui_v2::retroarch_journey_tests::amiga_hard_disk::child_entry";
const GAME: &str = "EMUWIZ_AMIGA_HARD_DISK_GAME";

/// A minimal hard-disk image, as in the scan's own tests.
fn image() -> Vec<u8> {
    let mut bytes = vec![0u8; 512 * 4];
    bytes[..4].copy_from_slice(b"RDSK");
    for (at, value) in [(16, 512u32), (28, 0xffff_ffff), (64, 20), (68, 10), (72, 2)] {
        bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    bytes
}

/// The way Play was offered, for a game in `folder` that is listed as `system`.
fn play(folder: &str, system: &str) -> String {
    let owned = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(owned.path()).unwrap().join("profile");
    let fixture = VerifiedGameFixture::build_at(&root).unwrap();
    let collection = root.join("collection");
    let game = collection.join(folder).join("Example_v1.0_CD32.hdf");
    fs::create_dir_all(game.parent().unwrap()).unwrap();
    fs::write(&game, image()).unwrap();
    archivefs_core::add_source_folder_at(&fixture.config_path, &fixture.database_path, &collection)
        .unwrap();
    archivefs_core::scan_source_folder_at(
        &fixture.config_path,
        &fixture.database_path,
        &collection,
        "amiga-hard-disk-journey",
    )
    .unwrap();
    let row = archivefs_core::Database::open_read_only(&fixture.database_path)
        .unwrap()
        .load_archives()
        .unwrap()
        .into_iter()
        .find(|row| row.absolute_path == game)
        .expect("the image is catalogued");
    assert_eq!(row.platform.as_deref(), Some(system), "{row:?}");
    let fake = fixture.fake_retroarch("mGBA").unwrap();
    let core = fake.cores_dir.join("puae_libretro.so");
    archivefs_core::verified_game_fixture::compile_stub_core(&core, "PUAE").unwrap();
    fs::write(
        fake.root.join("info/puae.info"),
        "display_name = \"Commodore - Amiga (PUAE)\"\nsystemname = \"Amiga\"\n\
         supported_extensions = \"adf|hdf|lha|cue|ccd|chd|iso|m3u\"\n\
         database = \"Commodore - Amiga|Commodore - CD32|Commodore - CDTV\"\n",
    )
    .unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", CHILD, "--nocapture", "--test-threads=1"])
        .env_clear()
        .envs(fixture.child_environment())
        .env("EMUWIZ_TEST_REAL_ENVIRONMENT", "1")
        .env("RUST_MIN_STACK", "8388608")
        .env("XDG_CONFIG_HOME", root.join("retroarch/config"))
        .env("PATH", root.join("retroarch/bin"))
        .env(ROOT, &root)
        .env(GAME, &game)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{system}: {text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&game).unwrap(), image(), "the original changed");
    let args: Vec<String> = fs::read_to_string(root.join("retroarch/record/args.txt"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_core(&args, &core);
    // A private copy is started, never the person's own image.
    assert!(
        args.iter().any(|arg| {
            arg.contains(archivefs_core::launch::amiga_hdf_working_copy::WORKING_COPY_DIR)
                && arg.ends_with("Example_v1.0_CD32.hdf")
        }),
        "{args:?}"
    );
    assert!(args.iter().all(|arg| Path::new(arg) != game), "{args:?}");
    text.lines()
        // (The test runner's own words can stand before it on the line.)
        .find_map(|line| line.split_once("offered: ").map(|(_, offered)| offered))
        .expect("the child says how Play was offered")
        .to_string()
}

#[test]
fn a_cd32_hard_disk_game_is_started_like_any_amiga_hard_disk_game() {
    let amiga = play("amiga", "Amiga");
    let cd32 = play("amiga-cd32", "AmigaCD32");
    assert_eq!(amiga, cd32);
}

/// Not a test on its own: Blue, started by the parent.
#[test]
fn child_entry() {
    let (Some(root), Some(game)) = (std::env::var_os(ROOT), std::env::var_os(GAME)) else {
        return;
    };
    let (root, path) = (PathBuf::from(root), PathBuf::from(game));
    let fixture = VerifiedGameFixture::reopen(&root).unwrap();
    let mut blue = working_copy::open(&fixture, &path);
    const TRY: &str = "Try once as ";
    blue.wait_until(|b| b.shown(TRY) || b.shown(PLAY), 60);
    let offered = blue
        .last
        .iter()
        .find(|text| text.starts_with(TRY))
        .cloned()
        .unwrap_or_else(|| PLAY.to_string());
    println!("offered: {offered}");
    if offered != PLAY {
        blue.click(&offered);
        blue.wait_until(|b| b.shown(PLAY), 60);
    }
    assert!(!blue.shown("Emulator needed"), "{:?}", blue.last);
    blue.guard_executables(&root);
    blue.click(PLAY);
    let record = root.join("retroarch/record/args.txt");
    blue.wait_until(|_| record.exists(), 45);
}
