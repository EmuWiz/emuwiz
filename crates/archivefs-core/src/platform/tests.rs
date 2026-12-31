//! Table-driven tests for the platform registry and detector.
//!
//! Every test in here is offline and, apart from the explicitly named
//! temp-tree tests, touches no filesystem at all.

use super::detect::*;
use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn validated_spectrum_tap_recovers_platform_without_a_dat_match() {
    let tree = TempTree::new("spectrum-tap-recovery");
    // One standard ZX data block: flag, payload, XOR checksum.
    let mut tape = vec![16, 0, 0xff];
    tape.extend([0; 14]);
    tape.push(0xff);
    let path = tree.file("Games/title.tap", &tape);
    let report =
        detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("ZX Spectrum"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);
    assert_eq!(report.deciding_source, Some(DetectionSource::Signature));
    assert_eq!(
        crate::detect_platform_with_details(&path, tree.path())
            .expect("validated tape has a platform")
            .provenance,
        crate::PlatformProvenance::HeaderIdentity
    );

    *tape.last_mut().unwrap() = 0;
    let misleading = tree.file("Games/bad.tap", &tape);
    let bad = detect_platform_report(
        &DetectionRequest::new(&misleading, tree.path()).inspecting_content(),
    );
    assert_ne!(bad.platform, Some("ZX Spectrum"));

    let other_only = tree.file("Games/other.tap", &[2, 0, 0, 0]);
    let other = detect_platform_report(
        &DetectionRequest::new(&other_only, tree.path()).inspecting_content(),
    );
    assert_ne!(other.platform, Some("ZX Spectrum"));
    assert!(!other.evidence.iter().any(|evidence| {
        evidence.platform == "ZX Spectrum" && evidence.source == DetectionSource::Signature
    }));
}

#[test]
fn amiga_model_source_folders_resolve_without_dat_evidence() {
    for folder in ["amiga600", "amiga1200"] {
        let path = PathBuf::from(format!("/roms/{folder}/custom-boot.adf"));
        let report = detect_platform_report(&DetectionRequest::new(&path, Path::new(ROOT)));
        assert_eq!(report.platform, Some("Amiga"));
        assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
        assert_eq!(report.confidence, DetectionConfidence::Probable);
    }
}

#[test]
fn observed_classic_source_folders_identify_zipped_media_without_dat_claims() {
    for (folder, platform) in [
        ("markiii", "MasterSystem"),
        ("sega32", "Sega 32X"),
        ("Commodore - Commodore 64", "Commodore 64"),
    ] {
        let path = PathBuf::from(format!("/roms/{folder}/game.zip"));
        let report = detect_platform_report(&DetectionRequest::new(&path, Path::new(ROOT)));
        assert_eq!(report.platform, Some(platform));
        assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
        assert_eq!(report.confidence, DetectionConfidence::Probable);
    }
}

#[test]
fn amiga_dos_prefix_on_corrupt_adf_is_not_platform_proof() {
    let tree = TempTree::new("amiga-corrupt-adf");
    let path = tree.file("Games/bad.adf", b"DOS\x00not-a-floppy");
    let report =
        detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());
    assert_ne!(report.platform, Some("Amiga"));
    assert!(!report.evidence.iter().any(|evidence| {
        evidence.platform == "Amiga" && evidence.source == DetectionSource::Signature
    }));
}

#[test]
fn spectrum_snapshot_requires_valid_structure_and_shared_tzx_stays_ambiguous() {
    let tree = TempTree::new("spectrum-snapshot-recovery");
    let mut sna = vec![0u8; 49_179];
    sna[23] = 0xff;
    sna[24] = 0x5f;
    let valid = tree.file("Games/title.sna", &sna);
    let report =
        detect_platform_report(&DetectionRequest::new(&valid, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("ZX Spectrum"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);

    let invalid = tree.file("Games/bad.sna", &[0u8; 32]);
    let bad =
        detect_platform_report(&DetectionRequest::new(&invalid, tree.path()).inspecting_content());
    assert_ne!(bad.platform, Some("ZX Spectrum"));

    let tzx = tree.file("Games/shared.tzx", b"ZXTape!\x1a\x01\x14");
    let shared =
        detect_platform_report(&DetectionRequest::new(&tzx, tree.path()).inspecting_content());
    assert_eq!(shared.confidence, DetectionConfidence::Ambiguous);

    let mut tiny_z80 = vec![0u8; 30];
    tiny_z80[6] = 1; // v1 PC
    tiny_z80[12] = 0x20; // compressed RAM
    tiny_z80.extend([0, 0xed, 0xed, 0]);
    let tiny = tree.file("Games/tiny.z80", &tiny_z80);
    let tiny_report =
        detect_platform_report(&DetectionRequest::new(&tiny, tree.path()).inspecting_content());
    assert!(!tiny_report.evidence.iter().any(|evidence| {
        evidence.platform == "ZX Spectrum" && evidence.source == DetectionSource::Signature
    }));

    let mut compressed = tiny_z80[..30].to_vec();
    for _ in 0..192 {
        compressed.extend([0xed, 0xed, 255, 0]);
    }
    compressed.extend([0xed, 0xed, 192, 0]);
    compressed.extend([0, 0xed, 0xed, 0]);
    let complete = tree.file("Games/complete.z80", &compressed);
    let complete_report =
        detect_platform_report(&DetectionRequest::new(&complete, tree.path()).inspecting_content());
    assert_eq!(complete_report.confidence, DetectionConfidence::Confirmed);
    assert_eq!(complete_report.platform, Some("ZX Spectrum"));
}

const ROOT: &str = "/roms";

/// Opt-in, read-only sample of a real collection. Kept bounded so it can be
/// rerun after catalogue changes without opening an entire library.
#[test]
#[ignore]
fn sample_classic_collection_platform_recovery() {
    let root = PathBuf::from(std::env::var("EMUWIZ_CLASSIC_SAMPLE_ROOT").expect("sample root"));
    let mut paths: Vec<_> = fs::read_dir(root.join("Games"))
        .expect("Games directory")
        .take(100_000)
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .collect();
    paths.sort();
    for extension in ["tap", "tzx", "z80", "scl", "trd", "sna"] {
        let sample: Vec<_> = paths
            .iter()
            .filter(|path| path.extension().is_some_and(|value| value == extension))
            .take(100)
            .collect();
        let mut before_unknown = 0;
        let mut after_unknown = 0;
        let mut recognised = 0;
        for path in &sample {
            let before = detect_platform_report(&DetectionRequest::new(path, &root));
            // The old scan path already used disk-format structural checks,
            // so only tape/snapshot results are compared with this baseline.
            let after =
                detect_platform_report(&DetectionRequest::new(path, &root).inspecting_content());
            before_unknown += usize::from(before.platform.is_none());
            after_unknown += usize::from(after.platform.is_none());
            recognised += usize::from(after.platform == Some("ZX Spectrum"));
        }
        eprintln!(
            "{extension}: sampled={} extension-only-unknown={before_unknown} after-unknown={after_unknown} spectrum-recognised={recognised}",
            sample.len()
        );
    }
}

#[test]
fn ps4_is_a_conservative_canonical_platform_distinct_from_ps3() {
    let ps4 = platform_by_id("PS4").expect("PS4 registry entry");
    assert_eq!(ps4.display_name, "Sony PlayStation 4");
    assert_ne!(ps4.id, "PS3");
    assert_eq!(
        platform_for_folder_name("PlayStation 4").map(|p| p.id),
        Some("PS4")
    );

    let package = detect_platform_report(&DetectionRequest::new(
        Path::new("/roms/ps4/CUSA00000.pkg"),
        Path::new(ROOT),
    ));
    assert_eq!(package.platform, Some("PS4"));
    assert!(!ps4.can_be_confirmed_by_signature());
}

/// A throwaway directory. Real trees are needed to prove the bounded reads and
/// the read-only guarantee; nothing outside one is ever written.
struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "archivefs-platform-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("temp tree");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn file(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("fixture");
        }
        fs::write(&path, contents).expect("fixture");
        path
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Detection from path text alone - no content reads.
fn detect(path: &str) -> PlatformDetectionReport {
    detect_platform_report(&DetectionRequest::new(Path::new(path), Path::new(ROOT)))
}

/// The platform a folder name resolves to, via a file placed inside it.
fn platform_for_folder(folder: &str) -> Option<&'static str> {
    detect(&format!("{ROOT}/{folder}/game.rom")).platform
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&current) else {
            continue;
        };
        for entry in read_dir.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                stack.push(path.clone());
            }
            entries.insert(
                path.to_string_lossy().into_owned(),
                format!(
                    "{:?}|{}|{:?}",
                    metadata.file_type(),
                    metadata.len(),
                    metadata.modified().ok()
                ),
            );
        }
    }
    entries
}

// --- 1. Every requested platform and its common folder aliases ------------

/// Test 1
#[test]
fn every_platform_the_milestone_requested_is_in_the_registry() {
    // The exact list from the milestone, by canonical identifier.
    for id in [
        "ZX Spectrum",
        "BBC Micro",
        "Acorn Electron",
        "Amstrad CPC",
        "Amiga",
        "AmigaCD32",
        "Commodore 64",
        "Commodore 128",
        "VIC-20",
        "Atari 8-bit",
        "AtariST",
        "Atari Jaguar",
        "Atari Lynx",
        "MegaDrive",
        "Sega CD",
        "Sega 32X",
        "MasterSystem",
        "GameGear",
        "Philips CD-i",
        "NeoGeo",
        "Neo Geo CD",
        "MSX",
        "MSX2",
        "PC Engine",
        "TurboGrafx-16",
        "PC Engine CD",
        "ColecoVision",
        "Intellivision",
        "Vectrex",
        "DOS",
        "ScummVM",
        "Sharp X68000",
        "FM Towns",
        "PC-98",
        "Apple II",
        "Macintosh",
        "Acorn Archimedes",
        "3DO",
        "Commodore CDTV",
    ] {
        let platform = platform_by_id(id).unwrap_or_else(|| panic!("{id} is missing"));
        assert!(
            !platform.display_name.is_empty(),
            "{id} has no display name"
        );
        assert!(
            platform.explanation.len() > 40,
            "{id} needs a real explanation of what evidence exists for it"
        );
        assert!(
            !platform.folder_aliases.is_empty(),
            "{id} has no folder alias, so nothing could ever detect it"
        );
    }
}

/// Test 2
#[test]
fn the_folder_aliases_the_milestone_listed_all_resolve() {
    let cases: &[(&str, &str)] = &[
        ("spectrum", "ZX Spectrum"),
        ("zx-spectrum", "ZX Spectrum"),
        ("zx_spectrum", "ZX Spectrum"),
        ("zxspectrum", "ZX Spectrum"),
        ("speccy", "ZX Spectrum"),
        ("bbc", "BBC Micro"),
        ("bbcmicro", "BBC Micro"),
        ("bbc-micro", "BBC Micro"),
        ("bbc model b", "BBC Micro"),
        ("electron", "Acorn Electron"),
        ("acorn-electron", "Acorn Electron"),
        ("cd32", "AmigaCD32"),
        ("amiga-cd32", "AmigaCD32"),
        ("amigacd32", "AmigaCD32"),
        ("megacd", "Sega CD"),
        ("mega-cd", "Sega CD"),
        ("sega-cd", "Sega CD"),
        ("segacd", "Sega CD"),
        ("amstrad", "Amstrad CPC"),
        ("amstrad-cpc", "Amstrad CPC"),
        ("cpc", "Amstrad CPC"),
        ("cdi", "Philips CD-i"),
        ("cd-i", "Philips CD-i"),
        ("philips-cdi", "Philips CD-i"),
        ("philips cd-i", "Philips CD-i"),
    ];
    for (folder, expected) in cases {
        assert_eq!(
            platform_for_folder(folder),
            Some(*expected),
            "folder `{folder}` should resolve to {expected}"
        );
    }
}

/// Test 3
#[test]
fn case_punctuation_spaces_underscores_and_hyphens_all_fold_together() {
    for spelling in [
        "ZX Spectrum",
        "zx spectrum",
        "ZX-SPECTRUM",
        "Zx_Spectrum",
        "zx.spectrum",
        "  zx   spectrum  ",
        "ZXSpectrum",
    ] {
        assert_eq!(
            platform_for_folder(spelling),
            Some("ZX Spectrum"),
            "`{spelling}` should normalise to the same alias"
        );
    }
}

/// The Commodore CDTV under the names people give its folder, with and
/// without the maker's name, and as the collection name that a file-name
/// length limit cut short.
#[test]
fn a_commodore_cdtv_folder_is_recognised_under_its_usual_names() {
    for folder in [
        "CDTV",
        "cdtv",
        "Commodore CDTV",
        "Commodore - CDTV",
        "commodore_cdtv",
        "Amiga CDTV",
        "Commodore Amiga CDTV",
        "commodore-cdtv-champion-collection",
        "commodore-cdtv-champion-collectio",
    ] {
        assert_eq!(
            platform_for_folder_name(folder).map(|platform| platform.id),
            Some("Commodore CDTV"),
            "`{folder}` names the Commodore CDTV"
        );
    }
    // The Amiga computer and the CD32 are other machines, and a longer name
    // is not this one.
    for folder in ["amiga-cd", "cd32", "amiga", "cdtv-and-cd32"] {
        assert_ne!(
            platform_for_folder_name(folder).map(|platform| platform.id),
            Some("Commodore CDTV"),
            "`{folder}` is not the Commodore CDTV"
        );
    }
}

// --- 3. Exact component matching, never substring -------------------------

/// Test 4
#[test]
fn an_alias_never_matches_a_substring_of_a_longer_folder_name() {
    // Every one of these folders exists in a real library and contains the
    // text of a shorter alias. None may match it.
    for folder in [
        "zx-spectrum-next",
        "segacd32",
        "amiga-cd",
        "atari-jaguar-cd",
        "amstrad-pcw",
        "neo-geo-x",
        "intellivision-amico",
        "apple-lisa",
        "apple-pippin",
        "colecoadam",
        "sharp-zaurus",
        "philips-vg-5000",
    ] {
        assert_eq!(
            platform_for_folder(folder),
            None,
            "`{folder}` is different hardware and must not match a shorter alias"
        );
    }
}

/// Test 5
#[test]
fn a_broad_alias_never_matches_an_unrelated_path_or_a_filename() {
    // The four aliases the milestone singled out as dangerous.
    for path in [
        "/roms/my bbc recordings/thing.rom",
        "/roms/cpcs-collection/thing.rom",
        "/roms/mac and cheese/thing.rom",
        "/roms/dos-not-a-platform-really/thing.rom",
    ] {
        let report =
            detect_platform_report(&DetectionRequest::new(Path::new(path), Path::new(ROOT)));
        assert!(
            !matches!(report.deciding_source, Some(DetectionSource::FolderAlias)),
            "`{path}` matched a folder alias by substring accident"
        );
    }
    // A file *named* after a platform is not in a platform folder.
    assert_eq!(detect("/roms/unsorted/bbc.rom").platform, None);
    assert_eq!(detect("/roms/unsorted/dos.zip").platform, None);
}

/// Test 6
#[test]
fn nothing_above_the_configured_source_root_participates() {
    let report = detect_platform_report(&DetectionRequest::new(
        Path::new("/roms/megadrive/unsorted/game.rom"),
        Path::new("/roms/megadrive/unsorted"),
    ));
    assert_eq!(
        report.platform, None,
        "a platform folder above the source root must not leak into detection"
    );
}

// --- 4. Existing systems unchanged ---------------------------------------

