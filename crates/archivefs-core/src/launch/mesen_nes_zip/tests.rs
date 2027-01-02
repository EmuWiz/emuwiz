use super::*;
use crate::launch::mesen_execution::{
    LaunchedMesenProcess, MesenLaunchPreflightErrorKind, MesenLaunchRequest,
    preflight_and_launch_mesen,
};
use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use crate::launch::process_spawn::CapturedFileIdentity;
use crate::patch_manager::MesenProfileDiscoveryRoots;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Synthetic cartridge data: `prg` and `chr` KiB of patterned bytes that
/// never begin with the iNES magic. Not game data.
fn member(prg_kib: usize, chr_kib: usize, seed: u8) -> Vec<u8> {
    (0..(prg_kib + chr_kib) * 1024)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) | 0x80)
        .collect()
}

fn crc_of(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

/// A `MesenNesDB.txt` row in Mesen 2's 16-column layout.
fn db_row(crc: u32, mapper: u16, prg: u32, chr: u32) -> String {
    format!("{crc:08X},NesNtsc,NROM,,,{mapper},{prg},{chr},0,0,0,0,h,0,,0\n")
}

/// An iNES 1.0 header for `mapper` with the given 16/8 KiB units.
fn ines(mapper: u8, prg16: u8, chr8: u8) -> [u8; 16] {
    let mut header = [0_u8; 16];
    header[..4].copy_from_slice(INES_MAGIC);
    header[4] = prg16;
    header[5] = chr8;
    header[6] = (mapper & 0x0F) << 4;
    header[7] = mapper & 0xF0;
    header
}

fn spaced_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A synthetic No-Intro headered NES catalogue: one game per entry, each
/// `(header, member, sha256 of the headered file)`.
fn headered_dat(version: &str, entries: &[([u8; 16], &[u8], String)]) -> String {
    let mut text = format!(
        "<?xml version=\"1.0\"?>\n<datafile>\n<header>\n<name>Nintendo - Nintendo Entertainment System (Headered)</name>\n<description>Nintendo - Nintendo Entertainment System (Headered) ({version})</description>\n<version>{version}</version>\n<homepage>No-Intro</homepage>\n<url>https://www.no-intro.org</url>\n</header>\n"
    );
    for (index, (header, member, sha256)) in entries.iter().enumerate() {
        text.push_str(&format!(
            "<game name=\"Game {index}\">\n<description>Game {index}</description>\n<rom name=\"Game {index}.nes\" size=\"{}\" sha256=\"{sha256}\" header=\"{}\"/>\n</game>\n",
            member.len() + 16,
            spaced_hex(header)
        ));
    }
    text.push_str("</datafile>\n");
    text
}

fn headered_sha(header: &[u8; 16], member: &[u8]) -> String {
    let mut bytes = header.to_vec();
    bytes.extend_from_slice(member);
    sha256_hex(&bytes)
}

fn write_zip(path: &Path, name: &str, bytes: &[u8]) {
    use std::io::Write as _;
    let mut writer = zip::write::ZipWriter::new(fs::File::create(path).unwrap());
    writer
        .start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap();
}

/// A disposable Mesen layout (scratch profile, stand-in program) and a
/// zipped NES game. The stand-in records the file it was given, then waits
/// for `release` before it exits. It is never the real emulator.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    profile: PathBuf,
    exe: PathBuf,
    zip: PathBuf,
    roots: MesenProfileDiscoveryRoots,
    // Last, so it is released after everything above: other tests count the
    // staged folders in the shared temporary directory.
    _serial: std::sync::MutexGuard<'static, ()>,
}

