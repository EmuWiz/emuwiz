//! Plain, original stand-in pictures for systems that have no hardware
//! picture of their own: a cartridge, disc, cassette, floppy, card or pocket
//! device with an accent colour per system (drawn by
//! `scripts/art/platform_motifs.py`; the medium follows the platform
//! registry's own file types). Flat on purpose: it replaces a grey sign and
//! never looks like a cover or a photo of a real machine. The system's name is
//! always shown as text beside it.

const MOTIFS: &[(&str, &[u8])] = &[
    (
        "acornatom",
        include_bytes!("../../assets/motifs/acornatom.png"),
    ),
    (
        "acornriscpc",
        include_bytes!("../../assets/motifs/acornriscpc.png"),
    ),
    (
        "amstradgx4000",
        include_bytes!("../../assets/motifs/amstradgx4000.png"),
    ),
    (
        "appleiigs",
        include_bytes!("../../assets/motifs/appleiigs.png"),
    ),
    (
        "casioloopy",
        include_bytes!("../../assets/motifs/casioloopy.png"),
    ),
    (
        "commodore16",
        include_bytes!("../../assets/motifs/commodore16.png"),
    ),
    (
        "commodoreplus4",
        include_bytes!("../../assets/motifs/commodoreplus4.png"),
    ),
    ("daphne", include_bytes!("../../assets/motifs/daphne.png")),
    (
        "dragontandycoco",
        include_bytes!("../../assets/motifs/dragontandycoco.png"),
    ),
    (
        "enterprise",
        include_bytes!("../../assets/motifs/enterprise.png"),
    ),
    (
        "msxturbor",
        include_bytes!("../../assets/motifs/msxturbor.png"),
    ),
    ("j2me", include_bytes!("../../assets/motifs/j2me.png")),
    ("oric", include_bytes!("../../assets/motifs/oric.png")),
    ("palmos", include_bytes!("../../assets/motifs/palmos.png")),
    (
        "pokemonmini",
        include_bytes!("../../assets/motifs/pokemonmini.png"),
    ),
    (
        "segabeena",
        include_bytes!("../../assets/motifs/segabeena.png"),
    ),
    (
        "segapico",
        include_bytes!("../../assets/motifs/segapico.png"),
    ),
    (
        "thomsonmo",
        include_bytes!("../../assets/motifs/thomsonmo.png"),
    ),
    (
        "thomsonto",
        include_bytes!("../../assets/motifs/thomsonto.png"),
    ),
    ("vc4000", include_bytes!("../../assets/motifs/vc4000.png")),
    (
        "videopac",
        include_bytes!("../../assets/motifs/videopac.png"),
    ),
    (
        "watarasupervision",
        include_bytes!("../../assets/motifs/watarasupervision.png"),
    ),
    (
        "sufamiturbo",
        include_bytes!("../../assets/motifs/sufamiturbo.png"),
    ),
    (
        "channelf",
        include_bytes!("../../assets/motifs/channelf.png"),
    ),
    (
        "famicomdisksystem",
        include_bytes!("../../assets/motifs/famicomdisksystem.png"),
    ),
    (
        "megaduck",
        include_bytes!("../../assets/motifs/megaduck.png"),
    ),
    (
        "myvision",
        include_bytes!("../../assets/motifs/myvision.png"),
    ),
    (
        "nintendodsi",
        include_bytes!("../../assets/motifs/nintendodsi.png"),
    ),
    (
        "nintendodsiware",
        include_bytes!("../../assets/motifs/nintendodsiware.png"),
    ),
    (
        "videopacg7400",
        include_bytes!("../../assets/motifs/videopacg7400.png"),
    ),
    ("sc3000", include_bytes!("../../assets/motifs/sc3000.png")),
    ("sg1000", include_bytes!("../../assets/motifs/sg1000.png")),
    (
        "yamahacopera",
        include_bytes!("../../assets/motifs/yamahacopera.png"),
    ),
    (
        "gamepocketcomputer",
        include_bytes!("../../assets/motifs/gamepocketcomputer.png"),
    ),
    (
        "rcastudioii",
        include_bytes!("../../assets/motifs/rcastudioii.png"),
    ),
    ("aleck64", include_bytes!("../../assets/motifs/aleck64.png")),
    ("sharpmz", include_bytes!("../../assets/motifs/sharpmz.png")),
    (
        "sharpmz2200",
        include_bytes!("../../assets/motifs/sharpmz2200.png"),
    ),
    ("sharpx1", include_bytes!("../../assets/motifs/sharpx1.png")),
    ("ti994a", include_bytes!("../../assets/motifs/ti994a.png")),
    ("gamecom", include_bytes!("../../assets/motifs/gamecom.png")),
    ("visicom", include_bytes!("../../assets/motifs/visicom.png")),
    (
        "creativision",
        include_bytes!("../../assets/motifs/creativision.png"),
    ),
    ("vsmile", include_bytes!("../../assets/motifs/vsmile.png")),
    (
        "sanyombc550",
        include_bytes!("../../assets/motifs/sanyombc550.png"),
    ),
    (
        "telenovacompis",
        include_bytes!("../../assets/motifs/telenovacompis.png"),
    ),
    ("nuon", include_bytes!("../../assets/motifs/nuon.png")),
    (
        "leapster",
        include_bytes!("../../assets/motifs/leapster.png"),
    ),
    (
        "projectegg",
        include_bytes!("../../assets/motifs/projectegg.png"),
    ),
    (
        "gizmondo",
        include_bytes!("../../assets/motifs/gizmondo.png"),
    ),
    ("pasopia", include_bytes!("../../assets/motifs/pasopia.png")),
    ("zeebo", include_bytes!("../../assets/motifs/zeebo.png")),
];

/// The stand-in picture for the canonical artwork stem `asset_id`, if any.
pub(super) fn motif_png(asset_id: &str) -> Option<&'static [u8]> {
    MOTIFS
        .iter()
        .find(|(id, _)| *id == asset_id)
        .map(|(_, png)| *png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::platform_artwork::bundled_platform_artwork;

    #[test]
    fn every_motif_is_for_a_registry_system_with_no_hardware_picture() {
        for (id, png) in MOTIFS {
            assert!(
                archivefs_core::platform_artwork::canonical_platform_for_stem(id).is_some(),
                "{id} is not a canonical artwork stem"
            );
            assert!(
                bundled_platform_artwork(id).is_none(),
                "{id} already has a hardware picture"
            );
            assert!(png.len() < 60_000, "{id} is {} bytes", png.len());
            let image = image::load_from_memory(png).expect("decodes").into_rgba8();
            assert_eq!((image.width(), image.height()), (256, 256), "{id}");
            assert_eq!(image.get_pixel(0, 0)[3], 0, "{id} has a clear background");
        }
    }

    #[test]
    fn every_system_without_a_hardware_picture_has_a_motif() {
        let missing: Vec<String> = archivefs_core::platform::PLATFORMS
            .iter()
            .map(|p| crate::ui::platform_artwork::canonical_platform_asset_id(p.id))
            .filter(|stem| bundled_platform_artwork(stem).is_none() && motif_png(stem).is_none())
            .collect();
        assert!(missing.is_empty(), "no picture and no motif: {missing:?}");
    }

    #[test]
    fn an_unknown_system_has_no_motif() {
        assert!(motif_png("nosuchsystem").is_none());
    }
}
