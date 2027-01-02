//! A CHD PlayStation disc against a Redump catalogue, end to end on a
//! synthetic chdman fixture and a disposable database: scan -> audit (every
//! track hashed as Redump hashed its `.bin`) -> saved identity -> freshness.
use super::*;
use crate::dat::chd_track_audit::TRACK_SHA1;
use crate::dat::library_identity_summary::{DatProvenanceFreshness, LibraryItemHashes};
use crate::dat::limits::DatLimits;
use crate::dat::sources::DatSourceKind;
use crate::dat::sources::audit_cache::AuditCacheConfig;
use crate::dat::sources::audit_run::{DatAuditRequest, run_dat_audit_with_cache};
use crate::safe_read::TrustedRoots;
use std::sync::atomic::AtomicBool;

const SOURCE: &str = "redump-psx";

/// The two `.bin` files `redump-two-track.chd` was made from (see the
/// fixture README): name, size, CRC32, SHA-1.
const TRACKS: [(&str, u64, &str, &str); 2] = [
    (
        "Orbit (USA) (Track 1).bin",
        17 * 2352,
        "bf087800",
        "d4328d4793fcda7bec74fc60d1673c4ff690e911",
    ),
    (
        "Orbit (USA) (Track 2).bin",
        20 * 2352,
        "1f945bd7",
        "f069e31530b95e014867af48b14ad8c7f6df0c4a",
    ),
];

fn fixture() -> PathBuf {
    fixture_named("redump-two-track.chd")
}

fn fixture_named(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/chd_cdrom")
        .join(name)
}

/// A catalogue entry with a sheet and the given tracks.
fn game(name: &str, tracks: &[(&str, u64, &str, &str)]) -> String {
    let mut roms = format!(
        r#"<rom name="{name}.cue" size="200" sha1="{}"/>"#,
        "ab".repeat(20)
    );
    for (rom, size, crc, sha1) in tracks {
        roms.push_str(&format!(
            r#"<rom name="{rom}" size="{size}" crc="{crc}" sha1="{sha1}"/>"#
        ));
    }
    format!(r#"<game name="{name}">{roms}</game>"#)
}

struct Library {
    root: PathBuf,
    chd: PathBuf,
    database: Database,
}

fn library(catalogue: &str) -> Library {
    library_with(catalogue, &fixture())
}

fn library_with(catalogue: &str, chd_fixture: &Path) -> Library {
    let root = tempfile::tempdir().unwrap().keep();
    let games = root.join("games").join("psx");
    fs::create_dir_all(&games).unwrap();
    let chd = games.join("Orbit (USA).chd");
    fs::copy(chd_fixture, &chd).unwrap();
    fs::write(
        root.join("redump.dat"),
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Sony - PlayStation</name><version>2026-10-01</version><author>redump.org</author></header>{catalogue}</datafile>"#
        ),
    )
    .unwrap();
    let config = crate::Config {
        configured_source_roots: Some(vec![root.join("games")]),
        source_folders: vec![root.join("games")],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    crate::scan_and_persist(&mut database, &config, "test").unwrap();
    Library {
        root,
        chd,
        database,
    }
}

impl Library {
    /// The CHD's verdict in a fresh audit (which also saves the result).
    fn verdict(&mut self) -> crate::dat::audit::AuditVerdict {
        let chd = self.chd.clone();
        self.audit()
            .report
            .entries
            .into_iter()
            .find(|e| Path::new(&e.local_path) == chd)
            .expect("the CHD was audited")
            .verdict
    }

    fn audit(&mut self) -> crate::dat::sources::audit_run::DatAuditOutcome {
        let outcome = run_dat_audit_with_cache(
            &DatAuditRequest {
                source_id: SOURCE.into(),
                source_display_name: "Redump PSX".into(),
                dat_path: self.root.join("redump.dat"),
                dat_kind: DatSourceKind::File,
                scan_root: self.root.join("games"),
                limits: DatLimits::default(),
                policy: None,
                platform: None,
            },
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::Disabled,
        )
        .unwrap();
        self.database
            .persist_library_dat_identities_from_audit(&outcome)
            .unwrap();
        outcome
    }

    fn summary(&self) -> Option<crate::dat::library_identity_summary::LibraryDatIdentitySummary> {
        let archive = self
            .database
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|a| a.absolute_path == self.chd)
            .expect("the CHD is a library entry");
        self.database
            .library_dat_identity_summary_for_item(
                archive.id,
                SOURCE,
                Some(&LibraryItemHashes {
                    size_bytes: archive.size_bytes,
                    ..Default::default()
                }),
                None,
                true,
            )
            .unwrap()
    }
}