fn fixture(member_name: &str, member_bytes: &[u8]) -> Fixture {
    let serial = crate::launch::execution::tests::staging_serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = root.join("config/Mesen2");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join("settings.json"),
        br#"{"Preferences":{"SingleInstance":false}}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    let exe = root.join("bin/Mesen");
    fs::write(
        &exe,
        format!(
            "#!/bin/sh\nfor last; do :; done\nprintf '%s' \"$last\" > '{root}/given'\nwhile [ ! -e '{root}/release' ]; do sleep 0.02; done\n",
            root = root.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(root.join("library")).unwrap();
    let zip = root.join("library/Game (USA).zip");
    write_zip(&zip, member_name, member_bytes);
    let roots = MesenProfileDiscoveryRoots {
        home: root.clone(),
        xdg_config_home: root.join("config"),
        explicit_configuration_roots: vec![profile.clone()],
        explicit_executables: vec![exe.clone()],
        known_version_outputs: BTreeMap::from([(exe.clone(), "Mesen v2.1.1".into())]),
    };
    Fixture {
        _dir: dir,
        root,
        profile,
        exe,
        zip,
        roots,
        _serial: serial,
    }
}

impl Fixture {
    fn write_db(&self, rows: &str) {
        fs::write(self.profile.join(MESEN_NES_DB_FILE), rows).unwrap();
    }

    /// What the readiness page authorises: the ZIP, its member's verified
    /// key, the bound profile and program.
    fn request(&self, member_bytes: &[u8]) -> (MesenLaunchRequest, CanonicalIdentityStatus) {
        use crate::launch::version_probe::{
            ExecutableStamp, VersionEvidence, VersionSource, hash_regular_file, hex,
        };
        let meta = |p: &Path| CapturedFileIdentity::capture(&fs::symlink_metadata(p).unwrap());
        let key = sha256_hex(member_bytes);
        let request = MesenLaunchRequest {
            selected_content_path: self.zip.clone(),
            expected_platform_id: "NES".into(),
            expected_game_key: key.clone(),
            profile_id: format!("mesen:{}", self.profile.display()),
            expected_executable: self.exe.clone(),
            content_identity: meta(&self.zip),
            executable_identity: meta(&self.exe),
            config_identity: meta(&self.profile.join("settings.json")),
            expected_firmware_sha256: None,
            version_evidence: VersionEvidence {
                executable: self.exe.clone(),
                version: "2.1.1".into(),
                sha256: hex(&hash_regular_file(&self.exe).unwrap()),
                stamp: ExecutableStamp::of_path(&self.exe).unwrap(),
                source: VersionSource::SelfReportedEmbeddedMetadata,
            },
        };
        let identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "NES".into(),
            game_key: key,
        });
        (request, identity)
    }

    fn launch(
        &self,
        member_bytes: &[u8],
        evidence: MesenNesCatalogueEvidence,
    ) -> Result<LaunchedMesenProcess, crate::launch::mesen_execution::MesenLaunchPreflightError>
    {
        let (request, identity) = self.request(member_bytes);
        // A private sandbox root of its own, as every session test uses.
        let sandbox = self.root.join("sandbox");
        fs::create_dir_all(&sandbox).unwrap();
        crate::launch::mesen_execution::launch_mesen_with(
            &request,
            &self.roots,
            &identity,
            move || evidence,
            || crate::launch::safe_launch_sandbox::SandboxManager::open(&sandbox),
            &self.root.join("kept"),
        )
    }

    fn release(&self) {
        fs::write(self.root.join("release"), b"").unwrap();
    }

    /// The path the stand-in was given, once it has started.
    fn given(&self) -> PathBuf {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(text) = fs::read_to_string(self.root.join("given"))
                && !text.is_empty()
            {
                return PathBuf::from(text);
            }
            assert!(Instant::now() < deadline, "the stand-in never started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn wait_for_exit(process: &mut LaunchedMesenProcess) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while process.poll().is_none() {
        assert!(
            Instant::now() < deadline,
            "the stand-in exits once released"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A catalogue the configured-catalogue loader would produce for `path`.
fn catalogue(path: &Path) -> ConfiguredCatalogue {
    ConfiguredCatalogue {
        reference: crate::dat::catalogue_selection::CatalogueRef::local("nes-headered"),
        source_id: path.display().to_string(),
        display_name: "synthetic".into(),
        path: path.to_path_buf(),
        kind: DatSourceKind::File,
        sha256: Some(sha256_hex(&fs::read(path).unwrap())),
        revision: None,
        needs_system: false,
        older_part: false,
        naming: Default::default(),
    }
}

fn write_dat(f: &Fixture, name: &str, text: &str) -> ConfiguredCatalogue {
    let path = f.root.join(name);
    fs::write(&path, text).unwrap();
    catalogue(&path)
}

#[test]
fn a_headerless_dump_in_mesens_database_launches_natively_under_its_stem_as_nes() {
    let data = member(32, 8, 1);
    let f = fixture("Game (USA).unh", &data);
    f.write_db(&format!(
        "# MesenNesDB comment line\n{}",
        db_row(crc_of(&data), 0, 32, 8)
    ));
    let zip_before = fs::read(&f.zip).unwrap();
    let mut process = f
        .launch(&data, MesenNesCatalogueEvidence::default())
        .expect("a dump Mesen's own database names starts natively");
    let given = f.given();
    // Mesen gets the private session's copy of the extracted file.
    assert_eq!(given.file_name().unwrap(), "primary-00.nes");
    assert_eq!(
        fs::read(&given).unwrap(),
        data,
        "bytes unchanged, no header"
    );
    let staged = process
        .staged_path()
        .expect("the extracted file")
        .to_path_buf();
    assert_eq!(staged.file_name().unwrap(), "Game (USA).nes");
    assert_ne!(staged, given);
    assert_eq!(fs::read(&staged).unwrap(), data);
    assert_eq!(fs::read(&f.zip).unwrap(), zip_before, "ZIP never modified");
    f.release();
    wait_for_exit(&mut process);
}

#[test]
fn the_private_session_gives_mesen_the_database_that_accepted_a_headerless_dump() {
    let data = member(32, 8, 7);
    let f = fixture("Game (USA).unh", &data);
    let db = format!(
        "# MesenNesDB comment line\n{}",
        db_row(crc_of(&data), 0, 32, 8)
    );
    f.write_db(&db);
    // The stand-in records the database in its own (the session's) folder.
    fs::write(
        &f.exe,
        format!(
            "#!/bin/sh\ncp \"$XDG_CONFIG_HOME/Mesen2/{MESEN_NES_DB_FILE}\" '{root}/seen-db' 2>/dev/null\nfor last; do :; done\nprintf '%s' \"$last\" > '{root}/given'\nwhile [ ! -e '{root}/release' ]; do sleep 0.02; done\n",
            root = f.root.display()
        ),
    )
    .unwrap();
    let mut process = f
        .launch(&data, MesenNesCatalogueEvidence::default())
        .expect("a dump Mesen's own database names starts natively");
    f.given();
    assert_eq!(
        fs::read_to_string(f.root.join("seen-db")).ok().as_deref(),
        Some(db.as_str()),
        "Mesen in the session loads the database the route was decided on"
    );
    assert_eq!(
        fs::read_to_string(f.profile.join(MESEN_NES_DB_FILE)).unwrap(),
        db
    );
    f.release();
    wait_for_exit(&mut process);
}

#[test]
fn a_verified_dump_gets_the_catalogues_header_when_the_result_hashes_to_the_entry() {
    let data = member(16, 8, 2);
    let f = fixture("Game (USA).unh", &data);
    f.write_db("");
    let header = ines(18, 1, 1);
    let dat = write_dat(
        &f,
        "headered.dat",
        &headered_dat(
            "20261201-000000",
            &[(header, &data, headered_sha(&header, &data))],
        ),
    );
    let zip_before = fs::read(&f.zip).unwrap();
    let mut process = f
        .launch(
            &data,
            MesenNesCatalogueEvidence {
                library_verified: true,
                headered_catalogue: Some(dat),
            },
        )
        .expect("a verified dump with an exact catalogue header starts");
    let given = f.given();
    assert_eq!(given.file_name().unwrap(), "primary-00.nes");
    assert_eq!(
        process.staged_path().unwrap().file_name().unwrap(),
        "Game (USA).nes"
    );
    let mut expected = header.to_vec();
    expected.extend_from_slice(&data);
    assert_eq!(fs::read(&given).unwrap(), expected);
    assert_eq!(
        fs::metadata(given.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(fs::read(&f.zip).unwrap(), zip_before, "ZIP never modified");
    f.release();
    wait_for_exit(&mut process);
}

#[test]
fn a_catalogue_header_that_does_not_hash_to_its_entry_is_refused() {
    let data = member(16, 8, 3);
    let f = fixture("Game (USA).unh", &data);
    f.write_db("");
    let header = ines(18, 1, 1);
    // Right size and header, but the entry describes other bytes.
    let dat = write_dat(
        &f,
        "headered.dat",
        &headered_dat("v", &[(header, &data, sha256_hex(b"some other file"))]),
    );
    let error = f
        .launch(
            &data,
            MesenNesCatalogueEvidence {
                library_verified: true,
                headered_catalogue: Some(dat),
            },
        )
        .err()
        .expect("refused");
    assert_eq!(
        error.kind,
        MesenLaunchPreflightErrorKind::ContentFormatUnsupported
    );
    assert_eq!(error.detail, MESEN_NES_NO_VERIFIED_DATA);
    assert!(!f.root.join("given").exists(), "nothing was started");
    // The writer itself refuses a built file that does not hash as expected.
    let staged = crate::zip_cartridge_stage::stage_zip_cartridge_for_launch(&f.zip, "NES").unwrap();
    assert!(
        write_verified_header(staged.path(), &data, &header, &sha256_hex(b"other"))
            .unwrap_err()
            .contains("does not match the catalogue")
    );
}

#[test]
fn an_unknown_dump_is_refused_plainly_and_points_to_retroarch() {
    let data = member(16, 0, 4);
    let f = fixture("Game (USA).unh", &data);
    // Listed for other bytes only; the game is not verified.
    f.write_db(&db_row(crc_of(&data) ^ 1, 0, 16, 0));
    let header = ines(0, 1, 0);
    let dat = write_dat(
        &f,
        "headered.dat",
        &headered_dat("v", &[(header, &data, headered_sha(&header, &data))]),
    );
    let error = f
        .launch(
            &data,
            MesenNesCatalogueEvidence {
                library_verified: false,
                headered_catalogue: Some(dat),
            },
        )
        .err()
        .expect("refused");
    assert_eq!(error.detail, MESEN_NES_NO_VERIFIED_DATA);
    assert!(error.detail.contains("RetroArch"));
    assert!(!f.root.join("given").exists(), "nothing was started");
    // The readiness preview says the same before Play.
    let profile = crate::patch_manager::discover_mesen_profiles(&f.roots)
        .profiles
        .remove(0);
    assert_eq!(
        zipped_mesen_nes_preview(&f.zip, &profile, false).unwrap_err(),
        MESEN_NES_NO_VERIFIED_DATA
    );
    assert!(zipped_mesen_nes_preview(&f.zip, &profile, true).is_ok());
}

#[test]
fn a_mapper_conflict_with_mesens_database_is_settled_by_the_catalogue_header() {
    let data = member(32, 8, 5);
    let f = fixture("Game (USA).unh", &data);
    // Mesen's database names mapper 11; the catalogue says 34.
    f.write_db(&db_row(crc_of(&data), 11, 32, 8));
    let header = ines(34, 2, 1);
    let text = headered_dat("v", &[(header, &data, headered_sha(&header, &data))]);
    let dat = HeaderedNesDat::parse(text.as_bytes()).unwrap();
    let db = MesenNesDb::parse(&db_row(crc_of(&data), 11, 32, 8));
    assert_eq!(
        decide_mesen_nes_route(&data, Some(&db), Some(&dat), false).unwrap_err(),
        MESEN_NES_NO_VERIFIED_DATA,
        "never the native route against the catalogue"
    );
    // Without the catalogue entry, the database alone decides.
    assert_eq!(
        decide_mesen_nes_route(&data, Some(&db), None, false).unwrap(),
        MesenNesRoute::Native
    );
    let catalogue = write_dat(&f, "headered.dat", &text);
    let mut process = f
        .launch(
            &data,
            MesenNesCatalogueEvidence {
                library_verified: true,
                headered_catalogue: Some(catalogue),
            },
        )
        .expect("the verified header route starts it");
    let given = f.given();
    assert_eq!(given.file_name().unwrap(), "primary-00.nes");
    let bytes = fs::read(&given).unwrap();
    assert_eq!(
        crate::nes_header_evidence::parse_ines_header(&bytes[..16])
            .unwrap()
            .mapper,
        34,
        "the catalogue's mapper, not the database's"
    );
    f.release();
    wait_for_exit(&mut process);
}

/// Verified by a MAME software list only: it has no file name to give, but the
/// game is verified, so another catalogue's mapper does not stop Mesen's own.
#[test]
fn a_game_only_a_software_list_verified_starts_whatever_another_list_says() {
    let data = member(32, 8, 5);
    let f = fixture("Game (USA).unh", &data);
    let db = MesenNesDb::parse(&db_row(crc_of(&data), 11, 32, 8));
    let header = ines(34, 2, 1);
    let text = headered_dat("v", &[(header, &data, headered_sha(&header, &data))]);
    let headered = write_dat(&f, "headered.dat", &text);
    let catalogues = std::collections::HashMap::from([(headered.source_id.clone(), headered)]);
    let route = |proved: bool| {
        let proving: Option<&[String]> = proved.then_some(&[]);
        let evidence = MesenNesCatalogueEvidence::proved_by(proving, &catalogues);
        let dat = evidence.headered_catalogue.as_ref();
        let dat = dat.map(|one| load_headered_nes_dat(one).unwrap());
        decide_mesen_nes_route(&data, Some(&db), dat.as_ref(), evidence.library_verified)
    };
    assert_eq!(route(true), Ok(MesenNesRoute::Native));
    // Not verified at all: the catalogue's other mapper still counts.
    assert_eq!(route(false), Err(MESEN_NES_NO_VERIFIED_DATA.into()));
}

/// The same from the library's own saved check, through every step between.
#[test]
fn a_saved_software_list_match_is_read_from_the_library_as_verified() {
    use crate::dat::model::DatEcosystem;
    let game = crate::verified_game_fixture::VerifiedGameFixture::build().unwrap();
    let id = game.archive_id().unwrap();
    let evidence = || {
        mesen_nes_catalogue_evidence_at(
            &game.rom_path,
            &game.database_path,
            &game.config_dir.join("dat_sources.toml"),
        )
    };
    let save = |identity: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity| {
        crate::Database::open_or_create(&game.database_path)
            .unwrap()
            .persist_library_dat_identity(id, identity)
            .unwrap()
    };
    let updated = crate::database::LibraryDatIdentityPersistOutcome::Updated;
    assert!(evidence().library_verified, "by an ordinary catalogue");
    let mut saved = game.persisted_identity().unwrap().unwrap();
    saved.source.ecosystem = Some(DatEcosystem::MAMESoftwareList);
    // Such a list says nothing of its system: the person chose it.
    saved.source.configured_platform = Some(crate::verified_game_fixture::PLATFORM.into());
    assert_eq!(save(&saved), updated);
    let found = evidence();
    assert!(found.library_verified, "by a software list only");
    assert!(found.headered_catalogue.is_none());
    // A check without its proof verifies nothing.
    saved.audit_file = None;
    saved.source.catalogue_sha256 = None;
    assert_eq!(save(&saved), updated);
    assert!(!evidence().library_verified);
}

#[test]
fn the_extracted_copy_is_kept_while_mesen_runs_and_removed_after_it_exits() {
    let data = member(16, 8, 6);
    let f = fixture("Game (USA).unh", &data);
    f.write_db(&db_row(crc_of(&data), 0, 16, 8));
    let mut process = f
        .launch(&data, MesenNesCatalogueEvidence::default())
        .unwrap();
    let given = f.given();
    let staged = process.staged_path().unwrap().to_path_buf();
    let folder = staged.parent().unwrap().to_path_buf();
    for _ in 0..5 {
        assert!(process.poll().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        given.exists() && staged.exists(),
        "kept while Mesen may still read them"
    );
    f.release();
    wait_for_exit(&mut process);
    assert!(!folder.exists(), "removed once Mesen has exited");

    // Dropped while still running (EmuWiz closed): the extracted copy stays.
    fs::remove_file(f.root.join("release")).unwrap();
    fs::remove_file(f.root.join("given")).unwrap();
    let process = f
        .launch(&data, MesenNesCatalogueEvidence::default())
        .unwrap();
    let given = f.given();
    let staged = process.staged_path().unwrap().to_path_buf();
    drop(process);
    assert!(
        given.exists() && staged.exists(),
        "never removed under a running Mesen"
    );
    f.release();
    fs::remove_dir_all(staged.parent().unwrap()).unwrap();
}

#[test]
fn mesens_database_is_read_the_way_mesen_reads_it() {
    let text = "# comment,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15\n\
                0000ABCD,NesNtsc,NROM,,,0,32,8,0,0,0,0,h,0,,0\n\
                0000BEEF,NesNtsc,NROM,,,0,32\n\
                00001234,NesNtsc,A,,,1,128,0,0,0,0,0,h,0,,0\r\n\
                00001234,NesNtsc,B,,,4,128,0,0,0,0,0,h,0,,0\n";
    let db = MesenNesDb::parse(text);
    assert_eq!(
        db.lookup(0xABCD),
        Some(MesenNesDbEntry {
            mapper: 0,
            prg_rom_kib: 32,
            chr_rom_kib: 8
        })
    );
    assert_eq!(
        db.lookup(0xBEEF),
        None,
        "a short row is skipped, as Mesen does"
    );
    assert_eq!(db.lookup(0x1234), None, "two meanings for one CRC: neither");
    assert_eq!(
        header_bytes("4E 45 53 1A 02 01 01 00 00 00 00 00 00 00 00 00").unwrap()[4],
        2
    );
    assert_eq!(
        header_bytes("4E45531A020101000000000000000000").unwrap()[5],
        1
    );
    assert!(header_bytes("00 45 53 1A 02 01 01 00 00 00 00 00 00 00 00 00").is_none());
    assert!(header_bytes("4E 45 53 1A").is_none());
}

#[test]
fn the_headered_catalogue_comes_from_the_verifying_catalogues_pack_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let headerless = |version: &str| {
        format!(
            "<?xml version=\"1.0\"?><datafile><header><name>Nintendo - Nintendo Entertainment System (Headerless)</name><description>x</description><version>{version}</version><homepage>No-Intro</homepage></header></datafile>"
        )
    };
    let write = |name: &str, text: &str| {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        catalogue(&path)
    };
    let verified = write("a/207.dat", &headerless("20261201"));
    let same = write("b/206.dat", &headered_dat("20261201", &[]));
    let older = write("c/206-old.dat", &headered_dat("20250101", &[]));
    let catalogues: HashMap<String, ConfiguredCatalogue> = [&verified, &same, &older]
        .into_iter()
        .map(|c| (c.source_id.clone(), c.clone()))
        .collect();
    assert_eq!(
        headered_nes_catalogue_for(&verified, &catalogues).map(|c| c.path),
        Some(same.path.clone())
    );
    assert!(
        sole_headered_nes_catalogue(&catalogues).is_none(),
        "two configured"
    );
    // No version match: only one in the verifying catalogue's own folder.
    let other = write("a/207b.dat", &headerless("20990101"));
    let beside = write("a/206.dat", &headered_dat("20990102", &[]));
    let mut catalogues = catalogues;
    catalogues.insert(other.source_id.clone(), other.clone());
    catalogues.insert(beside.source_id.clone(), beside.clone());
    assert_eq!(
        headered_nes_catalogue_for(&other, &catalogues).map(|c| c.path),
        Some(beside.path.clone())
    );
    // A catalogue that changed since it was recorded is not read.
    let mut changed = same.clone();
    changed.sha256 = Some("00".repeat(32));
    assert!(
        load_headered_nes_dat(&changed)
            .unwrap_err()
            .contains("changed")
    );
}

/// Real-world acceptance with the person's own Mesen and a real zipped
/// No-Intro game. Never part of an ordinary run: it is started by hand,
/// inside an isolated harness (scratch HOME/XDG/TMPDIR, private display, the
/// real file system read-only), with every input a scratch copy:
///
/// - `EMUWIZ_MESEN_ACCEPT_ZIP`: the copied ZIP;
/// - `EMUWIZ_MESEN_ACCEPT_EXE`: the Mesen program;
/// - `EMUWIZ_MESEN_ACCEPT_DAT`: optional copied No-Intro headered NES DAT;
/// - `EMUWIZ_MESEN_ACCEPT_VERIFIED`: `1` when the library verified the game;
/// - `EMUWIZ_MESEN_ACCEPT_EXPECT`: `native`, `header` or `refused`;
/// - `EMUWIZ_MESEN_ACCEPT_OUT`: where the result and a screenshot go.
///
/// Mesen ignores SIGTERM, so the test ends the Mesen it started with SIGKILL
/// by that child's own PID, then checks the private copy is gone.
#[test]
#[ignore = "real Mesen acceptance: run by hand inside the isolated harness only"]
fn real_mesen_acceptance() {
    use std::io::Write as _;
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let zip = var("EMUWIZ_MESEN_ACCEPT_ZIP").expect("zip");
    let exe = var("EMUWIZ_MESEN_ACCEPT_EXE").expect("exe");
    let out = var("EMUWIZ_MESEN_ACCEPT_OUT").expect("out");
    let expect = std::env::var("EMUWIZ_MESEN_ACCEPT_EXPECT").expect("expect");
    let verified = std::env::var("EMUWIZ_MESEN_ACCEPT_VERIFIED").as_deref() == Ok("1");
    // Fail closed outside a scratch home.
    let home = var("HOME").unwrap();
    assert!(home.starts_with("/tmp/"), "HOME must be a scratch folder");
    let mut log = fs::File::create(out.join("result.txt")).unwrap();
    let staged_dirs = || {
        fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("emuwiz-zip-rom-")
            })
            .count()
    };
    let before = staged_dirs();
    let evidence = crate::launch::mesen_version::read_embedded_mesen_version(&exe).unwrap();
    let mut roots = MesenProfileDiscoveryRoots::from_environment().unwrap();
    roots.explicit_executables = vec![exe.clone()];
    crate::launch::mesen_version::apply_version_evidence(
        &mut roots,
        std::slice::from_ref(&evidence),
    );
    let profile = crate::patch_manager::discover_mesen_profiles(&roots)
        .profiles
        .into_iter()
        .find(|p| p.eligible)
        .expect("an eligible scratch Mesen profile");
    let report = crate::game_identity::inspect_catalogued_game_identity(&zip, Some("NES"));
    let identity = crate::launch::evidence_bridge::canonical_identity_from_game_report(&report).0;
    let CanonicalIdentityStatus::Resolved(resolved) = &identity else {
        panic!("the ZIP has no resolved NES identity: {identity:?}");
    };
    writeln!(log, "zip={}\nidentity={}", zip.display(), resolved.game_key).unwrap();
    let meta = |p: &Path| CapturedFileIdentity::capture(&fs::symlink_metadata(p).unwrap());
    let request = MesenLaunchRequest {
        selected_content_path: zip.clone(),
        expected_platform_id: "NES".into(),
        expected_game_key: resolved.game_key.clone(),
        profile_id: profile.profile_id.clone(),
        expected_executable: exe.clone(),
        content_identity: meta(&zip),
        executable_identity: meta(&exe),
        config_identity: meta(&profile.config_path),
        expected_firmware_sha256: None,
        version_evidence: evidence,
    };
    let headered_catalogue = var("EMUWIZ_MESEN_ACCEPT_DAT").map(|dat: PathBuf| catalogue(&dat));
    let zip_before = sha256_hex(&fs::read(&zip).unwrap());
    let result =
        preflight_and_launch_mesen(&request, &roots, &identity, || MesenNesCatalogueEvidence {
            library_verified: verified,
            headered_catalogue,
        });
    match result {
        Err(error) => {
            writeln!(log, "refused: {:?}: {}", error.kind, error.detail).unwrap();
            assert_eq!(expect, "refused", "{}", error.detail);
            assert_eq!(error.detail, MESEN_NES_NO_VERIFIED_DATA);
        }
        Ok(mut process) => {
            let staged = process.staged_path().unwrap().to_path_buf();
            let bytes = fs::read(&staged).unwrap();
            let headered = bytes.starts_with(INES_MAGIC);
            writeln!(
                log,
                "started pid={} staged={} size={} sha256={} header={}",
                process.pid,
                staged.display(),
                bytes.len(),
                sha256_hex(&bytes),
                if headered {
                    spaced_hex(&bytes[..16])
                } else {
                    "none".into()
                }
            )
            .unwrap();
            assert_eq!(expect, if headered { "header" } else { "native" });
            std::thread::sleep(Duration::from_secs(14));
            let shot = std::process::Command::new("xwd")
                .args(["-root", "-silent", "-out"])
                .arg(out.join("shot.xwd"))
                .status();
            writeln!(log, "screenshot={shot:?}").unwrap();
            assert!(process.poll().is_none(), "Mesen exited before 14 s");
            assert!(staged.exists(), "copy kept while Mesen runs");
            // SAFETY: our own unreaped child; its PID cannot be reused yet.
            unsafe { libc::kill(process.pid as i32, libc::SIGKILL) };
            wait_for_exit(&mut process);
            assert!(!staged.exists(), "copy removed after Mesen exited");
            writeln!(log, "exited; staged copy removed").unwrap();
        }
    }
    assert_eq!(staged_dirs(), before, "no staged folder left behind");
    assert_eq!(
        sha256_hex(&fs::read(&zip).unwrap()),
        zip_before,
        "ZIP unchanged"
    );
    writeln!(log, "PASS {expect}").unwrap();
}
