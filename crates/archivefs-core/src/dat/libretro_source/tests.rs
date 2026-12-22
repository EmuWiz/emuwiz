use super::*;
use crate::dat::acquisition::DatAcquisitionTrust;
use crate::dat::custom_sources::CustomDatSourceRegistry;
use crate::dat::model::DatEcosystem;
use crate::identity_source::managed_snapshot::SourceResponseMetadata;
use crate::identity_source::net_policy::StaticResolver;
use std::cell::RefCell;
use std::io::Write;

/// Header and first entries of libretro's `The 3DO Company - 3DO.dat`.
const DAT_3DO: &str = "clrmamepro (\n\tname \"The 3DO Company - 3DO\"\n\tdescription \"The 3DO Company - 3DO\"\n\tversion \"2026.11.14\"\n\textensions \"bin\"\n\thomepage \"http://github.com/robloach/libretro-dats\"\n)\n\ngame (\n\tname \"20th Century Video Almanac (USA)\"\n\tregion \"USA\"\n\trom ( name \"20th Century Video Almanac (USA).bin\" size 769856640 crc DA9FF284 md5 5AE0AAE81971E6E043635DDE48490DB6 sha1 8BA402DF7110E155AC1895FC4596979237CD50C4 )\n)\ngame (\n\tname \"3D Atlas (Europe)\"\n\tregion \"Europe\"\n\trom ( name \"3D Atlas (Europe).bin\" size 771060864 crc 230C0578 md5 CE41818EB6073447649B84D14ABA602B sha1 475454B06E0380D6A0A55BB48B375D669E2BB7AF )\n)\n";

#[derive(Default)]
struct Fake {
    fetches: RefCell<usize>,
    urls: RefCell<Vec<String>>,
}

impl ManagedSourceTransport for Fake {
    fn metadata(
        &self,
        _url: &str,
        _headers: &[(String, String)],
    ) -> std::result::Result<SourceResponseMetadata, String> {
        Ok(SourceResponseMetadata {
            status: 200,
            ..SourceResponseMetadata::default()
        })
    }

    fn fetch(
        &self,
        url: &str,
        _headers: &[(String, String)],
        _maximum_size: u64,
        destination: &mut dyn Write,
    ) -> std::result::Result<SourceResponseMetadata, String> {
        *self.fetches.borrow_mut() += 1;
        self.urls.borrow_mut().push(url.to_string());
        destination
            .write_all(DAT_3DO.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(SourceResponseMetadata {
            status: 200,
            content_length: Some(DAT_3DO.len() as u64),
            ..SourceResponseMetadata::default()
        })
    }
}

fn public() -> StaticResolver {
    StaticResolver::new().with(ALLOWED_HOST, &["185.199.108.133".parse().unwrap()])
}

fn threedo() -> LibretroSystem {
    *systems()
        .iter()
        .find(|s| s.file == "The 3DO Company - 3DO.dat")
        .unwrap()
}

#[test]
fn every_list_has_an_allowed_address_a_unique_name_and_user_provided_trust() {
    assert_eq!(systems().len(), 24);
    let mut seen = std::collections::BTreeSet::new();
    for system in systems() {
        assert!(is_allowed_url(&system.url()), "{}", system.file);
        assert!(seen.insert(system.file));
        assert!(!system.url().contains("redump.org"));
        let source = source_for(system).unwrap();
        assert_eq!(source.trust, DatAcquisitionTrust::UserProvided);
        assert_eq!(provenance(&source), Some(system.folder.provenance()));
        assert!(
            source
                .display_name
                .starts_with(system.folder.source_label())
        );
    }
}

#[test]
fn a_registered_list_round_trips_through_the_saved_registry_with_its_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("custom_dat_sources.json");
    let source = source_for(&threedo()).unwrap();
    let mut registry = CustomDatSourceRegistry::default();
    registry.add(source.clone()).unwrap();
    registry.save(&path).unwrap();
    let loaded = CustomDatSourceRegistry::load(&path).unwrap();
    let back = loaded.get(&source.id).unwrap();
    assert_eq!(back, &source);
    assert_eq!(provenance(back), Some(PROVENANCE));
}

#[test]
fn the_address_check_refuses_other_hosts_http_and_tricks() {
    let good = threedo().url();
    assert!(is_allowed_url(&good));
    for bad in [
        good.replacen("https://", "http://", 1),
        good.replace(ALLOWED_HOST, "github.com"),
        good.replace(ALLOWED_HOST, "raw.githubusercontent.com.evil.test"),
        good.replace(ALLOWED_HOST, "evil.test"),
        good.replace(ALLOWED_HOST, "user:pw@raw.githubusercontent.com"),
        good.replace(ALLOWED_HOST, "raw.githubusercontent.com:8443"),
        format!("{good}?x=1"),
        format!("{good}#frag"),
        good.replace("libretro/libretro-database", "someone/else"),
        good.replace("/metadat/redump/", "/metadat/mame/"),
        good.replace("/metadat/redump/", "/metadat/redump/../"),
        good.replace(".dat", ".zip"),
        "https://redump.org/datfile/psx/".to_string(),
        "https://raw.githubusercontent.com/libretro/libretro-database/master/metadat/redump/"
            .to_string(),
        "not a url".to_string(),
    ] {
        assert!(!is_allowed_url(&bad), "{bad}");
    }
}

