use std::path::PathBuf;

use serde_json::json;

use super::*;
use crate::Archive;
use crate::dat::catalogue_selection::CatalogueRef;
use crate::dat::library_identity_summary::{
    DatAuditCompleteness, DatCanonicalIdentity, DatHashEvidenceSummary, DatSourceProvenance,
    DurableDatEntryRef, LibraryItemHashes, PersistedLibraryDatIdentity,
};
use crate::dat::model::DatEcosystem;
use crate::dat::sources::DatSourceKind;
use crate::identity_source::hashing::FileFingerprint;
use crate::identity_source::path_map::{PathMapping, PathMappings, ProviderPathKind};
use crate::identity_source::romm::normalise::{NormalisationReport, normalise_rom};

const SOURCE: &str = "no-intro-nes";
/// SHA-1 of `b"test"`, the fixture game's content.
const SHA1_TEST: &str = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3";
const CATALOGUE_SHA256: &str = "c0c0c0";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    database: Database,
    folder: i64,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        let folder = database
            .register_source_folders(std::slice::from_ref(&root))
            .unwrap()[0]
            .id;
        Self {
            _dir: dir,
            root,
            database,
            folder,
        }
    }

    fn game(&mut self, name: &str, content: &[u8]) -> (PathBuf, i64) {
        let path = self.root.join(name);
        std::fs::write(&path, content).unwrap();
        let archive = Archive::from_path_in_root(&path, self.root.clone()).unwrap();
        let id = self
            .database
            .upsert_archive(self.folder, &self.root, &archive)
            .unwrap()
            .archive_id;
        self.database
            .assign_platform(id, Some("NES"), "folder_alias")
            .unwrap();
        (path, id)
    }

    /// Saves a verified match whose proof is the file as it is now.
    fn verify(&mut self, path: &Path, id: i64) {
        self.verify_with(path, id, DatEcosystem::NoIntro);
    }

    fn verify_with(&mut self, path: &Path, id: i64, ecosystem: DatEcosystem) {
        let persisted = PersistedLibraryDatIdentity {
            verification_state: DatVerificationState::VerifiedSingleMatch {
                algorithm: "SHA-1".into(),
            },
            source: DatSourceProvenance {
                source_id: SOURCE.into(),
                source_name: "NES".into(),
                ecosystem: Some(ecosystem),
                variant: None,
                source_revision: Some("v1".into()),
                catalogue_sha256: Some(CATALOGUE_SHA256.into()),
                author: None,
                configured_platform: Some("NES".into()),
                catalogue_names: vec!["Nintendo - Nintendo Entertainment System".into()],
                dat_path: "/dats/nes.dat".into(),
            },
            canonical: DatCanonicalIdentity {
                canonical_dat_name: Some("Game (USA)".into()),
                canonical_rom_name: Some("Game (USA).nes".into()),
                region: Some("USA".into()),
                revision: None,
            },
            hash_evidence: DatHashEvidenceSummary {
                matched_algorithm: Some("SHA-1".into()),
                matched_value: Some(SHA1_TEST.into()),
                available_algorithms: vec!["SHA-1".into()],
            },
            ambiguous_candidates: Vec::new(),
            candidate_provenance: Vec::new(),
            matched_entries: vec![DurableDatEntryRef {
                source_id: SOURCE.into(),
                game_name: "Game (USA)".into(),
                rom_name: Some("Game (USA).nes".into()),
                checksums: vec![("SHA-1".into(), SHA1_TEST.into())],
            }],
            audited_hashes: LibraryItemHashes {
                size_bytes: Some(4),
                crc32: None,
                md5: None,
                sha1: Some(SHA1_TEST.into()),
                sha256: None,
            },
            audited_at: "2026-12-02T00:00:00Z".into(),
            completeness: DatAuditCompleteness::Exhaustive,
            archive_member: None,
            disc_members: Vec::new(),
            disc_member_hashes: Vec::new(),
            audit_file: FileFingerprint::observe(path),
            raw_disks_as_dim: false,
            saved_without_read_at: None,
            also_listed_as: Vec::new(),
            person_choice: None,
        };
        self.database
            .persist_library_dat_identity(id, &persisted)
            .unwrap();
    }

    /// The matcher over `records`, with the NES catalogue configured
    /// (`configured`) or not.
    fn matcher(self, records: Vec<ExternalIdentityRecord>, configured: bool) -> Matcher {
        let database_path = self.root.join("library.sqlite3");
        let mut content = RommVerifiedContent::open(&database_path, None, records).unwrap();
        if configured {
            configure(&mut content);
        }
        Matcher {
            fixture: self,
            content,
        }
    }
}

/// Configures the NES catalogue as read, without touching the real
/// configuration.
fn configure(content: &mut RommVerifiedContent) {
    configure_at(content, Path::new("/dats/nes.dat"));
}

