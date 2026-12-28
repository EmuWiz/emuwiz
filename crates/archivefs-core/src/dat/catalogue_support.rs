//! An honest, per-platform answer to "can EmuWiz identify games on this
//! system, and what would it take?". Merely recognising a platform is not
//! catalogue support: the state says whether a usable catalogue is installed,
//! could be downloaded for you, failed to download, must be imported by hand,
//! or does not exist as a reviewed source at all.
//!
//! Pure projection of existing facts (the reviewed coverage expectations, the
//! reviewed Redump download table and the installed inventory). It performs no
//! network access and reads no game.

use std::collections::BTreeSet;

use super::coverage_expectations::{
    ExpectedAuthoritativeSource, PlatformCoverageExpectation, expected_authoritative_coverage,
};
use super::model::DatEcosystem;
use super::updates::RedumpGameSystem;
use crate::identity_attention::ReferenceInventory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CatalogueSupport {
    /// A usable catalogue for this system is installed.
    InstalledWorking,
    /// EmuWiz can download and keep one up to date for you; not installed yet.
    AvailableNotInstalled,
    /// EmuWiz tried to download it and the source failed; retry or import.
    FailedSource,
    /// Reviewed catalogues exist, but the provider only allows a download in a
    /// browser: download the pack once and import it.
    ManualImportOnly,
    /// No reviewed catalogue is known for this system.
    NoKnownCatalogue,
}

