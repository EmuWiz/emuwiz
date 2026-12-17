use super::*;
use archivefs_core::identity_source::managed_snapshot::{
    ManagedSourceTransport, SourceResponseMetadata,
};
use archivefs_core::identity_source::net_policy::StaticResolver;
use std::cell::Cell;
use std::io::Write;

const DAT: &str = "clrmamepro (\n\tname \"The 3DO Company - 3DO\"\n\tversion \"2026.11.14\"\n)\n\ngame (\n\tname \"3D Atlas (Europe)\"\n\tregion \"Europe\"\n\trom ( name \"3D Atlas (Europe).bin\" size 771060864 crc 230C0578 md5 CE41818EB6073447649B84D14ABA602B sha1 475454B06E0380D6A0A55BB48B375D669E2BB7AF )\n)\n";

struct Fake(Cell<usize>);

impl ManagedSourceTransport for Fake {
    fn metadata(&self, _: &str, _: &[(String, String)]) -> Result<SourceResponseMetadata, String> {
        Ok(SourceResponseMetadata {
            status: 200,
            ..SourceResponseMetadata::default()
        })
    }
    fn fetch(
        &self,
        _: &str,
        _: &[(String, String)],
        _: u64,
        out: &mut dyn Write,
    ) -> Result<SourceResponseMetadata, String> {
        self.0.set(self.0.get() + 1);
        out.write_all(DAT.as_bytes()).map_err(|e| e.to_string())?;
        Ok(SourceResponseMetadata {
            status: 200,
            content_length: Some(DAT.len() as u64),
            ..SourceResponseMetadata::default()
        })
    }
}

fn resolver() -> StaticResolver {
    StaticResolver::new().with(
        libretro::ALLOWED_HOST,
        &["185.199.108.133".parse().unwrap()],
    )
}

#[test]
fn confirmed_lists_are_registered_activated_and_labelled_via_libretro() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("custom_dat_sources.json");
    let root = dir.path().join("custom");
    let chosen: Vec<_> = libretro::systems()
        .iter()
        .filter(|s| s.file.starts_with("The 3DO"))
        .copied()
        .collect();
    let fake = Fake(Cell::new(0));
    let outcome = add_lists(&registry, &root, &chosen, &resolver(), &fake);
    assert_eq!(fake.0.get(), 1, "{:?}", outcome.lines);
    assert_eq!(outcome.activated.len(), 1, "{:?}", outcome.lines);
    assert!(outcome.activated[0].is_file());
    assert!(outcome.lines.iter().any(|l| l.contains("via libretro")));
    let saved = CustomDatSourceRegistry::load(&registry).unwrap();
    assert_eq!(saved.sources().len(), 1);
    assert!(libretro::provenance(&saved.sources()[0]).is_some());
}

#[test]
fn choosing_nothing_downloads_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("custom_dat_sources.json");
    let fake = Fake(Cell::new(0));
    let outcome = add_lists(
        &registry,
        &dir.path().join("custom"),
        &[],
        &resolver(),
        &fake,
    );
    assert_eq!(fake.0.get(), 0);
    assert!(outcome.activated.is_empty());
    assert!(
        CustomDatSourceRegistry::load(&registry)
            .unwrap()
            .sources()
            .is_empty()
    );
}