#[test]
fn a_chd_whose_every_track_matches_redump_is_saved_verified_and_current() {
    let mut lib = library(&game("Orbit (USA)", &TRACKS));
    let outcome = lib.audit();
    let entry = outcome
        .report
        .entries
        .iter()
        .find(|e| Path::new(&e.local_path) == lib.chd)
        .expect("the CHD was audited");
    assert_eq!(
        entry.verdict,
        crate::dat::audit::AuditVerdict::Exact {
            game_name: "Orbit (USA)".into(),
            rom_name: "Orbit (USA) (Track 1).bin".into(),
            algorithm: TRACK_SHA1,
        }
    );
    let summary = lib.summary().expect("an identity was saved for the CHD");
    assert!(summary.is_verified(), "{summary:?}");
    assert_eq!(
        summary.provenance_freshness,
        DatProvenanceFreshness::Current
    );

    // The same file, rewritten: the saved identity no longer describes it.
    let bytes = fs::read(&lib.chd).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&lib.chd, bytes).unwrap();
    let summary = lib.summary().unwrap();
    assert_ne!(
        summary.provenance_freshness,
        DatProvenanceFreshness::Current
    );
}

#[test]
fn a_chd_verified_track_by_track_identifies_its_system_and_offers_only_its_own_file_hashes() {
    let mut lib = library(&game("Orbit (USA)", &TRACKS));
    let mut outcome = lib.audit();
    let archive = lib
        .database
        .load_archives()
        .unwrap()
        .into_iter()
        .find(|a| a.absolute_path == lib.chd)
        .unwrap();
    let row = lib
        .database
        .library_dat_identity_for_item(archive.id, SOURCE)
        .unwrap()
        .expect("saved");
    // Strong enough to give a game with no system its system.
    assert!(crate::dat::identity::identifies_system(&row));
    outcome.platform = Some("PSX".into());
    let evidence = crate::platform::identity::PlatformIdentityEvidence::from_verified_dat(
        &outcome, &lib.chd, 1,
    )
    .expect("platform evidence");
    assert_eq!(evidence.platform, "PSX");
    // The catalogue's checksums are never offered (the row keeps none for a
    // CHD). The lookup hashes are the stored .chd file's own, marked as the
    // container's, with its size: they find only a copy of the same file.
    assert!(
        row.matched_entries
            .iter()
            .all(|entry| entry.checksums.is_empty())
    );
    let size = fs::metadata(&lib.chd).unwrap().len();
    let summary = lib.summary().unwrap();
    // Never shown as the hash the catalogue match was made on.
    assert_eq!(summary.hash_evidence.matched_value, None);
    let view = crate::game_identity_view::GameIdentityView::default()
        .with_lookup_hashes(&[(summary, row.clone())]);
    let lookup = view.lookup_hashes().expect("the file's own hashes");
    assert_eq!(
        lookup.scope,
        crate::game_identity_view::LookupScope::ContainerFile
    );
    assert_eq!(lookup.size_bytes, Some(size));
    for (algorithm, own) in [
        ("SHA-1", &row.audited_hashes.sha1),
        ("MD5", &row.audited_hashes.md5),
        ("CRC32", &row.audited_hashes.crc32),
    ] {
        let own = own.as_deref().expect("audited").to_ascii_lowercase();
        assert_eq!(lookup.value(algorithm), Some(own.as_str()), "{algorithm}");
    }
    // None of them is a track's catalogue hash.
    for (_, _, crc, sha1) in TRACKS {
        assert!(lookup.checksums.iter().all(|(_, v)| v != crc && v != sha1));
    }
}