/// Test 7
#[test]
fn every_previously_supported_platform_and_alias_still_resolves() {
    // The complete alias set this build shipped before the registry existed.
    let cases: &[(&str, &str)] = &[
        ("msx", "MSX"),
        ("msx1", "MSX"),
        ("msx2", "MSX2"),
        ("msx-turbo", "MSX turboR"),
        ("msxturbo", "MSX turboR"),
        ("msxturbor", "MSX turboR"),
        ("MSX turbo R", "MSX turboR"),
        ("neogeo", "NeoGeo"),
        ("neogeoaes", "NeoGeo"),
        ("neogeomvs", "NeoGeo"),
        ("neogeo64", "NeoGeo64"),
        ("ngage", "NGage"),
        ("intellivision", "Intellivision"),
        ("amiga", "Amiga"),
        ("commodoreamiga", "Amiga"),
        ("atarist", "AtariST"),
        ("atari2600", "Atari2600"),
        ("a2600", "Atari2600"),
        ("atarivcs", "Atari2600"),
        ("atari5200", "Atari5200"),
        ("atari7800", "Atari7800"),
        ("nes", "NES"),
        ("famicom", "NES"),
        ("snes", "SNES"),
        ("superfamicom", "SNES"),
        ("n64", "N64"),
        ("gamecube", "GameCube"),
        ("gcn", "GameCube"),
        ("gc", "GameCube"),
        ("ngc", "GameCube"),
        ("wii", "Wii"),
        ("wiiu", "WiiU"),
        ("switch", "Switch"),
        ("megadrive", "MegaDrive"),
        ("genesis", "MegaDrive"),
        ("smd", "MegaDrive"),
        ("mastersystem", "MasterSystem"),
        ("sms", "MasterSystem"),
        ("gamegear", "GameGear"),
        ("saturn", "Saturn"),
        ("dreamcast", "Dreamcast"),
        ("psx", "PSX"),
        ("ps1", "PSX"),
        ("playstation", "PSX"),
        ("ps2", "PS2"),
        ("ps3", "PS3"),
        ("psp", "PSP"),
        ("xbox", "Xbox"),
        ("xbox360", "Xbox360"),
        ("x360", "Xbox360"),
        ("arcade", "Arcade"),
        ("mame", "Arcade"),
        ("fbneo", "Arcade"),
        ("dos", "DOS"),
        ("msdos", "DOS"),
        ("scummvm", "ScummVM"),
        ("archimedes", "Acorn Archimedes"),
        ("riscos", "Acorn Archimedes"),
        ("pc", "PC"),
        ("windows", "PC"),
        ("gameboy", "Game Boy"),
        ("gb", "Game Boy"),
        ("gbc", "Game Boy Color"),
        ("gba", "Game Boy Advance"),
        ("nds", "Nintendo DS"),
        ("ds", "Nintendo DS"),
        ("c64", "Commodore 64"),
        ("zxs", "ZX Spectrum"),
        ("32x", "Sega 32X"),
        ("pcengine", "PC Engine"),
        ("turbografx16", "TurboGrafx-16"),
        ("tg16", "TurboGrafx-16"),
        ("lynx", "Atari Lynx"),
        ("jaguar", "Atari Jaguar"),
        ("ngp", "Neo Geo Pocket"),
        ("ngpc", "Neo Geo Pocket Color"),
        ("wonderswan", "WonderSwan"),
        ("wsc", "WonderSwan Color"),
        ("3do", "3DO"),
        ("vita", "PlayStation Vita"),
        ("colecovision", "ColecoVision"),
        ("coleco", "ColecoVision"),
        ("vectrex", "Vectrex"),
        ("virtualboy", "Virtual Boy"),
        ("vb", "Virtual Boy"),
        ("nintendo3ds", "Nintendo 3DS"),
        ("x68000", "Sharp X68000"),
        ("x68k", "Sharp X68000"),
        ("pc8801", "NEC PC-8801"),
        ("pc9801", "NEC PC-9801"),
        ("pcenginecd", "PC Engine CD"),
        ("tgcd", "PC Engine CD"),
        ("cdrom2", "PC Engine CD"),
        ("supercdrom2", "PC Engine CD"),
        ("turboduo", "PC Engine CD"),
        ("c128", "Commodore 128"),
        ("vic20", "VIC-20"),
        // libretro-database directory spellings.
        ("nintendonintendoentertainmentsystem", "NES"),
        ("segamegacdsegacd", "Sega CD"),
        ("snkneogeopocket", "Neo Geo Pocket"),
        ("bandaiwonderswancolor", "WonderSwan Color"),
        ("gcevectrex", "Vectrex"),
        ("microsoftmsx2", "MSX2"),
        ("atarilynxlynx", "Atari Lynx"),
        ("necpcengineturbografx16", "PC Engine"),
    ];
    for (alias, expected) in cases {
        assert_eq!(
            platform_for_folder(alias),
            Some(*expected),
            "previously supported alias `{alias}` regressed"
        );
    }
}

/// Test 8
#[test]
fn no_alias_is_claimed_by_two_platforms() {
    let mut owner: BTreeMap<&str, &str> = BTreeMap::new();
    for platform in PLATFORMS {
        for alias in platform.folder_aliases {
            if let Some(existing) = owner.insert(alias, platform.id) {
                panic!(
                    "alias `{alias}` is claimed by both `{existing}` and `{}`",
                    platform.id
                );
            }
        }
    }
    assert!(
        owner.len() > 300,
        "the registry lost aliases: {}",
        owner.len()
    );
}

/// Test 9
#[test]
fn every_alias_is_already_normalised_so_lookup_can_be_an_exact_match() {
    for platform in PLATFORMS {
        for alias in platform.folder_aliases {
            assert_eq!(
                &normalize_alias(alias),
                alias,
                "alias `{alias}` on {} is not stored normalised",
                platform.id
            );
        }
    }
}

/// Test 10
#[test]
fn canonical_identifiers_are_unique_and_stable() {
    let ids = canonical_ids();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        ids, sorted,
        "canonical identifiers must be sorted and unique"
    );
    assert_eq!(
        ids.len(),
        PLATFORMS.len(),
        "two platforms share an identifier"
    );
}

// --- 5, 6. Inheritance and manual assignment ------------------------------

/// Test 11
#[test]
fn a_trusted_parent_platform_is_inherited_by_a_child_resource_file() {
    let path = Path::new("/roms/unsorted/laurabow2/RESOURCE.GEN");
    let report = detect_platform_report(
        &DetectionRequest::new(path, Path::new(ROOT)).with_trusted_platform(Some("ScummVM")),
    );
    assert_eq!(report.platform, Some("ScummVM"));
    assert_eq!(
        report.deciding_source,
        Some(DetectionSource::TrustedMetadata)
    );
}

/// Test 12
#[test]
fn a_weak_extension_never_replaces_a_trusted_parent_platform() {
    // `.bin` would otherwise pull in dozens of candidates.
    let report = detect_platform_report(
        &DetectionRequest::new(Path::new("/roms/unsorted/game/DATA.BIN"), Path::new(ROOT))
            .with_trusted_platform(Some("ScummVM")),
    );
    assert_eq!(report.platform, Some("ScummVM"));
    assert!(
        report
            .evidence
            .iter()
            .any(|item| item.source == DetectionSource::SharedExtension),
        "the weaker evidence should still be recorded for display"
    );
    assert_eq!(
        report.deciding_source,
        Some(DetectionSource::TrustedMetadata),
        "a shared extension must never outrank trusted parent metadata"
    );
}