#[test]
fn another_source_is_refused_before_any_network_use() {
    let dir = tempfile::tempdir().unwrap();
    let other = CustomDatSource::github("https://github.com/acme/catalogue/raw/main/a.dat", "Acme")
        .unwrap();
    assert_eq!(provenance(&other), None);
    let fake = Fake::default();
    let error = download_with(&other, dir.path(), &public(), &fake).unwrap_err();
    assert!(error.to_string().contains("libretro"));
    assert_eq!(*fake.fetches.borrow(), 0);
    assert!(
        source_for(&LibretroSystem {
            folder: LibretroFolder::Redump,
            file: "../x.dat",
            approx_bytes: 1
        })
        .is_err()
    );
}

#[test]
fn preview_names_systems_sizes_and_licence_and_touches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let before = std::fs::read_dir(dir.path()).unwrap().count();
    let preview = preview(&[threedo(), systems()[0]]);
    assert_eq!(
        preview.systems,
        ["The 3DO Company - 3DO", "Atari - Jaguar CD"]
    );
    assert_eq!(preview.approx_total_bytes, 8_073 + 183_976);
    assert!(preview.licence_text.contains(ATTRIBUTION));
    assert!(preview.licence_text.contains("not Redump-verified"));
    assert!(preview.licence_text.contains("Nothing is downloaded"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), before);
}

#[test]
fn a_confirmed_list_downloads_from_the_fixed_address_and_is_not_classified_as_redump() {
    let dir = tempfile::tempdir().unwrap();
    let source = source_for(&threedo()).unwrap();
    let fake = Fake::default();
    let candidate = download_with(&source, dir.path(), &public(), &fake).unwrap();
    assert_eq!(*fake.fetches.borrow(), 1);
    assert_eq!(fake.urls.borrow()[0], threedo().url());
    assert_eq!(candidate.validation.entry_count, 2);
    assert_ne!(candidate.validation.ecosystem, DatEcosystem::Redump);
    assert_eq!(candidate.trust, DatAcquisitionTrust::UserProvided);
    // Nothing is active until the person activates it explicitly.
    assert!(
        CustomDatLifecycle::new(&source, dir.path())
            .unwrap()
            .active()
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_tosec_x68000_list_is_offered_from_its_own_folder_with_its_own_provenance() {
    let list = systems()
        .iter()
        .find(|s| s.file == "Sharp - X68000.dat")
        .expect("the X68000 TOSEC list is offered");
    assert_eq!(list.folder, LibretroFolder::Tosec);
    let url = list.url();
    assert!(
        url.contains("/metadat/tosec/Sharp%20-%20X68000.dat"),
        "{url}"
    );
    assert!(is_allowed_url(&url));
    let source = source_for(list).unwrap();
    assert!(
        provenance(&source)
            .unwrap()
            .contains("snapshot of TOSEC data, not TOSEC-verified")
    );
    assert!(
        source
            .display_name
            .starts_with("libretro-database (TOSEC folder)")
    );
    // The No-Intro folder is allowed too; another folder is not.
    assert!(is_allowed_url(
        &url.replace("/metadat/tosec/", "/metadat/no-intro/")
    ));
    assert!(!is_allowed_url(
        &url.replace("/metadat/tosec/", "/metadat/mame/")
    ));
    // Nothing is fetched before the person confirms: the preview names TOSEC,
    // not Redump.
    let shown = preview(&[*list]);
    assert_eq!(shown.systems, ["Sharp - X68000"]);
    assert!(shown.licence_text.contains("not TOSEC-verified"));
    assert!(!shown.licence_text.contains("Redump"));
}

/// Both libretro X68000 lists carry the header "Sharp - X68000"; on import
/// they must resolve to the X68000 game catalogue, not to "no system", so the
/// verification planner can pick them for the person's X68000 games.
#[test]
fn the_libretro_x68000_header_resolves_to_the_x68000_game_catalogue() {
    use crate::dat::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
    let recognised = recognise_catalogue(Some("Sharp - X68000"), None);
    assert!(
        matches!(
            recognised,
            CatalogueRecognition::Games {
                platform: "Sharp X68000"
            }
        ),
        "{recognised:?}"
    );
}
