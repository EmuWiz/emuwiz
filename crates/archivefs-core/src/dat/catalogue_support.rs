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
use super::updates::{RedumpAcquisitionMode, RedumpGameSystem};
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
                && system.acquisition_mode() == RedumpAcquisitionMode::RemoteManaged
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
            "{} only allows downloads in a browser. Download its pack for {canonical} once, then import the whole pack in one step.",
            primary.label()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(platform: &str, inventory: &ReferenceInventory) -> CatalogueSupport {
        platform_catalogue_support(platform, inventory, &BTreeSet::new()).state
    }

    #[test]
    fn each_state_is_reported_honestly() {
        let empty = ReferenceInventory::default();
        // Redump with a working downloader, not installed yet.
        assert_eq!(
            state("PSX", &empty),
            CatalogueSupport::AvailableNotInstalled
        );
        assert_eq!(
            state("Xbox", &empty),
            CatalogueSupport::AvailableNotInstalled
        );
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
}