/// Test 13
#[test]
fn a_manual_assignment_always_wins_and_is_labelled_as_manual() {
    // Every competing signal at once: a contradicting folder, a strong
    // extension for another platform, and trusted metadata.
    let report = detect_platform_report(
        &DetectionRequest::new(Path::new("/roms/megadrive/game.sfc"), Path::new(ROOT))
            .with_trusted_platform(Some("MegaDrive"))
            .with_manual_platform(Some("ZX Spectrum")),
    );
    assert_eq!(report.platform, Some("ZX Spectrum"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);
    assert!(report.manually_assigned);
    assert!(
        !report.requires_confirmation,
        "a person already confirmed this one"
    );
    assert_eq!(
        report.deciding_source,
        Some(DetectionSource::ExplicitAssignment)
    );
}

/// Test 14
#[test]
fn a_manual_assignment_is_accepted_under_any_spelling_but_stored_canonically() {
    for spelling in ["zx-spectrum", "ZX Spectrum", "speccy", "zxspectrum"] {
        let report = detect_platform_report(
            &DetectionRequest::new(Path::new("/roms/unsorted/game.bin"), Path::new(ROOT))
                .with_manual_platform(Some(spelling)),
        );
        assert_eq!(
            report.platform,
            Some("ZX Spectrum"),
            "`{spelling}` should resolve to the canonical identifier"
        );
    }
}

/// Test 15
#[test]
fn an_unrecognised_manual_hint_is_refused_rather_than_invented() {
    let report = detect_platform_report(
        &DetectionRequest::new(Path::new("/roms/unsorted/game.bin"), Path::new(ROOT))
            .with_manual_platform(Some("Nintendo Playstation 5")),
    );
    assert!(
        !report.manually_assigned,
        "a hint the registry does not know must not become a platform"
    );
}

// --- 7, 8, 9, 10. Extension ranking, ambiguity and unknown ----------------

/// Test 16
#[test]
fn every_shared_extension_stays_ambiguous_on_its_own() {
    for extension in SHARED_EXTENSIONS {
        let report = detect(&format!("{ROOT}/unsorted/game.{extension}"));
        assert_eq!(
            report.platform, None,
            "`.{extension}` selected a platform on its own"
        );
        assert!(
            matches!(
                report.confidence,
                DetectionConfidence::Ambiguous | DetectionConfidence::Unknown
            ),
            "`.{extension}` should never be Probable or Confirmed alone"
        );
        assert!(report.requires_confirmation);
    }
}

/// Test 17
#[test]
fn a_bin_file_is_never_assumed_to_be_mega_drive() {
    let report = detect(&format!("{ROOT}/unsorted/game.bin"));
    assert_ne!(report.platform, Some("MegaDrive"));
    assert!(
        report
            .candidates
            .iter()
            .any(|candidate| candidate.platform == "MegaDrive"),
        "Mega Drive should be offered as one candidate among many"
    );
    assert!(
        report.candidates.len() > 5,
        "a `.bin` has many possible homes"
    );
}

/// Test 18
#[test]
fn an_iso_file_is_never_assumed_to_be_playstation() {
    let report = detect(&format!("{ROOT}/unsorted/game.iso"));
    assert_ne!(report.platform, Some("PSX"));
    let names: Vec<&str> = report
        .candidates
        .iter()
        .map(|candidate| candidate.platform)
        .collect();
    // Exactly the ambiguity the milestone's example names.
    for expected in ["Sega CD", "PSX", "PC Engine CD", "Philips CD-i"] {
        assert!(
            names.contains(&expected),
            "{expected} should be a candidate"
        );
    }
}

/// Test 19
#[test]
fn a_dsk_file_stays_ambiguous_across_every_system_that_uses_one() {
    let report = detect(&format!("{ROOT}/unsorted/game.dsk"));
    assert_eq!(report.platform, None);
    let names: Vec<&str> = report
        .candidates
        .iter()
        .map(|candidate| candidate.platform)
        .collect();
    for expected in [
        "Amstrad CPC",
        "BBC Micro",
        "Acorn Electron",
        "AtariST",
        "Apple II",
        "PC-98",
    ] {
        assert!(names.contains(&expected), "{expected} uses `.dsk` too");
    }
}

/// Test 20
#[test]
fn a_tap_file_stays_ambiguous_between_the_tape_systems() {
    let names: Vec<&str> = detect(&format!("{ROOT}/unsorted/game.tap"))
        .candidates
        .iter()
        .map(|candidate| candidate.platform)
        .collect();
    assert!(names.contains(&"ZX Spectrum"));
    assert!(names.contains(&"Commodore 64"));
}

#[test]
fn valid_commodore_tap_header_disambiguates_the_shared_tap_extension() {
    let tree = TempTree::new("commodore-tap-structure");
    let mut tap = Vec::from(&b"C64-TAPE-RAW"[..]);
    tap.extend([2, 0, 0, 0]);
    tap.extend(1_u32.to_le_bytes());
    tap.push(0xaa);
    let c64 = tree.file("unsorted/c64.tap", &tap);
    let c64_report =
        detect_platform_report(&DetectionRequest::new(&c64, tree.path()).inspecting_content());
    assert_eq!(c64_report.platform, Some("Commodore 64"));
    assert_eq!(c64_report.confidence, DetectionConfidence::Confirmed);

    tap[13] = 1;
    let vic20 = tree.file("unsorted/vic20.tap", &tap);
    let vic20_report =
        detect_platform_report(&DetectionRequest::new(&vic20, tree.path()).inspecting_content());
    assert_eq!(vic20_report.platform, Some("VIC-20"));
    assert_eq!(vic20_report.confidence, DetectionConfidence::Confirmed);
}

/// Test 21
#[test]
fn a_zip_file_never_identifies_a_platform_by_itself() {
    let report = detect(&format!("{ROOT}/unsorted/game.zip"));
    assert_eq!(report.platform, None);
    assert!(
        report.candidates.len() > 10,
        "`.zip` is a container, not a platform"
    );
}

#[test]
fn sis_is_weak_n_gage_evidence_but_n_gage_extension_remains_strong() {
    let sis = detect("/roms/unsorted/game.sis");
    assert_eq!(sis.platform, None);
    assert_eq!(sis.deciding_source, Some(DetectionSource::SharedExtension));
    assert!(
        sis.evidence
            .iter()
            .any(|e| { e.platform == "NGage" && e.source == DetectionSource::SharedExtension })
    );
    assert!(sis.requires_confirmation);

    let n_gage = detect("/roms/unsorted/game.n-gage");
    assert_eq!(n_gage.platform, Some("NGage"));
    assert_eq!(
        n_gage.deciding_source,
        Some(DetectionSource::StrongExtension)
    );
    assert_eq!(n_gage.confidence, DetectionConfidence::Probable);

    let contextual_sis = detect("/roms/ngage/game.sis");
    assert_eq!(contextual_sis.platform, Some("NGage"));
    assert_eq!(
        contextual_sis.deciding_source,
        Some(DetectionSource::FolderAlias)
    );
}

/// Test 22
#[test]
fn a_strong_extension_carries_a_detection_on_its_own() {
    for (extension, expected) in [
        ("sfc", "SNES"),
        ("z64", "N64"),
        ("gba", "Game Boy Advance"),
        ("col", "ColecoVision"),
        ("vec", "Vectrex"),
        ("a26", "Atari2600"),
        ("a52", "Atari5200"),
        ("a78", "Atari7800"),
        ("atr", "Atari 8-bit"),
        ("atx", "Atari 8-bit"),
        ("xfd", "Atari 8-bit"),
        ("woz", "Apple II"),
        ("j64", "Atari Jaguar"),
        ("jag", "Atari Jaguar"),
        ("lnx", "Atari Lynx"),
        ("lyx", "Atari Lynx"),
        ("stx", "AtariST"),
    ] {
        let report = detect(&format!("{ROOT}/unsorted/game.{extension}"));
        assert_eq!(
            report.platform,
            Some(expected),
            "`.{extension}` should identify {expected}"
        );
        assert_eq!(
            report.confidence,
            DetectionConfidence::Probable,
            "an extension is good evidence but not proof"
        );
    }
}

#[test]
fn apple_and_macintosh_strong_extensions_are_registry_candidates() {
    for (extension, expected) in [
        ("do", "Apple II"),
        ("po", "Apple II"),
        ("woz", "Apple II"),
        ("2mg", "Apple II"),
        ("nib", "Apple II"),
        ("hfv", "Macintosh"),
        ("dc42", "Macintosh"),
        ("sit", "Macintosh"),
    ] {
        let report = detect(&format!("{ROOT}/unsorted/game.{extension}"));
        assert_eq!(report.platform, Some(expected), ".{extension}");
        assert_eq!(
            report.deciding_source,
            Some(DetectionSource::StrongExtension)
        );
        assert_eq!(report.confidence, DetectionConfidence::Probable);
    }
}

#[test]
fn apple_and_macintosh_conflicting_folder_evidence_keeps_folder_precedence() {
    for (folder, extension, expected, conflict) in [
        ("macintosh", "woz", "Macintosh", "Apple II"),
        ("apple2", "dc42", "Apple II", "Macintosh"),
    ] {
        let report = detect(&format!("{ROOT}/{folder}/game.{extension}"));
        assert_eq!(report.platform, Some(expected));
        assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
        assert!(
            report
                .evidence
                .iter()
                .any(|e| e.source == DetectionSource::StrongExtension && e.platform == conflict)
        );
    }
}

#[test]
fn shared_extensions_and_unsupported_apple_aliases_fail_closed() {
    for (extension, forbidden) in [
        ("dsk", "Apple II"),
        ("dsk", "Macintosh"),
        ("img", "Apple II"),
        ("img", "Macintosh"),
        ("bin", "Macintosh"),
        ("iso", "Macintosh"),
    ] {
        let report = detect(&format!("{ROOT}/unsorted/game.{extension}"));
        assert_ne!(report.platform, Some(forbidden));
    }
    for alias in ["apple-lisa", "apple-pippin"] {
        assert_eq!(
            platform_for_folder(alias),
            None,
            "{alias} must stay unsupported"
        );
    }
}

#[test]
fn commodore_1571_and_1581_extensions_resolve_to_c128() {
    for extension in ["d71", "d81"] {
        let report = detect(&format!("{ROOT}/unsorted/game.{extension}"));
        assert_eq!(report.platform, Some("Commodore 128"), ".{extension}");
        assert_eq!(report.confidence, DetectionConfidence::Probable);
    }
}

#[test]
fn c128_folder_precedence_keeps_d64_and_g64_on_c128() {
    for extension in ["d64", "g64"] {
        let report = detect(&format!("{ROOT}/c128/game.{extension}"));
        assert_eq!(report.platform, Some("Commodore 128"), ".{extension}");
        assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
    }
}

#[test]
fn d81_in_c64_folder_surfaces_the_conflicting_c128_extension_evidence() {
    let report = detect(&format!("{ROOT}/c64/game.d81"));
    assert_eq!(report.platform, Some("Commodore 64"));
    assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
    assert!(report.evidence.iter().any(|e| {
        e.source == DetectionSource::StrongExtension && e.platform == "Commodore 128"
    }));
    assert!(
        report
            .candidates
            .iter()
            .any(|candidate| candidate.platform == "Commodore 128")
    );
}

/// Test 23
#[test]
fn a_folder_alias_defeats_a_contradicting_weak_extension() {
    let report = detect(&format!("{ROOT}/zx-spectrum/game.bin"));
    assert_eq!(report.platform, Some("ZX Spectrum"));
    assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
}

/// Test 24
#[test]
fn two_genuinely_different_platforms_sharing_evidence_return_ambiguous() {
    // `TMR SEGA` is the 8-bit Sega ROM header, shared by the Master System and
    // the Game Gear. They are different machines, so a header-only match must
    // not choose one.
    let tree = TempTree::new("ambiguous-signature");
    let mut rom = vec![0_u8; 0x8000];
    rom[0x7ff0..0x7ff8].copy_from_slice(b"TMR SEGA");
    let target = tree.file("unsorted/mystery.rom", &rom);
    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(report.confidence, DetectionConfidence::Ambiguous);
    assert_eq!(report.platform, None);
    let reason = report
        .ambiguity_reason
        .expect("ambiguity must be explained");
    assert!(
        reason.contains("MasterSystem") && reason.contains("GameGear"),
        "both machines must be named: {reason}"
    );
}

/// Test 24b
#[test]
fn equivalent_identifiers_sharing_evidence_resolve_deterministically() {
    // `.pce` is strong for both `PC Engine` and `TurboGrafx-16`, which are one
    // console under two stored identifiers. That is a naming difference, not a
    // real ambiguity, so it must resolve rather than block - deterministically,
    // and with both identifiers still visible in the evidence.
    let report = detect(&format!("{ROOT}/unsorted/game.pce"));
    assert_eq!(report.platform, Some("PC Engine"));
    assert_eq!(report.confidence, DetectionConfidence::Probable);
    let pointed: Vec<&str> = report.evidence.iter().map(|item| item.platform).collect();
    assert!(pointed.contains(&"PC Engine") && pointed.contains(&"TurboGrafx-16"));
    for _ in 0..8 {
        assert_eq!(
            detect(&format!("{ROOT}/unsorted/game.pce")).platform,
            Some("PC Engine"),
            "the choice between equivalent identifiers must be stable"
        );
    }
}

/// Test 25
#[test]
fn unknown_remains_a_valid_result_with_a_stated_reason() {
    let report = detect(&format!("{ROOT}/unsorted/notes.txt"));
    assert_eq!(report.confidence, DetectionConfidence::Unknown);
    assert_eq!(report.platform, None);
    assert!(report.candidates.is_empty());
    assert!(
        report
            .ambiguity_reason
            .as_deref()
            .expect("unknown must say why")
            .contains("no folder, signature, layout or extension evidence"),
        "a person must be told why detection failed"
    );
    assert_eq!(report.summary(), "Platform unknown");
}

// --- 11, 12, 13, 14. ScummVM and Mega Drive ------------------------------

/// Test 26 - the exact reported misclassification.
#[test]
fn scummvm_resource_gen_is_never_classified_as_mega_drive() {
    let report = detect("/roms/scummvm/laurabow2/RESOURCE.GEN");
    assert_ne!(
        report.platform,
        Some("MegaDrive"),
        "this is the reported defect: a Sierra SCI resource file labelled as a Mega Drive ROM"
    );
    assert_eq!(report.platform, Some("ScummVM"));
    assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
}

/// Test 27
#[test]
fn a_gen_file_alone_is_not_a_mega_drive_rom() {
    // Without a folder saying otherwise, `.gen` is shared evidence at best.
    let report = detect("/roms/unsorted/RESOURCE.GEN");
    assert_ne!(report.platform, Some("MegaDrive"));
    assert!(
        crate::archive_kind(Path::new("/roms/unsorted/RESOURCE.GEN")).is_none(),
        "`.gen` must not be classified as a Mega Drive ROM from its extension"
    );
}

/// Test 28
#[test]
fn a_scummvm_child_resource_inherits_scummvm_rather_than_its_extension() {
    for name in [
        "RESOURCE.GEN",
        "RESOURCE.MAP",
        "RESOURCE.000",
        "RESOURCE.AUD",
        "DATA.BIN",
        "100.SCR",
    ] {
        let report = detect_platform_report(
            &DetectionRequest::new(
                Path::new(&format!("/roms/unsorted/laurabow2/{name}")),
                Path::new(ROOT),
            )
            .with_trusted_platform(Some("ScummVM")),
        );
        assert_eq!(
            report.platform,
            Some("ScummVM"),
            "`{name}` should keep its parent's ScummVM context"
        );
    }
}

/// Test 29
#[test]
fn a_scummvm_directory_layout_identifies_scummvm_from_its_files() {
    let tree = TempTree::new("scummvm-layout");
    // A real Sierra SCI game directory, in a folder whose name says nothing.
    let target = tree.file("unsorted/laurabow2/RESOURCE.GEN", b"not a rom");
    tree.file("unsorted/laurabow2/RESOURCE.MAP", b"map");
    tree.file("unsorted/laurabow2/RESOURCE.000", b"volume");

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(
        report.platform,
        Some("ScummVM"),
        "the directory layout alone should identify ScummVM: {:?}",
        report.evidence
    );
    assert_eq!(report.deciding_source, Some(DetectionSource::Layout));
}

/// A directory whose only DOS signal is a structurally verified
/// `dosbox.conf` (real `[autoexec]` section) identifies DOS from layout.
#[test]
fn a_verified_dosbox_conf_identifies_dos_from_layout() {
    let tree = TempTree::new("dosbox-verified");
    let target = tree.file("unsorted/keen/KEEN.EXE", b"MZ not really parsed here");
    tree.file(
        "unsorted/keen/dosbox.conf",
        b"[dosbox]\nmemsize=16\n[autoexec]\nmount c .\nc:\nkeen.exe\n",
    );

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(
        report.platform,
        Some("DOS"),
        "a verified dosbox.conf should identify DOS from layout: {:?}",
        report.evidence
    );
    assert_eq!(report.deciding_source, Some(DetectionSource::Layout));
}

/// A file merely *named* `dosbox.conf`, whose contents do not parse as a
/// DOSBox config, is no longer sufficient to identify DOS.
#[test]
fn a_filename_only_dosbox_conf_no_longer_identifies_dos() {
    let tree = TempTree::new("dosbox-name-only");
    let target = tree.file("unsorted/mystery/thing.dat", b"not an exe");
    tree.file(
        "unsorted/mystery/dosbox.conf",
        b"this file is called dosbox.conf but is just notes, no sections at all\n",
    );

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_ne!(
        report.platform,
        Some("DOS"),
        "a bare dosbox.conf filename must not identify DOS: {:?}",
        report.evidence
    );
    assert!(
        !report
            .evidence
            .iter()
            .any(|item| item.platform == "DOS" && item.source == DetectionSource::Layout)
    );
}

/// An empty `dosbox.conf` is likewise not evidence.
#[test]
fn an_empty_dosbox_conf_is_not_dos_layout_evidence() {
    let tree = TempTree::new("dosbox-empty");
    let target = tree.file("unsorted/g/g.dat", b"x");
    tree.file("unsorted/g/dosbox.conf", b"");

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_ne!(report.platform, Some("DOS"));
}

/// A `[dosbox]`-only config with no `[autoexec]` is not DOS layout evidence.
#[test]
fn a_dosbox_conf_without_autoexec_is_not_dos_layout_evidence() {
    let tree = TempTree::new("dosbox-no-autoexec");
    let target = tree.file("unsorted/g/g.dat", b"x");
    tree.file(
        "unsorted/g/dosbox.conf",
        b"[dosbox]\nmemsize=16\n[cpu]\ncycles=max\n",
    );

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_ne!(report.platform, Some("DOS"));
}

/// A DOS folder alias plus a verified `dosbox.conf`: the folder alias wins
/// the deciding tier, and DOS is the answer either way.
#[test]
fn a_dos_folder_alias_and_a_verified_dosbox_conf_agree_on_dos() {
    let tree = TempTree::new("dosbox-folder-and-config");
    let target = tree.file("dos/keen/KEEN.EXE", b"MZ");
    tree.file(
        "dos/keen/dosbox.conf",
        b"[autoexec]\nmount c .\nc:\nkeen.exe\n",
    );

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("DOS"));
}

/// Test 30
#[test]
fn a_real_mega_drive_rom_is_still_detected_from_its_cartridge_header() {
    let tree = TempTree::new("megadrive-header");
    // A Mega Drive header: `SEGA` at 0x100, in a folder that says nothing.
    let mut rom = vec![0_u8; 0x200];
    rom[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    let target = tree.file("unsorted/mystery.bin", &rom);

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("MegaDrive"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);
    assert_eq!(report.deciding_source, Some(DetectionSource::Signature));
}

/// Test 31
#[test]
fn a_mega_drive_rom_is_still_detected_from_its_folder_and_extension() {
    for path in [
        "/roms/genesis/Sonic (USA).md",
        "/roms/megadrive/Sonic (USA).bin",
        "/roms/sega-mega-drive/Sonic (USA).gen",
    ] {
        assert_eq!(
            detect(path).platform,
            Some("MegaDrive"),
            "{path} should still be recognised"
        );
    }
    // And `.smd` needs no corroboration at all.
    assert_eq!(
        crate::archive_kind(Path::new("/roms/unsorted/Sonic.smd")),
        Some(crate::ArchiveKind::MegaDriveRom)
    );
}

/// Test 32
#[test]
fn a_gen_file_inside_a_mega_drive_folder_is_still_a_mega_drive_rom() {
    assert_eq!(
        crate::archive_kind_in_root(Path::new("/roms/megadrive/Sonic.gen"), Path::new("/roms")),
        Some(crate::ArchiveKind::MegaDriveRom),
        "corroborated `.gen` must still work"
    );
    assert_eq!(
        crate::archive_kind_in_root(
            Path::new("/roms/scummvm/laurabow2/RESOURCE.GEN"),
            Path::new("/roms")
        ),
        None,
        "a ScummVM folder positively contradicts the Mega Drive reading"
    );
}

/// Test 33
#[test]
fn mega_cd_and_mega_drive_stay_separate_canonical_platforms() {
    assert_ne!(
        platform_by_id("Sega CD").map(|p| p.id),
        platform_by_id("MegaDrive").map(|p| p.id)
    );
    assert_eq!(platform_for_folder("megacd"), Some("Sega CD"));
    assert_eq!(platform_for_folder("megadrive"), Some("MegaDrive"));
    assert!(
        platform_by_id("Sega CD")
            .expect("registered")
            .conflicts_with
            .contains(&"MegaDrive"),
        "the two are confusable and should say so"
    );
}

/// Test 34
#[test]
fn a_mega_cd_image_is_identified_by_its_boot_signature_not_its_extension() {
    let tree = TempTree::new("megacd-header");
    let mut image = vec![0_u8; 0x40];
    image[0..14].copy_from_slice(b"SEGADISCSYSTEM");
    let target = tree.file("unsorted/disc.bin", &image);

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("Sega CD"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);
}

// --- 15-19. Platforms that must stay distinct ----------------------------

/// Test 35
#[test]
fn platform_pairs_the_milestone_named_stay_separate() {
    for (left, right) in [
        ("Amiga", "AmigaCD32"),
        ("BBC Micro", "Acorn Electron"),
        ("PC Engine", "PC Engine CD"),
        ("NeoGeo", "Neo Geo CD"),
        ("MegaDrive", "Sega CD"),
        ("MegaDrive", "Sega 32X"),
        ("MSX", "MSX2"),
        ("MSX", "MSX turboR"),
        ("MSX2", "MSX turboR"),
        ("Commodore 64", "Commodore 128"),
        ("Apple II", "Macintosh"),
        ("Amiga", "Commodore CDTV"),
    ] {
        assert!(platform_by_id(left).is_some(), "{left} missing");
        assert!(platform_by_id(right).is_some(), "{right} missing");
        assert_ne!(left, right);
        // Each must be reachable by its own folder alias, so a library can
        // actually separate them.
        let left_aliases = platform_by_id(left).expect("registered").folder_aliases;
        let right_aliases = platform_by_id(right).expect("registered").folder_aliases;
        assert!(
            left_aliases
                .iter()
                .all(|alias| !right_aliases.contains(alias)),
            "{left} and {right} share a folder alias"
        );
    }
}

/// Test 36
#[test]
fn philips_cd_i_is_identified_by_its_system_identifier_not_by_being_an_iso() {
    let tree = TempTree::new("cdi-header");
    // An ISO 9660 primary volume descriptor naming CD-RTOS as the system.
    let mut image = vec![0_u8; 0x8100];
    image[0x8001..0x8006].copy_from_slice(b"CD001");
    image[0x8008..0x8010].copy_from_slice(b"CD-RTOS ");
    let target = tree.file("unsorted/disc.iso", &image);

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(
        report.platform,
        Some("Philips CD-i"),
        "the system identifier is what separates CD-i from a generic ISO"
    );
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);
}

/// Test 37
#[test]
fn a_playstation_iso_is_not_confused_with_a_cd_i_one() {
    let tree = TempTree::new("psx-header");
    let mut image = vec![0_u8; 0x8100];
    image[0x8001..0x8006].copy_from_slice(b"CD001");
    image[0x8008..0x8013].copy_from_slice(b"PLAYSTATION");
    let target = tree.file("unsorted/disc.iso", &image);

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    // PSX and PS2 both name PLAYSTATION, so the family is confirmed but the
    // generation is honestly ambiguous.
    assert_eq!(report.confidence, DetectionConfidence::Ambiguous);
    let names: Vec<&str> = report
        .candidates
        .iter()
        .map(|candidate| candidate.platform)
        .collect();
    assert!(names.contains(&"PSX") && names.contains(&"PS2"));
    assert!(
        !report.evidence.iter().any(
            |item| item.source == DetectionSource::Signature && item.platform == "Philips CD-i"
        ),
        "a PlayStation disc must never match the CD-i signature"
    );
}