impl CatalogueSupport {
    pub fn label(self) -> &'static str {
        match self {
            Self::InstalledWorking => "Installed and working",
            Self::AvailableNotInstalled => "Available to install",
            Self::FailedSource => "Download failed",
            Self::ManualImportOnly => "Manual import only",
            Self::NoKnownCatalogue => "No suitable catalogue known",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformCatalogueSupport {
    pub platform: String,
    pub state: CatalogueSupport,
    pub ecosystems: Vec<DatEcosystem>,
    /// The provider's public page to get the catalogue from by hand.
    pub source_link: Option<&'static str>,
    /// One plain-English sentence for a person.
    pub explanation: String,
}

fn link_for(ecosystem: DatEcosystem) -> Option<&'static str> {
    match ecosystem {
        DatEcosystem::NoIntro => Some("https://datomatic.no-intro.org/"),
        DatEcosystem::Redump => Some("https://redump.info/downloads"),
        DatEcosystem::Tosec => Some("https://www.tosecdev.org/downloads"),
        _ => None,
    }
}

/// Whether EmuWiz has a working automatic download for this platform.
fn automatic_download(platform: &str, ecosystem: DatEcosystem) -> bool {
    match ecosystem {
        DatEcosystem::Redump => RedumpGameSystem::all().iter().any(|system| {
            system.canonical_platform()
                == crate::game_identity::IdentityPlatform::from_catalogue(Some(platform))
                && crate::dat::updates::redump_games_automatic_download_permitted(*system)
        }),
        _ => false,
    }
}

/// `failed_platforms` holds canonical platform names whose last automatic
/// download failed.
pub fn platform_catalogue_support(
    platform: &str,
    inventory: &ReferenceInventory,
    failed_platforms: &BTreeSet<String>,
) -> PlatformCatalogueSupport {
    let canonical = crate::canonical_platform_for_alias(platform).unwrap_or(platform);
    let sources: Vec<ExpectedAuthoritativeSource> =
        match expected_authoritative_coverage(Some(canonical)) {
            PlatformCoverageExpectation::ExpectedAuthoritativeSource { source, .. } => {
                vec![source.source]
            }
            PlatformCoverageExpectation::MultipleCandidateSources { sources, .. } => {
                sources.into_iter().map(|s| s.source).collect()
            }
            _ => Vec::new(),
        };
    let ecosystems: Vec<DatEcosystem> = sources
        .iter()
        .filter_map(|source| match source {
            ExpectedAuthoritativeSource::Dat(ecosystem) => Some(*ecosystem),
            ExpectedAuthoritativeSource::OfficialScummVmDetector => None,
        })
        .collect();
    let make = |state, source_link, explanation: String| PlatformCatalogueSupport {
        platform: canonical.to_string(),
        state,
        ecosystems: ecosystems.clone(),
        source_link,
        explanation,
    };
    // A usable list the person's catalogues assign to exactly this system is
    // installed, whether or not the system is on the reviewed list of
    // expected publishers (Atari Jaguar's No-Intro list, for example).
    if inventory.platforms.contains(&canonical.to_lowercase()) {
        return make(
            CatalogueSupport::InstalledWorking,
            None,
            format!("A catalogue for {canonical} is installed."),
        );
    }
    if sources.is_empty() {
        return make(
            CatalogueSupport::NoKnownCatalogue,
            None,
            format!(
                "No reviewed catalogue is known for {canonical}, so its games cannot be verified yet. They can still be played and organised."
            ),
        );
    }
    if ecosystems.is_empty() {
        // ScummVM: identified by the official detector, nothing to install.
        return make(
            CatalogueSupport::InstalledWorking,
            None,
            format!("{canonical} games are identified by ScummVM's own detector."),
        );
    }
    // Per system: a Redump catalogue for PlayStation says nothing about Wii.
    // An installed catalogue whose system is not recorded counts only for its
    // own ecosystem.
    let installed = inventory.platforms.contains(&canonical.to_lowercase())
        || (inventory.has_unattributed
            && ecosystems.iter().any(|e| inventory.ecosystems.contains(e)));
    if installed {
        return make(
            CatalogueSupport::InstalledWorking,
            None,
            format!("A catalogue for {canonical} is installed."),
        );
    }
    let primary = ecosystems[0];
    let link = link_for(primary);
    if failed_platforms.contains(canonical) {
        return make(
            CatalogueSupport::FailedSource,
            link,
            format!(
                "The automatic {} download for {canonical} failed. Press Retry, or download it yourself and import it.",
                primary.label()
            ),
        );
    }
    if ecosystems.iter().any(|e| automatic_download(canonical, *e)) {
        return make(
            CatalogueSupport::AvailableNotInstalled,
            link,
            format!(
                "EmuWiz can download and update the {} catalogue for {canonical}; add it and press Update All.",
                primary.label()
            ),
        );
    }
    make(
        CatalogueSupport::ManualImportOnly,
        link,
        format!(
            "{} does not allow automatic downloads. Download its pack for {canonical} once, then import the whole pack in one step.",
            primary.label()
        ),
    )
}

/// The list a system's games are compared with first, when it is not there
/// although another list of the same system may be. A TOSEC list of a disc
/// system does not list each track of a disc, so a CHD is only compared with
/// the Redump list: having the one says nothing about the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeededCatalogue {
    /// Canonical platform name.
    pub platform: String,
    pub ecosystem: DatEcosystem,
    /// Its name for a person: "the Redump list for Commodore CDTV".
    pub name: String,
    /// One sentence: why this list.
    pub why: String,
    /// The provider's own page to get it from by hand.
    pub source_link: Option<&'static str>,
    /// EmuWiz may download it itself when the person asks: the provider's
    /// terms allow it (libretro-database's No-Intro and TOSEC folders; never
    /// Redump, not even through a mirror).
    pub automatic: bool,
}

/// `None` when the system's main list is installed, when no list is known for
/// the system, or when an installed list whose system is not recorded may be
/// it: then nothing proves it missing, and nothing is asked for.
pub fn needed_catalogue(platform: &str, inventory: &ReferenceInventory) -> Option<NeededCatalogue> {
    if let Some(arcade) = arcade_machine(platform) {
        return needed_arcade_catalogue(arcade, inventory);
    }
    let support = platform_catalogue_support(platform, inventory, &BTreeSet::new());
    let ecosystem = *support.ecosystems.first()?;
    let platform = support.platform;
    let key = platform.to_lowercase();
    if inventory
        .platform_ecosystems
        .contains(&(key.clone(), ecosystem))
    {
        return None;
    }
    if inventory.has_unattributed && inventory.ecosystems.contains(&ecosystem) {
        return None;
    }
    let display = crate::platform::display_name_for(&platform);
    let why = match ecosystem {
        DatEcosystem::Redump => format!(
            "It lists many more {display} discs, with every track of each, which is what disc images such as CHD are compared with."
        ),
        _ => format!("It is the main catalogue for {display}."),
    };
    let automatic = automatic_download(&platform, ecosystem)
        || crate::dat::auto_catalogues::eligible_lists(&BTreeSet::from([platform.clone()]))
            .iter()
            .any(|(list, _)| list.folder.provider() == ecosystem.label());
    Some(NeededCatalogue {
        name: format!("the {} list for {display}", ecosystem.label()),
        why,
        source_link: link_for(ecosystem),
        automatic,
        ecosystem,
        platform,
    })
}