#[test]
fn a_chd_is_not_verified_when_one_track_differs_or_is_missing() {
    use crate::dat::audit::AuditVerdict;
    let mut wrong = TRACKS;
    wrong[1].3 = "f069e31530b95e014867af48b14ad8c7f6df0c40";
    let mut lib = library(&game("Orbit (USA)", &wrong));
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));

    // A catalogue disc with a third track the CHD does not have.
    let mut three: Vec<(&str, u64, &str, &str)> = TRACKS.to_vec();
    let sha1 = "cd".repeat(20);
    three.push(("Orbit (USA) (Track 3).bin", 2352, "0badc0de", &sha1));
    let mut lib = library(&game("Orbit (USA)", &three));
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));

    // Track 2 listed with a CRC only is not judged by SHA-1, so the disc is
    // not verified, though its first track (with a SHA-1) matches.
    let (name, size, crc, _) = TRACKS[1];
    let mut lib = library(&format!(
        r#"<game name="Orbit (USA)"><rom name="{}" size="{}" crc="{}" sha1="{}"/><rom name="{name}" size="{size}" crc="{crc}"/></game>"#,
        TRACKS[0].0, TRACKS[0].1, TRACKS[0].2, TRACKS[0].3
    ));
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
}

#[test]
fn a_chd_matching_a_bad_dump_or_undumped_track_is_never_verified() {
    for status in ["baddump", "nodump"] {
        // Every track matches its published hashes, but the catalogue marks
        // track 2 with `status`.
        let catalogue = game("Orbit (USA)", &TRACKS).replace(
            &format!(r#"<rom name="{}""#, TRACKS[1].0),
            &format!(r#"<rom name="{}" status="{status}""#, TRACKS[1].0),
        );
        assert!(catalogue.contains(status));
        let mut lib = library(&catalogue);
        assert!(
            matches!(
                lib.verdict(),
                crate::dat::audit::AuditVerdict::Ambiguous { .. }
            ),
            "{status}"
        );
        assert!(!lib.summary().is_some_and(|s| s.is_verified()), "{status}");
    }
}

#[test]
fn two_catalogue_discs_with_the_same_tracks_are_not_one_identity() {
    let mut lib = library(&format!(
        "{}{}",
        game("Orbit (USA)", &TRACKS),
        game("Orbit (USA) (Alt)", &TRACKS)
    ));
    assert!(matches!(
        lib.verdict(),
        crate::dat::audit::AuditVerdict::ExactMultipleCandidates { count: 2, .. }
    ));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));
    // Every track matched, but two catalogue discs: neither the saved row
    // nor the audit establishes a system.
    let mut outcome = lib.audit();
    let archive = lib
        .database
        .load_archives()
        .unwrap()
        .into_iter()
        .find(|a| a.absolute_path == lib.chd)
        .unwrap();
    if let Some(row) = lib
        .database
        .library_dat_identity_for_item(archive.id, SOURCE)
        .unwrap()
    {
        assert!(!crate::dat::identity::identifies_system(&row));
    }
    outcome.platform = Some("PSX".into());
    assert!(
        crate::platform::identity::PlatformIdentityEvidence::from_verified_dat(
            &outcome, &lib.chd, 1
        )
        .is_none()
    );
}

#[test]
fn a_chd_whose_tracks_cannot_be_hashed_is_never_called_missing_from_the_catalogue() {
    // A cooked MODE1/2048 track: the CHD has no raw sectors to hash.
    let mut lib = library_with(
        &game("Orbit (USA)", &TRACKS),
        &fixture_named("cooked-mode1.chd"),
    );
    assert_eq!(
        lib.verdict(),
        crate::dat::audit::AuditVerdict::NoUsableEvidence
    );
}