/// Test 38
#[test]
fn equivalent_identifiers_are_related_rather_than_renamed() {
    assert_eq!(equivalent_platform_ids("PC Engine"), vec!["TurboGrafx-16"]);
    assert_eq!(equivalent_platform_ids("TurboGrafx-16"), vec!["PC Engine"]);
    assert_eq!(equivalent_platform_ids("PC-98"), vec!["NEC PC-9801"]);
    // Both identifiers still exist, so nothing stored was rewritten.
    assert!(platform_by_id("PC Engine").is_some());
    assert!(platform_by_id("TurboGrafx-16").is_some());
    assert!(platform_by_id("PC-98").is_some());
    assert!(platform_by_id("NEC PC-9801").is_some());
    assert!(equivalent_platform_ids("MegaDrive").is_empty());
}

// --- 20, 21, 22. Failing safely ------------------------------------------

/// Test 39
#[test]
fn a_malformed_or_truncated_file_fails_safely() {
    let tree = TempTree::new("malformed");
    // Shorter than every signature offset, including a zero-byte file.
    for (name, contents) in [
        ("unsorted/empty.bin", &b""[..]),
        ("unsorted/tiny.iso", &b"SEG"[..]),
        ("unsorted/truncated.cue", &b"FILE \"missing"[..]),
        ("unsorted/garbage.bin", &[0xff_u8; 8][..]),
    ] {
        let target = tree.file(name, contents);
        let report = detect_platform_report(
            &DetectionRequest::new(&target, tree.path()).inspecting_content(),
        );
        assert!(
            report.platform.is_none() || report.confidence != DetectionConfidence::Confirmed,
            "`{name}` must not be confidently identified from nothing"
        );
    }
}

/// Test 40
#[test]
fn a_symlink_is_never_followed_to_read_a_signature() {
    #[cfg(unix)]
    {
        let tree = TempTree::new("symlink");
        let mut rom = vec![0_u8; 0x200];
        rom[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
        let real = tree.file("elsewhere/real.bin", &rom);
        let link = tree.path().join("unsorted/link.bin");
        fs::create_dir_all(link.parent().expect("parent")).expect("fixture");
        std::os::unix::fs::symlink(&real, &link).expect("fixture");

        let report =
            detect_platform_report(&DetectionRequest::new(&link, tree.path()).inspecting_content());
        assert!(
            !report
                .evidence
                .iter()
                .any(|item| item.source == DetectionSource::Signature),
            "a signature must never be read through a symlink"
        );
    }
}

/// Test 41
#[test]
fn an_inaccessible_or_missing_file_fails_safely() {
    let tree = TempTree::new("missing");
    let absent = tree.path().join("unsorted/absent.bin");
    let report =
        detect_platform_report(&DetectionRequest::new(&absent, tree.path()).inspecting_content());
    // The extension still contributes; nothing panics and nothing is confirmed.
    assert_ne!(report.confidence, DetectionConfidence::Confirmed);
    assert!(
        !report
            .evidence
            .iter()
            .any(|item| item.source == DetectionSource::Signature)
    );
}

/// Test 42
#[test]
fn a_directory_is_not_read_as_if_it_were_a_rom() {
    let tree = TempTree::new("directory");
    let directory = tree.path().join("unsorted/game.bin");
    fs::create_dir_all(&directory).expect("fixture");
    let report = detect_platform_report(
        &DetectionRequest::new(&directory, tree.path()).inspecting_content(),
    );
    assert!(
        !report
            .evidence
            .iter()
            .any(|item| item.source == DetectionSource::Signature),
        "a directory has no cartridge header"
    );
}

/// Test 43
#[test]
fn magic_reads_stay_within_the_documented_bound() {
    for platform in PLATFORMS {
        for rule in platform.magic {
            assert!(
                rule.bytes.len() <= MAX_MAGIC_READ_BYTES,
                "{} reads {} bytes, over the {MAX_MAGIC_READ_BYTES}-byte bound",
                platform.id,
                rule.bytes.len()
            );
            assert!(
                rule.offset <= MAX_MAGIC_OFFSET,
                "{} looks at offset {:#x}, past the documented {MAX_MAGIC_OFFSET:#x} limit",
                platform.id,
                rule.offset
            );
            assert!(
                !rule.bytes.is_empty(),
                "{} has an empty signature, which would match everything",
                platform.id
            );
            assert!(
                rule.description.len() > 20,
                "{} needs a real explanation of its signature",
                platform.id
            );
        }
    }
}

/// Test 44
#[test]
fn a_huge_file_is_not_read_beyond_its_signature_offsets() {
    let tree = TempTree::new("bounded-read");
    // 64 KiB is larger than every offset the registry uses, so this proves the
    // read is positional rather than a scan.
    let mut image = vec![0_u8; 0x10000];
    image[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    let target = tree.file("unsorted/big.bin", &image);
    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("MegaDrive"));
    // Nothing at any other offset was interpreted: every signature item is
    // the Mega Drive header at 0x100 (the shared `SEGA` bytes and the console
    // name read from the same 0x200-byte prefix), and no other platform
    // gained signature evidence.
    let signatures: Vec<&DetectionEvidence> = report
        .evidence
        .iter()
        .filter(|item| item.source == DetectionSource::Signature)
        .collect();
    assert!(
        signatures.iter().all(|item| item.platform == "MegaDrive"),
        "{signatures:?}"
    );
    assert_eq!(signatures.len(), 2);
}

// --- 24, 25, 26. Purity, determinism, JSON -------------------------------

/// Test 45
#[test]
fn detection_never_writes_to_the_filesystem() {
    let tree = TempTree::new("read-only");
    let mut rom = vec![0_u8; 0x200];
    rom[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    let target = tree.file("scummvm/laurabow2/RESOURCE.GEN", b"resource");
    tree.file("scummvm/laurabow2/RESOURCE.MAP", b"map");
    tree.file("unsorted/rom.bin", &rom);
    let before = snapshot_tree(tree.path());

    for path in [
        target.clone(),
        tree.path().join("unsorted/rom.bin"),
        tree.path().join("unsorted/absent.iso"),
    ] {
        let _ =
            detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());
    }

    assert_eq!(
        snapshot_tree(tree.path()),
        before,
        "detection must not create, remove, modify or re-timestamp anything"
    );
}

/// Test 46
#[test]
fn results_are_deterministic_regardless_of_directory_iteration_order() {
    let tree = TempTree::new("determinism");
    // Many sibling files, so the order `read_dir` happens to return them in
    // varies between runs and filesystems.
    for index in 0..64 {
        tree.file(&format!("unsorted/game/file{index:03}.dat"), b"x");
    }
    tree.file("unsorted/game/RESOURCE.MAP", b"map");
    tree.file("unsorted/game/RESOURCE.000", b"volume");
    let target = tree.file("unsorted/game/RESOURCE.GEN", b"resource");

    let first =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    for _ in 0..12 {
        let again = detect_platform_report(
            &DetectionRequest::new(&target, tree.path()).inspecting_content(),
        );
        assert_eq!(first, again, "the same inputs produced a different report");
    }
}

/// Test 47
#[test]
fn evidence_is_ordered_strongest_first_and_stably() {
    let report = detect_platform_report(
        &DetectionRequest::new(Path::new("/roms/megadrive/game.bin"), Path::new(ROOT))
            .with_trusted_platform(Some("Sega CD")),
    );
    let sources: Vec<DetectionSource> = report.evidence.iter().map(|item| item.source).collect();
    let mut expected = sources.clone();
    expected.sort_by(|left, right| right.cmp(left));
    assert_eq!(sources, expected, "evidence must be strongest-first");
}

/// Test 48
#[test]
fn the_json_evidence_shape_is_stable_and_typed() {
    let report = detect(&format!("{ROOT}/zx-spectrum/game.tap"));
    let json = serde_json::to_value(&report).expect("serialises");
    for key in [
        "platform",
        "display_name",
        "confidence",
        "deciding_source",
        "evidence",
        "candidates",
        "ambiguity_reason",
        "requires_confirmation",
        "manually_assigned",
    ] {
        assert!(json.get(key).is_some(), "`{key}` is missing from the JSON");
    }
    assert_eq!(json["confidence"], serde_json::json!("probable"));
    assert_eq!(json["platform"], serde_json::json!("ZX Spectrum"));
    assert!(json["requires_confirmation"].is_boolean());
    let first = &json["evidence"][0];
    assert_eq!(first["source"], serde_json::json!("folder_alias"));
    assert!(first["detail"].is_string());
    assert!(first["platform"].is_string());
}

/// Test 49
#[test]
fn confidence_and_source_names_are_snake_case_for_scripts() {
    for (confidence, expected) in [
        (DetectionConfidence::Confirmed, "confirmed"),
        (DetectionConfidence::Probable, "probable"),
        (DetectionConfidence::Ambiguous, "ambiguous"),
        (DetectionConfidence::Unknown, "unknown"),
    ] {
        assert_eq!(
            serde_json::to_value(confidence).expect("serialises"),
            serde_json::json!(expected)
        );
    }
    assert_eq!(
        serde_json::to_value(DetectionSource::SharedExtension).expect("serialises"),
        serde_json::json!("shared_extension")
    );
}

// --- Registry hygiene ----------------------------------------------------

/// Test 56b
#[test]
fn a_folder_and_a_signature_that_agree_confirm_the_platform() {
    let tree = TempTree::new("corroborated");
    let mut rom = vec![0_u8; 0x200];
    // Only the shared `SEGA` bytes: corroborating, never decisive on their own.
    rom[0x100..0x104].copy_from_slice(b"SEGA");
    let target = tree.file("megadrive/Sonic.bin", &rom);

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("MegaDrive"));
    assert_eq!(
        report.confidence,
        DetectionConfidence::Confirmed,
        "a folder and a header that agree are corroboration, not mere probability"
    );
    assert!(
        !report.requires_confirmation,
        "nothing is left for a person to decide here"
    );
    // The folder still decided; the signature raised the confidence.
    assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
    assert!(
        !report.evidence.iter().any(|item| item.conclusive),
        "this is the corroboration path: nothing here was decisive on its own: {:?}",
        report.evidence
    );
}

/// Test 56c
#[test]
fn a_folder_that_contradicts_a_signature_still_wins_but_only_as_probable() {
    let tree = TempTree::new("contradicted");
    // A genuine Mega Drive header inside a folder that says Master System.
    let mut rom = vec![0_u8; 0x200];
    rom[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    let target = tree.file("mastersystem/mystery.bin", &rom);

    let report =
        detect_platform_report(&DetectionRequest::new(&target, tree.path()).inspecting_content());
    assert_eq!(
        report.platform,
        Some("MasterSystem"),
        "the folder outranks a contradicting signature, as the priority order requires"
    );
    assert_eq!(
        report.confidence,
        DetectionConfidence::Probable,
        "a contradicted result must not be presented as confirmed"
    );
    assert!(
        report
            .evidence
            .iter()
            .any(|item| item.source == DetectionSource::Signature && item.platform == "MegaDrive"),
        "the contradicting evidence must stay visible so a person can see the conflict"
    );
}

/// Test 50
#[test]
fn no_extension_is_both_strong_and_shared_for_one_platform() {
    for platform in PLATFORMS {
        for extension in platform.strong_extensions {
            assert!(
                !platform.weak_extensions.contains(extension),
                "{} lists `.{extension}` as both strong and shared",
                platform.id
            );
            assert!(
                !is_shared_extension(extension),
                "{} claims the shared extension `.{extension}` as strong evidence",
                platform.id
            );
        }
    }
}

/// Test 51
#[test]
fn every_conflicting_platform_actually_exists() {
    for platform in PLATFORMS {
        for conflict in platform.conflicts_with {
            assert!(
                platform_by_id(conflict).is_some(),
                "{} conflicts with `{conflict}`, which is not in the registry",
                platform.id
            );
            assert_ne!(
                *conflict, platform.id,
                "{} lists itself as a conflict",
                platform.id
            );
        }
    }
}

/// Test 52
#[test]
fn extensions_are_stored_lowercase_without_a_dot() {
    for platform in PLATFORMS {
        for extension in platform
            .strong_extensions
            .iter()
            .chain(platform.weak_extensions)
        {
            assert!(
                !extension.starts_with('.'),
                "{} stores `{extension}` with a leading dot",
                platform.id
            );
            assert_eq!(
                *extension,
                extension.to_ascii_lowercase(),
                "{} stores `{extension}` with uppercase characters",
                platform.id
            );
        }
    }
}

/// Test 53
#[test]
fn detection_is_case_insensitive_about_extensions() {
    for name in ["GAME.SFC", "game.sfc", "Game.Sfc"] {
        assert_eq!(
            detect(&format!("{ROOT}/unsorted/{name}")).platform,
            Some("SNES"),
            "`{name}` should detect the same way"
        );
    }
}

/// Test 54
#[test]
fn a_layout_rule_names_lowercase_files_so_matching_is_case_insensitive() {
    for platform in PLATFORMS {
        for rule in platform.layout {
            assert!(
                !rule.any_of_files.is_empty(),
                "{} has an empty layout rule",
                platform.id
            );
            for file in rule.any_of_files {
                assert_eq!(
                    *file,
                    file.to_ascii_lowercase(),
                    "{} stores layout file `{file}` with uppercase characters",
                    platform.id
                );
            }
        }
    }
}

/// Test 55
#[test]
fn the_registry_is_sorted_by_display_name_so_every_derived_list_is_stable() {
    let names: Vec<String> = PLATFORMS
        .iter()
        .map(|platform| platform.display_name.to_lowercase())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "the registry table is out of order");
}

/// Test 56
#[test]
fn no_network_or_process_call_exists_anywhere_in_the_platform_module() {
    for (name, source) in [
        ("mod.rs", include_str!("mod.rs")),
        ("detect.rs", include_str!("detect.rs")),
    ] {
        let code = source
            .split("#[cfg(test)]")
            .next()
            .expect("production half");
        for forbidden in [
            "ureq",
            "reqwest",
            "TcpStream",
            "Command::new",
            "std::process",
            "fs::write",
            "fs::create_dir",
            "fs::remove_",
            "File::create",
            "OpenOptions",
            "set_permissions",
        ] {
            assert!(
                !code.contains(forbidden),
                "`{forbidden}` must never appear in {name}: detection is read-only and offline"
            );
        }
    }
}

// --- Signature reads through a safely resolved symlink --------------------

/// The library and download trees a real setup has: game files live in the
/// download tree and are symlinked into the library.
struct SymlinkFixture {
    tree: TempTree,
}

impl SymlinkFixture {
    fn new(label: &str) -> Self {
        let tree = TempTree::new(label);
        for directory in ["library", "downloads", "elsewhere"] {
            fs::create_dir_all(tree.path().join(directory)).expect("fixture");
        }
        Self { tree }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.tree.path().join(relative)
    }

    fn file(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.path(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("fixture");
        }
        fs::write(&path, contents).expect("fixture");
        path
    }

    fn link(&self, from: &str, to: &Path) -> PathBuf {
        let path = self.path(from);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("fixture");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, &path).expect("fixture");
        path
    }

    fn trusted(&self) -> crate::safe_read::TrustedRoots {
        crate::safe_read::TrustedRoots::from_paths([self.path("library"), self.path("downloads")])
    }

    /// Detection with content inspection and the trusted roots supplied.
    fn detect(&self, path: &Path) -> PlatformDetectionReport {
        detect_platform_report(
            &DetectionRequest::new(path, &self.path("library"))
                .inspecting_content()
                .with_trusted_roots(self.trusted()),
        )
    }

    /// Detection with content inspection but no trusted roots at all.
    fn detect_without_roots(&self, path: &Path) -> PlatformDetectionReport {
        detect_platform_report(
            &DetectionRequest::new(path, &self.path("library")).inspecting_content(),
        )
    }
}

fn playstation_image() -> Vec<u8> {
    let mut image = vec![0_u8; 0x8100];
    image[0x8001..0x8006].copy_from_slice(b"CD001");
    image[0x8008..0x8013].copy_from_slice(b"PLAYSTATION");
    image
}

