//! Real path, synthetic data: structurally valid Atari ST images (and a CPC
//! disk) in platform folders -> `scan_and_persist` -> `run_dat_audit` (which
//! also saves the digest-bound entry list) -> `tosec_disk_launch_identity`.
//! Nothing touches a real library, catalogue, emulator or home directory.
use super::*;
use crate::dat::catalogue_selection::CatalogueRef;
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::dat::limits::DatLimits;
use crate::dat::sources::DatSourceKind;
use crate::dat::sources::audit_cache::AuditCacheConfig;
use crate::dat::sources::audit_run::{DatAuditRequest, run_dat_audit_with_cache};
use crate::dat::tosec_disk_identity::{TosecDiskIdentityRefusal as R, TosecDiskPlatform as P};
use crate::safe_read::TrustedRoots;
use sha1::Sha1;
use sha2::Sha256;
use std::sync::atomic::AtomicBool;

const VERSION: &str = "2026-10-01";
const ST_GAMES: &str = "Atari ST - Games - [ST]";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A 720 KiB TOS-formatted floppy (see `disk_format`'s own builder); `tag`
/// lands in the data area so each image's bytes differ.
fn st(tag: &str) -> Vec<u8> {
    let (sides, spt, tracks) = (2_u16, 9_u16, 80_u16);
    let total = u32::from(spt) * u32::from(sides) * u32::from(tracks);
    let mut image = vec![0_u8; (total * 512) as usize];
    image[0x00] = 0x60;
    image[0x01] = 0x1c;
    image[0x02..0x08].copy_from_slice(b"Loader");
    image[0x0B..0x0D].copy_from_slice(&512_u16.to_le_bytes());
    image[0x0D] = 2;
    image[0x0E..0x10].copy_from_slice(&1_u16.to_le_bytes());
    image[0x10] = 2;
    image[0x11..0x13].copy_from_slice(&112_u16.to_le_bytes());
    image[0x13..0x15].copy_from_slice(&u16::try_from(total).unwrap().to_le_bytes());
    image[0x15] = 0xf9;
    image[0x16..0x18].copy_from_slice(&5_u16.to_le_bytes());
    image[0x18..0x1A].copy_from_slice(&spt.to_le_bytes());
    image[0x1A..0x1C].copy_from_slice(&sides.to_le_bytes());
    let tag = tag.as_bytes();
    image[20_000..20_000 + tag.len()].copy_from_slice(tag);
    image
}

/// A standard CPCEMU `.dsk` with one empty 40-track side (bytes vary by tag).
fn cpc_dsk(tag: &str) -> Vec<u8> {
    let tracks = 40_u8;
    let track_size = 256 + 9 * 512;
    let mut image = vec![0_u8; 256 + usize::from(tracks) * track_size];
    image[..34].copy_from_slice(b"MV - CPCEMU Disk-File\r\nDisk-Info\r\n");
    image[0x30] = tracks;
    image[0x31] = 1;
    image[0x32..0x34].copy_from_slice(&(track_size as u16).to_le_bytes());
    for track in 0..usize::from(tracks) {
        let at = 256 + track * track_size;
        image[at..at + 12].copy_from_slice(b"Track-Info\r\n");
        image[at + 0x10] = track as u8;
        image[at + 0x14] = 2;
        image[at + 0x15] = 9;
        image[at + 0x16] = 0x4e;
        image[at + 0x17] = 0xe5;
        for sector in 0..9 {
            let id = at + 0x18 + sector * 8;
            image[id] = track as u8;
            image[id + 2] = 0xC1 + sector as u8;
            image[id + 3] = 2;
        }
    }
    let tag = tag.as_bytes();
    let at = 256 + 256 + 10;
    image[at..at + tag.len()].copy_from_slice(tag);
    image
}

struct Catalogue<'a> {
    source: &'a str,
    header: &'a str,
    /// (entry name, ROM file name, image bytes)
    entries: Vec<(&'a str, String, Vec<u8>)>,
}

struct Lab {
    root: PathBuf,
    db: Database,
    catalogues: HashMap<String, ConfiguredCatalogue>,
}

fn write_dat(root: &Path, catalogue: &Catalogue) -> PathBuf {
    let body: String = catalogue
        .entries
        .iter()
        .map(|(entry, rom, bytes)| {
            format!(
                r#"<game name="{entry}"><description>{entry}</description><rom name="{rom}" size="{}" sha1="{}"/></game>"#,
                bytes.len(),
                hex(&Sha1::digest(bytes))
            )
        })
        .collect();
    let header = catalogue.header;
    let dat = root.join(format!("{header} (TOSEC-v{VERSION}_CM).dat"));
    fs::write(
        &dat,
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>{header}</name><description>{header} (TOSEC-v{VERSION})</description><category>TOSEC</category><version>{VERSION}</version><author>Tester</author><homepage>TOSEC</homepage><url>http://www.tosecdev.org</url></header>{body}</datafile>"#
        ),
    )
    .unwrap();
    dat
}