/// The fixture with one stretch of bytes replaced (by one of the same
/// length); `nth` picks which occurrence.
fn fixture_with(from: &[u8], to: &[u8], nth: usize, folder: &Path) -> PathBuf {
    assert_eq!(from.len(), to.len());
    let mut bytes = fs::read(fixture()).unwrap();
    let at: Vec<usize> = bytes
        .windows(from.len())
        .enumerate()
        .filter(|(_, window)| *window == from)
        .map(|(at, _)| at)
        .collect();
    let at = at[nth];
    bytes[at..at + to.len()].copy_from_slice(to);
    let path = folder.join(format!("changed-{nth}-{}.chd", String::from_utf8_lossy(to)));
    fs::write(&path, &bytes).unwrap();
    path
}

#[test]
fn a_chd_whose_track_list_could_lose_a_track_is_never_verified() {
    // Each change could make the audio track drop out of the list and leave
    // the data track to match a one-track catalogue entry. Every one must
    // leave the disc unverified, against one- and two-track entries alike.
    let folder = tempfile::tempdir().unwrap();
    let changed = [
        // A repeated track number.
        fixture_with(b"TRACK:2", b"TRACK:1", 0, folder.path()),
        // A track entry whose number is not a number.
        fixture_with(b"TRACK:2", b"TRACK:x", 0, folder.path()),
        // A track entry with a garbled optional number.
        fixture_with(b"PREGAP:10", b"PREGAP:1x", 0, folder.path()),
        // A track with no frames.
        fixture_with(b"FRAMES:20", b"FRAMES:00", 0, folder.path()),
        // The second track's entry under a tag nothing reads: only the
        // frame count shows the track is missing.
        fixture_with(b"CHT2", b"CHTX", 1, folder.path()),
    ];
    for chd in &changed {
        for tracks in [&TRACKS[..1], &TRACKS[..]] {
            let mut lib = library_with(&game("Orbit (USA)", tracks), chd);
            assert_eq!(
                lib.verdict(),
                crate::dat::audit::AuditVerdict::NoUsableEvidence,
                "{} against {} track(s)",
                chd.display(),
                tracks.len()
            );
        }
    }
}

#[test]
fn many_discs_screened_against_two_catalogues_are_each_read_once() {
    use crate::dat::chd_track_audit::{DECODED, audit_chd_tracks};
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    // More discs than the old list of eight remembered reads.
    let discs: Vec<std::path::PathBuf> = (0..12)
        .map(|n| {
            let path = lib.chd.with_file_name(format!("Orbit {n}.chd"));
            fs::copy(&lib.chd, &path).unwrap();
            path
        })
        .collect();
    let cancel = AtomicBool::new(false);
    for _catalogue in 0..2 {
        for disc in &discs {
            audit_chd_tracks(
                disc,
                &TrustedRoots::none(),
                &parsed.games,
                &index,
                &cancel,
                true,
            )
            .unwrap();
        }
    }
    let reads = DECODED.lock().unwrap();
    for disc in &discs {
        let n = reads.iter().filter(|p| *p == disc).count();
        assert_eq!(n, 1, "{} was read {n} times", disc.display());
    }
}

#[test]
fn a_disc_that_cannot_be_decoded_is_not_read_again_for_every_catalogue() {
    use crate::dat::chd_track_audit::{DECODED, audit_chd_tracks};
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    // Not a CHD at all: it hashes, but nothing can be decoded from it.
    let broken = lib.chd.with_file_name("Broken Disc.chd");
    fs::write(&broken, vec![7_u8; 100_000]).unwrap();
    let cancel = AtomicBool::new(false);
    for _catalogue in 0..28 {
        audit_chd_tracks(
            &broken,
            &TrustedRoots::none(),
            &parsed.games,
            &index,
            &cancel,
            false,
        )
        .unwrap();
    }
    let reads = DECODED.lock().unwrap();
    let n = reads.iter().filter(|p| **p == broken).count();
    assert_eq!(n, 1, "the disc was read {n} times for 28 catalogues");
}

#[test]
fn a_remembered_read_is_not_used_for_a_changed_file() {
    use crate::dat::chd_track_audit::audit_chd_tracks;
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    let judge = || {
        audit_chd_tracks(
            &lib.chd,
            &TrustedRoots::none(),
            &parsed.games,
            &index,
            &AtomicBool::new(false),
            true,
        )
        .unwrap()
        .verdict
    };
    assert!(matches!(
        judge(),
        crate::dat::audit::AuditVerdict::Exact { .. }
    ));
    fs::copy(fixture_named("cooked-mode1.chd"), &lib.chd).unwrap();
    assert_eq!(judge(), crate::dat::audit::AuditVerdict::NoUsableEvidence);
}