fn mega_drive_rom() -> Vec<u8> {
    let mut rom = vec![0_u8; 0x200];
    rom[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    rom
}

/// Test 57
#[test]
fn a_ps2_signature_through_a_safe_symlink_reaches_confirmed() {
    let fixture = SymlinkFixture::new("symlink-ps2");
    let target = fixture.file("downloads/Silent Hill 2.iso", &playstation_image());
    let link = fixture.link("library/ps2/Silent Hill 2.iso", &target);

    let report = fixture.detect(&link);
    assert_eq!(
        report.platform,
        Some("PS2"),
        "the `ps2` folder decides, and the signature confirms it: {:?}",
        report.evidence
    );
    assert_eq!(
        report.confidence,
        DetectionConfidence::Confirmed,
        "a folder and a signature that agree confirm, even through a symlink"
    );
    assert!(
        report.evidence.iter().any(|item| {
            item.source == DetectionSource::Signature
                && item
                    .detail
                    .contains("signature read from validated symlink target")
        }),
        "the evidence must say a link was followed: {:?}",
        report.evidence
    );
}

/// Test 58
#[test]
fn evidence_from_a_symlink_never_names_the_target_path() {
    let fixture = SymlinkFixture::new("symlink-privacy");
    let target = fixture.file("downloads/Silent Hill 2.iso", &playstation_image());
    let link = fixture.link("library/ps2/Silent Hill 2.iso", &target);

    let report = fixture.detect(&link);
    let target_text = target.to_string_lossy().into_owned();
    for item in &report.evidence {
        assert!(
            !item.detail.contains(&target_text),
            "ordinary output must not expose where the link pointed: {}",
            item.detail
        );
        assert!(!item.detail.contains("downloads"));
    }
}

/// Test 59
#[test]
fn a_mega_drive_header_through_a_safe_symlink_is_detected() {
    let fixture = SymlinkFixture::new("symlink-megadrive");
    let target = fixture.file("downloads/mystery.bin", &mega_drive_rom());
    // A folder that says nothing, so only the signature can identify it.
    let link = fixture.link("library/mystery.bin", &target);

    let report = fixture.detect(&link);
    assert_eq!(report.platform, Some("MegaDrive"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);
}

/// Test 60
#[test]
fn without_trusted_roots_a_symlink_yields_no_signature_evidence() {
    let fixture = SymlinkFixture::new("symlink-fail-closed");
    let target = fixture.file("downloads/mystery.bin", &mega_drive_rom());
    let link = fixture.link("library/mystery.bin", &target);

    let report = fixture.detect_without_roots(&link);
    assert!(
        !report
            .evidence
            .iter()
            .any(|item| item.source == DetectionSource::Signature),
        "absent trusted roots must keep the historical refusal"
    );
    assert_ne!(report.confidence, DetectionConfidence::Confirmed);
}

/// Test 61
#[test]
fn a_symlink_escaping_the_trusted_roots_yields_no_signature_evidence() {
    let fixture = SymlinkFixture::new("symlink-escape");
    let target = fixture.file("elsewhere/mystery.bin", &mega_drive_rom());
    let link = fixture.link("library/mystery.bin", &target);

    let report = fixture.detect(&link);
    assert!(
        !report
            .evidence
            .iter()
            .any(|item| item.source == DetectionSource::Signature),
        "a target outside the library must not be read"
    );
    assert_ne!(report.platform, Some("MegaDrive"));
}

/// Test 62
#[test]
fn a_broken_a_looping_and_a_directory_symlink_all_fail_safely_in_detection() {
    let fixture = SymlinkFixture::new("symlink-refusals");
    let broken = fixture.link("library/broken.bin", &fixture.path("downloads/absent.bin"));
    let directory = fixture.link("library/dir.bin", &fixture.path("downloads"));
    let first = fixture.path("library/loop-a.bin");
    let second = fixture.path("library/loop-b.bin");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&second, &first).expect("fixture");
        std::os::unix::fs::symlink(&first, &second).expect("fixture");
    }

    for path in [broken, directory, first] {
        let report = fixture.detect(&path);
        assert!(
            !report
                .evidence
                .iter()
                .any(|item| item.source == DetectionSource::Signature),
            "{} must produce no signature evidence",
            path.display()
        );
        // And nothing panicked, and no platform was invented from nothing.
        assert_ne!(report.confidence, DetectionConfidence::Confirmed);
    }
}

/// Test 63
#[test]
fn a_manual_assignment_still_wins_over_a_symlink_signature() {
    let fixture = SymlinkFixture::new("symlink-manual");
    let target = fixture.file("downloads/mystery.bin", &mega_drive_rom());
    let link = fixture.link("library/mystery.bin", &target);

    let report = detect_platform_report(
        &DetectionRequest::new(&link, &fixture.path("library"))
            .inspecting_content()
            .with_trusted_roots(fixture.trusted())
            .with_manual_platform(Some("ZX Spectrum")),
    );
    assert_eq!(report.platform, Some("ZX Spectrum"));
    assert!(report.manually_assigned);
    assert_eq!(
        report.deciding_source,
        Some(DetectionSource::ExplicitAssignment),
        "following a symlink must not disturb the precedence order"
    );
}

/// Test 64
#[test]
fn a_folder_alias_still_outranks_a_contradicting_symlink_signature() {
    let fixture = SymlinkFixture::new("symlink-precedence");
    let target = fixture.file("downloads/mystery.bin", &mega_drive_rom());
    let link = fixture.link("library/mastersystem/mystery.bin", &target);

    let report = fixture.detect(&link);
    assert_eq!(
        report.platform,
        Some("MasterSystem"),
        "the folder still wins over a contradicting signature"
    );
    assert_eq!(report.confidence, DetectionConfidence::Probable);
    assert!(
        report.evidence.iter().any(|item| {
            item.source == DetectionSource::Signature && item.platform == "MegaDrive"
        }),
        "the contradiction must remain visible"
    );
}

/// Test 65
#[test]
fn scummvm_resource_gen_stays_scummvm_even_through_a_symlink() {
    let fixture = SymlinkFixture::new("symlink-scummvm");
    let target = fixture.file("downloads/laurabow2/RESOURCE.GEN", b"not a rom");
    fixture.file("downloads/laurabow2/RESOURCE.MAP", b"map");
    fs::create_dir_all(fixture.path("library/scummvm/laurabow2")).expect("fixture");
    let link = fixture.link("library/scummvm/laurabow2/RESOURCE.GEN", &target);

    let report = fixture.detect(&link);
    assert_eq!(report.platform, Some("ScummVM"));
    assert_ne!(report.platform, Some("MegaDrive"));
}

/// Test 66
#[test]
fn following_a_symlink_during_detection_changes_nothing_on_disk() {
    let fixture = SymlinkFixture::new("symlink-read-only");
    let target = fixture.file("downloads/game.iso", &playstation_image());
    let link = fixture.link("library/ps2/game.iso", &target);
    fixture.link("library/broken.iso", &fixture.path("downloads/absent.iso"));
    let outside = fixture.file("elsewhere/secret.iso", &playstation_image());
    fixture.link("library/escape.iso", &outside);
    let before = snapshot_tree(fixture.tree.path());

    for path in [
        link,
        fixture.path("library/broken.iso"),
        fixture.path("library/escape.iso"),
    ] {
        let _ = fixture.detect(&path);
    }

    assert_eq!(
        snapshot_tree(fixture.tree.path()),
        before,
        "following a symlink to read 11 bytes must not change anything"
    );
}

/// Test 67
#[test]
fn a_plain_file_behaves_exactly_as_it_did_before_trusted_roots_existed() {
    let fixture = SymlinkFixture::new("symlink-unchanged");
    let plain = fixture.file("library/mystery.bin", &mega_drive_rom());

    // With roots and without roots must give the same answer for a plain file.
    let with_roots = fixture.detect(&plain);
    let without_roots = fixture.detect_without_roots(&plain);
    assert_eq!(with_roots, without_roots);
    assert_eq!(with_roots.platform, Some("MegaDrive"));
    assert_eq!(with_roots.confidence, DetectionConfidence::Confirmed);
    assert!(
        with_roots
            .evidence
            .iter()
            .all(|item| !item.detail.contains("symlink")),
        "a plain file must not claim a link was followed"
    );
}

// --- MAME machine/software-list identity hygiene --------------------------

/// The bare MAME front-loader shortname `neocd` must resolve to the same
/// canonical `Neo Geo CD` platform as its existing aliases, and must never be
/// pulled into the separate cartridge `NeoGeo` platform.
#[test]
fn bare_neocd_alias_resolves_to_neo_geo_cd_and_never_to_cartridge_neo_geo() {
    assert_eq!(
        platform_for_alias("neocd").map(|p| p.id),
        Some("Neo Geo CD")
    );
    assert_eq!(
        platform_for_alias("neocdz").map(|p| p.id),
        Some("Neo Geo CD")
    );
    assert_ne!(platform_for_alias("neocd").map(|p| p.id), Some("NeoGeo"));
}

/// The new canonical `PC-FX` row exists and every reviewed alias spelling
/// resolves to it - closing the registry gap the PC-FX identity stack
/// (`pcfx_boot_evidence`, `inspect_pcfx_source`, `evidence_bridge`) already
/// depended on.
#[test]
fn pcfx_canonical_row_and_aliases_resolve() {
    assert!(platform_by_id("PC-FX").is_some());
    assert_eq!(
        platform_by_id("PC-FX").map(|p| p.display_name),
        Some("PC-FX")
    );
    for hint in [
        "PC-FX",
        "pc-fx",
        "pcfx",
        "PCFX",
        "nec pc-fx",
        "NEC PCFX",
        "necpcfx",
    ] {
        assert_eq!(
            platform_for_alias(hint).map(|p| p.id),
            Some("PC-FX"),
            "`{hint}` should resolve to PC-FX"
        );
    }
    // A shared optical extension alone never names PC-FX (or anything).
    assert!(!platform_by_id("PC-FX").unwrap().has_strong_extension("chd"));
    assert!(platform_by_id("PC-FX").unwrap().has_weak_extension("chd"));
}

#[test]
fn mame_software_list_suffix_strip_uses_a_fixed_allowlist_only() {
    for (raw, expected_base) in [
        ("c128_flop", "c128"),
        ("c128_cart", "c128"),
        ("c128_cass", "c128"),
        ("c128_rom", "c128"),
        ("megacd_cd", "megacd"),
    ] {
        assert_eq!(
            strip_mame_software_list_suffix(raw),
            expected_base,
            "`{raw}` should strip to `{expected_base}`"
        );
    }

    // A suffix outside the fixed allowlist is never stripped, generically or
    // otherwise - it might be part of the machine's real short name.
    for raw in ["c128_unknown", "c128_flop3", "c128", "_flop"] {
        assert_eq!(
            strip_mame_software_list_suffix(raw),
            raw,
            "`{raw}` must be left unchanged"
        );
    }
}

/// The suffix strip is only half the job: the resulting base name still has
/// to resolve through the ordinary alias pipeline like any other hint.
#[test]
fn mame_software_list_suffix_strip_resolves_toward_the_right_canonical_platform() {
    let base = strip_mame_software_list_suffix("c128_flop");
    assert_eq!(base, "c128");
    assert_eq!(
        platform_for_alias(base).map(|p| p.id),
        Some("Commodore 128")
    );

    // An unrecognised suffix is never stripped, so it must not accidentally
    // resolve to anything either.
    let unstripped = strip_mame_software_list_suffix("c128_unknown");
    assert_eq!(platform_for_alias(unstripped), None);
}

// --- Extension candidate registry ------------------------------------------

#[test]
fn extension_candidates_are_case_insensitive_and_leading_dot_tolerant() {
    let plain = platform_candidates_for_extension("nes");
    assert_eq!(plain, vec!["NES"]);
    assert_eq!(platform_candidates_for_extension(".nes"), plain);
    assert_eq!(platform_candidates_for_extension("NES"), plain);
    assert_eq!(platform_candidates_for_extension(".NES"), plain);
}

#[test]
fn an_unknown_extension_has_no_candidates() {
    assert_eq!(
        platform_candidates_for_extension("not-a-real-extension"),
        Vec::<&str>::new()
    );
}

#[test]
fn d64_includes_both_c64_and_c128() {
    let candidates = platform_candidates_for_extension("d64");
    assert!(candidates.contains(&"Commodore 128"));
    assert!(candidates.contains(&"VIC-20"));
    assert!(candidates.contains(&"Commodore 64"));
}

/// A loose C64 disk is only weak evidence: the folder decides, never the
/// extension alone, and the C128's 1571/1581 formats stay strong only there.
#[test]
fn c64_disk_formats_are_weak_evidence_only() {
    let c64 = platform_by_id("Commodore 64").expect("C64 is registered");
    for ext in ["d64", "d71", "d81"] {
        assert!(c64.weak_extensions.contains(&ext), "{ext}");
        assert!(!c64.strong_extensions.contains(&ext), "{ext}");
    }
    let c128 = platform_by_id("Commodore 128").expect("C128 is registered");
    assert!(c128.strong_extensions.contains(&"d71"));
    assert!(c128.strong_extensions.contains(&"d81"));
}

#[test]
fn cue_returns_several_optical_candidates() {
    let candidates = platform_candidates_for_extension("cue");
    assert!(
        candidates.len() >= 5,
        "expected several optical-disc platforms for `.cue`, got {candidates:?}"
    );
}

#[test]
fn bin_is_ambiguous_across_many_platforms() {
    let candidates = platform_candidates_for_extension("bin");
    assert!(
        candidates.len() > 5,
        "`.bin` should be shared by many platforms, got {candidates:?}"
    );
}

#[test]
fn extension_candidate_ordering_is_deterministic() {
    let first = platform_candidates_for_extension("bin");
    let second = platform_candidates_for_extension("bin");
    assert_eq!(first, second);
    let mut sorted = first.clone();
    sorted.sort_unstable();
    assert_eq!(first, sorted, "candidates should already be sorted by id");
}

#[test]
fn every_extension_candidate_id_exists_in_the_registry() {
    for platform in PLATFORMS {
        for extension in platform
            .strong_extensions
            .iter()
            .chain(platform.weak_extensions)
        {
            for id in platform_candidates_for_extension(extension) {
                assert!(
                    platform_by_id(id).is_some(),
                    "`{id}` returned for `.{extension}` is not a registered platform"
                );
            }
        }
    }
}

#[test]
fn extension_candidates_never_contain_a_duplicate_platform_id() {
    for extension in ["bin", "cue", "d64", "nes", "zip", "iso", "rom"] {
        let candidates = platform_candidates_for_extension(extension);
        let mut deduped = candidates.clone();
        deduped.sort_unstable();
        deduped.dedup();
        assert_eq!(
            candidates.len(),
            deduped.len(),
            "`.{extension}` returned a duplicate platform id: {candidates:?}"
        );
    }
}

#[test]
fn archive_container_formats_never_resolve_a_platform_by_themselves() {
    // `.zip`/`.7z` are shared with too many platforms to mean anything; this
    // asserts the registry does not pretend an archive container identifies
    // one, whatever candidates it happens to list.
    for extension in ["zip", "7z"] {
        let candidates = platform_candidates_for_extension(extension);
        assert_ne!(
            candidates.len(),
            1,
            "`.{extension}` must never look like a single-platform match"
        );
    }
}

// --- Magic candidate registry -----------------------------------------

/// A zero-filled buffer with `pattern` placed at `offset`, exactly long
/// enough to hold it - enough to exercise a real [`MagicRule`] without ever
/// touching a filesystem.
fn bytes_with_signature_at(offset: usize, pattern: &[u8]) -> Vec<u8> {
    let mut buffer = vec![0u8; offset + pattern.len()];
    buffer[offset..offset + pattern.len()].copy_from_slice(pattern);
    buffer
}

#[test]
fn distinctive_magic_returns_the_expected_canonical_candidate() {
    let nes = bytes_with_signature_at(0, b"NES\x1a");
    assert_eq!(platform_candidates_from_bytes(&nes), vec!["NES"]);

    let dreamcast = bytes_with_signature_at(0, b"SEGA SEGAKATANA");
    assert_eq!(
        platform_candidates_from_bytes(&dreamcast),
        vec!["Dreamcast"]
    );

    let n64 = bytes_with_signature_at(0, &[0x80, 0x37, 0x12, 0x40]);
    assert_eq!(platform_candidates_from_bytes(&n64), vec!["N64"]);
}

