//! Java phone games and Palm OS programs through the production scanner and
//! discovery: named by their own content, never by the extension, and the
//! files are never changed.

use archivefs_core::ingestion::discover_source;
use archivefs_core::{Archive, ArchiveScanner, Config, SkipReason};
use std::io::Write;
use std::path::Path;

fn jar(manifest: &str) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    writer.write_all(manifest.as_bytes()).unwrap();
    writer.finish().unwrap().into_inner()
}

fn palm(name: &str, kind: &[u8; 4], creator: &[u8; 4]) -> Vec<u8> {
    let mut bytes = vec![0u8; 96];
    bytes[..name.len()].copy_from_slice(name.as_bytes());
    bytes[33] = u8::from(kind == b"appl");
    bytes[60..64].copy_from_slice(kind);
    bytes[64..68].copy_from_slice(creator);
    bytes[77] = 1;
    bytes
}

const GAME: &str = "MIDlet-1: Snake,,Snake\r\nMIDlet-Name: Snake Deluxe\r\n\
    MIDlet-Vendor: Example Games\r\nMIDlet-Version: 1.2\r\n";

fn library(root: &Path) {
    let put = |name: &str, bytes: &[u8]| {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    put("stuff/s40v3.jar", &jar(GAME));
    put("stuff/s40v3.jad", b"MIDlet-Name: Snake Deluxe\n");
    put("stuff/lonely.jad", b"MIDlet-Name: Gone\n");
    put("stuff/tool.jar", &jar("Main-Class: app.Main\r\n"));
    put("palm/golf.prc", &palm("MiniGolf", b"appl", b"CGLF"));
    put("palm/levels.pdb", &palm("Levels", b"DATA", b"CGLF"));
    put("palm/protein.pdb", b"HEADER    OXYGEN TRANSPORT");
}

#[test]
fn the_scan_lists_the_games_by_their_own_names_and_calls_the_rest_what_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("roms");
    library(&root);
    let config = Config {
        configured_source_roots: Some(vec![root.clone()]),
        source_folders: vec![root.clone()],
        mount_root: dir.path().join("mount"),
        ratarmount_bin: String::new(),
        master_rom_root: None,
    };
    let scan = ArchiveScanner::new(&config)
        .scan_archives_with_summary()
        .unwrap();
    let mut found: Vec<_> = scan
        .archives
        .iter()
        .map(|archive: &Archive| {
            (
                archive.identity.platform.as_deref().unwrap_or_default(),
                archive.identity.display_name.as_str(),
                archive.identity.normalized_name.as_str(),
            )
        })
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("J2ME", "Snake Deluxe", "snake_deluxe"),
            ("Palm OS", "MiniGolf", "minigolf"),
        ]
    );
    let skipped = |name: &str| {
        scan.skipped_files
            .iter()
            .find(|file| file.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name} was not reported"))
    };
    let data = skipped("levels.pdb");
    assert_eq!(data.reason, SkipReason::UnsupportedVariant);
    assert!(data.is_palm_data());
    assert_eq!(data.label(), "Palm OS data file, no game found");
    let tool = skipped("tool.jar");
    assert_eq!(tool.label(), "Java file, not a mobile phone game");
    assert!(!skipped("protein.pdb").is_palm_data());
}

#[test]
fn discovery_explains_every_phone_and_palm_file_in_words() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("roms");
    library(&root);
    let report = discover_source(&root).unwrap();
    let says = |name: &str| {
        report
            .items
            .iter()
            .find(|item| item.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name} is missing"))
            .explanation
            .clone()
    };
    assert_eq!(
        says("s40v3.jar"),
        "Java mobile phone game: Snake Deluxe, version 1.2, by Example Games."
    );
    assert!(says("s40v3.jad").contains("s40v3.jar"));
    assert!(says("lonely.jad").contains("the game itself is missing"));
    assert!(says("tool.jar").contains("ordinary Java program"));
    assert_eq!(says("golf.prc"), "Palm OS program: MiniGolf.");
    assert!(says("levels.pdb").contains("no game found"));
    assert!(says("protein.pdb").contains("Not a Palm OS file"));
}