#[test]
fn a_remembered_read_is_not_used_when_this_run_may_not_read_the_file() {
    use crate::dat::audit::AuditVerdict;
    use crate::dat::chd_track_audit::audit_chd_tracks;
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    // A symlink inside the library, to the CHD beside it.
    let link = lib.chd.with_file_name("Orbit link.chd");
    std::os::unix::fs::symlink(&lib.chd, &link).unwrap();
    let judge = |trusted: &TrustedRoots| {
        audit_chd_tracks(
            &link,
            trusted,
            &parsed.games,
            &index,
            &AtomicBool::new(false),
            true,
        )
        .unwrap()
        .verdict
    };
    // A run that trusts the library follows it, and remembers the read.
    let library_root = TrustedRoots::from_paths([lib.root.join("games")]);
    assert!(matches!(judge(&library_root), AuditVerdict::Exact { .. }));
    // A run that trusts nothing may not follow it: the remembered read is not
    // an answer for it.
    assert_eq!(judge(&TrustedRoots::none()), AuditVerdict::NoUsableEvidence);
}

#[test]
fn a_chd_against_a_catalogue_that_is_not_redump_is_judged_by_the_files_it_lists() {
    let mut lib = library(&game("Orbit (USA)", &TRACKS));
    let dat = lib.root.join("redump.dat");
    let text = fs::read_to_string(&dat)
        .unwrap()
        .replace("redump.org", "someone");
    fs::write(&dat, text).unwrap();
    let outcome = lib.audit();
    // A list that names every track as a file of the disc is judged by those
    // files, strictly, whoever published it.
    assert!(
        outcome
            .report
            .entries
            .iter()
            .any(|e| Path::new(&e.local_path) == lib.chd)
    );
}

/// The four files `gdrom-synthetic.chd` was made from (see the fixture
/// README): a Dreamcast GD-ROM, whose Redump entry lists `.bin` data tracks
/// and `.raw` audio tracks.
const GD_TRACKS: [(&str, u64, &str, &str); 4] = [
    (
        "Orbit (USA) (Track 1).bin",
        10 * 2352,
        "82507f3d",
        "69c4aac33aadfada1608766d76df1b9d85eaffdd",
    ),
    (
        "Orbit (USA) (Track 2).raw",
        8 * 2352,
        "214fb15c",
        "3c7e340bd59574399d1c0edd67390199767a8a99",
    ),
    (
        "Orbit (USA) (Track 3).bin",
        12 * 2352,
        "15e75a2f",
        "8a961cfd46af6d60c6eb708f57223ccdb8100611",
    ),
    (
        "Orbit (USA) (Track 4).raw",
        6 * 2352,
        "d38ccddf",
        "a37af4feba8de09b9db0d5526246ca42a9c51914",
    ),
];

#[test]
fn a_gd_rom_chd_whose_every_track_matches_redump_is_verified() {
    let mut lib = library_with(
        &game("Orbit (USA)", &GD_TRACKS),
        &fixture_named("gdrom-synthetic.chd"),
    );
    assert_eq!(
        lib.verdict(),
        crate::dat::audit::AuditVerdict::Exact {
            game_name: "Orbit (USA)".into(),
            rom_name: "Orbit (USA) (Track 1).bin".into(),
            algorithm: TRACK_SHA1,
        }
    );
    assert!(lib.summary().is_some_and(|s| s.is_verified()));
}

#[test]
fn a_gd_rom_catalogue_listing_its_tracks_out_of_order_still_verifies() {
    let shuffled = [GD_TRACKS[2], GD_TRACKS[0], GD_TRACKS[3], GD_TRACKS[1]];
    let mut lib = library_with(
        &game("Orbit (USA)", &shuffled),
        &fixture_named("gdrom-synthetic.chd"),
    );
    assert!(matches!(
        lib.verdict(),
        crate::dat::audit::AuditVerdict::Exact { .. }
    ));
}