#[test]
fn unknown_bytes_have_no_magic_candidates() {
    let random = vec![1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    assert_eq!(platform_candidates_from_bytes(&random), Vec::<&str>::new());
    assert_eq!(platform_candidates_from_bytes(&[]), Vec::<&str>::new());
}

#[test]
fn magic_candidate_ordering_is_deterministic() {
    let buffer = bytes_with_signature_at(0x7ff0, b"TMR SEGA");
    let first = platform_candidates_from_bytes(&buffer);
    let second = platform_candidates_from_bytes(&buffer);
    assert_eq!(first, second);
    let mut sorted = first.clone();
    sorted.sort_unstable();
    assert_eq!(first, sorted);
}

#[test]
fn every_magic_candidate_id_exists_in_the_registry() {
    for platform in PLATFORMS {
        for rule in platform.magic {
            let buffer = bytes_with_signature_at(rule.offset as usize, rule.bytes);
            for id in platform_candidates_from_bytes(&buffer) {
                assert!(
                    platform_by_id(id).is_some(),
                    "`{id}` matched from a registered rule is not a registered platform"
                );
            }
        }
    }
}

#[test]
fn a_platform_with_several_rules_matching_the_same_buffer_is_not_duplicated() {
    // The Master System declares three `TMR SEGA` rules at three different
    // offsets. A buffer big enough to satisfy all three must still report
    // `MasterSystem` exactly once.
    let mut buffer = vec![0u8; 0x7ff0 + 8];
    for offset in [0x7ff0usize, 0x3ff0, 0x1ff0] {
        buffer[offset..offset + 8].copy_from_slice(b"TMR SEGA");
    }
    let candidates = platform_candidates_from_bytes(&buffer);
    assert_eq!(
        candidates
            .iter()
            .filter(|id| **id == "MasterSystem")
            .count(),
        1
    );
}

#[test]
fn shared_magic_bytes_report_every_platform_that_declares_them() {
    // `TMR SEGA` is deliberately shared by the Master System and Game Gear;
    // `PLAYSTATION` is deliberately shared by the PS1 and PS2. Neither
    // signature alone should look like a single-platform match.
    let sega_header = bytes_with_signature_at(0x7ff0, b"TMR SEGA");
    let sega_candidates = platform_candidates_from_bytes(&sega_header);
    assert!(sega_candidates.contains(&"MasterSystem"));
    assert!(sega_candidates.contains(&"GameGear"));

    let playstation_header = bytes_with_signature_at(0x8008, b"PLAYSTATION");
    let playstation_candidates = platform_candidates_from_bytes(&playstation_header);
    assert!(playstation_candidates.contains(&"PSX"));
    assert!(playstation_candidates.contains(&"PS2"));
}

#[test]
fn platform_candidates_from_bytes_behaviour_is_unchanged_by_the_confidence_field() {
    // The plain candidate function must still answer only "which platforms
    // match", exactly as before - the Mega Drive `SEGA` header still yields
    // exactly one candidate, even though that candidate is no longer treated
    // as Strong anywhere downstream.
    let mega_drive_header = bytes_with_signature_at(0x100, b"SEGA");
    assert_eq!(
        platform_candidates_from_bytes(&mega_drive_header),
        vec!["MegaDrive"]
    );
    assert_eq!(platform_candidates_from_bytes(&[]), Vec::<&str>::new());
}

// --- Explicit, reviewed magic confidence -----------------------------------

/// One row per [`MagicRule`] currently in the registry: `(platform id,
/// offset, bytes, expected confidence)`. This table is the audit this chunk
/// exists to produce - every rule in [`PLATFORMS`] must appear here exactly
/// once, and every entry's confidence must match what the registry actually
/// declares. Adding a new rule to the registry without adding it here is
/// caught by [`every_magic_rule_in_the_registry_has_a_reviewed_confidence`].
const REVIEWED_MAGIC_CONFIDENCE: &[(&str, u64, &[u8], MagicConfidence)] = &[
    ("Atari7800", 0x1, b"ATARI7800", MagicConfidence::Strong),
    ("Atari Lynx", 0, b"LYNX", MagicConfidence::Strong),
    ("N64", 0, &[0x80, 0x37, 0x12, 0x40], MagicConfidence::Strong),
    ("NES", 0, b"NES\x1a", MagicConfidence::Strong),
    (
        "GameCube",
        0x1c,
        &[0xc2, 0x33, 0x9f, 0x3d],
        MagicConfidence::Strong,
    ),
    (
        "Wii",
        0x18,
        &[0x5d, 0x1c, 0x9e, 0xa3],
        MagicConfidence::Strong,
    ),
    ("Philips CD-i", 0x8008, b"CD-RTOS", MagicConfidence::Strong),
    (
        "Pokemon Mini",
        0x21a4,
        b"NINTENDO",
        MagicConfidence::Corroborated,
    ),
    ("Dreamcast", 0, b"SEGA SEGAKATANA", MagicConfidence::Strong),
    (
        "GameGear",
        0x7ff0,
        b"TMR SEGA",
        MagicConfidence::Corroborated,
    ),
    (
        "MasterSystem",
        0x7ff0,
        b"TMR SEGA",
        MagicConfidence::Corroborated,
    ),
    (
        "MasterSystem",
        0x3ff0,
        b"TMR SEGA",
        MagicConfidence::Corroborated,
    ),
    (
        "MasterSystem",
        0x1ff0,
        b"TMR SEGA",
        MagicConfidence::Corroborated,
    ),
    ("MegaDrive", 0x100, b"SEGA", MagicConfidence::Corroborated),
    (
        "Sega CD",
        0,
        b"SEGADISCSYSTEM",
        MagicConfidence::Corroborated,
    ),
    (
        "Sega CD",
        0x10,
        b"SEGADISCSYSTEM",
        MagicConfidence::Corroborated,
    ),
    ("Saturn", 0, b"SEGA SEGASATURN", MagicConfidence::Strong),
    ("PSX", 0x8008, b"PLAYSTATION", MagicConfidence::Corroborated),
    ("PS2", 0x8008, b"PLAYSTATION", MagicConfidence::Corroborated),
    (
        "ZX Spectrum",
        0,
        b"ZXTape!\x1a",
        MagicConfidence::Corroborated,
    ),
    (
        "Amstrad CPC",
        0,
        b"ZXTape!\x1a",
        MagicConfidence::Corroborated,
    ),
];

#[test]
fn every_magic_rule_in_the_registry_has_a_reviewed_confidence() {
    // This is the audit table itself: every rule currently in `PLATFORMS`
    // must have exactly one row here, and a future rule added to the
    // registry without a matching row here fails this test loudly rather
    // than silently inheriting some default confidence.
    let mut registry_rules: Vec<(&str, u64, &[u8])> = Vec::new();
    for platform in PLATFORMS {
        for rule in platform.magic {
            registry_rules.push((platform.id, rule.offset, rule.bytes));
        }
    }
    let mut reviewed_rules: Vec<(&str, u64, &[u8])> = REVIEWED_MAGIC_CONFIDENCE
        .iter()
        .map(|(platform, offset, bytes, _)| (*platform, *offset, *bytes))
        .collect();

    registry_rules.sort();
    reviewed_rules.sort();
    assert_eq!(
        registry_rules, reviewed_rules,
        "every MagicRule in PLATFORMS must have exactly one row in \
         REVIEWED_MAGIC_CONFIDENCE, and vice versa"
    );

    for platform in PLATFORMS {
        for rule in platform.magic {
            let expected = REVIEWED_MAGIC_CONFIDENCE
                .iter()
                .find(|(id, offset, bytes, _)| {
                    *id == platform.id && *offset == rule.offset && *bytes == rule.bytes
                })
                .map(|(_, _, _, confidence)| *confidence)
                .unwrap_or_else(|| {
                    panic!(
                        "{} rule at offset {:#x} has no reviewed confidence entry",
                        platform.id, rule.offset
                    )
                });
            assert_eq!(
                rule.confidence, expected,
                "{} rule at offset {:#x} does not match its reviewed confidence",
                platform.id, rule.offset
            );
        }
    }
}

#[test]
fn known_shared_signatures_remain_corroborated() {
    for (platform, offset, bytes) in [
        ("GameGear", 0x7ff0u64, b"TMR SEGA".as_slice()),
        ("MasterSystem", 0x7ff0, b"TMR SEGA"),
        ("PSX", 0x8008, b"PLAYSTATION"),
        ("PS2", 0x8008, b"PLAYSTATION"),
    ] {
        let rule = platform_by_id(platform)
            .unwrap()
            .magic
            .iter()
            .find(|rule| rule.offset == offset && rule.bytes == bytes)
            .unwrap_or_else(|| panic!("{platform} has no rule at {offset:#x}"));
        assert_eq!(
            rule.confidence,
            MagicConfidence::Corroborated,
            "{platform}'s rule at {offset:#x} must remain Corroborated"
        );
    }
}

#[test]
fn mega_drive_sega_header_is_corroborated_not_strong() {
    let rule = platform_by_id("MegaDrive")
        .unwrap()
        .magic
        .iter()
        .find(|rule| rule.offset == 0x100)
        .expect("Mega Drive has a SEGA header rule");
    assert_eq!(
        rule.confidence,
        MagicConfidence::Corroborated,
        "Sega 32X carts share this exact header and have no rule of their \
         own yet, so this must not be treated as Mega-Drive-unique"
    );
}

#[test]
fn at_least_one_reviewed_rule_is_genuinely_strong() {
    let nes_rule = platform_by_id("NES")
        .unwrap()
        .magic
        .iter()
        .find(|rule| rule.bytes == b"NES\x1a")
        .expect("NES has an iNES header rule");
    assert_eq!(nes_rule.confidence, MagicConfidence::Strong);
}

#[test]
fn magic_confidence_lookup_ordering_is_deterministic() {
    let buffer = bytes_with_signature_at(0x7ff0, b"TMR SEGA");
    let first = platform_magic_confidence_from_bytes(&buffer);
    let second = platform_magic_confidence_from_bytes(&buffer);
    assert_eq!(first, second);
    let mut sorted = first.clone();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    assert_eq!(first, sorted);
}

#[test]
fn a_platform_with_mixed_confidence_rules_reports_its_best_match() {
    // Not a real registry scenario today (every platform's rules currently
    // share one confidence), but the lookup's own "best match wins" rule is
    // still worth proving directly against the actual Master System entry:
    // matching only the Strong-if-it-were-Strong offset should never be
    // silently downgraded by an unrelated Corroborated rule on the same
    // platform. Here all three Master System rules are Corroborated, so the
    // result should simply be Corroborated - this is the "no accidental
    // upgrade or downgrade across a platform's own rules" check.
    let buffer = bytes_with_signature_at(0x1ff0, b"TMR SEGA");
    let matches = platform_magic_confidence_from_bytes(&buffer);
    let master_system = matches
        .iter()
        .find(|(id, _)| *id == "MasterSystem")
        .expect("Master System matches its smallest-dump offset");
    assert_eq!(master_system.1, MagicConfidence::Corroborated);
}

#[test]
fn total_magic_rule_coverage_is_twenty_one_rules_across_eighteen_platforms() {
    let mut rule_count = 0usize;
    let mut platform_count = 0usize;
    for platform in PLATFORMS {
        if !platform.magic.is_empty() {
            platform_count += 1;
        }
        rule_count += platform.magic.len();
    }
    assert_eq!(rule_count, 21);
    assert_eq!(
        platform_count, 18,
        "Amiga DOS prefix now requires structural validation"
    );
}

#[test]
fn zxtape_is_corroborated_not_strong() {
    let rule = platform_by_id("ZX Spectrum")
        .unwrap()
        .magic
        .iter()
        .find(|rule| rule.bytes == b"ZXTape!\x1a")
        .expect("ZX Spectrum has a ZXTape rule");
    assert_eq!(
        rule.confidence,
        MagicConfidence::Corroborated,
        "TZX/CDT is a tape-container format shared across more than one \
         platform family; it must not be treated as unique ZX Spectrum \
         platform evidence"
    );
}

#[test]
fn bare_tzx_zxtape_content_is_ambiguous_between_spectrum_and_cpc() {
    let tree = TempTree::new("zxtape-tzx-parity");
    let path = tree.file("unsorted/game.tzx", b"ZXTape!\x1a");
    let report =
        detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());

    assert_eq!(report.platform, None);
    assert_eq!(report.confidence, DetectionConfidence::Ambiguous);
    assert_eq!(
        report
            .candidates
            .iter()
            .map(|candidate| candidate.platform)
            .collect::<Vec<_>>(),
        vec!["Amstrad CPC", "ZX Spectrum"]
    );
}

#[test]
fn bare_cdt_zxtape_content_is_ambiguous_between_spectrum_and_cpc() {
    let tree = TempTree::new("zxtape-cdt-parity");
    let path = tree.file("unsorted/game.cdt", b"ZXTape!\x1a");
    let report =
        detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());

    assert_eq!(report.platform, None);
    assert_eq!(report.confidence, DetectionConfidence::Ambiguous);
    assert_eq!(
        report
            .candidates
            .iter()
            .map(|candidate| candidate.platform)
            .collect::<Vec<_>>(),
        vec!["Amstrad CPC", "ZX Spectrum"]
    );
}

#[test]
fn unsigned_tape_extensions_do_not_prefer_spectrum_or_cpc() {
    let tree = TempTree::new("unsigned-tape-parity");
    for extension in ["tzx", "cdt"] {
        let path = tree.file(&format!("unsorted/game.{extension}"), b"not a signed tape");
        let report =
            detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());
        assert_eq!(report.platform, None, ".{extension} selected a platform");
        assert_eq!(
            report.confidence,
            DetectionConfidence::Ambiguous,
            ".{extension}"
        );
        assert_eq!(
            report
                .candidates
                .iter()
                .map(|candidate| candidate.platform)
                .collect::<Vec<_>>(),
            vec!["Amstrad CPC", "ZX Spectrum"],
            ".{extension} must retain both tape-platform candidates"
        );
    }
}

#[test]
fn generic_voc_does_not_identify_amstrad_cpc() {
    let report = detect(&format!("{ROOT}/unsorted/game.voc"));
    assert_ne!(report.platform, Some("Amstrad CPC"));
    assert!(
        !report
            .candidates
            .iter()
            .any(|candidate| candidate.platform == "Amstrad CPC")
    );
}

#[test]
fn commodore_prg_remains_ambiguous_and_not_strong_c64_evidence() {
    let report = detect(&format!("{ROOT}/unsorted/game.prg"));
    assert_ne!(report.platform, Some("Commodore 64"));
    assert!(matches!(
        report.confidence,
        DetectionConfidence::Ambiguous | DetectionConfidence::Unknown
    ));
}

#[test]
fn zxtape_folder_aliases_break_the_spectrum_cpc_tie() {
    let tree = TempTree::new("zxtape-folder-parity");
    let spectrum = tree.file("spectrum/game.tzx", b"ZXTape!\x1a");
    let cpc = tree.file("cpc/game.cdt", b"ZXTape!\x1a");

    let spectrum_report =
        detect_platform_report(&DetectionRequest::new(&spectrum, tree.path()).inspecting_content());
    let cpc_report =
        detect_platform_report(&DetectionRequest::new(&cpc, tree.path()).inspecting_content());

    assert_eq!(spectrum_report.platform, Some("ZX Spectrum"));
    assert_eq!(cpc_report.platform, Some("Amstrad CPC"));
}

#[test]
fn trusted_cpc_metadata_breaks_zxtape_tie() {
    let tree = TempTree::new("zxtape-trusted-parity");
    let path = tree.file("unsorted/game.tzx", b"ZXTape!\x1a");
    let report = detect_platform_report(
        &DetectionRequest::new(&path, tree.path())
            .inspecting_content()
            .with_trusted_platform(Some("Amstrad CPC")),
    );

    assert_eq!(report.platform, Some("Amstrad CPC"));
    assert_eq!(
        report.deciding_source,
        Some(DetectionSource::TrustedMetadata)
    );
}