/// As [`configure`], with the catalogue file at `dat`.
fn configure_at(content: &mut RommVerifiedContent, dat: &Path) {
    content.catalogues.insert(
        SOURCE.into(),
        ConfiguredCatalogue {
            reference: CatalogueRef::Local {
                source_id: SOURCE.into(),
                member: None,
            },
            source_id: SOURCE.into(),
            display_name: "NES".into(),
            path: dat.to_path_buf(),
            kind: DatSourceKind::File,
            sha256: Some(CATALOGUE_SHA256.into()),
            revision: Some("v1".into()),
            needs_system: false,
            older_part: false,
            naming: Default::default(),
        },
    );
    content.catalogues_read.insert(SOURCE.into());
    content.catalogue_stamp = content.catalogue_stamp_now();
}

struct Matcher {
    fixture: Fixture,
    content: RommVerifiedContent,
}

fn romm(id: u64, slug: &str, sha1: &str) -> ExternalIdentityRecord {
    let mappings = PathMappings::validate(
        &[PathMapping {
            provider_prefix: "roms".to_string(),
            archivefs_prefix: PathBuf::from("/tmp/romm-verified-content-tests"),
            provider_aliases: Vec::new(),
        }],
        &[],
        ProviderPathKind::ProviderRelative,
    )
    .unwrap();
    let value = json!({
        "id": id,
        "platform_slug": slug,
        "fs_path": format!("roms/{slug}"),
        "fs_name": format!("Elsewhere {id}.nes"),
        "fs_size_bytes": 4,
        "name": format!("RomM game {id}"),
        "sha1_hash": sha1,
    });
    normalise_rom(
        &value,
        "server",
        &mappings,
        1,
        &mut NormalisationReport::default(),
    )
    .unwrap()
}

fn verified_game(records: Vec<ExternalIdentityRecord>, configured: bool) -> (PathBuf, Matcher) {
    let mut fixture = Fixture::new();
    let (path, id) = fixture.game("Game.nes", b"test");
    fixture.verify(&path, id);
    (path, fixture.matcher(records, configured))
}

#[test]
fn a_verified_game_finds_the_one_romm_game_holding_its_content() {
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], true);
    let found = matcher.content.find(&path).unwrap();
    let shown = found.record_to_show().expect("one RomM game");
    assert_eq!(shown.hit.record.provider_game_id, "7");
    assert!(!shown.platform_mismatch);
    let RommContentLookup::Searched {
        found: RommHashMatch::One(hit),
        ..
    } = found
    else {
        panic!("expected one match, got {found:?}");
    };
    assert_eq!(
        hit.platform,
        crate::identity_source::romm::hash_match::RommPlatformAgreement::Agrees
    );
}

/// The short code of a MAME software list is no title to look for in RomM.
#[test]
fn a_software_lists_short_code_is_no_verified_title() {
    for (ecosystem, titles) in [
        (DatEcosystem::MAMESoftwareList, 0),
        (DatEcosystem::NoIntro, 1),
    ] {
        let mut fixture = Fixture::new();
        let (path, id) = fixture.game("Game.nes", b"test");
        fixture.verify_with(&path, id, ecosystem);
        let mut matcher = fixture.matcher(vec![romm(7, "nes", SHA1_TEST)], true);
        let RommContentLookup::Searched {
            verified_titles, ..
        } = matcher.content.find(&path).unwrap()
        else {
            panic!("looked up by its content");
        };
        assert_eq!(verified_titles.len(), titles, "{ecosystem:?}");
    }
}

#[test]
fn a_duplicate_under_another_platform_is_left_out() {
    let (path, mut matcher) = verified_game(
        vec![romm(7, "nes", SHA1_TEST), romm(8, "snes", SHA1_TEST)],
        true,
    );
    let found = matcher.content.find(&path).unwrap();
    assert!(
        matches!(&found, RommContentLookup::Searched { found: RommHashMatch::Several(hits), .. } if hits.len() == 2),
        "{found:?}"
    );
    let shown = found.record_to_show().expect("the NES copy");
    assert_eq!(shown.hit.record.provider_game_id, "7");
    assert_eq!((shown.among, shown.platform_mismatch), (1, false));
}

#[test]
fn only_a_wrong_platform_copy_with_the_verified_title_is_shown_flagged() {
    let mut named = romm(8, "snes", SHA1_TEST);
    named.title = Some("Game".into());
    let (path, mut matcher) = verified_game(vec![named], true);
    let shown = matcher
        .content
        .find(&path)
        .unwrap()
        .record_to_show()
        .expect("shown by its verified title");
    assert!(shown.platform_mismatch);

    let (path, mut matcher) = verified_game(vec![romm(8, "snes", SHA1_TEST)], true);
    assert_eq!(
        matcher.content.find(&path).unwrap().preferred(),
        RommPreferredRecord::WrongPlatform,
        "another title on the wrong platform is never used"
    );
}