#[test]
fn a_gd_rom_chd_is_not_verified_when_an_audio_track_differs() {
    use crate::dat::audit::AuditVerdict;
    let mut wrong = GD_TRACKS;
    wrong[1].3 = "3c7e340bd59574399d1c0edd67390199767a8a90";
    let mut lib = library_with(
        &game("Orbit (USA)", &wrong),
        &fixture_named("gdrom-synthetic.chd"),
    );
    assert!(matches!(lib.verdict(), AuditVerdict::Ambiguous { .. }));
    assert!(!lib.summary().is_some_and(|s| s.is_verified()));
}

/// What `chdman extractcd` gives for the two-track fixture, turned into the
/// files a catalogue of files (TOSEC) lists: the data track as an `.iso`
/// (2048 bytes a sector), the audio track as a `.wav` (44-byte header), and
/// the whole disc as one image. Hashed outside EmuWiz.
const COOKED_DATA_TRACK: &str = "99c4255bada58f9eca2f7e96184b10bcc23c90b3";
const AUDIO_TRACK_AS_WAV: &str = "1ba45a525927988ae12a0fb411229e7f958c0227";
const WHOLE_DISC_IMAGE: &str = "7247c3465bf95028589153e71933ac8293c6c172";

fn audit_as_files(catalogue: &str) -> crate::dat::audit::AuditVerdict {
    let lib = library(catalogue);
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    crate::dat::chd_track_audit::audit_chd_files(
        &lib.chd,
        &TrustedRoots::none(),
        &parsed.games,
        &index,
        &AtomicBool::new(false),
        false,
    )
    .unwrap()
    .verdict
}

#[test]
fn a_chd_matches_a_catalogue_of_files_when_every_file_is_one_of_its_tracks() {
    use crate::dat::audit::AuditVerdict;
    let verdict = audit_as_files(&game(
        "Orbit (USA)",
        &[
            (
                "Orbit (USA)[Track 01 of 02].iso",
                17 * 2048,
                "00000000",
                COOKED_DATA_TRACK,
            ),
            (
                "Orbit (USA)[Track 02 of 02].wav",
                20 * 2352 + 44,
                "00000000",
                AUDIO_TRACK_AS_WAV,
            ),
        ],
    ));
    assert!(
        matches!(&verdict, AuditVerdict::Exact { game_name, algorithm, .. }
            if game_name == "Orbit (USA)" && *algorithm == TRACK_SHA1),
        "{verdict:?}"
    );
    // The same disc listed as one whole image.
    let whole = audit_as_files(&game(
        "Orbit (USA)",
        &[("Orbit (USA).img", 37 * 2352, "00000000", WHOLE_DISC_IMAGE)],
    ));
    assert!(matches!(whole, AuditVerdict::Exact { .. }), "{whole:?}");
}

/// The fixture with its audio track's pregap marked as not stored in the CHD
/// (the CHD keeps the track's own frames, as a Neo Geo CD's does).
fn without_stored_pregap(folder: &Path) -> PathBuf {
    fixture_with(b"PGTYPE:VAUDIO", b"PGTYPE:XAUDIO", 0, folder)
}