#[test]
fn content_without_zxtape_signature_adds_no_cpc_signature_evidence() {
    let tree = TempTree::new("zxtape-no-signature");
    let path = tree.file("unsorted/random.bin", b"not a tape container");
    let report =
        detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());

    assert_ne!(report.platform, Some("Amstrad CPC"));
    assert!(!report.evidence.iter().any(|evidence| {
        evidence.platform == "Amstrad CPC" && evidence.source == DetectionSource::Signature
    }));
}

#[test]
fn segadiscsystem_rules_are_corroborated_not_strong() {
    for offset in [0u64, 0x10] {
        let rule = platform_by_id("Sega CD")
            .unwrap()
            .magic
            .iter()
            .find(|rule| rule.offset == offset)
            .unwrap_or_else(|| panic!("Sega CD has a rule at {offset:#x}"));
        assert_eq!(
            rule.confidence,
            MagicConfidence::Corroborated,
            "SEGADISCSYSTEM at {offset:#x} is not established as unique \
             across every related Sega CD / 32X-CD-compatible case"
        );
    }
}

#[test]
fn watara_supervision_has_scoped_aliases_and_candidate_sv_media() {
    for alias in ["Watara Supervision", "Supervision", "svision"] {
        assert_eq!(
            platform_for_alias(alias).map(|platform| platform.id),
            Some("Watara Supervision")
        );
    }
    let platform = platform_by_id("Watara Supervision").expect("Supervision registry row");
    assert!(platform.weak_extensions.contains(&"sv"));
    assert!(!platform.strong_extensions.contains(&"sv"));
    assert!(platform.weak_extensions.contains(&"bin"));
}

mod format_specific_structural_evidence {
    //! Formats whose bytes identify a platform but which no fixed-offset
    //! magic can express (see `detect::format_specific_evidence`).
    use crate::platform::detect::{DetectionRequest, detect_platform_report};
    use crate::platform::{DetectionConfidence, DetectionSource};
    use crate::synthetic_media;

    fn detect(name: &str, bytes: &[u8]) -> crate::platform::PlatformDetectionReport {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("unsorted");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(name);
        std::fs::write(&path, bytes).unwrap();
        let mut request = DetectionRequest::new(&path, &root);
        request.read_signatures = true;
        detect_platform_report(&request)
    }

    fn confirmed_by_signature(report: &crate::platform::PlatformDetectionReport, platform: &str) {
        assert_eq!(report.platform, Some(platform), "{report:?}");
        assert_eq!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
        assert_eq!(report.deciding_source, Some(DetectionSource::Signature));
    }

    #[test]
    fn a_valid_ffs_floppy_without_the_dos0_magic_is_confirmed_amiga() {
        confirmed_by_signature(
            &detect("disk.adf", &synthetic_media::amiga_adf(1, b"FFS")),
            "Amiga",
        );
        confirmed_by_signature(
            &detect("disk.adf", &synthetic_media::amiga_adf(5, b"INTL")),
            "Amiga",
        );
    }

    #[test]
    fn sinclair_snapshots_are_confirmed_from_their_structure() {
        confirmed_by_signature(
            &detect("game.sna", &synthetic_media::zx_sna_48k()),
            "ZX Spectrum",
        );
        confirmed_by_signature(
            &detect("game.z80", &synthetic_media::zx_z80_v1()),
            "ZX Spectrum",
        );
    }

    #[test]
    fn the_detector_leaves_game_boy_headers_to_the_scans_own_header_rule() {
        // `detect_game_boy_header_platform` owns .gb/.gbc (header_identity
        // provenance, extension/colour-flag contract); a second verdict here
        // would pre-empt it.
        for (name, flag) in [("game.gb", 0x00), ("game.gbc", 0xC0), ("game.gbc", 0x80)] {
            let report = detect(name, &synthetic_media::gameboy(flag));
            assert!(
                !report
                    .evidence
                    .iter()
                    .any(|item| item.source == DetectionSource::Signature),
                "{name}/{flag:#x}: {report:?}"
            );
        }
    }

    #[test]
    fn a_super_magic_drive_dump_is_confirmed_from_its_deinterleaved_header() {
        confirmed_by_signature(
            &detect("game.smd", &synthetic_media::megadrive_smd()),
            "MegaDrive",
        );
    }

    #[test]
    fn junk_bytes_contribute_no_format_specific_evidence() {
        for name in [
            "disk.adf", "game.sna", "game.z80", "game.gb", "game.gbc", "game.smd",
        ] {
            let report = detect(name, &[0x5A; 20000]);
            assert!(
                !report
                    .evidence
                    .iter()
                    .any(|item| item.source == DetectionSource::Signature),
                "{name}: {report:?}"
            );
            assert_ne!(report.confidence, DetectionConfidence::Confirmed, "{name}");
        }
    }
}

mod shared_signature_families {
    //! Signatures the registry marks `Corroborated` are shared between two
    //! machines. They must never confirm a platform on their own; the
    //! bounded family checks in `detect::format_specific_evidence` name the
    //! machine where the bytes can, and ambiguity is reported otherwise.
    use crate::platform::detect::{DetectionRequest, detect_platform_report};
    use crate::platform::{DetectionConfidence, DetectionSource, PlatformDetectionReport};
    use crate::synthetic_media;

    fn detect_in(folder: &str, name: &str, bytes: &[u8]) -> PlatformDetectionReport {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("collection");
        let folder = root.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        let mut request = DetectionRequest::new(&path, &root);
        request.read_signatures = true;
        detect_platform_report(&request)
    }

    fn detect(name: &str, bytes: &[u8]) -> PlatformDetectionReport {
        detect_in("unsorted", name, bytes)
    }

    fn confirmed(report: &PlatformDetectionReport, platform: &str) {
        assert_eq!(report.platform, Some(platform), "{report:?}");
        assert_eq!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
        assert_eq!(report.deciding_source, Some(DetectionSource::Signature));
    }

    fn ambiguous_between(report: &PlatformDetectionReport, platforms: &[&str]) {
        assert_eq!(report.platform, None, "{report:?}");
        assert_eq!(
            report.confidence,
            DetectionConfidence::Ambiguous,
            "{report:?}"
        );
        let names: Vec<&str> = report.candidates.iter().map(|c| c.platform).collect();
        for platform in platforms {
            assert!(
                names.contains(platform),
                "{platform} missing from {names:?}"
            );
        }
    }

    #[test]
    fn mega_drive_and_32x_cartridges_are_told_apart_by_the_console_name() {
        confirmed(
            &detect("game.md", &synthetic_media::megadrive_bin(0x400)),
            "MegaDrive",
        );
        confirmed(
            &detect("game.bin", &synthetic_media::megadrive_bin(0x400)),
            "MegaDrive",
        );
        confirmed(
            &detect("game.32x", &synthetic_media::sega32x_bin(0x400)),
            "Sega 32X",
        );
        confirmed(
            &detect("game.bin", &synthetic_media::sega32x_bin(0x400)),
            "Sega 32X",
        );
        confirmed(
            &detect("game.md", &synthetic_media::sega32x_bin(0x400)),
            "Sega 32X",
        );
    }

    #[test]
    fn playstation_and_playstation_2_discs_are_told_apart_by_system_cnf() {
        confirmed(&detect("game.iso", &synthetic_media::psx_iso()), "PSX");
        confirmed(&detect("game.iso", &synthetic_media::ps2_iso()), "PS2");
        confirmed(&detect("game.img", &synthetic_media::ps2_iso()), "PS2");
    }

    #[test]
    fn master_system_and_game_gear_are_told_apart_by_the_region_nibble() {
        confirmed(
            &detect("game.sms", &synthetic_media::tmr_sega_cartridge(4)),
            "MasterSystem",
        );
        confirmed(
            &detect("game.sms", &synthetic_media::tmr_sega_cartridge(3)),
            "MasterSystem",
        );
        confirmed(
            &detect("game.gg", &synthetic_media::tmr_sega_cartridge(6)),
            "GameGear",
        );
        confirmed(
            &detect("game.bin", &synthetic_media::tmr_sega_cartridge(5)),
            "GameGear",
        );
        // The nibble and the file's own extension disagree (a Game Gear
        // cartridge in Master System mode, or a misnamed file): neither fact
        // outranks the other, so the file is ambiguous and asks.
        ambiguous_between(
            &detect("game.sms", &synthetic_media::tmr_sega_cartridge(7)),
            &["MasterSystem", "GameGear"],
        );
        ambiguous_between(
            &detect("game.gg", &synthetic_media::tmr_sega_cartridge(4)),
            &["MasterSystem", "GameGear"],
        );
    }

    #[test]
    fn a_32x_file_whose_header_says_genesis_asks_instead_of_being_confirmed() {
        let mut rom = synthetic_media::sega32x_bin(0x400);
        rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
        let report = detect("game.32x", &rom);
        assert_ne!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
        assert!(report.requires_confirmation);
        assert!(report.candidates.iter().any(|c| c.platform == "Sega 32X"));
        // Without the extension's say-so the documented name is what it is:
        // a known limit, stated in the CHANGELOG.
        confirmed(&detect("game.bin", &rom), "MegaDrive");
    }

    #[test]
    fn an_undocumented_sega_console_name_is_family_evidence_not_a_confirmation() {
        let mut rom = synthetic_media::megadrive_bin(0x400);
        rom[0x100..0x110].copy_from_slice(b"SEGA PICO       ");
        let report = detect("game.md", &rom);
        assert_ne!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
        assert!(report.requires_confirmation);
        assert!(report.candidates.iter().any(|c| c.platform == "MegaDrive"));
        let report = detect("game.bin", &rom);
        assert_ne!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
    }

    #[test]
    fn a_sega_cd_boot_sector_is_a_sega_cd_not_a_mega_drive_cartridge() {
        confirmed(
            &detect("disc.iso", &synthetic_media::segacd_iso()),
            "Sega CD",
        );
        confirmed(
            &detect("disc.bin", &synthetic_media::segacd_iso()),
            "Sega CD",
        );
    }

    #[test]
    fn a_shared_signature_alone_never_confirms_a_platform() {
        // `PLAYSTATION` in the volume descriptor with no SYSTEM.CNF.
        let mut image = vec![0u8; 0x8800];
        image[0x8008..0x8013].copy_from_slice(b"PLAYSTATION");
        ambiguous_between(&detect("disc.iso", &image), &["PSX", "PS2"]);

        // `TMR SEGA` with a region nibble the header module does not know.
        ambiguous_between(
            &detect("game.bin", &synthetic_media::tmr_sega_cartridge(0xF)),
            &["MasterSystem", "GameGear"],
        );

        // `ZXTape!` is shared by the Spectrum and the Amstrad CPC.
        ambiguous_between(
            &detect("tape.tzx", &synthetic_media::zx_tzx()),
            &["ZX Spectrum", "Amstrad CPC"],
        );

        // `NINTENDO` at the Pokémon Mini offset is corroborating only.
        let mut rom = vec![0u8; 0x2200];
        let rule = crate::platform::platform_by_id("Pokemon Mini")
            .unwrap()
            .magic[0];
        rom[rule.offset as usize..rule.offset as usize + rule.bytes.len()]
            .copy_from_slice(rule.bytes);
        let report = detect("game.min", &rom);
        assert_ne!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
        assert!(report.requires_confirmation);
    }

    #[test]
    fn a_folder_that_contradicts_a_32x_header_still_wins_but_only_as_probable() {
        let report = detect_in(
            "megadrive",
            "game.bin",
            &synthetic_media::sega32x_bin(0x400),
        );
        assert_eq!(report.platform, Some("MegaDrive"), "{report:?}");
        assert_eq!(report.confidence, DetectionConfidence::Probable);
        assert!(report.requires_confirmation);
        assert!(report.candidates.iter().any(|c| c.platform == "Sega 32X"));

        let agreeing = detect_in("sega32x", "game.bin", &synthetic_media::sega32x_bin(0x400));
        assert_eq!(agreeing.platform, Some("Sega 32X"));
        assert_eq!(agreeing.confidence, DetectionConfidence::Confirmed);
    }

    #[test]
    fn decisive_evidence_outranks_the_shared_signature_it_sits_beside() {
        // A PS2 disc still carries the shared `PLAYSTATION` bytes the PS1
        // rule matches; BOOT2= decides and PS1 remains a visible candidate.
        let report = detect("game.iso", &synthetic_media::ps2_iso());
        confirmed(&report, "PS2");
        assert!(report.candidates.iter().any(|c| c.platform == "PSX"));
    }
}

mod inspection_completeness {
    //! A "no platform" verdict is only a verdict when every read the
    //! detector tried completed; otherwise the report says so.
    use crate::platform::DetectionConfidence;
    use crate::platform::detect::{DetectionRequest, detect_platform_report};
    use crate::synthetic_media;

    fn detect(name: &str, bytes: &[u8]) -> crate::platform::PlatformDetectionReport {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("unsorted");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(name);
        std::fs::write(&path, bytes).unwrap();
        let mut request = DetectionRequest::new(&path, &root);
        request.read_signatures = true;
        detect_platform_report(&request)
    }

    #[test]
    fn a_completed_inspection_reports_no_problems_whatever_it_concludes() {
        let confirmed = detect("game.md", &synthetic_media::megadrive_bin(0x400));
        assert_eq!(confirmed.confidence, DetectionConfidence::Confirmed);
        assert!(confirmed.inspection_problems.is_empty(), "{confirmed:?}");
        let mut pico = synthetic_media::megadrive_bin(0x400);
        pico[0x100..0x110].copy_from_slice(b"SEGA PICO       ");
        let ambiguous = detect("game.md", &pico);
        assert_ne!(ambiguous.confidence, DetectionConfidence::Confirmed);
        assert!(ambiguous.inspection_problems.is_empty(), "{ambiguous:?}");
    }

    #[test]
    fn a_read_that_fails_after_the_first_bytes_is_reported_as_incomplete() {
        crate::safe_read::FAIL_READS_AT_OR_BEYOND
            .with(|fault| *fault.borrow_mut() = Some(("game.md".into(), 0x80)));
        let report = detect("game.md", &synthetic_media::megadrive_bin(0x400));
        crate::safe_read::FAIL_READS_AT_OR_BEYOND.with(|fault| *fault.borrow_mut() = None);
        assert_ne!(
            report.confidence,
            DetectionConfidence::Confirmed,
            "{report:?}"
        );
        assert!(!report.inspection_problems.is_empty(), "{report:?}");
        assert!(
            report
                .inspection_problems
                .iter()
                .any(|p| p.contains("0x100") || p.contains("prefix")),
            "{report:?}"
        );
    }

    #[test]
    fn a_snapshot_replaced_under_inspection_is_reported_as_incomplete() {
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = fired.clone();
        crate::zx_spectrum_snapshot::BETWEEN_OPEN_AND_READ.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |opened: &std::path::Path| {
                if !flag.get() {
                    flag.set(true);
                    std::fs::write(opened, b"replaced").unwrap();
                }
            }));
        });
        let report = detect("game.z80", &synthetic_media::zx_z80_v1());
        crate::zx_spectrum_snapshot::BETWEEN_OPEN_AND_READ.with(|hook| *hook.borrow_mut() = None);
        assert!(fired.get());
        assert!(
            report
                .inspection_problems
                .iter()
                .any(|p| p.contains("changed")),
            "{report:?}"
        );
        assert_ne!(report.confidence, DetectionConfidence::Confirmed);
    }
}

/// The scan consequence of the Sega Pico entry (owner approval 2026-11-10 is
/// for development only; the live library is not rescanned by this change):
/// a `sega-pico` folder now names Sega Pico, while a Mega Drive folder and a
/// Mega Drive header keep reading as Mega Drive. The Pico header is
/// deliberately not a registry magic rule.
#[test]
fn phone_and_palm_folders_are_known_and_their_extensions_prove_nothing() {
    for (folder, platform) in [
        ("j2me", "J2ME"),
        ("Java ME", "J2ME"),
        ("palm", "Palm OS"),
        ("palm-os", "Palm OS"),
    ] {
        assert_eq!(platform_for_folder(folder), Some(platform), "{folder}");
    }
    for extension in ["jar", "prc", "pdb"] {
        let found = detect(&format!("{ROOT}/misc/Game.{extension}"));
        assert!(found.requires_confirmation, ".{extension}: {found:?}");
    }
}