#[test]
fn other_content_in_romm_is_no_match() {
    let other = "07e11eec7bfbdd63a92100e793ecf87071ba7f28";
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", other)], true);
    let found = matcher.content.find(&path).unwrap();
    assert!(
        matches!(
            &found,
            RommContentLookup::Searched {
                found: RommHashMatch::None,
                ..
            }
        ),
        "{found:?}"
    );
}

#[test]
fn a_file_outside_the_library_is_not_looked_up() {
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], true);
    let elsewhere = path.with_file_name("Unknown.nes");
    assert_eq!(
        matcher.content.find(&elsewhere).unwrap(),
        RommContentLookup::NotInLibrary
    );
}

#[test]
fn a_game_without_a_verified_match_is_not_looked_up() {
    let mut fixture = Fixture::new();
    let (path, _id) = fixture.game("Game.nes", b"test");
    let mut matcher = fixture.matcher(vec![romm(7, "nes", SHA1_TEST)], true);
    assert_eq!(
        matcher.content.find(&path).unwrap(),
        RommContentLookup::NotVerified
    );
}

#[test]
fn a_file_changed_since_it_was_verified_is_not_looked_up() {
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], true);
    std::fs::write(&path, b"changed").unwrap();
    assert_eq!(
        matcher.content.find(&path).unwrap(),
        RommContentLookup::NotVerified
    );
}

#[test]
fn a_match_against_a_catalogue_no_longer_configured_is_not_looked_up() {
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], false);
    assert_eq!(
        matcher.content.find(&path).unwrap(),
        RommContentLookup::NotVerified
    );
}

#[test]
fn a_game_verified_after_the_matcher_opened_is_found_once_the_library_changed() {
    let mut fixture = Fixture::new();
    let (path, id) = fixture.game("Game.nes", b"test");
    let mut matcher = fixture.matcher(vec![romm(7, "nes", SHA1_TEST)], true);
    assert_eq!(
        matcher.content.find(&path).unwrap(),
        RommContentLookup::NotVerified
    );
    let before = matcher.content.revision().unwrap();
    assert_eq!(
        matcher.content.revision().unwrap(),
        before,
        "unchanged while nothing changed"
    );

    matcher.fixture.verify(&path, id);
    let after = matcher.content.revision().unwrap();
    assert_ne!(after, before, "a verification is a library change");
    configure(&mut matcher.content);
    assert_eq!(
        matcher
            .content
            .find(&path)
            .unwrap()
            .record_to_show()
            .map(|shown| shown.hit.record.provider_game_id.clone()),
        Some("7".to_string())
    );
}

#[test]
fn a_game_added_after_the_matcher_opened_is_in_the_library_once_it_changed() {
    let mut fixture = Fixture::new();
    let (first, first_id) = fixture.game("First.nes", b"test");
    fixture.verify(&first, first_id);
    let mut matcher = fixture.matcher(vec![romm(7, "nes", SHA1_TEST)], true);
    let later = matcher.fixture.root.join("Later.nes");
    assert_eq!(
        matcher.content.find(&later).unwrap(),
        RommContentLookup::NotInLibrary
    );

    let (later, _id) = matcher.fixture.game("Later.nes", b"more");
    assert_eq!(
        matcher.content.find(&later).unwrap(),
        RommContentLookup::NotVerified,
        "now in the library, not yet verified"
    );
}

#[test]
fn a_catalogue_replaced_after_it_was_read_is_read_again() {
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], false);
    let dat = matcher.fixture.root.join("nes.dat");
    std::fs::write(&dat, b"<datafile/>").unwrap();
    configure_at(&mut matcher.content, &dat);
    assert!(
        matcher
            .content
            .find(&path)
            .unwrap()
            .record_to_show()
            .is_some()
    );
    let before = matcher.content.revision().unwrap();

    // A new release of the DAT, written to a new file and renamed in.
    let replacement = matcher.fixture.root.join("nes.dat.new");
    std::fs::write(&replacement, b"<datafile><header/></datafile>").unwrap();
    std::fs::rename(&replacement, &dat).unwrap();
    assert_ne!(
        matcher.content.revision().unwrap(),
        before,
        "a replaced catalogue is a change"
    );
    // Nothing configures it again here, so the old reading is gone and the
    // game no longer counts as verified against it.
    assert_eq!(
        matcher.content.find(&path).unwrap(),
        RommContentLookup::NotVerified
    );
}