/// The arcade machine system `platform` is, canonical: its games are checked
/// against the arcade catalogue (MAME or FinalBurn Neo), never a list of
/// their own.
pub fn arcade_machine(platform: &str) -> Option<&'static str> {
    let canonical = crate::canonical_platform_for_alias(platform).unwrap_or(platform);
    crate::dat::identity::ARCADE_MACHINE_SYSTEMS
        .iter()
        .find(|system| system.eq_ignore_ascii_case(canonical))
        .copied()
}

/// For an arcade machine system: the arcade catalogue, unless one is there.
/// An arcade catalogue whose system is not recorded speaks for all of them.
fn needed_arcade_catalogue(
    platform: &'static str,
    inventory: &ReferenceInventory,
) -> Option<NeededCatalogue> {
    let arcade = [DatEcosystem::MAMEArcade, DatEcosystem::FBNeo];
    let there = inventory.ecosystems.iter().any(|e| arcade.contains(e))
        || inventory
            .platform_ecosystems
            .iter()
            .any(|(system, ecosystem)| {
                arcade.contains(ecosystem)
                    && crate::dat::identity::ARCADE_MACHINE_SYSTEMS
                        .iter()
                        .any(|machine| machine.eq_ignore_ascii_case(system))
            });
    if there {
        return None;
    }
    let display = crate::platform::display_name_for(platform);
    Some(NeededCatalogue {
        platform: platform.to_string(),
        ecosystem: DatEcosystem::MAMEArcade,
        name: "the MAME arcade catalogue".into(),
        why: format!(
            "{display} games are arcade machines: they are checked against the arcade catalogue, not a list of their own."
        ),
        source_link: None,
        automatic: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(platform: &str, inventory: &ReferenceInventory) -> CatalogueSupport {
        platform_catalogue_support(platform, inventory, &BTreeSet::new()).state
    }

    #[test]
    fn a_list_assigned_to_a_system_without_a_reviewed_publisher_is_installed() {
        // Atari Jaguar has no reviewed expected publisher; its No-Intro list,
        // installed and assigned to it, still makes it installed.
        let empty = ReferenceInventory::default();
        assert_eq!(
            state("Atari Jaguar", &empty),
            CatalogueSupport::NoKnownCatalogue
        );
        let installed = ReferenceInventory {
            platforms: ["atari jaguar".to_string()].into(),
            ecosystems: vec![DatEcosystem::NoIntro],
            ..ReferenceInventory::default()
        };
        assert_eq!(
            state("Atari Jaguar", &installed),
            CatalogueSupport::InstalledWorking
        );
        // A list of another system, or one assigned to no system, never counts.
        assert_eq!(
            state("Thomson MO", &installed),
            CatalogueSupport::NoKnownCatalogue
        );
        let unattributed = ReferenceInventory {
            ecosystems: vec![DatEcosystem::NoIntro],
            has_unattributed: true,
            ..ReferenceInventory::default()
        };
        assert_eq!(
            state("Atari Jaguar", &unattributed),
            CatalogueSupport::NoKnownCatalogue
        );
    }

    #[test]
    fn each_state_is_reported_honestly() {
        let empty = ReferenceInventory::default();
        // Redump asks automated clients not to fetch its game lists, so even
        // PSX/PS2/Xbox are manual until Redump gives permission.
        assert_eq!(state("PSX", &empty), CatalogueSupport::ManualImportOnly);
        assert_eq!(state("Xbox", &empty), CatalogueSupport::ManualImportOnly);
        // Recognised and expected, but no automatic endpoint: manual import.
        assert_eq!(state("Wii", &empty), CatalogueSupport::ManualImportOnly);
        assert_eq!(state("PS4", &empty), CatalogueSupport::ManualImportOnly);
        assert_eq!(state("NES", &empty), CatalogueSupport::ManualImportOnly);
        assert_eq!(
            state("Acorn Archimedes", &empty),
            CatalogueSupport::ManualImportOnly
        );
        // No reviewed catalogue at all.
        assert_eq!(
            state("Thomson MO", &empty),
            CatalogueSupport::NoKnownCatalogue
        );
        // Installed ecosystem makes it working.
        let installed = ReferenceInventory {
            platforms: ["wii".to_string()].into(),
            ecosystems: vec![DatEcosystem::Redump],
            ..ReferenceInventory::default()
        };
        assert_eq!(state("Wii", &installed), CatalogueSupport::InstalledWorking);
        // Another system's catalogue never counts.
        assert_eq!(state("PS4", &installed), CatalogueSupport::ManualImportOnly);
        // A failed automatic source is shown as failed, with a link.
        let failed: BTreeSet<String> = ["Xbox".to_string()].into();
        let support = platform_catalogue_support("Xbox", &empty, &failed);
        assert_eq!(support.state, CatalogueSupport::FailedSource);
        assert!(support.source_link.is_some());
    }

    #[test]
    fn manual_only_systems_always_give_a_link() {
        for platform in ["Wii", "NES", "Acorn Archimedes", "DOS", "AmigaCD32"] {
            let support = platform_catalogue_support(
                platform,
                &ReferenceInventory::default(),
                &BTreeSet::new(),
            );
            assert!(support.source_link.is_some(), "{platform}");
        }
    }

    #[test]
    fn a_disc_system_with_only_its_tosec_list_still_needs_its_redump_list() {
        let tosec_only = ReferenceInventory {
            platforms: ["commodore cdtv".to_string()].into(),
            ecosystems: vec![DatEcosystem::Tosec],
            platform_ecosystems: [("commodore cdtv".to_string(), DatEcosystem::Tosec)].into(),
            ..ReferenceInventory::default()
        };
        // Installed, as far as "is there a list" goes...
        assert_eq!(
            state("Commodore CDTV", &tosec_only),
            CatalogueSupport::InstalledWorking
        );
        // ...but the list a CHD is compared with is not there, and is named.
        let needed = needed_catalogue("Commodore CDTV", &tosec_only).expect("named");
        assert_eq!(needed.ecosystem, DatEcosystem::Redump);
        assert_eq!(needed.name, "the Redump list for Commodore CDTV");
        assert!(needed.why.contains("CHD"), "{}", needed.why);
        assert!(needed.source_link.is_some());
        // Redump lists arrive through the libretro mirror, never from redump.org.
        assert!(needed.automatic);
        // Once it is in, nothing more is asked for.
        let both = ReferenceInventory {
            platform_ecosystems: [
                ("commodore cdtv".to_string(), DatEcosystem::Tosec),
                ("commodore cdtv".to_string(), DatEcosystem::Redump),
            ]
            .into(),
            ..tosec_only.clone()
        };
        assert_eq!(needed_catalogue("Commodore CDTV", &both), None);
        // Another system's Redump list never counts.
        let other = ReferenceInventory {
            platform_ecosystems: [("amigacd32".to_string(), DatEcosystem::Redump)].into(),
            ..tosec_only
        };
        assert!(needed_catalogue("Commodore CDTV", &other).is_some());
    }

    #[test]
    fn an_arcade_machine_system_is_sent_to_the_arcade_catalogue_never_its_own() {
        let none = ReferenceInventory::default();
        let needed = needed_catalogue("NeoGeo", &none).expect("named");
        assert_eq!(needed.ecosystem, DatEcosystem::MAMEArcade);
        assert_eq!(needed.name, "the MAME arcade catalogue");
        let mame = ReferenceInventory {
            ecosystems: vec![DatEcosystem::MAMEArcade],
            platform_ecosystems: [("arcade".to_string(), DatEcosystem::MAMEArcade)].into(),
            ..ReferenceInventory::default()
        };
        for system in crate::dat::identity::ARCADE_MACHINE_SYSTEMS {
            assert_eq!(needed_catalogue(system, &mame), None, "{system}");
        }
    }

    #[test]
    fn nothing_is_asked_for_where_it_cannot_be_proven_missing_or_is_unknown() {
        let unclear = ReferenceInventory {
            ecosystems: vec![DatEcosystem::Redump],
            has_unattributed: true,
            ..ReferenceInventory::default()
        };
        assert_eq!(needed_catalogue("Commodore CDTV", &unclear), None);
        let empty = ReferenceInventory::default();
        assert_eq!(needed_catalogue("Thomson MO", &empty), None);
    }
}