#[test]
fn a_sega_pico_folder_is_sega_pico_and_mega_drive_folders_are_unchanged() {
    for folder in [
        "sega-pico",
        "Sega Pico",
        "pico",
        "kids-pico",
        "segatoys-pico",
    ] {
        assert_eq!(platform_for_folder(folder), Some("Sega Pico"), "{folder}");
        let zip = detect(&format!("{ROOT}/{folder}/Anpanman (Japan).zip"));
        assert_eq!(zip.platform, Some("Sega Pico"), "{folder}");
    }
    for folder in ["megadrive", "genesis", "md"] {
        assert_eq!(platform_for_folder(folder), Some("MegaDrive"), "{folder}");
    }
    // Extension-only files outside any system folder:
    // `.md` was already ambiguous (Sega 32X lists it too); the Pico is one
    // more named candidate, never a new decision.
    let md = detect(&format!("{ROOT}/misc/Game.md"));
    assert_eq!(md.platform, None, "{md:?}");
    let named: Vec<_> = md.candidates.iter().map(|c| c.platform).collect();
    assert_eq!(named, ["MegaDrive", "Sega 32X", "Sega Pico"]);
    assert_eq!(
        detect(&format!("{ROOT}/misc/Game.smd")).platform,
        Some("MegaDrive")
    );
    let tree = TempTree::new("pico-header-registry");
    let mut rom = vec![0u8; 0x400];
    rom[0x100..0x109].copy_from_slice(b"SEGA PICO");
    let path = tree.file("megadrive/Pico Game.md", &rom);
    let report =
        detect_platform_report(&DetectionRequest::new(&path, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("MegaDrive"), "{report:?}");
    let pico = platform_by_id("Sega Pico").expect("registered");
    assert!(pico.magic.is_empty());
    assert!(pico.conflicts_with.contains(&"MegaDrive"));
    assert!(pico.accepts_extension("zip") && !pico.accepts_extension("pco"));
}

#[test]
fn a_prg_alone_never_names_a_commodore_machine() {
    let report = detect(&format!("{ROOT}/unsorted/game.prg"));
    assert_eq!(report.platform, None);
    assert!(report.requires_confirmation);
    let names: Vec<_> = report.candidates.iter().map(|c| c.platform).collect();
    for expected in [
        "Commodore 64",
        "Commodore 128",
        "VIC-20",
        "Commodore 16",
        "Commodore Plus-4",
    ] {
        assert!(
            names.contains(&expected),
            "{expected} missing from {names:?}"
        );
    }
}

#[test]
fn a_prg_follows_folder_evidence_and_c16_plus4_folders_are_never_c64() {
    assert_eq!(
        detect(&format!("{ROOT}/c64/game.prg")).platform,
        Some("Commodore 64")
    );
    assert_eq!(
        detect(&format!("{ROOT}/vic20/game.prg")).platform,
        Some("VIC-20")
    );
    assert_eq!(
        detect(&format!("{ROOT}/c128/game.prg")).platform,
        Some("Commodore 128")
    );
    for (folder, platform) in [
        ("c16", "Commodore 16"),
        ("commodore16", "Commodore 16"),
        ("c116", "Commodore 16"),
        ("plus4", "Commodore Plus-4"),
        ("plus-4", "Commodore Plus-4"),
        ("commodore-plus-4", "Commodore Plus-4"),
    ] {
        let report = detect(&format!("{ROOT}/{folder}/game.prg"));
        assert_eq!(report.platform, Some(platform), "{folder}");
        assert_ne!(report.platform, Some("Commodore 64"), "{folder}");
    }
}

#[test]
fn c16_and_plus4_are_distinct_but_equivalent_ted_machines() {
    assert_eq!(
        platform_for_alias("c16").map(|p| p.id),
        Some("Commodore 16")
    );
    assert_eq!(
        platform_for_alias("plus4").map(|p| p.id),
        Some("Commodore Plus-4")
    );
    assert_eq!(
        equivalent_platform_ids("Commodore 16"),
        vec!["Commodore Plus-4"]
    );
    assert_eq!(
        equivalent_platform_ids("Commodore Plus-4"),
        vec!["Commodore 16"]
    );
    for id in ["Commodore 16", "Commodore Plus-4"] {
        assert!(
            equivalent_platform_ids("Commodore 64")
                .iter()
                .all(|e| *e != id)
        );
        assert!(equivalent_platform_ids("VIC-20").iter().all(|e| *e != id));
    }
}

#[test]
fn a_c16_tape_header_names_the_c16_and_contradicts_a_c64_folder() {
    let tree = TempTree::new("commodore-tap-c16");
    let mut tap = Vec::from(&b"C64-TAPE-RAW"[..]);
    tap.extend([2, 2, 0, 0]);
    tap.extend(1_u32.to_le_bytes());
    tap.push(0xaa);
    let loose = tree.file("unsorted/c16.tap", &tap);
    let report =
        detect_platform_report(&DetectionRequest::new(&loose, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("Commodore 16"));
    assert_eq!(report.confidence, DetectionConfidence::Confirmed);

    // Filed under c64/ by mistake: the folder still answers, but only as
    // Probable with the C16 on show, so the wrong assignment is visible and
    // waits for a person instead of being confirmed as a C64 tape.
    let misfiled = tree.file("c64/c16.tap", &tap);
    let report =
        detect_platform_report(&DetectionRequest::new(&misfiled, tree.path()).inspecting_content());
    assert_ne!(report.confidence, DetectionConfidence::Confirmed);
    assert!(report.requires_confirmation);
    assert!(
        report
            .candidates
            .iter()
            .any(|c| c.platform == "Commodore 16"),
        "{:?}",
        report.candidates
    );
}

/// #753 acceptance at 3e641d7c read "a Amstrad CPC game". Every registry id
/// and display name is listed here with its article, so a new system is read
/// aloud once before it ships.
#[test]
fn every_system_name_takes_the_article_it_is_spoken_with() {
    let an = [
        "Acorn Archimedes",
        "Acorn Atom",
        "Acorn Electron",
        "Acorn Risc PC",
        "Aleck 64",
        "Amiga",
        "Amiga CD32",
        "AmigaCD32",
        "Amstrad CPC",
        "Amstrad GX4000",
        "AmstradGX4000",
        "Apple II",
        "Apple IIGS",
        "Apple Macintosh",
        "Arcade",
        "Atari 2600",
        "Atari 5200",
        "Atari 7800",
        "Atari 8-bit",
        "Atari Jaguar",
        "Atari Lynx",
        "Atari ST",
        "Atari2600",
        "Atari5200",
        "Atari7800",
        "AtariST",
        "Enterprise",
        "Enterprise 64/128",
        "Epoch Game Pocket Computer",
        "FM Towns",
        "Intellivision",
        "Interton VC 4000",
        "MS-DOS",
        "MSX",
        "MSX turbo R",
        "MSX turboR",
        "MSX2",
        "N64",
        "NEC PC-8801",
        "NEC PC-98",
        "NEC PC-9801",
        "NES",
        "NUON",
        "Oric",
        "RCA Studio II",
        "SC-3000",
        "SG-1000",
        "Xbox",
        "Xbox360",
    ];
    let mut seen = Vec::new();
    for platform in PLATFORMS {
        for name in [platform.id, platform.display_name] {
            let said = with_article(name);
            let expected = if an.contains(&name) { "an" } else { "a" };
            assert_eq!(said, format!("{expected} {name}"));
            if expected == "an" && !seen.contains(&name) {
                seen.push(name);
            }
        }
    }
    seen.sort_unstable();
    assert_eq!(seen, an, "a name listed here is no longer in the registry");
    assert_eq!(with_article("Amstrad CPC"), "an Amstrad CPC");
    assert_eq!(with_article("Sega Saturn"), "a Sega Saturn");
    assert_eq!(
        with_article("Super Nintendo Entertainment System"),
        "a Super Nintendo Entertainment System"
    );
    assert_eq!(with_article("SNES"), "a SNES");
    assert_eq!(with_article("MAME"), "a MAME");
}

/// A Dragon 32/64 collection folder (`dragon-32-slash-64`) names its system:
/// its `.cas` files are no longer left with no known system.
#[test]
fn dragon_collection_folders_resolve_to_the_dragon_platform() {
    for folder in [
        "dragon-32-slash-64",
        "Dragon 32",
        "dragon64",
        "Dragon 32-64 (TOSEC)",
    ] {
        assert_eq!(
            detect::platform_for_folder_name(folder).map(|platform| platform.id),
            Some("Dragon / Tandy CoCo"),
            "{folder}"
        );
    }
}

/// Every folder name the owner's RomM / ES-DE collections use for a system the
/// registry did not know. Recognised, not playable: no emulator is implied.
#[test]
fn recovered_collection_folder_names_resolve_to_their_own_system() {
    for (folder, expected) in [
        ("sufami-turbo", "Sufami Turbo"),
        ("sufami", "Sufami Turbo"),
        ("fairchild-channel-f", "Channel F"),
        ("channelf", "Channel F"),
        ("fds", "Famicom Disk System"),
        ("mega-duck-slash-cougar-boy", "Mega Duck"),
        ("megaduck", "Mega Duck"),
        ("myvision", "My Vision"),
        ("videopac-g7400", "Videopac G7400"),
        ("sc3000", "SC-3000"),
        ("sg1000", "SG-1000"),
        ("SG-1000", "SG-1000"),
        ("yamaha-copera", "Yamaha Copera"),
        ("epoch-game-pocket-computer", "Game Pocket Computer"),
        ("rca-studio-ii", "RCA Studio II"),
        ("aleck64", "Aleck 64"),
        ("sharp-mz-80k7008001500", "Sharp MZ"),
        ("sharp-mz-2200", "Sharp MZ-2200"),
        ("x1", "Sharp X1"),
        ("ti-994a", "TI-99/4A"),
        ("ti99", "TI-99/4A"),
        ("game-dot-com", "Game.com"),
        ("gamecom", "Game.com"),
        ("visicom", "Visicom"),
        ("creativision", "CreatiVision"),
        ("crvision", "CreatiVision"),
        ("vsmile", "V.Smile"),
        ("sanyo-mbc-550", "Sanyo MBC-550"),
        ("telenova-compis", "Telenova Compis"),
        ("nuon", "NUON"),
        ("leapster", "Leapster"),
        ("project-egg", "Project EGG"),
        ("gizmondo", "Gizmondo"),
        ("pasopia", "Pasopia"),
        ("zeebo", "Zeebo"),
    ] {
        assert_eq!(platform_for_folder(folder), Some(expected), "{folder}");
        let platform = platform_by_id(expected).expect("registered");
        assert!(
            platform.preferred_emulator.is_none(),
            "{expected} must not imply an emulator route"
        );
    }
    // The DSi is not folded into the Nintendo DS, and until the header's unit
    // code is read its folder names no system at all (owner, 31 Dec 2026).
    for folder in ["nintendo-dsi", "dsi", "nintendo-dsiware", "dsiware"] {
        assert_eq!(platform_for_folder(folder), None, "{folder}");
    }
}

/// Owner, 31 Dec 2026: a folder that names a system with no emulator route
/// never outranks what the file shows for a playable system, and names only
/// files that show nothing better.
#[test]
fn a_folder_only_system_never_takes_a_file_that_shows_a_playable_system() {
    let tree = TempTree::new("folder-only-never-takes");
    // A DS cartridge (unit code 00) and a DSi-enhanced one (02) in a DSi
    // folder stay Nintendo DS.
    for (name, unit) in [("Plain.nds", 0_u8), ("Enhanced.nds", 2_u8)] {
        let mut rom = vec![0_u8; 0x200];
        rom[0x12] = unit;
        let target = tree.file(&format!("nintendo-dsi/{name}"), &rom);
        let report = detect_platform_report(
            &DetectionRequest::new(&target, tree.path()).inspecting_content(),
        );
        assert_eq!(report.platform, Some("Nintendo DS"), "{name}");
    }
    // A `.fds` disk under `fds/` stays with the system it can be played as.
    let disk = tree.file("fds/Disk.fds", b"FDS\x1a");
    let report =
        detect_platform_report(&DetectionRequest::new(&disk, tree.path()).inspecting_content());
    assert_ne!(report.platform, Some("Famicom Disk System"));
    assert_ne!(report.deciding_source, Some(DetectionSource::FolderAlias));
    // A file that shows nothing better is still named by the folder.
    let unknown = tree.file("zeebo/Some.dat", b"nothing to see");
    let report =
        detect_platform_report(&DetectionRequest::new(&unknown, tree.path()).inspecting_content());
    assert_eq!(report.platform, Some("Zeebo"));
    assert_eq!(report.deciding_source, Some(DetectionSource::FolderAlias));
}

#[test]
fn a_mega_drive_bin_or_md_in_a_folder_only_folder_stays_mega_drive() {
    let tree = TempTree::new("project-egg-bin");
    // A real Mega Drive header. `.bin` and `.md` are endings playable systems
    // use too, so a folder naming a system with no emulator route never takes
    // the file (owner, 31 Dec 2026).
    let mut package = vec![0_u8; 0x200];
    package[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    for folder in [
        "project-egg",
        "fairchild-channel-f",
        "mega-duck-slash-cougar-boy",
    ] {
        for name in ["Game.bin", "Game.md"] {
            let file = tree.file(&format!("{folder}/{name}"), &package);
            let report = detect_platform_report(
                &DetectionRequest::new(&file, tree.path()).inspecting_content(),
            );
            assert_eq!(report.platform, Some("MegaDrive"), "{folder}/{name}");
        }
    }
    let target = tree.file("project-egg/Some Package.bin", &package);
    // Still listed as a package of that folder, so it is not lost.
    assert_eq!(
        crate::archive_kind_in_root(&target, tree.path()),
        Some(crate::ArchiveKind::DirectGameImage),
        "a `.bin` under project-egg is listed, as a package of that folder"
    );
    assert_eq!(
        crate::detect_platform_from_folder_alias_with_match(&target, tree.path())
            .map(|(platform, _)| platform),
        Some("Project EGG")
    );
    // A folder that names a system the scan has no listing for is only a
    // hint: a real Mega Drive cartridge header there is still listed, as Mega
    // Drive (owner, 31 Dec 2026), never left out.
    let elsewhere = tree.file("zeebo/Some.bin", &package);
    assert_eq!(
        crate::archive_kind_in_root(&elsewhere, tree.path()),
        Some(crate::ArchiveKind::MegaDriveRom)
    );

    // Control: the same bytes in a folder that names nothing still read as before.
    let control = tree.file("unsorted/mystery.bin", &package);
    assert_eq!(
        crate::archive_kind_in_root(&control, tree.path()),
        Some(crate::ArchiveKind::MegaDriveRom)
    );
}

/// Owner, 31 Dec 2026: a valid Mega Drive cartridge is listed whatever folder
/// it is in; a folder name is a hint, never a filter. A text file with the
/// same ending is still never a game.
#[test]
fn a_mega_drive_cartridge_is_listed_whatever_folder_it_is_in() {
    let tree = TempTree::new("md-in-other-folders");
    let mut rom = vec![0_u8; 0x200];
    rom[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    for folder in [
        "fairchild-channel-f",
        "mega-duck-slash-cougar-boy",
        "project-egg",
        "zeebo",
        "unsorted",
    ] {
        let file = tree.file(&format!("{folder}/Game.md"), &rom);
        assert_eq!(
            crate::archive_kind_in_root(&file, tree.path()),
            Some(crate::ArchiveKind::MegaDriveRom),
            "{folder}/Game.md is not listed"
        );
    }
    for folder in ["fairchild-channel-f", "project-egg", "unsorted"] {
        let readme = tree.file(
            &format!("{folder}/README.md"),
            b"# Notes\nnot a cartridge\n",
        );
        assert_eq!(
            crate::archive_kind_in_root(&readme, tree.path()),
            None,
            "{folder}/README.md"
        );
    }
}