#[test]
fn a_changed_catalogue_configuration_is_a_change() {
    let mut fixture = Fixture::new();
    let (path, id) = fixture.game("Game.nes", b"test");
    fixture.verify(&path, id);
    let config = fixture.root.join("dat_sources.toml");
    std::fs::write(&config, b"# no sources\n").unwrap();
    let database_path = fixture.root.join("library.sqlite3");
    let mut content = RommVerifiedContent::open(
        &database_path,
        Some(config.clone()),
        vec![romm(7, "nes", SHA1_TEST)],
    )
    .unwrap();
    let before = content.revision().unwrap();
    assert_eq!(
        content.revision().unwrap(),
        before,
        "unchanged while nothing changed"
    );

    // A catalogue disabled or enabled rewrites the configuration.
    std::fs::write(&config, b"# a source was disabled\n").unwrap();
    assert_ne!(content.revision().unwrap(), before);
}

/// A matcher whose managed catalogues are configured and kept in a
/// temporary folder.
fn with_managed(matcher: &mut Matcher) -> (PathBuf, PathBuf) {
    let config = matcher.fixture.root.join("managed_dat_sources.toml");
    std::fs::write(&config, b"# managed sources\n").unwrap();
    let root = matcher.fixture.root.join("managed");
    std::fs::create_dir_all(&root).unwrap();
    matcher.content.managed = Some(ManagedCatalogueInputs {
        config: config.clone(),
        root: root.clone(),
    });
    matcher.content.catalogue_stamp = matcher.content.catalogue_stamp_now();
    (config, root)
}

#[test]
fn a_changed_managed_catalogue_configuration_is_a_change() {
    let (_path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], true);
    let (config, _root) = with_managed(&mut matcher);
    let before = matcher.content.revision().unwrap();
    assert_eq!(matcher.content.revision().unwrap(), before);

    // A managed catalogue disabled or removed rewrites its configuration.
    std::fs::write(&config, b"# a managed source was disabled\n").unwrap();
    assert_ne!(matcher.content.revision().unwrap(), before);
}

#[test]
fn a_managed_catalogue_updated_to_a_new_snapshot_is_a_change() {
    use crate::dat::updates::ManagedDatSourceId;

    let (_path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], false);
    let (_config, root) = with_managed(&mut matcher);
    let source_id = ManagedDatSourceId::fbneo();
    let state = managed_dat_state_path(&root, &source_id).unwrap();
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, b"{\"snapshot\":\"old\"}").unwrap();
    let snapshot = root.join("old-snapshot.dat");
    std::fs::write(&snapshot, b"<datafile/>").unwrap();
    matcher.content.catalogues.insert(
        SOURCE.into(),
        ConfiguredCatalogue {
            reference: CatalogueRef::ManagedCurrent {
                source_id,
                snapshot_sha256: "0ld".into(),
            },
            source_id: SOURCE.into(),
            display_name: "FBNeo".into(),
            path: snapshot,
            kind: DatSourceKind::File,
            sha256: Some(CATALOGUE_SHA256.into()),
            revision: Some("v1".into()),
            needs_system: false,
            older_part: false,
            naming: Default::default(),
        },
    );
    matcher.content.catalogues_read.insert(SOURCE.into());
    matcher.content.catalogue_stamp = matcher.content.catalogue_stamp_now();
    let before = matcher.content.revision().unwrap();

    // The update writes a new snapshot beside the old one and points the
    // state at it; the old snapshot file itself is untouched.
    std::fs::write(&state, b"{\"snapshot\":\"newer\"}").unwrap();
    assert_ne!(
        matcher.content.revision().unwrap(),
        before,
        "the old snapshot is unchanged, the state is not"
    );
}

#[test]
fn a_catalogue_missing_when_first_read_is_read_again_once_restored() {
    let (path, mut matcher) = verified_game(vec![romm(7, "nes", SHA1_TEST)], false);
    let dat = matcher.fixture.root.join("nes.dat");
    let config = matcher.fixture.root.join("dat_sources.toml");
    std::fs::write(
        &config,
        format!(
            "[[sources]]\nid = \"{SOURCE}\"\ndisplay_name = \"NES\"\npath = \"{}\"\nkind = \"file\"\nenabled = true\nplatform = \"NES\"\nhealth_state = \"valid\"\n",
            dat.display()
        ),
    )
    .unwrap();
    matcher.content.dat_sources_config = Some(config);
    matcher.content.catalogue_stamp = matcher.content.catalogue_stamp_now();

    // The DAT is not there on the first lookup, so nothing loads.
    assert_eq!(
        matcher.content.find(&path).unwrap(),
        RommContentLookup::NotVerified
    );
    let before = matcher.content.revision().unwrap();
    assert_eq!(
        matcher.content.revision().unwrap(),
        before,
        "unchanged while the DAT stays missing"
    );

    // Restoring it, with nothing else changed, is a change.
    std::fs::write(&dat, b"<datafile/>").unwrap();
    assert_ne!(
        matcher.content.revision().unwrap(),
        before,
        "a restored catalogue is read again"
    );
}