#[test]
fn an_audio_track_whose_pregap_is_not_stored_is_hashed_as_its_stored_frames_for_a_catalogue_of_files()
 {
    use crate::dat::audit::AuditVerdict;
    let folder = tempfile::tempdir().unwrap();
    let chd = without_stored_pregap(folder.path());
    // A catalogue of files (TOSEC): the `.wav` is the track without its
    // pregap, the `.cue` is not held by a CHD and is not compared.
    let files = library_with(
        &game(
            "Orbit (USA)",
            &[
                (
                    "Orbit (USA)[Track 01 of 02].iso",
                    17 * 2048,
                    "00000000",
                    COOKED_DATA_TRACK,
                ),
                (
                    "Orbit (USA)[Track 02 of 02].wav",
                    20 * 2352 + 44,
                    "00000000",
                    AUDIO_TRACK_AS_WAV,
                ),
            ],
        ),
        &chd,
    );
    let parsed =
        crate::dat::parsers::parse_dat_file(&files.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    let verdict = crate::dat::chd_track_audit::audit_chd_files(
        &files.chd,
        &TrustedRoots::none(),
        &parsed.games,
        &index,
        &AtomicBool::new(false),
        false,
    )
    .unwrap()
    .verdict;
    assert!(matches!(verdict, AuditVerdict::Exact { .. }), "{verdict:?}");
    // The same disc against a catalogue of raw per-track `.bin` files cannot
    // be compared: Redump's bytes include the pregap the CHD does not hold.
    let mut raw = library_with(&game("Orbit (USA)", &TRACKS), &chd);
    assert_eq!(raw.verdict(), AuditVerdict::NoUsableEvidence);
}

#[test]
fn a_chd_is_never_named_when_a_file_differs_or_is_left_over_or_lacking() {
    use crate::dat::audit::AuditVerdict;
    let wrong = "11".repeat(20);
    // One track differs.
    let differs = audit_as_files(&game(
        "Orbit (USA)",
        &[
            (
                "Orbit (USA)[Track 01 of 02].iso",
                17 * 2048,
                "00000000",
                COOKED_DATA_TRACK,
            ),
            (
                "Orbit (USA)[Track 02 of 02].wav",
                20 * 2352 + 44,
                "00000000",
                &wrong,
            ),
        ],
    ));
    assert!(
        matches!(differs, AuditVerdict::Ambiguous { .. }),
        "{differs:?}"
    );
    // The catalogue lists a track the disc does not have.
    let extra = audit_as_files(&game(
        "Orbit (USA)",
        &[
            (
                "Orbit (USA)[Track 01 of 03].iso",
                17 * 2048,
                "00000000",
                COOKED_DATA_TRACK,
            ),
            (
                "Orbit (USA)[Track 02 of 03].wav",
                20 * 2352 + 44,
                "00000000",
                AUDIO_TRACK_AS_WAV,
            ),
            (
                "Orbit (USA)[Track 03 of 03].wav",
                2352 + 44,
                "00000000",
                &wrong,
            ),
        ],
    ));
    assert!(matches!(extra, AuditVerdict::Ambiguous { .. }), "{extra:?}");
    // The disc has a track the catalogue does not list.
    let lacking = audit_as_files(&game(
        "Orbit (USA)",
        &[(
            "Orbit (USA)[Track 01 of 01].iso",
            17 * 2048,
            "00000000",
            COOKED_DATA_TRACK,
        )],
    ));
    assert!(
        matches!(lacking, AuditVerdict::Ambiguous { .. }),
        "{lacking:?}"
    );
    // Nothing of it is listed.
    let absent = audit_as_files(&game(
        "Other (USA)",
        &[("Other (USA).iso", 2048, "00000000", &wrong)],
    ));
    assert_eq!(absent, AuditVerdict::NotInDat);
}

#[test]
fn two_catalogue_entries_with_the_same_files_are_never_chosen_for_a_chd() {
    use crate::dat::audit::AuditVerdict;
    let tracks = [
        ("Disc.iso", 17 * 2048, "00000000", COOKED_DATA_TRACK),
        ("Disc.wav", 20 * 2352 + 44, "00000000", AUDIO_TRACK_AS_WAV),
    ];
    let both = format!(
        "{}{}",
        game("First (USA)", &tracks),
        game("Second (EU)", &tracks)
    );
    let verdict = audit_as_files(&both);
    assert!(
        matches!(
            verdict,
            AuditVerdict::ExactMultipleCandidates { count: 2, .. }
        ),
        "{verdict:?}"
    );
}

/// A list whose only disc entry is one whole-disc `.bin` (no `.cue`) still
/// names discs as files, so a CHD can be compared with it.
#[test]
fn a_list_of_whole_disc_bin_files_makes_a_chd_eligible() {
    use crate::dat::chd_track_audit::lists_disc_files;
    use crate::dat::model::{DatGameEntry, DatRomEntry};
    let entry = |name: &str| DatGameEntry {
        name: "Orbit".into(),
        roms: vec![DatRomEntry {
            name: name.into(),
            ..DatRomEntry::default()
        }],
        ..DatGameEntry::default()
    };
    assert!(lists_disc_files(&[entry("Orbit.bin")]));
    assert!(lists_disc_files(&[entry("Orbit.BIN")]));
    assert!(!lists_disc_files(&[entry("Orbit.zip")]));
}

/// Found in review, 2027-01-02: "Read these files again" and "Confirm
/// verification" took a kept read of an unchanged disc and gave it today's
/// date. A person's own read decodes the disc once, and what it finds
/// replaces what was kept.
#[test]
fn a_person_who_asks_for_a_read_gets_one_and_it_replaces_what_was_kept() {
    use crate::dat::audit::AuditVerdict;
    use crate::dat::chd_evidence_cache::ChdEvidenceCache;
    use crate::dat::chd_track_audit::{DECODED, KEPT_FOR_TEST, ReadingAfresh, audit_chd_tracks};
    let lib = library(&game("Orbit (USA)", &TRACKS));
    let parsed =
        crate::dat::parsers::parse_dat_file(&lib.root.join("redump.dat"), DatLimits::default())
            .unwrap()
            .dat;
    let index = crate::dat::index::DatIndex::build(&parsed);
    let judge = || {
        audit_chd_tracks(
            &lib.chd,
            &TrustedRoots::none(),
            &parsed.games,
            &index,
            &AtomicBool::new(false),
            false,
        )
        .unwrap()
        .verdict
    };
    let read = || {
        let reads = DECODED.lock().unwrap();
        reads.iter().filter(|path| **path == lib.chd).count()
    };
    let store = lib.root.join("kept.jsonl");
    KEPT_FOR_TEST.set(Some(ChdEvidenceCache::at(store.clone())));
    assert!(matches!(judge(), AuditVerdict::Exact { .. }));
    assert_eq!(read(), 1);
    // A kept line of this very file with the checksums of another disc.
    KEPT_FOR_TEST.with_borrow_mut(|kept| {
        let kept = kept.as_mut().unwrap();
        let (container, mut tracks, _) = kept.lookup(&lib.chd).unwrap();
        for track in &mut tracks {
            track.hashes = Some(Default::default());
            track.file_sha1s.clear();
        }
        kept.insert(&(container, tracks, None));
    });
    assert!(!matches!(judge(), AuditVerdict::Exact { .. }));
    assert_eq!(read(), 1, "an ordinary check takes the kept read");
    {
        let _asked = ReadingAfresh::begin();
        for _list in 0..3 {
            assert!(matches!(judge(), AuditVerdict::Exact { .. }));
        }
        assert_eq!(read(), 2, "read once for all lists of the run");
    }
    assert!(matches!(judge(), AuditVerdict::Exact { .. }));
    assert_eq!(read(), 2, "the new read is the kept one now");

    // The same with a disc that no longer gives any tracks.
    let good = KEPT_FOR_TEST
        .with_borrow(|kept| kept.as_ref().unwrap().lookup(&lib.chd))
        .unwrap();
    fs::write(&lib.chd, vec![7_u8; 100_000]).unwrap();
    KEPT_FOR_TEST.with_borrow_mut(|kept| {
        let kept = kept.as_mut().unwrap();
        let mut line = good.clone();
        line.0.fingerprint =
            crate::identity_source::hashing::FileFingerprint::observe(&lib.chd).unwrap();
        kept.insert(&line);
        kept.save();
    });
    assert!(matches!(judge(), AuditVerdict::Exact { .. }));
    {
        let _asked = ReadingAfresh::begin();
        assert_eq!(judge(), AuditVerdict::NoUsableEvidence);
    }
    assert_eq!(judge(), AuditVerdict::NoUsableEvidence);
    KEPT_FOR_TEST.with_borrow_mut(|kept| kept.as_mut().unwrap().save());
    assert_eq!(ChdEvidenceCache::at(store).lookup(&lib.chd), None);
    KEPT_FOR_TEST.set(None);
}