/// `files`: (folder, file name, bytes). Scans, then audits and persists each
/// catalogue in order.
fn lab(catalogues: &[Catalogue], files: &[(&str, &str, Vec<u8>)]) -> Lab {
    let root = tempfile::tempdir().unwrap().keep();
    for (folder, file, bytes) in files {
        let dir = root.join("games").join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(file), bytes).unwrap();
    }
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = crate::Config {
        configured_source_roots: None,
        source_folders: vec![root.join("games")],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    crate::scan_and_persist(&mut db, &config, "test").unwrap();
    let mut lab = Lab {
        root,
        db,
        catalogues: HashMap::new(),
    };
    for catalogue in catalogues {
        lab.audit(catalogue);
    }
    lab
}

impl Lab {
    /// Audits `catalogue` over the library as it now stands, persists the
    /// result and configures the catalogue with its current bytes.
    fn audit(&mut self, catalogue: &Catalogue) {
        let root = &self.root;
        let dat_dir = root.join("dats").join(catalogue.source);
        fs::create_dir_all(&dat_dir).unwrap();
        let dat = write_dat(&dat_dir, catalogue);
        let outcome = run_dat_audit_with_cache(
            &DatAuditRequest {
                source_id: catalogue.source.into(),
                source_display_name: catalogue.source.into(),
                dat_path: dat.clone(),
                dat_kind: DatSourceKind::File,
                scan_root: root.join("games"),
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
        self.db
            .persist_library_dat_identities_from_audit(&outcome)
            .unwrap();
        self.catalogues.insert(
            catalogue.source.to_string(),
            ConfiguredCatalogue {
                reference: CatalogueRef::Local {
                    source_id: catalogue.source.into(),
                    member: None,
                },
                source_id: catalogue.source.into(),
                display_name: catalogue.source.into(),
                path: dat.clone(),
                kind: DatSourceKind::File,
                sha256: Some(hex(&Sha256::digest(fs::read(&dat).unwrap()))),
                revision: Some(VERSION.into()),
                needs_system: false,
                older_part: false,
                naming: Default::default(),
            },
        );
    }
}

impl Lab {
    fn path(&self, folder: &str, file: &str) -> PathBuf {
        self.root.join("games").join(folder).join(file)
    }

    fn identity(
        &self,
        folder: &str,
        file: &str,
        platform: P,
    ) -> tosec_disk_identity::TosecDiskIdentityDecision {
        self.db
            .tosec_disk_launch_identity(&self.path(folder, file), platform, &self.catalogues)
            .unwrap()
    }
}

const XENON: &str = "Xenon (1988)(Melbourne House)";

fn st_games(entries: Vec<(&'static str, String, Vec<u8>)>) -> Catalogue<'static> {
    Catalogue {
        source: "tosec-st",
        header: ST_GAMES,
        entries,
    }
}

fn xenon_lab() -> Lab {
    lab(
        &[st_games(vec![(XENON, format!("{XENON}.st"), st("XENON"))])],
        &[("atarist", "xenon.st", st("XENON"))],
    )
}

#[test]
fn an_exact_match_in_a_complete_atari_st_games_catalogue_is_a_verified_identity() {
    let lab = xenon_lab();
    let identity = lab
        .identity("atarist", "xenon.st", P::AtariSt)
        .expect("verified");
    assert_eq!(identity.platform, P::AtariSt);
    assert_eq!(identity.entry_name, XENON);
    assert_eq!(
        identity.game_key,
        format!("tosec-st-sha1:{}", hex(&Sha1::digest(st("XENON"))))
    );
    // The identity resolves through the shared evidence bridge, Verified,
    // with the Atari ST adapter fact; never from the filename.
    let path = lab.path("atarist", "xenon.st");
    let (status, facts) = crate::launch::tosec_disk_canonical_identity(&path, &identity);
    match status {
        crate::launch::CanonicalIdentityStatus::Resolved(resolved) => {
            assert_eq!(resolved.platform_id, "AtariST");
            assert_eq!(resolved.game_key, identity.game_key);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        facts,
        vec![
            crate::launch::input_projection::VerifiedIdentityFact::AtariStTitle(
                identity.game_key.clone()
            )
        ]
    );
    // Asking for the wrong platform never borrows the identity.
    assert!(matches!(
        lab.identity("atarist", "xenon.st", P::AmstradCpc),
        Err(R::UnsupportedFormat)
    ));
}

/// Recorded content evidence from another system's catalogue refuses. The
/// audit records a match only for the system a file then belongs to, so the
/// real way such evidence exists is a file audited under one system and
/// later reassigned (here: catalogued as Amstrad CPC, then moved to Atari ST
/// by hand and audited against the Atari ST catalogue too).
#[test]
fn a_recorded_match_in_another_systems_catalogue_is_refused() {
    let mut lab = lab(
        &[Catalogue {
            source: "tosec-cpc",
            header: "Amstrad CPC - Games - [DSK]",
            entries: vec![(XENON, "Xenon.st".into(), st("XENON"))],
        }],
        &[("amstradcpc", "xenon.st", st("XENON"))],
    );
    let path = lab.path("amstradcpc", "xenon.st");
    let archive_id = lab
        .db
        .find_archive_id_by_absolute_path(&path)
        .unwrap()
        .expect("catalogued");
    assert_eq!(
        lab.db
            .library_dat_identities_for_item(archive_id)
            .unwrap()
            .len(),
        1,
        "the CPC audit recorded the match"
    );
    // While the library says Amstrad CPC, Atari ST is refused outright.
    assert!(matches!(
        lab.identity("amstradcpc", "xenon.st", P::AtariSt),
        Err(R::OtherPlatform(_))
    ));
    lab.db.set_manual_platform(archive_id, "AtariST").unwrap();
    // Only the other system's recorded match: refused, never "no evidence".
    let refusal = lab
        .identity("amstradcpc", "xenon.st", P::AtariSt)
        .unwrap_err();
    assert!(matches!(refusal, R::ForeignCatalogue(_)), "{refusal:?}");
    assert!(!refusal.permits_local_media());
    assert!(!refusal.permits_unverified_fallback());
    // Its own catalogue matching as well does not outweigh it.
    lab.audit(&st_games(vec![(XENON, format!("{XENON}.st"), st("XENON"))]));
    let refusal = lab.identity("amstradcpc", "xenon.st", P::AtariSt);
    assert!(
        matches!(refusal, Err(R::ForeignCatalogue(_))),
        "{refusal:?}"
    );
}

#[test]
fn known_limit_a_platform_assigned_disk_is_not_checked_against_other_systems() {
    let lab = lab(
        &[
            st_games(vec![(XENON, format!("{XENON}.st"), st("XENON"))]),
            Catalogue {
                source: "tosec-pc",
                header: "IBM PC Compatibles - Games - [IMG]",
                entries: vec![(
                    "Xenon (1988)(Melbourne House)",
                    "Xenon.st".into(),
                    st("XENON"),
                )],
            },
        ],
        &[("atarist", "xenon.st", st("XENON"))],
    );
    let identity = lab
        .identity("atarist", "xenon.st", P::AtariSt)
        .expect("known limit: verified from the Atari ST catalogue alone");
    assert_eq!(identity.source_id, "tosec-st");
}

#[test]
fn a_stale_or_unconfigured_catalogue_and_a_changed_file_are_refused() {
    let mut lab = xenon_lab();
    let mut changed = lab.catalogues["tosec-st"].clone();
    changed.sha256 = Some("0".repeat(64));
    lab.catalogues.insert("tosec-st".into(), changed);
    assert_eq!(
        lab.identity("atarist", "xenon.st", P::AtariSt),
        Err(R::CatalogueStale)
    );
    lab.catalogues.clear();
    assert_eq!(
        lab.identity("atarist", "xenon.st", P::AtariSt),
        Err(R::CatalogueStale)
    );

    let lab = xenon_lab();
    let path = lab.path("atarist", "xenon.st");
    let mut bytes = fs::read(&path).unwrap();
    bytes[30_000] ^= 0xff;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        lab.identity("atarist", "xenon.st", P::AtariSt),
        Err(R::FileChanged)
    );
}

#[test]
fn a_disk_of_a_multi_disk_set_is_never_implied_complete() {
    let set = [
        "Dungeon Master (1987)(FTL)(Disk 1 of 2)",
        "Dungeon Master (1987)(FTL)(Disk 2 of 2)",
    ];
    let lab = lab(
        &[st_games(vec![
            (set[0], format!("{}.st", set[0]), st("DM1")),
            (set[1], format!("{}.st", set[1]), st("DM2")),
        ])],
        &[
            ("atarist", "dm1.st", st("DM1")),
            ("atarist", "dm2.st", st("DM2")),
        ],
    );
    for file in ["dm1.st", "dm2.st"] {
        let refusal = lab.identity("atarist", file, P::AtariSt).unwrap_err();
        assert!(matches!(refusal, R::DiskNumbered(_)), "{file}: {refusal:?}");
        assert!(!refusal.permits_local_media());
    }
}

#[test]
fn an_uncatalogued_image_has_no_identity_but_may_use_the_local_route() {
    let lab = lab(
        &[st_games(vec![(XENON, format!("{XENON}.st"), st("XENON"))])],
        &[("atarist", "other.st", st("SOMETHING ELSE"))],
    );
    let refusal = lab.identity("atarist", "other.st", P::AtariSt).unwrap_err();
    assert_eq!(refusal, R::NoCurrentMatch);
    assert!(refusal.permits_local_media());
    assert_eq!(
        lab.identity("atarist", "absent.st", P::AtariSt),
        Err(R::NotInLibrary)
    );
}

#[test]
fn a_cpc_disk_with_no_catalogue_match_stays_unverified() {
    let lab = lab(
        &[Catalogue {
            source: "tosec-cpc",
            header: "Amstrad CPC - Games - [DSK]",
            entries: vec![(
                "Some Game (1986)(Ocean)",
                "Some Game (1986)(Ocean).dsk".into(),
                cpc_dsk("SOMEGAME"),
            )],
        }],
        &[("amstradcpc", "unknown.dsk", cpc_dsk("UNKNOWN"))],
    );
    let refusal = lab
        .identity("amstradcpc", "unknown.dsk", P::AmstradCpc)
        .unwrap_err();
    // Catalogued by the library but unmatched: no identity, never Verified.
    assert_eq!(refusal, R::NoCurrentMatch);
}

#[test]
fn a_cpc_disk_matching_its_own_catalogue_is_verified_for_cpc_only() {
    let name = "Some Game (1986)(Ocean)";
    let lab = lab(
        &[Catalogue {
            source: "tosec-cpc",
            header: "Amstrad CPC - Games - [DSK]",
            entries: vec![(name, format!("{name}.dsk"), cpc_dsk("SOMEGAME"))],
        }],
        &[("amstradcpc", "game.dsk", cpc_dsk("SOMEGAME"))],
    );
    let identity = lab
        .identity("amstradcpc", "game.dsk", P::AmstradCpc)
        .expect("verified");
    assert!(identity.game_key.starts_with("tosec-cpc-sha1:"));
    assert_eq!(identity.entry_name, name);
    let (status, facts) = crate::launch::tosec_disk_canonical_identity(
        &lab.path("amstradcpc", "game.dsk"),
        &identity,
    );
    assert!(matches!(
        status,
        crate::launch::CanonicalIdentityStatus::Resolved(ref r) if r.platform_id == "Amstrad CPC"
    ));
    assert!(facts.is_empty(), "no Atari ST fact for a CPC disk");
    // The same disk never verifies as Atari ST.
    assert_eq!(
        lab.identity("amstradcpc", "game.dsk", P::AtariSt),
        Err(R::UnsupportedFormat)
    );
}

/// A real catalogue lab with one verified Amstrad CPC disk, for click-time
/// tests elsewhere (the Caprice32 route): scanned, audited and persisted
/// exactly like the tests above, then rechecked through the real path.
pub(crate) struct CpcCatalogueLab {
    lab: Lab,
    pub(crate) disk: PathBuf,
    pub(crate) game_key: String,
}

impl CpcCatalogueLab {
    /// `tag` (8 bytes keeps every image the same size) varies the bytes.
    pub(crate) fn new(tag: &str) -> Self {
        let name = "Some Game (1986)(Ocean)";
        let lab = lab(
            &[Catalogue {
                source: "tosec-cpc",
                header: "Amstrad CPC - Games - [DSK]",
                entries: vec![(name, format!("{name}.dsk"), cpc_dsk(tag))],
            }],
            &[("amstradcpc", "game.dsk", cpc_dsk(tag))],
        );
        let game_key = lab
            .identity("amstradcpc", "game.dsk", P::AmstradCpc)
            .expect("verified")
            .game_key;
        let disk = lab.path("amstradcpc", "game.dsk");
        Self {
            lab,
            disk,
            game_key,
        }
    }

    /// Another structurally valid disk of exactly the same size.
    pub(crate) fn image(tag: &str) -> Vec<u8> {
        cpc_dsk(tag)
    }

    /// The production click-time recheck against this lab's database.
    pub(crate) fn recheck(
        &self,
        path: &Path,
        expected_game_key: &str,
    ) -> std::result::Result<crate::dat::tosec_disk_identity::TosecDiskLaunchIdentity, String> {
        crate::launch::tosec_disk_launch::recheck_tosec_disk_identity_in(
            &self.lab.db,
            &self.lab.catalogues,
            path,
            P::AmstradCpc,
            expected_game_key,
        )
    }
}
