//! Typed, offline-only ownership and provenance for managed DAT snapshots.
//!
//! The user-editable DAT registry deliberately remains a registry of local
//! paths.  This module is the narrow, separate authority a later downloader
//! will need before it can replace any bytes: one built-in MAME software-list
//! descriptor, one state file, and at most current plus previous snapshots.
//!
//! There is intentionally no transport, URL fetching, scheduler, or generic
//! provider registration here.  A repository-relative path is delivery
//! metadata only; it is never used as a filesystem path.

use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::dat::firmware_evidence::FirmwareSystem;
use crate::dat::limits::DEFAULT_MAX_FILE_SIZE;
use crate::dat::model::DatEcosystem;
use crate::dat::sources::DatSourceOwnership;
use crate::game_identity::IdentityPlatform;
use crate::{ArchiveFsError, Result};

/// The app-owned directory under EmuWiz's effective data directory.
pub const MANAGED_DAT_DIRECTORY: &str = "managed-dats";
const OBJECTS_DIRECTORY: &str = "objects";
const STATE_FILE_NAME: &str = "state.json";
const MAME_REPOSITORY: &str = "mamedev/mame";
const STAGING_DIRECTORY: &str = "staging";
const GITHUB_API_HOST: &str = "api.github.com";
const GITHUB_RAW_HOST: &str = "raw.githubusercontent.com";
const REDUMP_HOST: &str = "redump.info";
const REDUMP_DOWNLOADS_URL: &str = "https://redump.info/downloads";
const REDUMP_BIOS_STATIC_PATH: &str = "/static/bios/";
/// Redump's current BIOS download route (observed 2026-12: the BIOS table on
/// the downloads page links `/bios/<SLUG>` with the text "Datfile"; the older
/// `/static/bios/*.dat` + "Dat" form is still accepted).
const REDUMP_BIOS_ROUTE_PATH: &str = "/bios/";
const REDUMP_DOWNLOADS_MAX_PAYLOAD: u64 = 1024 * 1024;
/// Redump BIOS DATs are a handful of records at most - a few KiB. This cap
/// is generous while still being a real, enforced bound rather than reusing
/// the multi-hundred-MiB general DAT ceiling MAME software lists need.
const REDUMP_BIOS_MAX_PAYLOAD: u64 = 1024 * 1024;
const MANAGED_DAT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MANAGED_DAT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MANAGED_DAT_OVERALL_TIMEOUT: Duration = Duration::from_secs(90);
const MANAGED_DAT_HEADER_LIMIT: usize = 32 * 1024;
const MANAGED_DAT_NETWORK_CHUNK: usize = 64 * 1024;

/// The built-in managed-DAT providers this model supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedDatProvider {
    MameSoftwareList,
    /// Redump's dedicated machine-readable BIOS DATs - see
    /// [`RedumpBiosSystem`] for the fixed, closed set of systems this
    /// provider may name.
    RedumpBios,
    /// Redump's ordinary per-system game/disc DATs - see
    /// [`RedumpGameSystem`] for the fixed, closed set of systems this
    /// provider may name. A deliberately narrower set than
    /// [`RedumpBiosSystem`]'s three systems is not required - both draw
    /// from the same proven `redump.info` host and `/datfile/<slug>` path
    /// family (see [`RedumpGameSystem::fixed_url`]'s own doc comment) - but
    /// only systems this codebase has actual evidence for are ever added.
    RedumpGames,
    /// Explicitly imported local FBNeo DATs; no network endpoint is implied.
    Fbneo,
}

impl ManagedDatProvider {
    /// The provider's name as shown to a person.
    pub fn label(self) -> &'static str {
        match self {
            Self::MameSoftwareList => "MAME software list",
            Self::RedumpBios => "Redump BIOS",
            Self::RedumpGames => "Redump games",
            Self::Fbneo => "FinalBurn Neo",
        }
    }

    fn storage_component(self) -> &'static str {
        match self {
            Self::MameSoftwareList => "mame-software-list",
            Self::RedumpBios => "redump-bios",
            Self::RedumpGames => "redump-games",
            Self::Fbneo => "fbneo",
        }
    }
}

/// The fixed, closed set of systems Redump publishes a dedicated
/// machine-readable BIOS DAT for. There is intentionally no way to
/// construct a [`ManagedDatSourceDescriptor`] naming any other Redump
/// dataset, host, or path - see [`ManagedDatSourceDescriptor::redump_bios`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedumpBiosSystem {
    PlayStation,
    PlayStation2,
    Xbox,
}

impl RedumpBiosSystem {
    fn slug(self) -> &'static str {
        match self {
            Self::PlayStation => "playstation",
            Self::PlayStation2 => "playstation2",
            Self::Xbox => "xbox",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "playstation" => Some(Self::PlayStation),
            "playstation2" => Some(Self::PlayStation2),
            "xbox" => Some(Self::Xbox),
            _ => None,
        }
    }

    /// The exact system label on Redump's fixed downloads page.  This is
    /// used only to select one already-constrained BIOS DAT link, never as
    /// game/platform identity authority.
    fn downloads_page_label(self) -> &'static str {
        match self {
            Self::PlayStation => "Sony PlayStation",
            Self::PlayStation2 => "Sony PlayStation 2",
            Self::Xbox => "Microsoft Xbox",
        }
    }

    /// Which [`FirmwareSystem`] this Redump dataset produces
    /// [`crate::dat::firmware_evidence::FirmwareIdentityRecord`] evidence
    /// for - see [`FirmwareSystem::Xbox`]'s own doc comment for why the
    /// Xbox mapping in particular names only the BIOS/flash component.
    pub fn firmware_system(self) -> FirmwareSystem {
        match self {
            Self::PlayStation => FirmwareSystem::PlayStation,
            Self::PlayStation2 => FirmwareSystem::PlayStation2,
            Self::Xbox => FirmwareSystem::Xbox,
        }
    }
}

/// The typed Redump systems for which EmuWiz has a canonical platform, a
/// documented Redump system slug, and the existing bounded direct-DAT
/// acquisition/verification path.
///
/// This is deliberately a finite, reviewed table rather than a free-text
/// URL builder. Adding a Redump system requires all three pieces of evidence:
/// canonical platform support, a stable source mapping, and a parser identity
/// rule. A Redump system being visible on the public site is not by itself
/// enough to add it here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedumpGameSystem {
    PlayStation,
    PlayStation2,
    PlayStation3,
    PlayStation4,
    Psp,
    Saturn,
    Dreamcast,
    SegaCd,
    GameCube,
    Wii,
    WiiU,
    Xbox,
    Xbox360,
    ThreeDo,
    Pcfx,
    PcEngineCd,
    NeoGeoCd,
}

/// How EmuWiz may acquire a reviewed Redump DAT. A known Redump system slug
/// is not, by itself, evidence that the current managed downloader has a
/// verified endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedumpAcquisitionMode {
    RemoteManaged,
    RemoteRequiresUserAction,
    LocalImportOnly,
    UnavailableOrUnverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RedumpGameSystemDefinition {
    system: RedumpGameSystem,
    platform: IdentityPlatform,
    source_key: &'static str,
    url_slug: &'static str,
    dataset_label: &'static str,
    header_markers: &'static [&'static str],
}

const REDUMP_GAME_SYSTEM_DEFINITIONS: &[RedumpGameSystemDefinition] = &[
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::PlayStation,
        platform: IdentityPlatform::PlayStation,
        source_key: "playstation",
        url_slug: "psx",
        dataset_label: "Sony - PlayStation",
        header_markers: &["playstation"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::PlayStation2,
        platform: IdentityPlatform::PlayStation2,
        source_key: "playstation2",
        url_slug: "ps2",
        dataset_label: "Sony - PlayStation 2",
        header_markers: &["playstation 2", "playstation2", "ps2"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::PlayStation3,
        platform: IdentityPlatform::PlayStation3,
        source_key: "playstation3",
        url_slug: "ps3",
        dataset_label: "Sony - PlayStation 3",
        header_markers: &["playstation 3", "playstation3", "ps3"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::PlayStation4,
        platform: IdentityPlatform::PlayStation4,
        source_key: "playstation4",
        url_slug: "ps4",
        dataset_label: "Sony - PlayStation 4",
        header_markers: &["playstation 4", "playstation4", "ps4"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Psp,
        platform: IdentityPlatform::Psp,
        source_key: "psp",
        url_slug: "psp",
        dataset_label: "Sony - PlayStation Portable",
        header_markers: &["playstation portable", "psp"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Saturn,
        platform: IdentityPlatform::Saturn,
        source_key: "saturn",
        url_slug: "ss",
        dataset_label: "Sega - Saturn",
        header_markers: &["saturn"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Dreamcast,
        platform: IdentityPlatform::Dreamcast,
        source_key: "dreamcast",
        url_slug: "dc",
        dataset_label: "Sega - Dreamcast",
        header_markers: &["dreamcast"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::SegaCd,
        platform: IdentityPlatform::SegaCd,
        source_key: "sega_cd",
        url_slug: "mcd",
        dataset_label: "Sega - Mega CD & Sega CD",
        header_markers: &["mega cd", "sega cd", "megacd"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::GameCube,
        platform: IdentityPlatform::GameCube,
        source_key: "gamecube",
        url_slug: "gc",
        dataset_label: "Nintendo - GameCube",
        header_markers: &["gamecube"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Wii,
        platform: IdentityPlatform::Wii,
        source_key: "wii",
        url_slug: "wii",
        dataset_label: "Nintendo - Wii",
        header_markers: &["wii"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::WiiU,
        platform: IdentityPlatform::WiiU,
        source_key: "wiiu",
        url_slug: "wiiu",
        dataset_label: "Nintendo - Wii U",
        header_markers: &["wii u", "wiiu"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Xbox,
        platform: IdentityPlatform::Xbox,
        source_key: "xbox",
        url_slug: "xbox",
        dataset_label: "Microsoft - Xbox",
        header_markers: &["xbox"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Xbox360,
        platform: IdentityPlatform::Xbox360,
        source_key: "xbox360",
        url_slug: "xbox360",
        dataset_label: "Microsoft - Xbox 360",
        header_markers: &["xbox 360", "xbox360"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::ThreeDo,
        platform: IdentityPlatform::ThreeDo,
        source_key: "3do",
        url_slug: "3do",
        dataset_label: "Panasonic - 3DO Interactive Multiplayer",
        header_markers: &["3do"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::Pcfx,
        platform: IdentityPlatform::Pcfx,
        source_key: "pcfx",
        url_slug: "pc-fx",
        dataset_label: "NEC - PC-FX",
        header_markers: &["pc-fx", "pcfx"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::PcEngineCd,
        platform: IdentityPlatform::PcEngineCd,
        source_key: "pc_engine_cd",
        url_slug: "pce",
        dataset_label: "NEC - PC Engine CD & TurboGrafx CD",
        header_markers: &["pc engine cd", "turbografx cd", "cd-rom2"],
    },
    RedumpGameSystemDefinition {
        system: RedumpGameSystem::NeoGeoCd,
        platform: IdentityPlatform::NeoGeoCd,
        source_key: "neo_geo_cd",
        url_slug: "ngcd",
        dataset_label: "SNK - Neo Geo CD",
        header_markers: &["neo geo cd", "neogeo cd"],
    },
];

/// Whether a canonical platform can use the managed Redump game-DAT path.
///
/// This result is intentionally separate from DAT presence or freshness:
/// `SupportedManaged` means a typed source contract exists, not that a source
/// is configured or currently active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedumpManagedSupport {
    SupportedManaged(RedumpGameSystem),
    /// Reserved for a reviewed local-import contract when Redump publishes
    /// data that the bounded updater cannot safely acquire.
    SupportedLocalImportOnly,
    UnsupportedAcquisition,
    NotRedumpAuthority,
    UnknownPlatform,
}

/// Resolves canonical platform identity to the reviewed Redump support state.
/// No folder name, extension, title, or fuzzy alias participates in this
/// decision.
pub fn redump_managed_support(platform: Option<IdentityPlatform>) -> RedumpManagedSupport {
    let Some(platform) = platform else {
        return RedumpManagedSupport::UnknownPlatform;
    };
    if let Some(definition) = REDUMP_GAME_SYSTEM_DEFINITIONS
        .iter()
        .find(|definition| definition.platform == platform)
    {
        return match definition.system.acquisition_mode() {
            RedumpAcquisitionMode::RemoteManaged => {
                RedumpManagedSupport::SupportedManaged(definition.system)
            }
            RedumpAcquisitionMode::RemoteRequiresUserAction
            | RedumpAcquisitionMode::LocalImportOnly
            | RedumpAcquisitionMode::UnavailableOrUnverified => {
                RedumpManagedSupport::UnsupportedAcquisition
            }
        };
    }
    if platform == IdentityPlatform::Other {
        RedumpManagedSupport::UnknownPlatform
    } else {
        RedumpManagedSupport::NotRedumpAuthority
    }
}

impl RedumpGameSystem {
    pub const fn all() -> &'static [Self] {
        &[
            Self::PlayStation,
            Self::PlayStation2,
            Self::PlayStation3,
            Self::PlayStation4,
            Self::Psp,
            Self::Saturn,
            Self::Dreamcast,
            Self::SegaCd,
            Self::GameCube,
            Self::Wii,
            Self::WiiU,
            Self::Xbox,
            Self::Xbox360,
            Self::ThreeDo,
            Self::Pcfx,
            Self::PcEngineCd,
            Self::NeoGeoCd,
        ]
    }

    fn definition(self) -> &'static RedumpGameSystemDefinition {
        REDUMP_GAME_SYSTEM_DEFINITIONS
            .iter()
            .find(|definition| definition.system == self)
            .expect("every Redump game system has a reviewed definition")
    }

    pub fn canonical_platform(self) -> IdentityPlatform {
        self.definition().platform
    }

    pub fn source_key(self) -> &'static str {
        self.definition().source_key
    }

    pub fn acquisition_mode(self) -> RedumpAcquisitionMode {
        match self {
            Self::PlayStation | Self::PlayStation2 | Self::Xbox => {
                RedumpAcquisitionMode::RemoteManaged
            }
            _ => RedumpAcquisitionMode::UnavailableOrUnverified,
        }
    }

    fn slug(self) -> &'static str {
        self.definition().source_key
    }

    fn from_slug(slug: &str) -> Option<Self> {
        REDUMP_GAME_SYSTEM_DEFINITIONS
            .iter()
            .find(|definition| definition.source_key == slug || definition.url_slug == slug)
            .map(|definition| definition.system)
    }

    /// The one fixed, approved HTTPS URL for this system's ordinary Redump
    /// game DAT - the [`RedumpBiosSystem::fixed_url`] URL for the same
    /// system with the `-bios` path segment removed, never a separately
    /// guessed slug (see this enum's own doc comment).
    fn fixed_url(self) -> &'static str {
        match self.definition().url_slug {
            // The slug set above is reviewed against Redump's public system
            // catalogue; it is not caller-controlled.
            "psx" => "https://redump.info/datfile/psx",
            "ps2" => "https://redump.info/datfile/ps2",
            "ps3" => "https://redump.info/datfile/ps3",
            "ps4" => "https://redump.info/datfile/ps4",
            "psp" => "https://redump.info/datfile/psp",
            "ss" => "https://redump.info/datfile/ss",
            "dc" => "https://redump.info/datfile/dc",
            "mcd" => "https://redump.info/datfile/mcd",
            "gc" => "https://redump.info/datfile/gc",
            "wii" => "https://redump.info/datfile/wii",
            "wiiu" => "https://redump.info/datfile/wiiu",
            "xbox" => "https://redump.info/datfile/xbox",
            "xbox360" => "https://redump.info/datfile/xbox360",
            "3do" => "https://redump.info/datfile/3do",
            "pc-fx" => "https://redump.info/datfile/pc-fx",
            "pce" => "https://redump.info/datfile/pce",
            "ngcd" => "https://redump.info/datfile/ngcd",
            _ => unreachable!("every Redump game system has an approved slug"),
        }
    }

    /// A plain descriptive label for provenance/error text only - this is
    /// never asserted to appear verbatim in a downloaded DAT's header; see
    /// [`header_identifies_redump_game_dataset`] for the actual (tolerant,
    /// substring-based) match.
    fn dataset_label(self) -> &'static str {
        self.definition().dataset_label
    }
}

/// A stable provider-scoped identity, not a filename-derived local-source ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ManagedDatSourceId {
    pub provider: ManagedDatProvider,
    pub source_key: String,
}

impl ManagedDatSourceId {
    pub fn fbneo() -> Self {
        Self {
            provider: ManagedDatProvider::Fbneo,
            source_key: "fbneo".to_string(),
        }
    }

    /// Creates the stable ID for one authoritative MAME software-list name.
    pub fn mame_software_list(source_key: impl Into<String>) -> Result<Self> {
        let source_key = source_key.into();
        validate_mame_software_list_name(&source_key)?;
        Ok(Self {
            provider: ManagedDatProvider::MameSoftwareList,
            source_key,
        })
    }

    /// Creates the stable ID for one of the fixed Redump BIOS systems.
    /// Infallible: `system` is a closed enum, so there is no free-text
    /// input to validate.
    pub fn redump_bios(system: RedumpBiosSystem) -> Self {
        Self {
            provider: ManagedDatProvider::RedumpBios,
            source_key: system.slug().to_string(),
        }
    }

    /// Creates the stable ID for one of the fixed Redump ordinary
    /// game-DAT systems. Infallible: `system` is a closed enum, so there is
    /// no free-text input to validate.
    pub fn redump_games(system: RedumpGameSystem) -> Self {
        Self {
            provider: ManagedDatProvider::RedumpGames,
            source_key: system.slug().to_string(),
        }
    }

    fn validate(&self) -> Result<()> {
        match self.provider {
            ManagedDatProvider::MameSoftwareList => {
                validate_mame_software_list_name(&self.source_key)
            }
            ManagedDatProvider::RedumpBios => {
                if RedumpBiosSystem::from_slug(&self.source_key).is_none() {
                    return Err(config_error(
                        "Redump BIOS source key must name one of the fixed supported systems",
                    ));
                }
                Ok(())
            }
            ManagedDatProvider::RedumpGames => {
                if RedumpGameSystem::from_slug(&self.source_key).is_none() {
                    return Err(config_error(
                        "Redump game DAT source key must name one of the fixed supported systems",
                    ));
                }
                Ok(())
            }
            ManagedDatProvider::Fbneo => {
                if self.source_key != "fbneo" {
                    return Err(config_error("FBNeo source key must be fbneo"));
                }
                Ok(())
            }
        }
    }

    /// A stable, app-owned relative storage path.  It never accepts a local
    /// filesystem path from configuration or a provider response.
    pub fn storage_relative_path(&self) -> PathBuf {
        PathBuf::from(self.provider.storage_component()).join(&self.source_key)
    }
}

impl fmt::Display for ManagedDatSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}",
            self.provider.storage_component(),
            self.source_key
        )
    }
}

/// Whether a managed source is used and how it is kept up to date.
/// `Manual` and `Automatic` sources are both used; an `Automatic` one is
/// also checked by itself (see [`run_due_automatic_updates`]), through the
/// same verified download as the person's own Update.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedDatUpdatePolicy {
    #[default]
    Disabled,
    Manual,
    Automatic,
}

impl ManagedDatUpdatePolicy {
    /// Whether EmuWiz can fetch updates for `provider` itself. FBNeo is only
    /// ever imported from a local file, so it is never automatic.
    pub fn automatic_possible(provider: ManagedDatProvider) -> bool {
        provider != ManagedDatProvider::Fbneo
    }
}

/// How a descriptor's bytes are actually fetched. Private: a caller can
/// only ever get one of these values through
/// [`ManagedDatSourceDescriptor::mame_software_list`] or
/// [`ManagedDatSourceDescriptor::redump_bios`], never by constructing a URL
/// or hostname themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ManagedDatRemote {
    /// MAME's model: an immutable commit SHA is resolved first (via the
    /// GitHub API), then the file is downloaded from GitHub raw content
    /// pinned to that exact commit.
    GithubCommitPinned {
        repository: &'static str,
        repository_relative_path: PathBuf,
    },
    /// Redump's game/disc DAT model: one fixed HTTPS URL serves the current
    /// DAT directly.
    DirectHttps { url: &'static str },
    /// Redump's BIOS DAT model: the fixed downloads page exposes a
    /// versioned DAT link. The resolver accepts exactly one system-matching
    /// `https://redump.info/static/bios/*.dat` link before fetching it.
    RedumpBiosDownloadsPage,
    /// The user supplies the DAT; it is copied only after validation.
    LocalImport,
}

/// Which authoritative dataset a downloaded DAT's parsed header must
/// identify itself as, before its bytes are trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedDataset {
    /// MAME: exact `<softwarelist name="...">` match.
    MameSoftwareList(String),
    /// Redump: the fixed system's BIOS Images dataset, matched via
    /// [`crate::dat::firmware_evidence::header_identifies_redump_bios_dataset`]
    /// rather than exact string equality (see that function's own doc
    /// comment for why).
    RedumpBios(RedumpBiosSystem),
    /// Redump: the fixed system's ordinary game/disc dataset, matched via
    /// [`header_identifies_redump_game_dataset`] - tolerant substring
    /// matching, and an explicit rejection of anything that looks like a
    /// BIOS dataset instead.
    RedumpGames(RedumpGameSystem),
    FBNeo,
}

/// A built-in, validated future source contract.
///
/// Construction is intentionally limited to MAME software lists and
/// Redump's fixed BIOS datasets.  This keeps an arbitrary URL, hostname, or
/// provider-looking local DAT from becoming updater authority by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDatSourceDescriptor {
    source_id: ManagedDatSourceId,
    remote: ManagedDatRemote,
    expected_ecosystem: DatEcosystem,
    expected_dataset: ExpectedDataset,
    max_payload_size: u64,
    update_policy: ManagedDatUpdatePolicy,
}

impl ManagedDatSourceDescriptor {
    /// Constructs the fixed official MAME contract for one software list.
    ///
    /// It represents `mamedev/mame`, `hash/<name>.xml`, and a matching
    /// `<softwarelist name="<name>">`; it does not perform I/O or networking.
    pub fn mame_software_list(source_key: impl Into<String>) -> Result<Self> {
        let source_id = ManagedDatSourceId::mame_software_list(source_key)?;
        let source_key = source_id.source_key.clone();
        let descriptor = Self {
            source_id,
            remote: ManagedDatRemote::GithubCommitPinned {
                repository: MAME_REPOSITORY,
                repository_relative_path: PathBuf::from("hash").join(format!("{source_key}.xml")),
            },
            expected_ecosystem: DatEcosystem::MAMESoftwareList,
            expected_dataset: ExpectedDataset::MameSoftwareList(source_key),
            max_payload_size: DEFAULT_MAX_FILE_SIZE,
            update_policy: ManagedDatUpdatePolicy::Disabled,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Constructs the fixed contract for one of Redump's dedicated BIOS
    /// DATs. The caller supplies only a closed [`RedumpBiosSystem`] enum
    /// value - never a URL, hostname, or free-text dataset name. The fixed
    /// downloads page resolves the current versioned static DAT URL.
    pub fn redump_bios(system: RedumpBiosSystem) -> Result<Self> {
        let descriptor = Self {
            source_id: ManagedDatSourceId::redump_bios(system),
            remote: ManagedDatRemote::RedumpBiosDownloadsPage,
            expected_ecosystem: DatEcosystem::Redump,
            expected_dataset: ExpectedDataset::RedumpBios(system),
            max_payload_size: REDUMP_BIOS_MAX_PAYLOAD,
            update_policy: ManagedDatUpdatePolicy::Disabled,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Constructs the fixed contract for one of Redump's ordinary
    /// per-system game/disc DATs. The caller supplies only a closed
    /// [`RedumpGameSystem`] enum value - never a URL, hostname, or
    /// free-text dataset name - and each variant maps internally to exactly
    /// one approved endpoint (see [`RedumpGameSystem::fixed_url`]). The
    /// downloaded body may be a bare DAT/XML file or a ZIP archive
    /// containing exactly one - see [`fetch_and_validate_redump_games`] for
    /// how that is detected and safely unwrapped.
    pub fn redump_games(system: RedumpGameSystem) -> Result<Self> {
        let descriptor = Self {
            source_id: ManagedDatSourceId::redump_games(system),
            remote: ManagedDatRemote::DirectHttps {
                url: system.fixed_url(),
            },
            expected_ecosystem: DatEcosystem::Redump,
            expected_dataset: ExpectedDataset::RedumpGames(system),
            max_payload_size: DEFAULT_MAX_FILE_SIZE,
            update_policy: ManagedDatUpdatePolicy::Disabled,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Constructs the typed local-import contract for FBNeo DATs.
    pub fn fbneo() -> Result<Self> {
        let descriptor = Self {
            source_id: ManagedDatSourceId::fbneo(),
            remote: ManagedDatRemote::LocalImport,
            expected_ecosystem: DatEcosystem::FBNeo,
            expected_dataset: ExpectedDataset::FBNeo,
            max_payload_size: DEFAULT_MAX_FILE_SIZE,
            update_policy: ManagedDatUpdatePolicy::Manual,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    pub fn source_id(&self) -> &ManagedDatSourceId {
        &self.source_id
    }

    /// The GitHub repository this descriptor downloads from, for the MAME
    /// contract only. `None` for a Redump descriptor.
    pub fn repository(&self) -> Option<&'static str> {
        match &self.remote {
            ManagedDatRemote::GithubCommitPinned { repository, .. } => Some(repository),
            ManagedDatRemote::DirectHttps { .. }
            | ManagedDatRemote::RedumpBiosDownloadsPage
            | ManagedDatRemote::LocalImport => None,
        }
    }

    /// The repository-relative path this descriptor downloads, for the MAME
    /// contract only. `None` for a Redump descriptor.
    pub fn repository_relative_path(&self) -> Option<&Path> {
        match &self.remote {
            ManagedDatRemote::GithubCommitPinned {
                repository_relative_path,
                ..
            } => Some(repository_relative_path),
            ManagedDatRemote::DirectHttps { .. }
            | ManagedDatRemote::RedumpBiosDownloadsPage
            | ManagedDatRemote::LocalImport => None,
        }
    }

    pub fn expected_ecosystem(&self) -> DatEcosystem {
        self.expected_ecosystem
    }

    /// The exact expected `<softwarelist name="...">`, for the MAME
    /// contract only. Empty for a Redump descriptor - use
    /// [`Self::redump_bios_system`] there instead.
    pub fn expected_softwarelist_name(&self) -> &str {
        match &self.expected_dataset {
            ExpectedDataset::MameSoftwareList(name) => name,
            ExpectedDataset::RedumpBios(_)
            | ExpectedDataset::RedumpGames(_)
            | ExpectedDataset::FBNeo => "",
        }
    }

    /// The fixed Redump BIOS system this descriptor represents, for the
    /// Redump BIOS contract only. `None` otherwise.
    pub fn redump_bios_system(&self) -> Option<RedumpBiosSystem> {
        match &self.expected_dataset {
            ExpectedDataset::RedumpBios(system) => Some(*system),
            ExpectedDataset::MameSoftwareList(_)
            | ExpectedDataset::RedumpGames(_)
            | ExpectedDataset::FBNeo => None,
        }
    }

    /// The fixed Redump ordinary game-DAT system this descriptor
    /// represents, for the Redump game contract only. `None` otherwise.
    pub fn redump_games_system(&self) -> Option<RedumpGameSystem> {
        match &self.expected_dataset {
            ExpectedDataset::RedumpGames(system) => Some(*system),
            ExpectedDataset::MameSoftwareList(_)
            | ExpectedDataset::RedumpBios(_)
            | ExpectedDataset::FBNeo => None,
        }
    }

    /// A meaningful authoritative-dataset label for [`ManagedDatState`]
    /// provenance, for either provider - MAME's exact software-list name,
    /// or Redump's human-readable dataset label (e.g.
    /// `"Sony - PlayStation 2 - BIOS Images"`), never the empty string
    /// [`Self::expected_softwarelist_name`] returns for a Redump
    /// descriptor.
    fn expected_authoritative_name(&self) -> String {
        match &self.expected_dataset {
            ExpectedDataset::MameSoftwareList(name) => name.clone(),
            ExpectedDataset::RedumpBios(system) => {
                system.firmware_system().redump_dataset_label().to_string()
            }
            ExpectedDataset::RedumpGames(system) => system.dataset_label().to_string(),
            ExpectedDataset::FBNeo => "FBNeo".to_string(),
        }
    }

    pub fn max_payload_size(&self) -> u64 {
        self.max_payload_size
    }

    pub fn update_policy(&self) -> ManagedDatUpdatePolicy {
        self.update_policy
    }

    /// Enables only the explicit, non-scheduled manual policy.
    pub fn with_update_policy(mut self, policy: ManagedDatUpdatePolicy) -> Self {
        self.update_policy = policy;
        self
    }

    /// Validates that this still represents one of the built-in contracts.
    pub fn validate(&self) -> Result<()> {
        self.source_id.validate()?;
        match (
            &self.source_id.provider,
            &self.remote,
            &self.expected_dataset,
        ) {
            (
                ManagedDatProvider::MameSoftwareList,
                ManagedDatRemote::GithubCommitPinned {
                    repository,
                    repository_relative_path,
                },
                ExpectedDataset::MameSoftwareList(name),
            ) => {
                if *repository != MAME_REPOSITORY
                    || self.expected_ecosystem != DatEcosystem::MAMESoftwareList
                    || name != &self.source_id.source_key
                {
                    return Err(config_error(
                        "managed DAT descriptor is not the fixed MAME software-list contract",
                    ));
                }
                validate_repository_relative_path(repository_relative_path)?;
                let expected_path =
                    PathBuf::from("hash").join(format!("{}.xml", self.source_id.source_key));
                if repository_relative_path != &expected_path {
                    return Err(config_error(
                        "managed MAME software-list path does not match its typed source ID",
                    ));
                }
            }
            (
                ManagedDatProvider::RedumpBios,
                ManagedDatRemote::RedumpBiosDownloadsPage,
                ExpectedDataset::RedumpBios(system),
            ) => {
                if system.slug() != self.source_id.source_key
                    || self.expected_ecosystem != DatEcosystem::Redump
                {
                    return Err(config_error(
                        "managed DAT descriptor is not a fixed Redump BIOS contract",
                    ));
                }
            }
            (
                ManagedDatProvider::RedumpGames,
                ManagedDatRemote::DirectHttps { url },
                ExpectedDataset::RedumpGames(system),
            ) => {
                if system.slug() != self.source_id.source_key
                    || self.expected_ecosystem != DatEcosystem::Redump
                    || *url != system.fixed_url()
                {
                    return Err(config_error(
                        "managed DAT descriptor is not a fixed Redump game contract",
                    ));
                }
            }
            (ManagedDatProvider::Fbneo, ManagedDatRemote::LocalImport, ExpectedDataset::FBNeo) => {
                if self.source_id.source_key != "fbneo"
                    || self.expected_ecosystem != DatEcosystem::FBNeo
                {
                    return Err(config_error(
                        "managed DAT descriptor is not the fixed FBNeo local-import contract",
                    ));
                }
            }
            _ => {
                return Err(config_error(
                    "managed DAT descriptor fields do not match a known provider contract",
                ));
            }
        }
        if self.max_payload_size == 0 || self.max_payload_size > DEFAULT_MAX_FILE_SIZE {
            return Err(config_error(
                "managed DAT payload limit must be between one byte and the DAT parser limit",
            ));
        }
        Ok(())
    }
}

/// Rejects repository paths that could be interpreted as local filesystem
/// authority.  They are retained as remote metadata only after this check.
pub fn validate_repository_relative_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(config_error(
            "repository-relative path must be non-empty and relative",
        ));
    }
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(config_error(
                "repository-relative path must contain normal components only",
            ));
        }
    }
    Ok(())
}

/// One immutable managed object name.  It is a digest, never an upstream
/// filename, and is placed only below a source's `objects` directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedDatSnapshot {
    pub sha256: String,
}

impl ManagedDatSnapshot {
    pub fn new(sha256: impl Into<String>) -> Result<Self> {
        let snapshot = Self {
            sha256: sha256.into(),
        };
        validate_sha256(&snapshot.sha256)?;
        Ok(snapshot)
    }

    fn validate(&self) -> Result<()> {
        validate_sha256(&self.sha256)
    }
}

/// Durable provenance for exactly one current and one optional previous
/// validated snapshot.  This record is only state; it has no network behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedDatState {
    pub source_id: ManagedDatSourceId,
    pub current_snapshot: ManagedDatSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_snapshot: Option<ManagedDatSnapshot>,
    /// `upstream_revision` as it stood for `previous_snapshot` while that
    /// snapshot was still current, captured at the moment it was demoted
    /// (see [`publish_validated_snapshot`]). `None` for a state that has
    /// never been updated, or one persisted before this field existed -
    /// both are honestly "unknown", never guessed from the snapshot's own
    /// bytes. This is what lets rollback UI say which revision a previous
    /// snapshot actually was, and what
    /// [`rollback_managed_dat_to_previous`] restores `upstream_revision` to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_upstream_revision: Option<String>,
    /// `retrieved_at_unix_seconds` as it stood for `previous_snapshot` at
    /// the moment it was demoted. See `previous_upstream_revision`'s doc for
    /// why this is `None` rather than guessed when not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_retrieved_at_unix_seconds: Option<u64>,
    /// `validation_summary` as it stood for `previous_snapshot` at the
    /// moment it was demoted. See `previous_upstream_revision`'s doc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_validation_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Repeated deliberately for simple provenance inspection without
    /// dereferencing `current_snapshot`.
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieved_at_unix_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at_unix_seconds: Option<u64>,
    pub parsed_ecosystem: DatEcosystem,
    pub authoritative_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
}

impl ManagedDatState {
    /// Creates state for a validated current snapshot.  A future downloader
    /// fills provenance fields only after validating bytes and parser output.
    pub fn new(
        descriptor: &ManagedDatSourceDescriptor,
        current_snapshot: ManagedDatSnapshot,
    ) -> Result<Self> {
        descriptor.validate()?;
        let state = Self {
            source_id: descriptor.source_id.clone(),
            sha256: current_snapshot.sha256.clone(),
            current_snapshot,
            previous_snapshot: None,
            previous_upstream_revision: None,
            previous_retrieved_at_unix_seconds: None,
            previous_validation_summary: None,
            upstream_revision: None,
            etag: None,
            last_modified: None,
            retrieved_at_unix_seconds: None,
            last_checked_at_unix_seconds: None,
            parsed_ecosystem: descriptor.expected_ecosystem,
            authoritative_name: descriptor.expected_authoritative_name(),
            validation_summary: None,
            last_failure: None,
        };
        state.validate_for(descriptor)?;
        Ok(state)
    }

    /// Ensures state belongs to this descriptor and can only name current plus
    /// one previous snapshot.
    pub fn validate_for(&self, descriptor: &ManagedDatSourceDescriptor) -> Result<()> {
        descriptor.validate()?;
        self.source_id.validate()?;
        self.current_snapshot.validate()?;
        if let Some(previous) = &self.previous_snapshot {
            previous.validate()?;
            if previous.sha256 == self.current_snapshot.sha256 {
                return Err(config_error(
                    "managed DAT previous snapshot must differ from current snapshot",
                ));
            }
        } else if self.previous_upstream_revision.is_some()
            || self.previous_retrieved_at_unix_seconds.is_some()
            || self.previous_validation_summary.is_some()
        {
            // Provenance for a previous snapshot that does not exist is
            // ambiguous, not merely unused - refuse rather than let a
            // rollback UI describe a revision that names no real object.
            return Err(config_error(
                "managed DAT previous-snapshot provenance is set without a previous snapshot",
            ));
        }
        validate_sha256(&self.sha256)?;
        if self.sha256 != self.current_snapshot.sha256 {
            return Err(config_error(
                "managed DAT SHA-256 must name the current snapshot",
            ));
        }
        if self.source_id != descriptor.source_id
            || self.parsed_ecosystem != descriptor.expected_ecosystem
            || self.authoritative_name != descriptor.expected_authoritative_name()
        {
            return Err(config_error(
                "managed DAT state does not match its typed descriptor",
            ));
        }
        validate_optional_metadata("upstream revision", &self.upstream_revision)?;
        validate_optional_metadata("ETag", &self.etag)?;
        validate_optional_metadata("Last-Modified", &self.last_modified)?;
        validate_optional_metadata("validation summary", &self.validation_summary)?;
        validate_optional_metadata("last failure", &self.last_failure)?;
        validate_optional_metadata(
            "previous upstream revision",
            &self.previous_upstream_revision,
        )?;
        validate_optional_metadata(
            "previous validation summary",
            &self.previous_validation_summary,
        )?;
        Ok(())
    }
}

/// A validated read-only snapshot path suitable for the existing DAT parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDatReadOnlySource {
    source_id: ManagedDatSourceId,
    path: PathBuf,
}

/// One immutable managed object that is not named by the source's current or
/// retained previous state. This is intentionally an inspection result only:
/// no API here deletes, moves, or promotes an orphan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDatOrphanedObject {
    pub snapshot: ManagedDatSnapshot,
    pub path: PathBuf,
    pub size_bytes: u64,
}

impl ManagedDatReadOnlySource {
    pub fn ownership(&self) -> DatSourceOwnership {
        DatSourceOwnership::EmuWizManaged
    }

    pub fn source_id(&self) -> &ManagedDatSourceId {
        &self.source_id
    }

    /// The ordinary regular-file input path for `parse_dat_file` and other
    /// read-only DAT consumers.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Returns the managed DAT root under EmuWiz's effective data directory.
/// This merely resolves a path; it does not create it.
pub fn managed_dat_root() -> Result<PathBuf> {
    crate::app_dirs::data_path(MANAGED_DAT_DIRECTORY)
}

/// The durable state-file location for a managed source.  The returned path is
/// always lexically below `managed_root`; it is never caller-supplied.
pub fn managed_dat_state_path(
    managed_root: &Path,
    source_id: &ManagedDatSourceId,
) -> Result<PathBuf> {
    let source_dir = managed_source_dir(managed_root, source_id)?;
    Ok(source_dir.join(STATE_FILE_NAME))
}

/// Loads one managed state record after checking its path for symlink escape.
pub fn load_managed_dat_state(
    managed_root: &Path,
    descriptor: &ManagedDatSourceDescriptor,
) -> Result<ManagedDatState> {
    descriptor.validate()?;
    let path = managed_dat_state_path(managed_root, descriptor.source_id())?;
    ensure_existing_path_is_not_symlinked(managed_root, &path)?;
    let text =
        fs::read_to_string(&path).map_err(|source| ArchiveFsError::io(path.clone(), source))?;
    let state: ManagedDatState = serde_json::from_str(&text).map_err(|error| {
        config_error(format!(
            "failed to parse managed DAT state {}: {error}",
            path.display()
        ))
    })?;
    state.validate_for(descriptor)?;
    Ok(state)
}

/// Reconstructs the fixed built-in descriptor a source ID names, regardless
/// of which provider it belongs to. This is how [`save_managed_dat_state`]/
/// [`validate_managed_snapshot_ownership`] can revalidate a state record
/// without knowing in advance whether it is MAME or Redump - the exact
/// provider is read from `source_id.provider`, never guessed or accepted
/// from unrelated caller input.
fn descriptor_from_source_id(source_id: &ManagedDatSourceId) -> Result<ManagedDatSourceDescriptor> {
    match source_id.provider {
        ManagedDatProvider::MameSoftwareList => {
            ManagedDatSourceDescriptor::mame_software_list(source_id.source_key.clone())
        }
        ManagedDatProvider::RedumpBios => {
            let system = RedumpBiosSystem::from_slug(&source_id.source_key).ok_or_else(|| {
                config_error("managed DAT state names an unknown Redump BIOS system")
            })?;
            ManagedDatSourceDescriptor::redump_bios(system)
        }
        ManagedDatProvider::RedumpGames => {
            let system = RedumpGameSystem::from_slug(&source_id.source_key).ok_or_else(|| {
                config_error("managed DAT state names an unknown Redump game system")
            })?;
            ManagedDatSourceDescriptor::redump_games(system)
        }
        ManagedDatProvider::Fbneo => ManagedDatSourceDescriptor::fbneo(),
    }
}

/// Atomically saves a state record below the managed root.  It never accepts a
/// state-file destination outside the typed source's storage directory.
pub fn save_managed_dat_state(managed_root: &Path, state: &ManagedDatState) -> Result<()> {
    let descriptor = descriptor_from_source_id(&state.source_id)?;
    state.validate_for(&descriptor)?;
    create_managed_source_dir(managed_root, &state.source_id)?;
    let path = managed_dat_state_path(managed_root, &state.source_id)?;
    ensure_existing_path_is_not_symlinked(managed_root, &path)?;
    let body = serde_json::to_string_pretty(state)
        .map_err(|error| config_error(format!("failed to serialize managed DAT state: {error}")))?;
    crate::atomic_write_text(&path, &format!("{body}\n"))
}

/// Validates ownership of a current or previous snapshot and returns its
/// ordinary regular-file path.  There is no API that accepts an arbitrary
/// external file and labels it managed.
pub fn validate_managed_snapshot_ownership(
    managed_root: &Path,
    state: &ManagedDatState,
    snapshot: &ManagedDatSnapshot,
) -> Result<PathBuf> {
    let descriptor = descriptor_from_source_id(&state.source_id)?;
    state.validate_for(&descriptor)?;
    let known = snapshot == &state.current_snapshot
        || state
            .previous_snapshot
            .as_ref()
            .is_some_and(|previous| previous == snapshot);
    if !known {
        return Err(config_error(
            "managed DAT snapshot is not current or previous state",
        ));
    }
    managed_snapshot_path(managed_root, &state.source_id, snapshot)
}

/// Resolves the current managed snapshot as a normal read-only DAT parser
/// input, after all ownership checks have passed.
pub fn resolve_current_managed_dat_source(
    managed_root: &Path,
    state: &ManagedDatState,
) -> Result<ManagedDatReadOnlySource> {
    resolve_managed_dat_snapshot_source(managed_root, state, &state.current_snapshot)
}

/// Resolves either the current or retained previous snapshot as a normal
/// read-only DAT input.  Callers cannot supply an arbitrary filesystem path:
/// the snapshot must be named by the validated managed state.
pub fn resolve_managed_dat_snapshot_source(
    managed_root: &Path,
    state: &ManagedDatState,
    snapshot: &ManagedDatSnapshot,
) -> Result<ManagedDatReadOnlySource> {
    let path = validate_managed_snapshot_ownership(managed_root, state, snapshot)?;
    Ok(ManagedDatReadOnlySource {
        source_id: state.source_id.clone(),
        path,
    })
}

/// Swaps a managed source's current and previous snapshot, entirely
/// offline: no [`ManagedDatTransport`], no URL, no upstream contact of any
/// kind. `current` becomes exactly what `previous` was, together with the
/// provenance (`upstream_revision`, `retrieved_at_unix_seconds`,
/// `validation_summary`) that was recorded for it while it was still
/// current; the snapshot being replaced becomes the new `previous`, along
/// with *its* provenance - so rolling back a second time restores exactly
/// the state before the first rollback (an explicit design goal: rollback
/// must itself be reversible).
///
/// Fails closed rather than ever swapping to a dangling or ambiguous
/// snapshot:
/// - `Err` when there is no previous snapshot recorded at all (the caller's
///   UI is expected to check this first and not offer rollback at all, but
///   this is enforced here too, not only presentation-side).
/// - `Err` when either the current or the previous snapshot's immutable
///   object file fails the same ownership check
///   ([`validate_managed_snapshot_ownership`]) an ordinary read already
///   requires - missing, non-regular, or symlinked objects refuse rather
///   than silently naming a source that no longer exists on disk.
/// - `Err` (via [`ManagedDatState::validate_for`]) if the resulting state
///   would be internally inconsistent for any other reason this module
///   already checks.
///
/// Nothing is mutated on disk unless every check above passes.
pub fn rollback_managed_dat_to_previous(
    managed_root: &Path,
    descriptor: &ManagedDatSourceDescriptor,
) -> Result<ManagedDatState> {
    let mut state = load_managed_dat_state(managed_root, descriptor)?;
    let Some(previous) = state.previous_snapshot.clone() else {
        return Err(config_error(
            "no previous local snapshot is available to roll back to",
        ));
    };
    // Proves both objects are real, owned, regular files before anything is
    // mutated; the resolved paths themselves are not needed here.
    validate_managed_snapshot_ownership(managed_root, &state, &previous)?;
    validate_managed_snapshot_ownership(managed_root, &state, &state.current_snapshot.clone())?;

    let demoted_current = state.current_snapshot.clone();
    let demoted_upstream_revision = state.upstream_revision.take();
    let demoted_retrieved_at = state.retrieved_at_unix_seconds.take();
    let demoted_validation_summary = state.validation_summary.take();

    state.current_snapshot = previous;
    state.sha256 = state.current_snapshot.sha256.clone();
    state.upstream_revision = state.previous_upstream_revision.take();
    state.retrieved_at_unix_seconds = state.previous_retrieved_at_unix_seconds.take();
    state.validation_summary = state.previous_validation_summary.take();

    state.previous_snapshot = Some(demoted_current);
    state.previous_upstream_revision = demoted_upstream_revision;
    state.previous_retrieved_at_unix_seconds = demoted_retrieved_at;
    state.previous_validation_summary = demoted_validation_summary;

    state.validate_for(descriptor)?;
    save_managed_dat_state(managed_root, &state)?;
    Ok(state)
}

/// Lists unreferenced immutable objects for one typed managed source.
///
/// This is wholly offline and read-only. Every entry is required to be a
/// regular non-symlink file with a valid SHA-256 filename under the source's
/// app-owned `objects` directory. A malformed entry or a path/symlink escape
/// is rejected instead of being silently ignored or treated as deletable.
///
/// If no state exists yet, every valid immutable object is reported as
/// unreferenced. Callers must make any cleanup decision explicitly; this
/// function intentionally offers no deletion operation.
pub fn list_managed_dat_orphaned_objects(
    managed_root: &Path,
    descriptor: &ManagedDatSourceDescriptor,
) -> Result<Vec<ManagedDatOrphanedObject>> {
    descriptor.validate()?;
    let source_dir = managed_source_dir(managed_root, descriptor.source_id())?;
    let objects_dir = source_dir.join(OBJECTS_DIRECTORY);
    ensure_existing_path_is_not_symlinked(managed_root, &objects_dir)?;
    let entries = match fs::read_dir(&objects_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(ArchiveFsError::io(objects_dir, error)),
    };
    let objects_metadata = fs::symlink_metadata(&objects_dir)
        .map_err(|source| ArchiveFsError::io(objects_dir.clone(), source))?;
    if !objects_metadata.is_dir() || objects_metadata.file_type().is_symlink() {
        return Err(config_error(format!(
            "managed DAT objects directory is not a real directory: {}",
            objects_dir.display()
        )));
    }

    let state = load_optional_managed_dat_state(managed_root, descriptor)?;
    let current = state
        .as_ref()
        .map(|state| state.current_snapshot.sha256.as_str());
    let previous = state
        .as_ref()
        .and_then(|state| state.previous_snapshot.as_ref())
        .map(|snapshot| snapshot.sha256.as_str());
    let mut orphans = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ArchiveFsError::io(objects_dir.clone(), source))?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(config_error(format!(
                "managed DAT object filename is not valid UTF-8: {}",
                path.display()
            )));
        };
        let snapshot = ManagedDatSnapshot::new(name)?;
        let expected = objects_dir.join(&snapshot.sha256);
        if path != expected {
            return Err(config_error("managed DAT object path was not canonical"));
        }
        ensure_existing_path_is_not_symlinked(managed_root, &path)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|source| ArchiveFsError::io(path.clone(), source))?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(config_error(format!(
                "managed DAT object is not a regular non-symlink file: {}",
                path.display()
            )));
        }
        if current == Some(snapshot.sha256.as_str()) || previous == Some(snapshot.sha256.as_str()) {
            continue;
        }
        orphans.push(ManagedDatOrphanedObject {
            snapshot,
            path,
            size_bytes: metadata.len(),
        });
    }
    orphans.sort_by(|left, right| left.snapshot.sha256.cmp(&right.snapshot.sha256));
    Ok(orphans)
}

fn managed_snapshot_path(
    managed_root: &Path,
    source_id: &ManagedDatSourceId,
    snapshot: &ManagedDatSnapshot,
) -> Result<PathBuf> {
    snapshot.validate()?;
    let source_dir = managed_source_dir(managed_root, source_id)?;
    let path = source_dir.join(OBJECTS_DIRECTORY).join(&snapshot.sha256);
    ensure_existing_path_is_not_symlinked(managed_root, &path)?;
    let metadata =
        fs::symlink_metadata(&path).map_err(|source| ArchiveFsError::io(path.clone(), source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(config_error(format!(
            "managed DAT snapshot is not a regular non-symlink file: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn managed_source_dir(managed_root: &Path, source_id: &ManagedDatSourceId) -> Result<PathBuf> {
    validate_managed_root_path(managed_root)?;
    source_id.validate()?;
    let path = managed_root.join(source_id.storage_relative_path());
    if !path.starts_with(managed_root) {
        return Err(config_error("managed DAT source path escaped managed root"));
    }
    Ok(path)
}

fn create_managed_source_dir(managed_root: &Path, source_id: &ManagedDatSourceId) -> Result<()> {
    let source_dir = managed_source_dir(managed_root, source_id)?;
    fs::create_dir_all(&source_dir)
        .map_err(|source| ArchiveFsError::io(source_dir.clone(), source))?;
    ensure_existing_path_is_not_symlinked(managed_root, &source_dir)?;
    let metadata = fs::symlink_metadata(&source_dir)
        .map_err(|source| ArchiveFsError::io(source_dir.clone(), source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(config_error(format!(
            "managed DAT source directory is not a real directory: {}",
            source_dir.display()
        )));
    }
    Ok(())
}

fn validate_managed_root_path(root: &Path) -> Result<()> {
    if !root.is_absolute() {
        return Err(config_error("managed DAT root must be absolute"));
    }
    let mut current = PathBuf::new();
    for component in root.components() {
        match component {
            Component::CurDir | Component::ParentDir => {
                return Err(config_error(
                    "managed DAT root must not contain traversal components",
                ));
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                current.push(component.as_os_str());
                // Check every existing ancestor, rather than only `root`.
                // `symlink_metadata(root)` alone would follow a symlinked
                // parent and could falsely make an outside directory look
                // app-owned.
                check_non_symlink_if_present(&current)?;
            }
        }
    }
    Ok(())
}

/// Rejects a symlink at any existing component between the managed root and an
/// expected descendant.  This avoids using canonicalisation as ownership
/// evidence: a symlink is never accepted as an owned directory or object.
fn ensure_existing_path_is_not_symlinked(root: &Path, path: &Path) -> Result<()> {
    validate_managed_root_path(root)?;
    if !path.starts_with(root) {
        return Err(config_error("managed DAT path is outside managed root"));
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| config_error("managed DAT path escaped root"))?;
    let mut current = root.to_path_buf();
    check_non_symlink_if_present(&current)?;
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(config_error(
                "managed DAT path contains non-normal descendant component",
            ));
        };
        current.push(part);
        check_non_symlink_if_present(&current)?;
    }
    Ok(())
}

fn check_non_symlink_if_present(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(config_error(format!(
            "managed DAT path must not use symlinks: {}",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ArchiveFsError::io(path.to_path_buf(), error)),
    }
}

fn validate_mame_software_list_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(config_error(
            "MAME software-list name must be 1-64 lowercase ASCII letters, digits, or underscores",
        ));
    }
    Ok(())
}

fn validate_sha256(value: &str) -> Result<()> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(config_error(
            "managed DAT SHA-256 must be exactly 64 hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_optional_metadata(label: &str, value: &Option<String>) -> Result<()> {
    if value
        .as_ref()
        .is_some_and(|value| value.len() > 4096 || value.contains('\0'))
    {
        return Err(config_error(format!(
            "managed DAT {label} is too long or contains NUL"
        )));
    }
    Ok(())
}

fn config_error(detail: impl Into<String>) -> ArchiveFsError {
    ArchiveFsError::Config(detail.into())
}

/// The HTTP request shape used by the managed-DAT updater.  URLs are created
/// internally from a validated built-in descriptor; callers never supply one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDatHttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Response metadata retained for explicit update decisions and provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDatHttpResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub retry_after_seconds: Option<u64>,
    pub downloaded_bytes: u64,
}

/// Transport failures are classified rather than made actionable by matching
/// prose.  A GUI may present `detail`, but logic should use `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedDatTransportFailureKind {
    Offline,
    Timeout,
    Network,
    Tls,
    InvalidResponse,
    Destination,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDatTransportError {
    pub kind: ManagedDatTransportFailureKind,
    pub detail: String,
}

impl ManagedDatTransportError {
    fn new(kind: ManagedDatTransportFailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

/// Narrow synchronous seam for tests and the future GUI worker.  It performs
/// one serial request and streams any successful response into `destination`.
pub trait ManagedDatTransport {
    fn get(
        &self,
        request: &ManagedDatHttpRequest,
        maximum_bytes: u64,
        destination: &mut dyn Write,
    ) -> std::result::Result<ManagedDatHttpResponse, ManagedDatTransportError>;

    /// True only for the transport that really reaches the internet. Test
    /// doubles keep the default so the install pipeline stays testable.
    fn reaches_the_internet(&self) -> bool {
        false
    }
}

/// Redump's robots.txt (checked 2026-12) asks generic automated clients not to
/// fetch `/datfile/`. Until Redump gives written permission, EmuWiz never
/// downloads a Redump game list by itself: it guides the person to download
/// it in a browser and import it. Flip this only with that permission.
pub const REDUMP_GAME_DATFILE_AUTOMATIC_FETCH_PERMITTED: bool = false;

/// Whether EmuWiz may fetch this system's Redump game list automatically.
pub fn redump_games_automatic_download_permitted(system: RedumpGameSystem) -> bool {
    REDUMP_GAME_DATFILE_AUTOMATIC_FETCH_PERMITTED
        && system.acquisition_mode() == RedumpAcquisitionMode::RemoteManaged
}

/// Rustls-backed HTTPS transport.  It has no redirect policy because both
/// approved hosts and immutable URL shapes are fixed by this module.
#[derive(Debug, Clone)]
pub struct HttpsManagedDatTransport {
    agent: ureq::Agent,
}

impl HttpsManagedDatTransport {
    pub fn new() -> Self {
        let config = crate::http_agent::config(|builder| {
            builder
                .https_only(true)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(MANAGED_DAT_OVERALL_TIMEOUT))
                .timeout_resolve(Some(MANAGED_DAT_CONNECT_TIMEOUT))
                .timeout_connect(Some(MANAGED_DAT_CONNECT_TIMEOUT))
                .timeout_recv_response(None)
                .timeout_recv_body(Some(MANAGED_DAT_IDLE_TIMEOUT))
        });
        Self {
            agent: config.new_agent(),
        }
    }
}

impl Default for HttpsManagedDatTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ManagedDatTransport for HttpsManagedDatTransport {
    fn reaches_the_internet(&self) -> bool {
        true
    }

    fn get(
        &self,
        request: &ManagedDatHttpRequest,
        maximum_bytes: u64,
        destination: &mut dyn Write,
    ) -> std::result::Result<ManagedDatHttpResponse, ManagedDatTransportError> {
        validate_managed_dat_http_url(&request.url)?;
        let mut call = self
            .agent
            .get(&request.url)
            .config()
            .timeout_global(Some(MANAGED_DAT_OVERALL_TIMEOUT))
            .build()
            .header("Accept-Encoding", "identity")
            .header("User-Agent", concat!("EmuWiz/", env!("CARGO_PKG_VERSION")));
        for (name, value) in &request.headers {
            call = call.header(name, value);
        }
        let mut response = call.call().map_err(classify_managed_dat_ureq_error)?;
        let header_bytes = response
            .headers()
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>();
        if header_bytes > MANAGED_DAT_HEADER_LIMIT {
            return Err(ManagedDatTransportError::new(
                ManagedDatTransportFailureKind::InvalidResponse,
                "response headers exceed the managed DAT limit",
            ));
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let content_length = match header("content-length") {
            Some(value) => Some(value.parse::<u64>().map_err(|_| {
                ManagedDatTransportError::new(
                    ManagedDatTransportFailureKind::InvalidResponse,
                    "response Content-Length is invalid",
                )
            })?),
            None => None,
        };
        let etag = header("etag");
        let last_modified = header("last-modified");
        let retry_after_seconds = header("retry-after").and_then(|value| value.parse::<u64>().ok());
        if content_length.is_some_and(|size| size > maximum_bytes) {
            return Err(ManagedDatTransportError::new(
                ManagedDatTransportFailureKind::InvalidResponse,
                "response Content-Length exceeds the managed DAT limit",
            ));
        }
        let status = response.status().as_u16();
        let mut downloaded_bytes = 0u64;
        if (200..300).contains(&status) {
            let mut reader = response.body_mut().as_reader();
            let mut buffer = [0u8; MANAGED_DAT_NETWORK_CHUNK];
            loop {
                let count = reader.read(&mut buffer).map_err(|error| {
                    ManagedDatTransportError::new(
                        if error.kind() == std::io::ErrorKind::TimedOut {
                            ManagedDatTransportFailureKind::Timeout
                        } else {
                            ManagedDatTransportFailureKind::Network
                        },
                        error.to_string(),
                    )
                })?;
                if count == 0 {
                    break;
                }
                downloaded_bytes = downloaded_bytes.saturating_add(count as u64);
                if downloaded_bytes > maximum_bytes {
                    return Err(ManagedDatTransportError::new(
                        ManagedDatTransportFailureKind::InvalidResponse,
                        "received body exceeds the managed DAT limit",
                    ));
                }
                destination.write_all(&buffer[..count]).map_err(|error| {
                    ManagedDatTransportError::new(
                        ManagedDatTransportFailureKind::Destination,
                        error.to_string(),
                    )
                })?;
            }
        }
        Ok(ManagedDatHttpResponse {
            status,
            content_length,
            etag,
            last_modified,
            retry_after_seconds,
            downloaded_bytes,
        })
    }
}

/// Structured result of a manual check or update request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedDatUpdateOutcome {
    Disabled,
    UpToDate {
        upstream_revision: Option<String>,
    },
    UpdateAvailable {
        upstream_revision: String,
    },
    Updated {
        upstream_revision: String,
        sha256: String,
    },
    Offline,
    RateLimited {
        retry_after_seconds: Option<u64>,
    },
    Failed {
        kind: ManagedDatUpdateFailureKind,
        detail: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedDatUpdateFailureKind {
    Network,
    Timeout,
    Tls,
    Forbidden,
    NotFound,
    HttpStatus,
    InvalidResponse,
    DownloadTooLarge,
    EmptyDownload,
    TruncatedDownload,
    Parser,
    WrongEcosystem,
    WrongAuthoritativeName,
    EmptyCatalogue,
    Storage,
    UnsupportedAcquisition,
}

/// Options shared by the explicit check and update APIs.  `offline` is an
/// affirmative no-network mode, never inferred from a failure.
#[derive(Debug, Clone)]
pub struct ManagedDatUpdateOptions {
    pub managed_root: PathBuf,
    pub offline: bool,
    pub now_unix_seconds: u64,
}

impl ManagedDatUpdateOptions {
    pub fn new(managed_root: PathBuf, now_unix_seconds: u64) -> Self {
        Self {
            managed_root,
            offline: false,
            now_unix_seconds,
        }
    }
}

/// Checks whether an update is available for `descriptor`, dispatching by
/// provider - see [`check_mame_update`] for MAME's immutable-commit model
/// and [`check_redump_bios_update`] for Redump's resolve-then-fetch BIOS
/// model. Neither
/// branch downloads a full XML/DAT into the managed object store or changes
/// a current/previous snapshot; each only persists check metadata for an
/// already installed state.
pub fn check_managed_dat_update(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    descriptor.validate()?;
    if descriptor.update_policy() == ManagedDatUpdatePolicy::Disabled {
        return Ok(ManagedDatUpdateOutcome::Disabled);
    }
    if options.offline {
        return Ok(ManagedDatUpdateOutcome::Offline);
    }
    if let Some(system) = descriptor.redump_games_system()
        && (system.acquisition_mode() != RedumpAcquisitionMode::RemoteManaged
            || (transport.reaches_the_internet()
                && !redump_games_automatic_download_permitted(system)))
    {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
            detail: format!(
                "Redump {} is downloaded in your browser, then imported: Redump does not allow automatic downloads",
                system.dataset_label()
            ),
        });
    }
    match descriptor.source_id().provider {
        ManagedDatProvider::MameSoftwareList => check_mame_update(descriptor, options, transport),
        ManagedDatProvider::RedumpBios => check_redump_bios_update(descriptor, options, transport),
        ManagedDatProvider::RedumpGames => {
            check_redump_games_update(descriptor, options, transport)
        }
        ManagedDatProvider::Fbneo => Ok(ManagedDatUpdateOutcome::Offline),
    }
}

fn check_mame_update(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let revision = match resolve_mame_revision(descriptor, existing.as_ref(), transport) {
        Ok(revision) => revision,
        Err(outcome) => return Ok(outcome),
    };
    if revision.not_modified
        || existing.as_ref().is_some_and(|state| {
            state.upstream_revision.as_deref() == Some(revision.label.as_str())
        })
    {
        if let Some(mut state) = existing {
            state.last_checked_at_unix_seconds = Some(options.now_unix_seconds);
            state.etag = revision.etag.or(state.etag);
            state.last_modified = revision.last_modified.or(state.last_modified);
            if let Err(error) = save_managed_dat_state(&options.managed_root, &state) {
                return Ok(storage_failure(error));
            }
            return Ok(ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: state.upstream_revision,
            });
        }
        return Ok(ManagedDatUpdateOutcome::UpToDate {
            upstream_revision: None,
        });
    }
    Ok(ManagedDatUpdateOutcome::UpdateAvailable {
        upstream_revision: revision.label,
    })
}

/// Downloads and validates the XML at a revision resolved during this call,
/// dispatching by provider - see [`update_mame_dat`]/[`update_redump_bios`].
/// No bytes become current until they are parsed, validated, content-
/// addressed, and the next state record has been atomically written.
pub fn update_managed_dat(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    descriptor.validate()?;
    if descriptor.update_policy() == ManagedDatUpdatePolicy::Disabled {
        return Ok(ManagedDatUpdateOutcome::Disabled);
    }
    if options.offline {
        return Ok(ManagedDatUpdateOutcome::Offline);
    }
    if let Some(system) = descriptor.redump_games_system()
        && (system.acquisition_mode() != RedumpAcquisitionMode::RemoteManaged
            || (transport.reaches_the_internet()
                && !redump_games_automatic_download_permitted(system)))
    {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
            detail: format!(
                "Redump {} is downloaded in your browser, then imported: Redump does not allow automatic downloads",
                system.dataset_label()
            ),
        });
    }
    match descriptor.source_id().provider {
        ManagedDatProvider::MameSoftwareList => update_mame_dat(descriptor, options, transport),
        ManagedDatProvider::RedumpBios => update_redump_bios(descriptor, options, transport),
        ManagedDatProvider::RedumpGames => update_redump_games(descriptor, options, transport),
        ManagedDatProvider::Fbneo => Ok(ManagedDatUpdateOutcome::Offline),
    }
}

/// Imports one explicitly selected FBNeo DAT into the managed object store.
/// The input is never treated as a managed object until the shared parser has
/// confirmed its ecosystem and the resulting bytes have been content-hashed.
/// No network, provider URL, or background polling is involved.
pub fn import_managed_fbneo_dat(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    input: &Path,
) -> Result<ManagedDatUpdateOutcome> {
    descriptor.validate()?;
    if descriptor.source_id().provider != ManagedDatProvider::Fbneo {
        return Err(config_error(
            "FBNeo import requires the FBNeo managed descriptor",
        ));
    }
    let metadata = fs::symlink_metadata(input)
        .map_err(|error| ArchiveFsError::io(input.to_path_buf(), error))?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::Parser,
            detail: "FBNeo import requires a regular DAT file".to_string(),
        });
    }
    if metadata.len() > descriptor.max_payload_size() {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::DownloadTooLarge,
            detail: "FBNeo DAT exceeds the configured size limit".to_string(),
        });
    }

    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let source_dir = create_managed_source_dir(&options.managed_root, descriptor.source_id())
        .map(|()| managed_source_dir(&options.managed_root, descriptor.source_id()))??;
    let staging = create_private_staging_file(&options.managed_root, &source_dir)?;
    let _cleanup = ManagedDatStagingCleanup(staging.path.clone());
    fs::copy(input, &staging.path)
        .map_err(|error| ArchiveFsError::io(input.to_path_buf(), error))?;
    let parsed = match crate::dat::parsers::parse_dat_file(
        &staging.path,
        crate::dat::limits::DatLimits::default(),
    ) {
        Ok(outcome) => outcome.dat,
        Err(error) => {
            return Ok(ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::Parser,
                detail: error.to_string(),
            });
        }
    };
    if parsed.source.ecosystem != DatEcosystem::FBNeo {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongEcosystem,
            detail: format!(
                "expected FinalBurn Neo, received {}",
                parsed.source.ecosystem.label()
            ),
        });
    }
    if parsed.games.is_empty() || parsed.source.entry_count == 0 {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
            detail: "FBNeo DAT contains no game records".to_string(),
        });
    }
    let sha256 = sha256_file(&staging.path)?;
    if existing
        .as_ref()
        .is_some_and(|state| state.current_snapshot.sha256 == sha256)
    {
        let revision = parsed
            .source
            .version
            .clone()
            .unwrap_or_else(|| sha256.clone());
        return mark_up_to_date(
            existing,
            options,
            ResolvedRevisionMeta {
                label: revision,
                etag: None,
                last_modified: None,
                not_modified: false,
            },
        );
    }
    let revision = parsed
        .source
        .version
        .clone()
        .unwrap_or_else(|| sha256.clone());
    publish_validated_snapshot(
        descriptor,
        options,
        existing,
        ResolvedRevisionMeta {
            label: revision,
            etag: None,
            last_modified: None,
            not_modified: false,
        },
        sha256,
        staging.path,
        format!(
            "validated FBNeo DAT with {} records",
            parsed.source.entry_count
        ),
    )
}

fn update_mame_dat(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let revision = match resolve_mame_revision(descriptor, existing.as_ref(), transport) {
        Ok(revision) => revision,
        Err(outcome) => return Ok(outcome),
    };
    if revision.not_modified {
        return mark_up_to_date(existing, options, revision);
    }
    if existing
        .as_ref()
        .is_some_and(|state| state.upstream_revision.as_deref() == Some(revision.label.as_str()))
    {
        return mark_up_to_date(existing, options, revision);
    }

    let source_dir = match create_managed_source_dir(&options.managed_root, descriptor.source_id())
    {
        Ok(()) => managed_source_dir(&options.managed_root, descriptor.source_id())?,
        Err(error) => return Ok(storage_failure(error)),
    };
    let staging = match create_private_staging_file(&options.managed_root, &source_dir) {
        Ok(file) => file,
        Err(error) => return Ok(storage_failure(error)),
    };
    let _cleanup = ManagedDatStagingCleanup(staging.path.clone());
    let sha256 = match download_mame_xml(descriptor, &revision.label, &staging.path, transport) {
        Ok(sha256) => sha256,
        Err(outcome) => return Ok(outcome),
    };
    let parsed = match crate::dat::parsers::parse_dat_file(
        &staging.path,
        crate::dat::limits::DatLimits::default(),
    ) {
        Ok(outcome) => outcome.dat,
        Err(error) => {
            return Ok(ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::Parser,
                detail: error.to_string(),
            });
        }
    };
    if parsed.source.ecosystem != descriptor.expected_ecosystem() {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongEcosystem,
            detail: format!(
                "expected {}, received {}",
                descriptor.expected_ecosystem().label(),
                parsed.source.ecosystem.label()
            ),
        });
    }
    if parsed.source.name.as_deref() != Some(descriptor.expected_softwarelist_name()) {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
            detail: "parsed MAME software-list name differs from typed descriptor".to_string(),
        });
    }
    if parsed.games.is_empty() || parsed.source.entry_count == 0 {
        return Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
            detail: "MAME software-list contains no software records".to_string(),
        });
    }
    // The repository moved on, but this list did not: the bytes are the ones
    // already installed. The commit that was checked is recorded so the next
    // check does not download the same list again, and the outcome is "up to
    // date" rather than "updated" because nothing a saved audit depends on
    // changed - reporting an update here made the GUI mark every result
    // saved against this list as needing a re-check. Same rule as the Redump
    // providers.
    let existing = match existing {
        Some(mut state) if state.sha256 == sha256 => {
            state.upstream_revision = Some(revision.label.clone());
            state.etag = revision.etag;
            state.last_modified = revision.last_modified;
            state.last_checked_at_unix_seconds = Some(options.now_unix_seconds);
            if let Err(error) = save_managed_dat_state(&options.managed_root, &state) {
                return Ok(storage_failure(error));
            }
            return Ok(ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: state.upstream_revision,
            });
        }
        existing => existing,
    };
    publish_validated_snapshot(
        descriptor,
        options,
        existing,
        revision,
        sha256,
        staging.path,
        format!(
            "validated MAME software-list with {} records",
            parsed.source.entry_count
        ),
    )
}

/// Resolved provenance metadata for one check/update pass - MAME's
/// immutable commit SHA, or Redump's parsed DAT header version (or, absent
/// that, a digest-derived label - see [`update_redump_bios`]'s own doc
/// comment). Despite the field name, `label` is never treated as itself
/// proving bytes changed - see [`ManagedDatState::sha256`]'s own doc
/// comment: the content digest is always the authority for that.
#[derive(Debug)]
struct ResolvedRevisionMeta {
    label: String,
    etag: Option<String>,
    last_modified: Option<String>,
    not_modified: bool,
}

/// What the revision question asks GitHub for: the commit id alone, forty
/// characters. GitHub's JSON description of a commit carries the text of every
/// file the commit changed, so for a large commit it is far over the limit of
/// this question, the answer was refused, and a list that was not installed
/// yet could not be fetched for as long as that commit was the newest.
const GITHUB_COMMIT_ID_ONLY: &str = "application/vnd.github.sha";

/// The commit id in GitHub's answer: the bare id, or the `sha` of a JSON
/// description (what a server that does not know the id-only form sends).
/// Anything else is not a commit id.
fn commit_id_in(answer: &[u8]) -> Option<String> {
    if let Some(bare) = std::str::from_utf8(answer)
        .ok()
        .map(str::trim)
        .filter(|text| is_git_commit_sha(text))
    {
        return Some(bare.to_owned());
    }
    serde_json::from_slice::<serde_json::Value>(answer)
        .ok()
        .and_then(|value| {
            value
                .get("sha")
                .and_then(|sha| sha.as_str())
                .map(str::to_owned)
        })
        .filter(|sha| is_git_commit_sha(sha))
}

fn resolve_mame_revision(
    descriptor: &ManagedDatSourceDescriptor,
    existing: Option<&ManagedDatState>,
    transport: &dyn ManagedDatTransport,
) -> std::result::Result<ResolvedRevisionMeta, ManagedDatUpdateOutcome> {
    let mut headers = vec![("Accept".to_string(), GITHUB_COMMIT_ID_ONLY.to_string())];
    if let Some(state) = existing {
        if let Some(etag) = &state.etag {
            headers.push(("If-None-Match".to_string(), etag.clone()));
        }
        if let Some(last_modified) = &state.last_modified {
            headers.push(("If-Modified-Since".to_string(), last_modified.clone()));
        }
    }
    let repository = descriptor
        .repository()
        .expect("resolve_mame_revision is only ever called with a MAME descriptor");
    let request = ManagedDatHttpRequest {
        url: format!("https://{GITHUB_API_HOST}/repos/{repository}/commits/master"),
        headers,
    };
    let mut bytes = Vec::new();
    let response = transport
        .get(&request, 64 * 1024, &mut bytes)
        .map_err(transport_failure)?;
    match response.status {
        304 => Ok(ResolvedRevisionMeta {
            label: existing
                .and_then(|state| state.upstream_revision.clone())
                .unwrap_or_default(),
            etag: response.etag,
            last_modified: response.last_modified,
            not_modified: true,
        }),
        200 => {
            if response
                .content_length
                .is_some_and(|length| length != response.downloaded_bytes)
                || bytes.len() as u64 != response.downloaded_bytes
            {
                return Err(ManagedDatUpdateOutcome::Failed {
                    kind: ManagedDatUpdateFailureKind::TruncatedDownload,
                    detail: "revision response was truncated".to_string(),
                });
            }
            let commit = commit_id_in(&bytes).ok_or_else(|| ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::InvalidResponse,
                detail: "GitHub revision response did not contain a commit SHA".to_string(),
            })?;
            Ok(ResolvedRevisionMeta {
                label: commit,
                etag: response.etag,
                last_modified: response.last_modified,
                not_modified: false,
            })
        }
        status => Err(http_failure(status, response.retry_after_seconds)),
    }
}

fn download_mame_xml(
    descriptor: &ManagedDatSourceDescriptor,
    commit: &str,
    staging_path: &Path,
    transport: &dyn ManagedDatTransport,
) -> std::result::Result<String, ManagedDatUpdateOutcome> {
    if !is_git_commit_sha(commit) {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::InvalidResponse,
            detail: "resolved revision is not a commit SHA".to_string(),
        });
    }
    let repository = descriptor
        .repository()
        .expect("download_mame_xml is only ever called with a MAME descriptor");
    let repository_relative_path = descriptor
        .repository_relative_path()
        .expect("download_mame_xml is only ever called with a MAME descriptor");
    let request = ManagedDatHttpRequest {
        url: format!(
            "https://{GITHUB_RAW_HOST}/{repository}/{commit}/{}",
            repository_relative_path.to_string_lossy()
        ),
        headers: Vec::new(),
    };
    let (response, sha256) = download_to_staging(
        &request,
        staging_path,
        descriptor.max_payload_size(),
        "MAME software-list",
        transport,
    )?;
    match response.status {
        200 => {}
        status => return Err(http_failure(status, response.retry_after_seconds)),
    }
    Ok(sha256)
}

/// Downloads `request` into `staging_path` through a SHA-256-hashing
/// writer, then validates it is non-empty, within `max_payload_size`, and
/// not truncated relative to any declared `Content-Length`. Shared by both
/// [`download_mame_xml`] and [`update_redump_bios`]/
/// [`check_redump_bios_update`] - the only provider-specific behavior is
/// the resource label used in error details.
fn download_to_staging(
    request: &ManagedDatHttpRequest,
    staging_path: &Path,
    max_payload_size: u64,
    resource_label: &str,
    transport: &dyn ManagedDatTransport,
) -> std::result::Result<(ManagedDatHttpResponse, String), ManagedDatUpdateOutcome> {
    let file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(staging_path)
        .map_err(|error| storage_failure(ArchiveFsError::io(staging_path.to_path_buf(), error)))?;
    let mut writer = HashingWriter::new(file);
    let response = transport
        .get(request, max_payload_size, &mut writer)
        .map_err(transport_failure)?;
    writer
        .flush()
        .map_err(|error| storage_failure(ArchiveFsError::io(staging_path.to_path_buf(), error)))?;
    let sha256 = digest_hex(writer.hasher.finalize());
    let actual = fs::metadata(staging_path)
        .map_err(|error| storage_failure(ArchiveFsError::io(staging_path.to_path_buf(), error)))?
        .len();
    // Status is classified before any body-size validation, exactly the
    // order the original MAME-only download function used - a 403/404/429
    // error page body must never be misreported as an empty/oversized/
    // truncated *successful* download. 304 (conditional GET, Redump only)
    // carries no body to validate and is returned as-is for the caller to
    // interpret; every other non-200 status is a hard transport failure.
    if response.status != 200 && response.status != 304 {
        return Err(http_failure(response.status, response.retry_after_seconds));
    }
    if response.status == 304 {
        return Ok((response, sha256));
    }
    if actual == 0 || response.downloaded_bytes == 0 {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::EmptyDownload,
            detail: format!("{resource_label} response was empty"),
        });
    }
    if response
        .content_length
        .is_some_and(|length| length > max_payload_size)
    {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::DownloadTooLarge,
            detail: format!(
                "{resource_label} declared Content-Length exceeds the configured limit"
            ),
        });
    }
    if actual > max_payload_size || response.downloaded_bytes > max_payload_size {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::DownloadTooLarge,
            detail: format!("{resource_label} response exceeded the configured limit"),
        });
    }
    if response
        .content_length
        .is_some_and(|length| length != response.downloaded_bytes)
        || actual != response.downloaded_bytes
    {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::TruncatedDownload,
            detail: format!("{resource_label} response length did not match bytes received"),
        });
    }
    Ok((response, sha256))
}

/// Writes a validated DAT's bytes into the managed object store and
/// atomically updates state to name it as current, retaining the prior
/// current snapshot as previous. Shared by MAME and Redump - the caller has
/// already parsed and fully validated the DAT before this is called; this
/// function only ever performs content-addressed storage and state
/// bookkeeping, never parsing or dataset-identity validation itself.
fn publish_validated_snapshot(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    existing: Option<ManagedDatState>,
    revision: ResolvedRevisionMeta,
    sha256: String,
    staging_path: PathBuf,
    validation_summary: String,
) -> Result<ManagedDatUpdateOutcome> {
    let snapshot = ManagedDatSnapshot::new(sha256.clone())?;
    let source_dir = managed_source_dir(&options.managed_root, descriptor.source_id())?;
    let objects = source_dir.join(OBJECTS_DIRECTORY);
    fs::create_dir_all(&objects).map_err(|error| ArchiveFsError::io(objects.clone(), error))?;
    ensure_existing_path_is_not_symlinked(&options.managed_root, &objects)?;
    let object_path = objects.join(&sha256);
    if object_path.exists() {
        let existing_digest = sha256_file(&object_path)?;
        if existing_digest != sha256 {
            return Ok(ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::Storage,
                detail: "existing managed DAT object does not match its content-addressed name"
                    .to_string(),
            });
        }
    } else {
        fs::rename(&staging_path, &object_path)
            .map_err(|error| ArchiveFsError::io(object_path.clone(), error))?;
    }

    let old_current = existing
        .as_ref()
        .map(|state| state.current_snapshot.clone());
    let old_previous = existing
        .as_ref()
        .and_then(|state| state.previous_snapshot.clone());
    let mut state = existing.unwrap_or_else(|| {
        ManagedDatState::new(descriptor, snapshot.clone()).expect("validated descriptor and digest")
    });
    if state.current_snapshot != snapshot {
        // Captured before the unconditional overwrites below replace them,
        // so the snapshot being demoted keeps its own provenance rather than
        // silently losing it - see `ManagedDatState::previous_upstream_revision`'s
        // doc and `rollback_managed_dat_to_previous`.
        state.previous_upstream_revision = state.upstream_revision.clone();
        state.previous_retrieved_at_unix_seconds = state.retrieved_at_unix_seconds;
        state.previous_validation_summary = state.validation_summary.clone();
        state.previous_snapshot = Some(state.current_snapshot.clone());
        state.current_snapshot = snapshot.clone();
        state.sha256 = sha256.clone();
    }
    state.upstream_revision = Some(revision.label.clone());
    state.etag = revision.etag;
    state.last_modified = revision.last_modified;
    state.retrieved_at_unix_seconds = Some(options.now_unix_seconds);
    state.last_checked_at_unix_seconds = Some(options.now_unix_seconds);
    state.parsed_ecosystem = descriptor.expected_ecosystem();
    state.authoritative_name = descriptor.expected_authoritative_name();
    state.validation_summary = Some(validation_summary);
    state.last_failure = None;
    if let Err(error) = save_managed_dat_state(&options.managed_root, &state) {
        return Ok(storage_failure(error));
    }
    // Only after the state pointer is durable may an object older than the
    // retained previous snapshot be forgotten.  A failed cleanup leaves an
    // unreachable immutable object, never damages the active source.
    if let Some(old_previous) = old_previous
        && old_current.as_ref() != Some(&snapshot)
        && old_previous != snapshot
    {
        let obsolete = objects.join(old_previous.sha256);
        let _ = fs::remove_file(obsolete);
    }
    Ok(ManagedDatUpdateOutcome::Updated {
        upstream_revision: revision.label,
        sha256,
    })
}

fn mark_up_to_date(
    existing: Option<ManagedDatState>,
    options: &ManagedDatUpdateOptions,
    revision: ResolvedRevisionMeta,
) -> Result<ManagedDatUpdateOutcome> {
    let Some(mut state) = existing else {
        return Ok(ManagedDatUpdateOutcome::UpToDate {
            upstream_revision: None,
        });
    };
    state.last_checked_at_unix_seconds = Some(options.now_unix_seconds);
    state.etag = revision.etag.or(state.etag);
    state.last_modified = revision.last_modified.or(state.last_modified);
    if let Err(error) = save_managed_dat_state(&options.managed_root, &state) {
        return Ok(storage_failure(error));
    }
    Ok(ManagedDatUpdateOutcome::UpToDate {
        upstream_revision: state.upstream_revision,
    })
}

/// Resolves the current versioned BIOS DAT for one closed Redump system from
/// Redump's fixed downloads page.  The page is untrusted delivery metadata:
/// it may select only one exact system row and one `Dat` link which then has
/// to remain an HTTPS `redump.info/static/bios/*.dat` URL.  The DAT itself is
/// still parsed and identified independently by the existing BIOS pipeline.
fn resolve_redump_bios_download_url(
    system: RedumpBiosSystem,
    transport: &dyn ManagedDatTransport,
) -> std::result::Result<String, ManagedDatUpdateOutcome> {
    let request = ManagedDatHttpRequest {
        url: REDUMP_DOWNLOADS_URL.to_string(),
        headers: Vec::new(),
    };
    let mut page = Vec::new();
    let response = transport
        .get(&request, REDUMP_DOWNLOADS_MAX_PAYLOAD, &mut page)
        .map_err(transport_failure)?;
    if response.status != 200 {
        return Err(http_failure(response.status, response.retry_after_seconds));
    }
    if page.is_empty() || response.downloaded_bytes == 0 {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::EmptyDownload,
            detail: "Redump downloads page was empty".to_string(),
        });
    }
    if response
        .content_length
        .is_some_and(|length| length != response.downloaded_bytes)
        || page.len() as u64 != response.downloaded_bytes
    {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::TruncatedDownload,
            detail: "Redump downloads page length did not match bytes received".to_string(),
        });
    }
    let page = std::str::from_utf8(&page).map_err(|_| ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::InvalidResponse,
        detail: "Redump downloads page was not UTF-8 HTML".to_string(),
    })?;
    resolve_redump_bios_download_link(system, page)
}

fn resolve_redump_bios_download_link(
    system: RedumpBiosSystem,
    page: &str,
) -> std::result::Result<String, ManagedDatUpdateOutcome> {
    let document = Html::parse_document(page);
    let row_selector = Selector::parse("tr").expect("static CSS selector must parse");
    let cell_selector = Selector::parse("td").expect("static CSS selector must parse");
    let link_selector = Selector::parse("a[href]").expect("static CSS selector must parse");
    let mut candidates = Vec::new();

    for row in document.select(&row_selector) {
        let Some(system_cell) = row.select(&cell_selector).next() else {
            continue;
        };
        if normalise_downloads_page_text(&system_cell.text().collect::<String>())
            != system.downloads_page_label()
        {
            continue;
        }
        for link in row.select(&link_selector) {
            let link_text = normalise_downloads_page_text(&link.text().collect::<String>());
            if link_text != "Dat" && link_text != "Datfile" {
                continue;
            }
            let href = link.value().attr("href").expect("a[href] always has href");
            // The downloads page also lists ordinary game DATs for the same
            // system name. They are not BIOS candidates and must never make
            // a valid static BIOS link ambiguous or invalid.
            if !looks_like_redump_bios_static_candidate(href) {
                continue;
            }
            candidates.push(validate_redump_bios_download_candidate(href)?);
        }
    }

    match candidates.len() {
        1 => Ok(candidates.pop().expect("one candidate exists")),
        0 => Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::InvalidResponse,
            detail: format!(
                "the Redump download page does not list a BIOS catalogue for {} (Redump may have changed its site)",
                system.downloads_page_label()
            ),
        }),
        _ => Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::InvalidResponse,
            detail: format!(
                "the Redump download page lists more than one BIOS catalogue for {}, so EmuWiz will not guess",
                system.downloads_page_label()
            ),
        }),
    }
}

fn normalise_downloads_page_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn looks_like_redump_bios_static_candidate(href: &str) -> bool {
    let base = Url::parse(REDUMP_DOWNLOADS_URL).expect("fixed downloads URL must parse");
    base.join(href).ok().is_some_and(|url| {
        url.path().starts_with(REDUMP_BIOS_STATIC_PATH)
            || url.path().starts_with(REDUMP_BIOS_ROUTE_PATH)
    })
}

fn validate_redump_bios_download_candidate(
    href: &str,
) -> std::result::Result<String, ManagedDatUpdateOutcome> {
    let base = Url::parse(REDUMP_DOWNLOADS_URL).expect("fixed downloads URL must parse");
    let url = base
        .join(href)
        .map_err(|_| ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::InvalidResponse,
            detail: "Redump downloads page contained an invalid BIOS DAT link".to_string(),
        })?;
    let valid_static = url
        .path()
        .strip_prefix(REDUMP_BIOS_STATIC_PATH)
        .is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            !name.is_empty()
                && !name.contains('/')
                && !lower.contains("%2f")
                && !lower.contains("%5c")
                && !lower.contains("%2e")
                && lower.ends_with(".dat")
        });
    // `/bios/<SLUG>`: a single plain alphanumeric system slug, nothing else.
    let valid_route = url
        .path()
        .strip_prefix(REDUMP_BIOS_ROUTE_PATH)
        .is_some_and(|slug| {
            !slug.is_empty()
                && slug.len() <= 32
                && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    let valid_path = valid_static || valid_route;
    if url.scheme() != "https"
        || url.host_str() != Some(REDUMP_HOST)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !valid_path
    {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::InvalidResponse,
            detail: "Redump downloads page BIOS DAT link was outside the approved static BIOS path"
                .to_string(),
        });
    }
    Ok(url.into())
}

/// The validated result of [`fetch_and_validate_redump_bios`].
struct FetchedRedumpBios {
    response: ManagedDatHttpResponse,
    sha256: String,
    upstream_version: Option<String>,
    entry_count: usize,
}

/// Resolves `descriptor`'s versioned Redump BIOS DAT link from the fixed
/// downloads page, then downloads it into a private staging file and fully
/// validates it (parse, ecosystem, dataset identity,
/// non-empty usable evidence) - but never renames it into the managed
/// object store or touches `objects/`. Returns `Ok(None)` for a `304 Not
/// Modified` conditional response (no body to validate). Used by both
/// [`check_redump_bios_update`] (which only ever wants the resulting digest
/// and header version to decide `UpToDate`/`UpdateAvailable`) and
/// [`update_redump_bios`] (which additionally promotes the validated
/// staging file on success). The caller's [`ManagedDatStagingCleanup`]
/// guard is what actually deletes the staging file in either case.
fn fetch_and_validate_redump_bios(
    descriptor: &ManagedDatSourceDescriptor,
    system: RedumpBiosSystem,
    existing: Option<&ManagedDatState>,
    staging_path: &Path,
    transport: &dyn ManagedDatTransport,
) -> std::result::Result<Option<FetchedRedumpBios>, ManagedDatUpdateOutcome> {
    let url = resolve_redump_bios_download_url(system, transport)?;
    let mut headers = Vec::new();
    if let Some(state) = existing {
        if let Some(etag) = &state.etag {
            headers.push(("If-None-Match".to_string(), etag.clone()));
        }
        if let Some(last_modified) = &state.last_modified {
            headers.push(("If-Modified-Since".to_string(), last_modified.clone()));
        }
    }
    let request = ManagedDatHttpRequest { url, headers };
    let (response, sha256) = download_to_staging(
        &request,
        staging_path,
        descriptor.max_payload_size(),
        "Redump BIOS DAT",
        transport,
    )?;
    if response.status == 304 {
        return Ok(None);
    }
    if response.status != 200 {
        return Err(http_failure(response.status, response.retry_after_seconds));
    }
    let parsed =
        crate::dat::parsers::parse_dat_file(staging_path, crate::dat::limits::DatLimits::default())
            .map_err(|error| ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::Parser,
                detail: error.to_string(),
            })?
            .dat;
    if parsed.source.ecosystem != descriptor.expected_ecosystem() {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongEcosystem,
            detail: format!(
                "expected {}, received {}",
                descriptor.expected_ecosystem().label(),
                parsed.source.ecosystem.label()
            ),
        });
    }
    if !crate::dat::firmware_evidence::header_identifies_redump_bios_dataset(
        &parsed.source,
        system.firmware_system(),
    ) {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
            detail: format!(
                "downloaded DAT does not identify itself as the {} dataset",
                system.firmware_system().redump_dataset_label()
            ),
        });
    }
    let evidence = crate::dat::firmware_evidence::redump_bios_evidence_from_dat(
        &parsed,
        system.firmware_system(),
    )
    .map_err(|error| ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
        detail: error.to_string(),
    })?;
    Ok(Some(FetchedRedumpBios {
        response,
        sha256,
        upstream_version: parsed.source.version.clone(),
        entry_count: evidence.len(),
    }))
}

/// Resolves and checks Redump's fixed BIOS provider contract for `descriptor`.
/// Redump exposes no separate cheap version endpoint, so this genuinely
/// downloads the (small, bounded) DAT into private staging and fully validates it exactly like
/// [`update_redump_bios`] does - the only difference is that it never
/// renames the staging file into the managed object store and never
/// updates `current_snapshot`/`previous_snapshot`; only check-timestamp/
/// conditional-header metadata on an already-installed state may be
/// persisted. See [`ManagedDatState::sha256`]'s own doc comment: the
/// content digest, not the parsed header version, is what actually decides
/// `UpToDate` vs. `UpdateAvailable` here.
fn check_redump_bios_update(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    let system = descriptor
        .redump_bios_system()
        .expect("check_redump_bios_update is only ever called with a Redump descriptor");
    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let source_dir = match create_managed_source_dir(&options.managed_root, descriptor.source_id())
    {
        Ok(()) => managed_source_dir(&options.managed_root, descriptor.source_id())?,
        Err(error) => return Ok(storage_failure(error)),
    };
    let staging = match create_private_staging_file(&options.managed_root, &source_dir) {
        Ok(file) => file,
        Err(error) => return Ok(storage_failure(error)),
    };
    let _cleanup = ManagedDatStagingCleanup(staging.path.clone());
    let fetched = match fetch_and_validate_redump_bios(
        descriptor,
        system,
        existing.as_ref(),
        &staging.path,
        transport,
    ) {
        Ok(fetched) => fetched,
        Err(outcome) => return Ok(outcome),
    };
    let Some(fetched) = fetched else {
        // 304 Not Modified: bytes are provably unchanged without a body.
        let revision = ResolvedRevisionMeta {
            label: existing
                .as_ref()
                .and_then(|state| state.upstream_revision.clone())
                .unwrap_or_default(),
            etag: None,
            last_modified: None,
            not_modified: true,
        };
        return mark_up_to_date(existing, options, revision);
    };
    let up_to_date = existing
        .as_ref()
        .is_some_and(|state| state.sha256 == fetched.sha256);
    if up_to_date {
        let revision = ResolvedRevisionMeta {
            label: fetched
                .upstream_version
                .unwrap_or_else(|| fetched.sha256[..12].to_string()),
            etag: fetched.response.etag,
            last_modified: fetched.response.last_modified,
            not_modified: false,
        };
        return mark_up_to_date(existing, options, revision);
    }
    Ok(ManagedDatUpdateOutcome::UpdateAvailable {
        upstream_revision: fetched
            .upstream_version
            .unwrap_or_else(|| fetched.sha256[..12].to_string()),
    })
}

/// Downloads, validates, and (only on a genuine content change) promotes
/// Redump's fixed BIOS DAT for `descriptor`'s system. If the downloaded
/// bytes' SHA-256 matches the already-current snapshot, this leaves
/// `current`/`previous` untouched even when the parsed header version
/// differs from what is recorded - see [`ManagedDatState::sha256`]'s own
/// doc comment on why the digest, not the header, is authoritative for
/// whether bytes changed, and the module doc comment on why an upstream
/// header/version change is never treated as forcing a new snapshot.
fn update_redump_bios(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    let system = descriptor
        .redump_bios_system()
        .expect("update_redump_bios is only ever called with a Redump descriptor");
    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let source_dir = match create_managed_source_dir(&options.managed_root, descriptor.source_id())
    {
        Ok(()) => managed_source_dir(&options.managed_root, descriptor.source_id())?,
        Err(error) => return Ok(storage_failure(error)),
    };
    let staging = match create_private_staging_file(&options.managed_root, &source_dir) {
        Ok(file) => file,
        Err(error) => return Ok(storage_failure(error)),
    };
    let _cleanup = ManagedDatStagingCleanup(staging.path.clone());
    let fetched = match fetch_and_validate_redump_bios(
        descriptor,
        system,
        existing.as_ref(),
        &staging.path,
        transport,
    ) {
        Ok(fetched) => fetched,
        Err(outcome) => return Ok(outcome),
    };
    let Some(fetched) = fetched else {
        let revision = ResolvedRevisionMeta {
            label: existing
                .as_ref()
                .and_then(|state| state.upstream_revision.clone())
                .unwrap_or_default(),
            etag: None,
            last_modified: None,
            not_modified: true,
        };
        return mark_up_to_date(existing, options, revision);
    };
    let revision = ResolvedRevisionMeta {
        label: fetched
            .upstream_version
            .clone()
            .unwrap_or_else(|| fetched.sha256[..12].to_string()),
        etag: fetched.response.etag,
        last_modified: fetched.response.last_modified,
        not_modified: false,
    };
    if existing
        .as_ref()
        .is_some_and(|state| state.sha256 == fetched.sha256)
    {
        // Bytes are byte-for-byte identical to the current snapshot - never
        // churn a new object/snapshot just because the upstream header
        // version text changed.
        return mark_up_to_date(existing, options, revision);
    }
    publish_validated_snapshot(
        descriptor,
        options,
        existing,
        revision,
        fetched.sha256,
        staging.path,
        format!(
            "validated Redump {} BIOS DAT with {} usable record(s)",
            system.firmware_system().redump_dataset_label(),
            fetched.entry_count
        ),
    )
}

/// Whether `parsed`'s header text identifies it as Redump's ordinary
/// (non-BIOS) game/disc dataset for `system` - checked across the same
/// header fields [`crate::dat::firmware_evidence::header_identifies_redump_bios_dataset`]
/// checks, using the same PS1-vs-PS2 disambiguation, but requiring "bios"
/// to be *absent* rather than present (task requirement: an ordinary game
/// DAT that happens to look like the BIOS dataset must never be accepted
/// here - the BIOS provider already owns that dataset).
fn header_identifies_redump_game_dataset(
    source: &crate::dat::model::DatSource,
    system: RedumpGameSystem,
) -> bool {
    let fields = [
        &source.name,
        &source.description,
        &source.author,
        &source.version,
    ];
    let joined: String = fields
        .iter()
        .filter_map(|field| field.as_deref())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if joined.contains("bios") {
        return false;
    }
    match system {
        RedumpGameSystem::PlayStation => {
            joined.contains("playstation")
                && !joined.contains("playstation 2")
                && !joined.contains("playstation2")
                && !joined.contains("playstation 3")
                && !joined.contains("playstation3")
                && !joined.contains("playstation 4")
                && !joined.contains("playstation4")
                && !joined.contains("portable")
                && !joined.contains("ps2")
                && !joined.contains("ps3")
                && !joined.contains("ps4")
                && !joined.contains("psp")
        }
        RedumpGameSystem::PlayStation2 => {
            joined.contains("playstation 2")
                || joined.contains("playstation2")
                || joined.contains("ps2")
        }
        RedumpGameSystem::Xbox => joined.contains("xbox") && !joined.contains("360"),
        RedumpGameSystem::Wii => {
            joined.contains("wii") && !joined.contains("wii u") && !joined.contains("wiiu")
        }
        _ => system
            .definition()
            .header_markers
            .iter()
            .any(|marker| joined.contains(marker)),
    }
}

/// Whether the bytes staged at `path` begin with a ZIP local-file-header
/// signature (`PK\x03\x04`) - the one detail this function inspects. It
/// never trusts a `Content-Type` header or file extension; only these first
/// four bytes decide whether [`fetch_and_validate_redump_games`] attempts a
/// bounded ZIP unwrap before parsing.
fn staged_file_looks_like_zip(path: &Path) -> std::result::Result<bool, ManagedDatUpdateOutcome> {
    let mut file = fs::File::open(path)
        .map_err(|error| storage_failure(ArchiveFsError::io(path.to_path_buf(), error)))?;
    let mut magic = [0_u8; 4];
    let read = file
        .read(&mut magic)
        .map_err(|error| storage_failure(ArchiveFsError::io(path.to_path_buf(), error)))?;
    Ok(read == 4 && magic == *b"PK\x03\x04")
}

/// The validated result of [`fetch_and_validate_redump_games`].
struct FetchedRedumpGames {
    response: ManagedDatHttpResponse,
    sha256: String,
    upstream_version: Option<String>,
    entry_count: usize,
}

/// Downloads `descriptor`'s fixed Redump game-DAT URL into a private
/// staging file, unwraps a ZIP-wrapped response to its single DAT/XML
/// member if present (see [`crate::dat::archive::zip::extract_sole_zip_member`],
/// reusing the same bounded ZIP metadata scan and member-safety checks
/// every other ZIP consumer in this crate relies on - never a second,
/// independent extraction path), and fully validates the resulting bytes
/// (parse, ecosystem, dataset identity for the requested system, not a
/// BIOS dataset, non-empty game list). An HTML/login/error page - which is
/// neither a ZIP nor a well-formed DAT - fails closed at the parse step
/// with [`ManagedDatUpdateFailureKind::Parser`], exactly like any other
/// malformed response. Never renames the staging file into the managed
/// object store; see [`update_redump_games`] for promotion. Returns `Ok(None)`
/// for a `304 Not Modified` conditional response.
fn fetch_and_validate_redump_games(
    descriptor: &ManagedDatSourceDescriptor,
    system: RedumpGameSystem,
    existing: Option<&ManagedDatState>,
    staging_path: &Path,
    transport: &dyn ManagedDatTransport,
) -> std::result::Result<Option<FetchedRedumpGames>, ManagedDatUpdateOutcome> {
    let mut headers = Vec::new();
    if let Some(state) = existing {
        if let Some(etag) = &state.etag {
            headers.push(("If-None-Match".to_string(), etag.clone()));
        }
        if let Some(last_modified) = &state.last_modified {
            headers.push(("If-Modified-Since".to_string(), last_modified.clone()));
        }
    }
    let request = ManagedDatHttpRequest {
        url: system.fixed_url().to_string(),
        headers,
    };
    let (response, downloaded_sha256) = download_to_staging(
        &request,
        staging_path,
        descriptor.max_payload_size(),
        "Redump game DAT",
        transport,
    )?;
    if response.status == 304 {
        return Ok(None);
    }
    if response.status != 200 {
        return Err(http_failure(response.status, response.retry_after_seconds));
    }

    // The content digest that ends up in `ManagedDatState`/no-update-churn
    // comparisons must always be over the *DAT bytes themselves*, never the
    // outer ZIP container (whose own metadata/compression could vary
    // without the actual game data changing) - so a ZIP response replaces
    // the staged bytes with its unwrapped content before hashing continues.
    let sha256 = if staged_file_looks_like_zip(staging_path)? {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let extracted = crate::dat::archive::zip::extract_sole_zip_member(
            staging_path,
            &crate::dat::archive::limits::ArchiveLimits::default(),
            &cancel,
        )
        .map_err(|error| ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::InvalidResponse,
            detail: format!("Redump game DAT ZIP could not be safely unwrapped: {error}"),
        })?;
        fs::write(staging_path, &extracted).map_err(|error| {
            storage_failure(ArchiveFsError::io(staging_path.to_path_buf(), error))
        })?;
        sha256_file(staging_path).map_err(storage_failure)?
    } else {
        downloaded_sha256
    };

    let parsed =
        crate::dat::parsers::parse_dat_file(staging_path, crate::dat::limits::DatLimits::default())
            .map_err(|error| ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::Parser,
                detail: error.to_string(),
            })?
            .dat;
    if parsed.source.ecosystem != descriptor.expected_ecosystem() {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongEcosystem,
            detail: format!(
                "expected {}, received {}",
                descriptor.expected_ecosystem().label(),
                parsed.source.ecosystem.label()
            ),
        });
    }
    if !header_identifies_redump_game_dataset(&parsed.source, system) {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
            detail: format!(
                "downloaded DAT does not identify itself as the {} game dataset (or looks like \
                 a BIOS dataset)",
                system.dataset_label()
            ),
        });
    }
    if parsed.games.is_empty() {
        return Err(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
            detail: "downloaded Redump game DAT contains no game records".to_string(),
        });
    }
    Ok(Some(FetchedRedumpGames {
        response,
        sha256,
        upstream_version: parsed.source.version.clone(),
        entry_count: parsed.games.len(),
    }))
}

/// Checks Redump's fixed game-DAT URL for `descriptor` - structurally
/// identical to [`check_redump_bios_update`] (same fully-validate-then-
/// compare-digest model, since Redump exposes no separate cheap version
/// endpoint here either), dispatching to [`fetch_and_validate_redump_games`]
/// instead of the BIOS fetch.
fn check_redump_games_update(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    let system = descriptor
        .redump_games_system()
        .expect("check_redump_games_update is only ever called with a Redump games descriptor");
    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let source_dir = match create_managed_source_dir(&options.managed_root, descriptor.source_id())
    {
        Ok(()) => managed_source_dir(&options.managed_root, descriptor.source_id())?,
        Err(error) => return Ok(storage_failure(error)),
    };
    let staging = match create_private_staging_file(&options.managed_root, &source_dir) {
        Ok(file) => file,
        Err(error) => return Ok(storage_failure(error)),
    };
    let _cleanup = ManagedDatStagingCleanup(staging.path.clone());
    let fetched = match fetch_and_validate_redump_games(
        descriptor,
        system,
        existing.as_ref(),
        &staging.path,
        transport,
    ) {
        Ok(fetched) => fetched,
        Err(outcome) => return Ok(outcome),
    };
    let Some(fetched) = fetched else {
        let revision = ResolvedRevisionMeta {
            label: existing
                .as_ref()
                .and_then(|state| state.upstream_revision.clone())
                .unwrap_or_default(),
            etag: None,
            last_modified: None,
            not_modified: true,
        };
        return mark_up_to_date(existing, options, revision);
    };
    let up_to_date = existing
        .as_ref()
        .is_some_and(|state| state.sha256 == fetched.sha256);
    if up_to_date {
        let revision = ResolvedRevisionMeta {
            label: fetched
                .upstream_version
                .unwrap_or_else(|| fetched.sha256[..12].to_string()),
            etag: fetched.response.etag,
            last_modified: fetched.response.last_modified,
            not_modified: false,
        };
        return mark_up_to_date(existing, options, revision);
    }
    Ok(ManagedDatUpdateOutcome::UpdateAvailable {
        upstream_revision: fetched
            .upstream_version
            .unwrap_or_else(|| fetched.sha256[..12].to_string()),
    })
}

/// Downloads, validates, and (only on a genuine content change) promotes
/// Redump's fixed game DAT for `descriptor`'s system - structurally
/// identical to [`update_redump_bios`]: bytes identical to the current
/// snapshot's SHA-256 leave `current`/`previous` untouched even when the
/// parsed header version text differs.
fn update_redump_games(
    descriptor: &ManagedDatSourceDescriptor,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    let system = descriptor
        .redump_games_system()
        .expect("update_redump_games is only ever called with a Redump games descriptor");
    let existing = load_optional_managed_dat_state(&options.managed_root, descriptor)?;
    let source_dir = match create_managed_source_dir(&options.managed_root, descriptor.source_id())
    {
        Ok(()) => managed_source_dir(&options.managed_root, descriptor.source_id())?,
        Err(error) => return Ok(storage_failure(error)),
    };
    let staging = match create_private_staging_file(&options.managed_root, &source_dir) {
        Ok(file) => file,
        Err(error) => return Ok(storage_failure(error)),
    };
    let _cleanup = ManagedDatStagingCleanup(staging.path.clone());
    let fetched = match fetch_and_validate_redump_games(
        descriptor,
        system,
        existing.as_ref(),
        &staging.path,
        transport,
    ) {
        Ok(fetched) => fetched,
        Err(outcome) => return Ok(outcome),
    };
    let Some(fetched) = fetched else {
        let revision = ResolvedRevisionMeta {
            label: existing
                .as_ref()
                .and_then(|state| state.upstream_revision.clone())
                .unwrap_or_default(),
            etag: None,
            last_modified: None,
            not_modified: true,
        };
        return mark_up_to_date(existing, options, revision);
    };
    let revision = ResolvedRevisionMeta {
        label: fetched
            .upstream_version
            .clone()
            .unwrap_or_else(|| fetched.sha256[..12].to_string()),
        etag: fetched.response.etag,
        last_modified: fetched.response.last_modified,
        not_modified: false,
    };
    if existing
        .as_ref()
        .is_some_and(|state| state.sha256 == fetched.sha256)
    {
        return mark_up_to_date(existing, options, revision);
    }
    publish_validated_snapshot(
        descriptor,
        options,
        existing,
        revision,
        fetched.sha256,
        staging.path,
        format!(
            "validated Redump {} game DAT with {} record(s)",
            system.dataset_label(),
            fetched.entry_count
        ),
    )
}

fn load_optional_managed_dat_state(
    root: &Path,
    descriptor: &ManagedDatSourceDescriptor,
) -> Result<Option<ManagedDatState>> {
    match load_managed_dat_state(root, descriptor) {
        Ok(state) => Ok(Some(state)),
        Err(ArchiveFsError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

struct PrivateStagingFile {
    path: PathBuf,
}

struct ManagedDatStagingCleanup(PathBuf);

impl Drop for ManagedDatStagingCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn create_private_staging_file(root: &Path, source_dir: &Path) -> Result<PrivateStagingFile> {
    let staging = source_dir.join(STAGING_DIRECTORY);
    fs::create_dir_all(&staging).map_err(|error| ArchiveFsError::io(staging.clone(), error))?;
    ensure_existing_path_is_not_symlinked(root, &staging)?;
    for sequence in 0..128u32 {
        let path = staging.join(format!("{}-{sequence}.part", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(PrivateStagingFile { path }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ArchiveFsError::io(path, error)),
        }
    }
    Err(config_error(
        "could not allocate a private managed DAT staging file",
    ))
}

struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
}

impl<W> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let count = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        fs::File::open(path).map_err(|error| ArchiveFsError::io(path.to_path_buf(), error))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; MANAGED_DAT_NETWORK_CHUNK];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| ArchiveFsError::io(path.to_path_buf(), error))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(digest_hex(hasher.finalize()))
}

fn digest_hex(digest: impl AsRef<[u8]>) -> String {
    let digest = digest.as_ref();
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut output, "{byte:02x}").expect("writing to String cannot fail");
    }
    output
}

fn validate_managed_dat_http_url(value: &str) -> std::result::Result<(), ManagedDatTransportError> {
    let url = url::Url::parse(value).map_err(|error| {
        ManagedDatTransportError::new(
            ManagedDatTransportFailureKind::InvalidResponse,
            error.to_string(),
        )
    })?;
    if url.host_str() == Some(REDUMP_HOST)
        && url.path().to_ascii_lowercase().starts_with("/datfile")
    {
        return Err(ManagedDatTransportError::new(
            ManagedDatTransportFailureKind::InvalidResponse,
            "Redump does not allow automatic downloads of its game lists; download in a browser and import",
        ));
    }
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some(GITHUB_API_HOST | GITHUB_RAW_HOST | REDUMP_HOST)
        )
    {
        return Err(ManagedDatTransportError::new(
            ManagedDatTransportFailureKind::InvalidResponse,
            "managed DAT transport rejected a non-approved HTTPS host",
        ));
    }
    Ok(())
}

fn classify_managed_dat_ureq_error(error: ureq::Error) -> ManagedDatTransportError {
    let detail = error.to_string();
    let lower = detail.to_ascii_lowercase();
    let kind = if lower.contains("timed out") || lower.contains("timeout") {
        ManagedDatTransportFailureKind::Timeout
    } else if lower.contains("tls") || lower.contains("certificate") {
        ManagedDatTransportFailureKind::Tls
    } else {
        ManagedDatTransportFailureKind::Network
    };
    ManagedDatTransportError::new(kind, detail)
}

fn transport_failure(error: ManagedDatTransportError) -> ManagedDatUpdateOutcome {
    ManagedDatUpdateOutcome::Failed {
        kind: match error.kind {
            ManagedDatTransportFailureKind::Timeout => ManagedDatUpdateFailureKind::Timeout,
            ManagedDatTransportFailureKind::Tls => ManagedDatUpdateFailureKind::Tls,
            ManagedDatTransportFailureKind::Offline
            | ManagedDatTransportFailureKind::Network
            | ManagedDatTransportFailureKind::Destination => ManagedDatUpdateFailureKind::Network,
            ManagedDatTransportFailureKind::InvalidResponse => {
                ManagedDatUpdateFailureKind::InvalidResponse
            }
        },
        detail: error.detail,
    }
}

fn http_failure(status: u16, retry_after_seconds: Option<u64>) -> ManagedDatUpdateOutcome {
    match status {
        403 => ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::Forbidden,
            detail: "managed DAT source returned HTTP 403".to_string(),
        },
        404 => ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::NotFound,
            detail: "managed DAT source returned HTTP 404".to_string(),
        },
        429 => ManagedDatUpdateOutcome::RateLimited {
            retry_after_seconds,
        },
        _ => ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::HttpStatus,
            detail: format!("managed DAT source returned HTTP {status}"),
        },
    }
}

fn storage_failure(error: ArchiveFsError) -> ManagedDatUpdateOutcome {
    ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::Storage,
        detail: error.to_string(),
    }
}

fn is_git_commit_sha(value: &str) -> bool {
    (40..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// How long an automatic source rests after a check before it is checked
/// again.
pub const AUTOMATIC_UPDATE_INTERVAL_SECONDS: u64 = 7 * 24 * 60 * 60;

/// Whether `descriptor` is due an automatic check at `now`: it is set to
/// update automatically, EmuWiz can fetch it, and it was never installed or
/// last checked or retrieved at least [`AUTOMATIC_UPDATE_INTERVAL_SECONDS`]
/// ago.
pub fn automatic_update_due(
    descriptor: &ManagedDatSourceDescriptor,
    state: Option<&ManagedDatState>,
    now_unix_seconds: u64,
) -> bool {
    if descriptor.update_policy() != ManagedDatUpdatePolicy::Automatic
        || !ManagedDatUpdatePolicy::automatic_possible(descriptor.source_id().provider)
    {
        return false;
    }
    let Some(state) = state else {
        return true;
    };
    let last = state
        .last_checked_at_unix_seconds
        .max(state.retrieved_at_unix_seconds)
        .unwrap_or(0);
    now_unix_seconds.saturating_sub(last) >= AUTOMATIC_UPDATE_INTERVAL_SECONDS
}

/// Checks every due automatic source and updates the ones with a newer
/// revision (or not installed yet), each through [`check_managed_dat_update`]
/// and [`update_managed_dat`]: the same verified, content-addressed download
/// that keeps the previous snapshot for rollback. Sources that are not due,
/// manual, disabled or local-import only are left alone (their state is not
/// even read). Each source has its own result: one that fails (an unreadable
/// state file, say) never discards what the others already installed.
pub fn run_due_automatic_updates(
    sources: &crate::dat::managed_sources::ManagedDatSources,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<Vec<(ManagedDatSourceId, Result<ManagedDatUpdateOutcome>)>> {
    let mut outcomes = Vec::new();
    for descriptor in sources.descriptors()? {
        if descriptor.update_policy() != ManagedDatUpdatePolicy::Automatic
            || !ManagedDatUpdatePolicy::automatic_possible(descriptor.source_id().provider)
        {
            continue;
        }
        let outcome = (|| {
            let state = load_optional_managed_dat_state(&options.managed_root, &descriptor)?;
            if !automatic_update_due(&descriptor, state.as_ref(), options.now_unix_seconds) {
                return Ok(None);
            }
            check_then_update(&descriptor, state, options, transport).map(Some)
        })();
        if let Some(outcome) = outcome.transpose() {
            outcomes.push((descriptor.source_id().clone(), outcome));
        }
    }
    Ok(outcomes)
}

/// Not installed: install it. Installed: check, and update only when a newer
/// revision exists. The same verified, rollback-preserving path every
/// update uses.
fn check_then_update(
    descriptor: &ManagedDatSourceDescriptor,
    state: Option<ManagedDatState>,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
) -> Result<ManagedDatUpdateOutcome> {
    match state {
        None => update_managed_dat(descriptor, options, transport),
        Some(_) => match check_managed_dat_update(descriptor, options, transport)? {
            ManagedDatUpdateOutcome::UpdateAvailable { .. } => {
                update_managed_dat(descriptor, options, transport)
            }
            other => Ok(other),
        },
    }
}

/// The person's "Update All": every configured source EmuWiz can fetch
/// (automatic or manual policy; disabled and import-only sources are left
/// alone), checked and updated now, whatever its weekly schedule says.
/// `only` limits the run to one source (a per-source Retry). Each source has
/// its own result: a failing source (an unavailable download link, say)
/// never stops the others, and a failure never touches the installed copy.
pub fn update_all_managed_dats(
    sources: &crate::dat::managed_sources::ManagedDatSources,
    options: &ManagedDatUpdateOptions,
    transport: &dyn ManagedDatTransport,
    only: Option<&ManagedDatSourceId>,
) -> Result<Vec<(ManagedDatSourceId, Result<ManagedDatUpdateOutcome>)>> {
    let mut outcomes = Vec::new();
    for descriptor in sources.descriptors()? {
        if descriptor.update_policy() == ManagedDatUpdatePolicy::Disabled
            || !ManagedDatUpdatePolicy::automatic_possible(descriptor.source_id().provider)
            || only.is_some_and(|id| id != descriptor.source_id())
        {
            continue;
        }
        let outcome = load_optional_managed_dat_state(&options.managed_root, &descriptor)
            .and_then(|state| check_then_update(&descriptor, state, options, transport));
        outcomes.push((descriptor.source_id().clone(), outcome));
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    use crate::dat::limits::DatLimits;
    use crate::dat::parsers::parse_dat_file;
    use crate::dat::sources::{DatSourceEntry, DatSourceKind, DatSourceRegistry};

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn descriptor() -> ManagedDatSourceDescriptor {
        ManagedDatSourceDescriptor::mame_software_list("gamecom")
            .unwrap()
            .with_update_policy(ManagedDatUpdatePolicy::Manual)
    }

    fn state() -> ManagedDatState {
        ManagedDatState::new(&descriptor(), ManagedDatSnapshot::new(SHA_A).unwrap()).unwrap()
    }

    fn write_current_object(root: &Path, state: &ManagedDatState) -> PathBuf {
        let path = root
            .join(state.source_id.storage_relative_path())
            .join(OBJECTS_DIRECTORY)
            .join(&state.current_snapshot.sha256);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"<softwarelist name="gamecom" description="Game.com">
<software name="test"><description>Test</description><year>1997</year><publisher>Test</publisher>
<part name="cart" interface="cart"><dataarea name="rom" size="1"><rom name="test.bin" size="1" crc="00000000"/></dataarea></part>
</software></softwarelist>"#,
        )
        .unwrap();
        path
    }

    const REV_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const REV_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const REV_C: &str = "cccccccccccccccccccccccccccccccccccccccc";

    #[derive(Clone)]
    struct FakeReply {
        status: u16,
        body: Vec<u8>,
        content_length: Option<u64>,
        downloaded_bytes: Option<u64>,
        etag: Option<String>,
        last_modified: Option<String>,
        retry_after_seconds: Option<u64>,
    }

    impl FakeReply {
        fn ok(body: impl Into<Vec<u8>>) -> Self {
            let body = body.into();
            Self {
                status: 200,
                content_length: Some(body.len() as u64),
                downloaded_bytes: None,
                body,
                etag: None,
                last_modified: None,
                retry_after_seconds: None,
            }
        }

        fn status(status: u16) -> Self {
            Self {
                status,
                body: Vec::new(),
                content_length: Some(0),
                downloaded_bytes: Some(0),
                etag: None,
                last_modified: None,
                retry_after_seconds: None,
            }
        }
    }

    struct FakeTransport {
        replies: RefCell<Vec<std::result::Result<FakeReply, ManagedDatTransportError>>>,
        calls: RefCell<Vec<ManagedDatHttpRequest>>,
    }

    impl FakeTransport {
        fn new(replies: Vec<std::result::Result<FakeReply, ManagedDatTransportError>>) -> Self {
            Self {
                replies: RefCell::new(replies),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl ManagedDatTransport for FakeTransport {
        fn get(
            &self,
            request: &ManagedDatHttpRequest,
            maximum_bytes: u64,
            destination: &mut dyn Write,
        ) -> std::result::Result<ManagedDatHttpResponse, ManagedDatTransportError> {
            self.calls.borrow_mut().push(request.clone());
            let reply = self.replies.borrow_mut().remove(0)?;
            if (200..300).contains(&reply.status) && reply.body.len() as u64 > maximum_bytes {
                return Err(ManagedDatTransportError::new(
                    ManagedDatTransportFailureKind::InvalidResponse,
                    "mock body too large",
                ));
            }
            if (200..300).contains(&reply.status) {
                destination.write_all(&reply.body).map_err(|error| {
                    ManagedDatTransportError::new(
                        ManagedDatTransportFailureKind::Destination,
                        error.to_string(),
                    )
                })?;
            }
            Ok(ManagedDatHttpResponse {
                status: reply.status,
                content_length: reply.content_length,
                etag: reply.etag,
                last_modified: reply.last_modified,
                retry_after_seconds: reply.retry_after_seconds,
                downloaded_bytes: reply.downloaded_bytes.unwrap_or(reply.body.len() as u64),
            })
        }
    }

    fn revision(sha: &str) -> FakeReply {
        FakeReply::ok(format!(r#"{{"sha":"{sha}"}}"#))
    }

    fn mame_xml(name: &str, game: &str) -> Vec<u8> {
        format!(
            r#"<softwarelist name="{name}" description="Test"><software name="{game}"><description>Test</description><year>1997</year><publisher>Test</publisher><part name="cart" interface="cart"><dataarea name="rom" size="1"><rom name="{game}.bin" size="1" crc="00000000"/></dataarea></part></software></softwarelist>"#
        )
        .into_bytes()
    }

    fn update_options(root: PathBuf) -> ManagedDatUpdateOptions {
        ManagedDatUpdateOptions::new(root, 1_700_000_000)
    }

    fn install(root: PathBuf, revision_sha: &str, body: Vec<u8>) -> ManagedDatState {
        let transport =
            FakeTransport::new(vec![Ok(revision(revision_sha)), Ok(FakeReply::ok(body))]);
        let outcome =
            update_managed_dat(&descriptor(), &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(outcome, ManagedDatUpdateOutcome::Updated { .. }));
        load_managed_dat_state(&root, &descriptor()).unwrap()
    }

    // -----------------------------------------------------------------
    // Redump BIOS provider
    // -----------------------------------------------------------------

    fn redump_descriptor(system: RedumpBiosSystem) -> ManagedDatSourceDescriptor {
        ManagedDatSourceDescriptor::redump_bios(system)
            .unwrap()
            .with_update_policy(ManagedDatUpdatePolicy::Manual)
    }

    fn redump_header(system: RedumpBiosSystem) -> &'static str {
        match system {
            RedumpBiosSystem::PlayStation => "Sony - PlayStation - BIOS Images",
            RedumpBiosSystem::PlayStation2 => "Sony - PlayStation 2 - BIOS Images",
            RedumpBiosSystem::Xbox => "Microsoft - Xbox - BIOS Images",
        }
    }

    /// A synthetic, self-hashing Redump BIOS DAT body - never a real Redump
    /// hash or a real BIOS dump.
    fn redump_bios_dat(system: RedumpBiosSystem, game: &str, bytes: &[u8]) -> Vec<u8> {
        let crc32 = crate::identity_source::hashing::Crc32::of(bytes);
        let md5 = {
            use md5::{Digest as _, Md5};
            let digest = Md5::digest(bytes);
            digest_hex(digest)
        };
        let sha1 = {
            use sha1::{Digest as _, Sha1};
            let digest = Sha1::digest(bytes);
            digest_hex(digest)
        };
        let header = redump_header(system);
        format!(
            r#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>{header}</name>
        <description>{header}</description>
        <version>20240115</version>
        <author>Redump.info</author>
    </header>
    <game name="{game}">
        <description>{game}</description>
        <rom name="bios.bin" size="{}" crc="{crc32}" md5="{md5}" sha1="{sha1}"/>
    </game>
</datafile>"#,
            bytes.len()
        )
        .into_bytes()
    }

    fn redump_bios_bytes(seed: &str) -> Vec<u8> {
        format!("synthetic managed redump bios bytes - {seed}").into_bytes()
    }

    fn redump_bios_downloads_page(system: RedumpBiosSystem) -> Vec<u8> {
        format!(
            r#"<table><tr><td>{}</td><td><a href="/static/bios/{}.dat">Dat</a></td></tr></table>"#,
            system.downloads_page_label(),
            system.slug()
        )
        .into_bytes()
    }

    fn redump_downloads_page_with_rows(rows: &[(&str, &str)]) -> String {
        let rows = rows
            .iter()
            .map(|(system, href)| {
                format!(r#"<tr><td>{system}</td><td><a href="{href}">Dat</a></td></tr>"#)
            })
            .collect::<String>();
        format!("<table>{rows}</table>")
    }

    fn redump_bios_transport(system: RedumpBiosSystem, dat_reply: FakeReply) -> FakeTransport {
        FakeTransport::new(vec![
            Ok(FakeReply::ok(redump_bios_downloads_page(system))),
            Ok(dat_reply),
        ])
    }

    /// A two-request Redump BIOS update: the fixed downloads page resolves
    /// the current versioned static DAT URL before the DAT is downloaded.
    fn install_redump(
        system: RedumpBiosSystem,
        root: PathBuf,
        body: Vec<u8>,
    ) -> ManagedDatUpdateOutcome {
        let transport = redump_bios_transport(system, FakeReply::ok(body));
        update_redump_dat(system, root, &transport)
    }

    fn update_redump_dat(
        system: RedumpBiosSystem,
        root: PathBuf,
        transport: &FakeTransport,
    ) -> ManagedDatUpdateOutcome {
        update_managed_dat(&redump_descriptor(system), &update_options(root), transport).unwrap()
    }

    #[test]
    fn typed_descriptor_builds_the_correct_internal_provider_for_all_three_systems() {
        for (system, slug, label) in [
            (
                RedumpBiosSystem::PlayStation,
                "playstation",
                "Sony - PlayStation - BIOS Images",
            ),
            (
                RedumpBiosSystem::PlayStation2,
                "playstation2",
                "Sony - PlayStation 2 - BIOS Images",
            ),
            (
                RedumpBiosSystem::Xbox,
                "xbox",
                "Microsoft - Xbox - BIOS Images",
            ),
        ] {
            let descriptor = ManagedDatSourceDescriptor::redump_bios(system).unwrap();
            assert_eq!(
                descriptor.source_id().provider,
                ManagedDatProvider::RedumpBios
            );
            assert_eq!(descriptor.source_id().source_key, slug);
            assert_eq!(descriptor.expected_ecosystem(), DatEcosystem::Redump);
            assert_eq!(descriptor.redump_bios_system(), Some(system));
            assert_eq!(
                descriptor.source_id().to_string(),
                format!("redump-bios/{slug}")
            );
            assert_eq!(system.firmware_system().redump_dataset_label(), label);
            descriptor.validate().unwrap();
        }
    }

    #[test]
    fn redump_downloads_page_resolves_exactly_one_static_bios_dat_per_supported_system() {
        for (system, page_label, expected_url) in [
            (
                RedumpBiosSystem::PlayStation,
                "Sony PlayStation",
                "https://redump.info/static/bios/ps1-current.dat",
            ),
            (
                RedumpBiosSystem::PlayStation2,
                "Sony PlayStation 2",
                "https://redump.info/static/bios/ps2-current.dat",
            ),
            (
                RedumpBiosSystem::Xbox,
                "Microsoft Xbox",
                "https://redump.info/static/bios/xbox-current.dat",
            ),
        ] {
            let page = redump_downloads_page_with_rows(&[(page_label, expected_url)]);
            assert_eq!(
                resolve_redump_bios_download_link(system, &page).unwrap(),
                expected_url
            );
        }
    }

    #[test]
    fn redump_bios_resolution_ignores_the_same_systems_ordinary_game_dat_link() {
        let page = redump_downloads_page_with_rows(&[
            ("Sony PlayStation", "/datfile/psx"),
            ("Sony PlayStation", "/static/bios/ps1-current.dat"),
        ]);
        assert_eq!(
            resolve_redump_bios_download_link(RedumpBiosSystem::PlayStation, &page).unwrap(),
            "https://redump.info/static/bios/ps1-current.dat"
        );
    }

    #[test]
    fn redump_bios_downloads_page_does_not_confuse_ps1_with_ps2() {
        let page = redump_downloads_page_with_rows(&[
            ("Sony PlayStation", "/static/bios/ps1-current.dat"),
            ("Sony PlayStation 2", "/static/bios/ps2-current.dat"),
        ]);
        assert_eq!(
            resolve_redump_bios_download_link(RedumpBiosSystem::PlayStation, &page).unwrap(),
            "https://redump.info/static/bios/ps1-current.dat"
        );
        let only_ps2 = redump_downloads_page_with_rows(&[(
            "Sony PlayStation 2",
            "/static/bios/ps2-current.dat",
        )]);
        assert!(
            resolve_redump_bios_download_link(RedumpBiosSystem::PlayStation, &only_ps2).is_err()
        );
    }

    /// Regression (owner's "Xbox Redump BIOS" update failure, 2026-12): Redump
    /// moved BIOS downloads to `/bios/<SLUG>` with the link text "Datfile".
    #[test]
    fn redump_bios_resolves_current_bios_route_with_datfile_text() {
        let page = r#"<h4>BIOS</h4><table><tbody>
            <tr><td>Microsoft Xbox</td><td>2026-06-16</td><td><a href="/bios/XBOX">Datfile</a></td></tr>
            <tr><td>Sony PlayStation</td><td>2026-06-16</td><td><a href="/bios/PSX">Datfile</a></td></tr>
            </tbody></table>
            <table><tr><td>Microsoft Xbox</td><td><a href="/datfile/XBOX">Datfile</a></td></tr></table>"#;
        assert_eq!(
            resolve_redump_bios_download_link(RedumpBiosSystem::Xbox, page).unwrap(),
            "https://redump.info/bios/XBOX"
        );
        for bad in ["/bios/../x", "/bios/XB/OX", "/bios/", "/bios/X%2fY"] {
            let page = redump_downloads_page_with_rows(&[("Microsoft Xbox", bad)]);
            assert!(resolve_redump_bios_download_link(RedumpBiosSystem::Xbox, &page).is_err());
        }
    }

    #[test]
    fn redump_bios_downloads_page_rejects_zero_ambiguous_and_unapproved_candidates() {
        let no_match = redump_downloads_page_with_rows(&[(
            "Microsoft Xbox 360",
            "/static/bios/xbox-360-current.dat",
        )]);
        assert!(resolve_redump_bios_download_link(RedumpBiosSystem::Xbox, &no_match).is_err());

        let multiple = redump_downloads_page_with_rows(&[
            ("Microsoft Xbox", "/static/bios/xbox-first.dat"),
            ("Microsoft Xbox", "/static/bios/xbox-second.dat"),
        ]);
        assert!(resolve_redump_bios_download_link(RedumpBiosSystem::Xbox, &multiple).is_err());

        for href in [
            "https://example.invalid/static/bios/xbox.dat",
            "/static/not-bios/xbox.dat",
            "/static/bios/xbox.zip",
            "/static/bios/%2e%2e%2foutside.dat",
        ] {
            let page = redump_downloads_page_with_rows(&[("Microsoft Xbox", href)]);
            assert!(resolve_redump_bios_download_link(RedumpBiosSystem::Xbox, &page).is_err());
        }
    }

    /// Compile-time proof: the only way to build a Redump BIOS descriptor
    /// is through this closed enum - there is no overload or parameter
    /// that accepts a URL, hostname, or free-text dataset name.
    #[test]
    fn redump_bios_constructor_takes_only_the_closed_system_enum() {
        fn assert_signature(_: fn(RedumpBiosSystem) -> Result<ManagedDatSourceDescriptor>) {}
        assert_signature(ManagedDatSourceDescriptor::redump_bios);
    }

    #[test]
    fn arbitrary_redump_source_key_fails_validation() {
        let bogus = ManagedDatSourceId {
            provider: ManagedDatProvider::RedumpBios,
            source_key: "gamecube-bios".to_string(),
        };
        assert!(bogus.validate().is_err());
    }

    #[test]
    fn manual_and_disabled_policy_persist_for_all_three_systems() {
        for system in [
            RedumpBiosSystem::PlayStation,
            RedumpBiosSystem::PlayStation2,
            RedumpBiosSystem::Xbox,
        ] {
            for policy in [
                ManagedDatUpdatePolicy::Manual,
                ManagedDatUpdatePolicy::Disabled,
            ] {
                let descriptor = ManagedDatSourceDescriptor::redump_bios(system)
                    .unwrap()
                    .with_update_policy(policy);
                assert_eq!(descriptor.update_policy(), policy);
                descriptor.validate().unwrap();
            }
        }
    }

    #[test]
    fn valid_synthetic_dat_is_accepted_for_each_system() {
        for system in [
            RedumpBiosSystem::PlayStation,
            RedumpBiosSystem::PlayStation2,
            RedumpBiosSystem::Xbox,
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(MANAGED_DAT_DIRECTORY);
            let body = redump_bios_dat(system, "BIOS", &redump_bios_bytes("valid"));
            let outcome = install_redump(system, root, body);
            assert!(
                matches!(outcome, ManagedDatUpdateOutcome::Updated { .. }),
                "{system:?}: expected Updated, got {outcome:?}"
            );
        }
    }

    #[test]
    fn ps1_descriptor_rejects_a_ps2_bios_dat_at_update_time() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = redump_bios_dat(
            RedumpBiosSystem::PlayStation2,
            "PS2 BIOS",
            &redump_bios_bytes("cross-system"),
        );
        let outcome = install_redump(RedumpBiosSystem::PlayStation, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
                ..
            }
        ));
    }

    #[test]
    fn arbitrary_redump_game_dat_is_rejected_at_update_time() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = br#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>Sony - PlayStation 2</name>
        <description>Sony - PlayStation 2 Datfile (full game discs)</description>
        <author>Redump.org</author>
    </header>
    <game name="Some Game">
        <rom name="game.bin" size="1" crc="00000000" md5="00000000000000000000000000000000" sha1="0000000000000000000000000000000000000000"/>
    </game>
</datafile>"#
            .to_vec();
        let outcome = install_redump(RedumpBiosSystem::PlayStation2, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
                ..
            }
        ));
    }

    #[test]
    fn missing_hashes_are_rejected_as_authoritative_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let header = redump_header(RedumpBiosSystem::PlayStation2);
        let body = format!(
            r#"<?xml version="1.0"?>
<datafile>
    <header><name>{header}</name><description>{header}</description><author>Redump.org</author></header>
    <game name="incomplete"><rom name="bios.bin" size="4" crc="aabbccdd"/></game>
</datafile>"#
        )
        .into_bytes();
        let outcome = install_redump(RedumpBiosSystem::PlayStation2, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
                ..
            }
        ));
    }

    #[test]
    fn empty_dataset_is_rejected_at_update_time() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let header = redump_header(RedumpBiosSystem::Xbox);
        let body = format!(
            r#"<?xml version="1.0"?>
<datafile><header><name>{header}</name><description>{header}</description><author>Redump.org</author></header></datafile>"#
        )
        .into_bytes();
        let outcome = install_redump(RedumpBiosSystem::Xbox, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
                ..
            }
        ));
    }

    #[test]
    fn malformed_dat_is_rejected_at_update_time() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        // A `<?xml`/`<datafile` prefix commits the sniffer to the Logiqx
        // path (plain unrecognised text is instead accepted as an empty
        // ClrMamePro catalogue - a different, already-covered rejection
        // reason, and the streaming parser tolerates a body simply cut
        // short). A mismatched closing tag is what genuinely trips the
        // streaming XML parser's own `MalformedXml` error path.
        let outcome = install_redump(
            RedumpBiosSystem::PlayStation,
            root,
            b"<?xml version=\"1.0\"?><datafile><header></wrong></datafile>".to_vec(),
        );
        assert!(
            matches!(
                outcome,
                ManagedDatUpdateOutcome::Failed {
                    kind: ManagedDatUpdateFailureKind::Parser,
                    ..
                }
            ),
            "expected Parser failure, got {outcome:?}"
        );
    }

    #[test]
    fn redump_first_install_up_to_date_changed_bytes_and_no_churn_on_header_only_change() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpBiosSystem::PlayStation2;
        let descriptor = redump_descriptor(system);
        let bytes_v1 = redump_bios_bytes("v1");

        // 20: first install.
        let body_v1 = redump_bios_dat(system, "PS2 BIOS v1", &bytes_v1);
        let outcome = install_redump(system, root.clone(), body_v1.clone());
        let (first_sha256, first_upstream) = match outcome {
            ManagedDatUpdateOutcome::Updated {
                sha256,
                upstream_revision,
            } => (sha256, upstream_revision),
            other => panic!("expected Updated, got {other:?}"),
        };
        let state_after_install = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state_after_install.current_snapshot.sha256, first_sha256);
        assert!(state_after_install.previous_snapshot.is_none());
        assert_eq!(state_after_install.parsed_ecosystem, DatEcosystem::Redump);

        // 21: identical bytes -> UpToDate, no state churn.
        let outcome = install_redump(system, root.clone(), body_v1.clone());
        assert!(matches!(outcome, ManagedDatUpdateOutcome::UpToDate { .. }));
        let state_unchanged = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state_unchanged.current_snapshot.sha256, first_sha256);
        assert!(state_unchanged.previous_snapshot.is_none());

        // 24: the recorded state's `upstream_revision` label is mutated to
        // look like a different header version was seen last time (as if a
        // prior check had observed a header/version change), but the
        // actual downloaded bytes handed to this update are byte-for-byte
        // identical to what is already current. The content digest, not
        // the stale label, must still decide - this must not churn a new
        // object/snapshot, proving the digest is genuinely authoritative
        // rather than the header text.
        let mut mutated_label_state = load_managed_dat_state(&root, &descriptor).unwrap();
        mutated_label_state.upstream_revision = Some("99999999".to_string());
        save_managed_dat_state(&root, &mutated_label_state).unwrap();
        let outcome = install_redump(system, root.clone(), body_v1.clone());
        assert!(
            matches!(outcome, ManagedDatUpdateOutcome::UpToDate { .. }),
            "identical downloaded bytes must never churn a snapshot, regardless of the \
             previously recorded header/version label"
        );
        let state_still_unchanged = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state_still_unchanged.current_snapshot.sha256, first_sha256);
        assert!(state_still_unchanged.previous_snapshot.is_none());

        // 22 + 23: genuinely different bytes -> promotes current, retains
        // the old current as previous.
        let bytes_v2 = redump_bios_bytes("v2 - genuinely different content");
        let body_v2 = redump_bios_dat(system, "PS2 BIOS v2", &bytes_v2);
        let outcome = install_redump(system, root.clone(), body_v2);
        let second_sha256 = match outcome {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };
        assert_ne!(second_sha256, first_sha256);
        let state_after_v2 = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state_after_v2.current_snapshot.sha256, second_sha256);
        assert_eq!(
            state_after_v2.previous_snapshot.as_ref().unwrap().sha256,
            first_sha256
        );
        assert_eq!(
            first_upstream, "20240115",
            "the recorded upstream revision is the DAT's own parsed header version"
        );
    }

    #[test]
    fn redump_403_404_429_and_offline_are_structured_and_do_not_create_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpBiosSystem::Xbox;
        let descriptor = redump_descriptor(system);

        for (reply, expected) in [
            (
                FakeReply::status(403),
                ManagedDatUpdateFailureKind::Forbidden,
            ),
            (
                FakeReply::status(404),
                ManagedDatUpdateFailureKind::NotFound,
            ),
        ] {
            let transport = redump_bios_transport(system, reply);
            let outcome =
                update_managed_dat(&descriptor, &update_options(root.clone()), &transport).unwrap();
            assert!(matches!(
                outcome,
                ManagedDatUpdateOutcome::Failed { kind, .. } if kind == expected
            ));
            assert!(
                load_optional_managed_dat_state(&root, &descriptor)
                    .unwrap()
                    .is_none()
            );
        }

        let mut rate_limited = FakeReply::status(429);
        rate_limited.retry_after_seconds = Some(120);
        let transport = redump_bios_transport(system, rate_limited);
        let outcome =
            update_managed_dat(&descriptor, &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::RateLimited {
                retry_after_seconds: Some(120)
            }
        ));

        // Offline: zero transport calls, regardless of provider.
        let transport = FakeTransport::new(Vec::new());
        let mut options = update_options(root.clone());
        options.offline = true;
        let outcome = update_managed_dat(&descriptor, &options, &transport).unwrap();
        assert!(matches!(outcome, ManagedDatUpdateOutcome::Offline));
        assert!(transport.calls.borrow().is_empty());
        assert!(
            load_optional_managed_dat_state(&root, &descriptor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn redump_validation_failure_preserves_the_existing_current_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpBiosSystem::PlayStation;
        let descriptor = redump_descriptor(system);
        let good_bytes = redump_bios_bytes("known-good");
        let good_body = redump_bios_dat(system, "PS1 BIOS", &good_bytes);
        let outcome = install_redump(system, root.clone(), good_body);
        let good_sha256 = match outcome {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };

        // A wrong-dataset DAT must never replace the known-good current
        // snapshot, even though it is bytewise well-formed XML.
        let bad_body = redump_bios_dat(RedumpBiosSystem::Xbox, "Xbox BIOS", b"unrelated bytes");
        let transport = redump_bios_transport(system, FakeReply::ok(bad_body));
        let outcome =
            update_managed_dat(&descriptor, &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
                ..
            }
        ));
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state.current_snapshot.sha256, good_sha256);
    }

    #[test]
    fn redump_bios_resolution_failure_preserves_the_existing_current_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpBiosSystem::PlayStation;
        let descriptor = redump_descriptor(system);
        let good_body = redump_bios_dat(system, "PS1 BIOS", &redump_bios_bytes("known-good"));
        let good_sha256 = match install_redump(system, root.clone(), good_body) {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };

        let page = redump_downloads_page_with_rows(&[(
            "Sony PlayStation 2",
            "/static/bios/ps2-current.dat",
        )]);
        let transport = FakeTransport::new(vec![Ok(FakeReply::ok(page))]);
        let outcome =
            update_managed_dat(&descriptor, &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::InvalidResponse,
                ..
            }
        ));
        assert_eq!(transport.calls.borrow().len(), 1);
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state.current_snapshot.sha256, good_sha256);
    }

    // -----------------------------------------------------------------
    // Redump game/disc DAT provider
    // -----------------------------------------------------------------

    fn redump_games_descriptor(system: RedumpGameSystem) -> ManagedDatSourceDescriptor {
        ManagedDatSourceDescriptor::redump_games(system)
            .unwrap()
            .with_update_policy(ManagedDatUpdatePolicy::Manual)
    }

    fn redump_game_header(system: RedumpGameSystem) -> &'static str {
        system.dataset_label()
    }

    /// A synthetic, self-hashing Redump ordinary game DAT body - deliberate
    /// never real Redump content, and deliberately carries no "bios"
    /// wording anywhere.
    fn redump_game_dat(system: RedumpGameSystem, game: &str, bytes: &[u8]) -> Vec<u8> {
        let crc32 = crate::identity_source::hashing::Crc32::of(bytes);
        let md5 = {
            use md5::{Digest as _, Md5};
            digest_hex(Md5::digest(bytes))
        };
        let sha1 = {
            use sha1::{Digest as _, Sha1};
            digest_hex(Sha1::digest(bytes))
        };
        let header = redump_game_header(system).replace('&', "&amp;");
        format!(
            r#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>{header}</name>
        <description>{header} Datfile</description>
        <version>20240115</version>
        <author>Redump.org</author>
    </header>
    <game name="{game}">
        <description>{game}</description>
        <rom name="track.bin" size="{}" crc="{crc32}" md5="{md5}" sha1="{sha1}"/>
    </game>
</datafile>"#,
            bytes.len()
        )
        .into_bytes()
    }

    fn redump_game_bytes(seed: &str) -> Vec<u8> {
        format!("synthetic managed redump game bytes - {seed}").into_bytes()
    }

    /// Wraps `entries` in an in-memory ZIP - mirrors exactly what a
    /// ZIP-wrapped Redump datfile download would deliver as its body.
    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Cursor;
        use std::io::Write as _;
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn install_redump_games(
        system: RedumpGameSystem,
        root: PathBuf,
        body: Vec<u8>,
    ) -> ManagedDatUpdateOutcome {
        let transport = FakeTransport::new(vec![Ok(FakeReply::ok(body))]);
        update_managed_dat(
            &redump_games_descriptor(system),
            &update_options(root),
            &transport,
        )
        .unwrap()
    }

    #[test]
    fn typed_game_descriptor_uses_the_reviewed_url_table() {
        for (system, slug, expected_url) in
            REDUMP_GAME_SYSTEM_DEFINITIONS.iter().map(|definition| {
                (
                    definition.system,
                    definition.source_key,
                    format!("https://redump.info/datfile/{}", definition.url_slug),
                )
            })
        {
            let descriptor = ManagedDatSourceDescriptor::redump_games(system).unwrap();
            assert_eq!(
                descriptor.source_id().provider,
                ManagedDatProvider::RedumpGames
            );
            assert_eq!(descriptor.source_id().source_key, slug);
            assert_eq!(descriptor.expected_ecosystem(), DatEcosystem::Redump);
            assert_eq!(descriptor.redump_games_system(), Some(system));
            assert_eq!(descriptor.redump_bios_system(), None);
            assert_eq!(
                descriptor.source_id().to_string(),
                format!("redump-games/{slug}")
            );
            assert_eq!(system.fixed_url(), expected_url);
            descriptor.validate().unwrap();
        }
    }

    #[test]
    fn canonical_platform_support_is_explicit_and_fail_closed() {
        for definition in REDUMP_GAME_SYSTEM_DEFINITIONS {
            let support = redump_managed_support(Some(definition.platform));
            match definition.system.acquisition_mode() {
                RedumpAcquisitionMode::RemoteManaged => assert_eq!(
                    support,
                    RedumpManagedSupport::SupportedManaged(definition.system)
                ),
                _ => assert_eq!(support, RedumpManagedSupport::UnsupportedAcquisition),
            }
        }
        assert_eq!(
            redump_managed_support(Some(IdentityPlatform::GameBoy)),
            RedumpManagedSupport::NotRedumpAuthority
        );
        assert_eq!(
            redump_managed_support(Some(IdentityPlatform::Other)),
            RedumpManagedSupport::UnknownPlatform
        );
        assert_eq!(
            redump_managed_support(None),
            RedumpManagedSupport::UnknownPlatform
        );
    }

    #[test]
    fn canonical_aliases_are_normalised_before_redump_mapping() {
        for (alias, expected) in [
            ("psx", IdentityPlatform::PlayStation),
            ("PlayStation 3", IdentityPlatform::PlayStation3),
            ("sega dreamcast", IdentityPlatform::Dreamcast),
            ("GC", IdentityPlatform::GameCube),
            ("TurboGrafx-CD", IdentityPlatform::PcEngineCd),
        ] {
            let actual =
                redump_managed_support(Some(IdentityPlatform::from_catalogue(Some(alias))));
            match redump_managed_support(Some(expected)) {
                RedumpManagedSupport::SupportedManaged(system) => {
                    assert_eq!(actual, RedumpManagedSupport::SupportedManaged(system))
                }
                RedumpManagedSupport::UnsupportedAcquisition => {
                    assert_eq!(actual, RedumpManagedSupport::UnsupportedAcquisition)
                }
                other => panic!("unexpected expected-platform support: {other:?}"),
            }
        }
    }

    #[test]
    fn mapped_systems_retain_stable_keys_but_unverified_endpoints_cannot_update() {
        assert_eq!(RedumpGameSystem::PlayStation.source_key(), "playstation");
        assert_eq!(RedumpGameSystem::PlayStation2.source_key(), "playstation2");
        assert_eq!(RedumpGameSystem::Xbox.source_key(), "xbox");
        assert_eq!(
            RedumpGameSystem::Dreamcast.acquisition_mode(),
            RedumpAcquisitionMode::UnavailableOrUnverified
        );
        let root = tempfile::tempdir().unwrap().path().to_path_buf();
        let transport = FakeTransport::new(Vec::new());
        let outcome = check_managed_dat_update(
            &redump_games_descriptor(RedumpGameSystem::Dreamcast),
            &update_options(root),
            &transport,
        )
        .unwrap();
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
                ..
            }
        ));
    }

    #[test]
    fn redump_bios_uses_the_fixed_downloads_page_and_game_urls_remain_typed() {
        assert_eq!(REDUMP_DOWNLOADS_URL, "https://redump.info/downloads");
        validate_managed_dat_http_url(REDUMP_DOWNLOADS_URL).unwrap();
        for (system, expected_label) in [
            (RedumpBiosSystem::PlayStation, "Sony PlayStation"),
            (RedumpBiosSystem::PlayStation2, "Sony PlayStation 2"),
            (RedumpBiosSystem::Xbox, "Microsoft Xbox"),
        ] {
            assert_eq!(system.downloads_page_label(), expected_label);
            ManagedDatSourceDescriptor::redump_bios(system)
                .unwrap()
                .validate()
                .unwrap();
        }
        for (system, expected) in [
            (
                RedumpGameSystem::PlayStation,
                "https://redump.info/datfile/psx",
            ),
            (
                RedumpGameSystem::PlayStation2,
                "https://redump.info/datfile/ps2",
            ),
            (RedumpGameSystem::Xbox, "https://redump.info/datfile/xbox"),
        ] {
            assert_eq!(system.fixed_url(), expected);
            // Redump disallows automatic /datfile/ fetches: the live
            // transport must refuse every configured game-list URL.
            assert!(validate_managed_dat_http_url(system.fixed_url()).is_err());
            assert!(!redump_games_automatic_download_permitted(system));
        }
        assert!(validate_managed_dat_http_url("https://redump.org/datfile/psx").is_err());
    }

    /// A transport that claims to reach the internet but fails the test if
    /// it is ever asked for anything.
    struct LiveButMustNotBeCalled;

    impl ManagedDatTransport for LiveButMustNotBeCalled {
        fn get(
            &self,
            request: &ManagedDatHttpRequest,
            _maximum_bytes: u64,
            _destination: &mut dyn Write,
        ) -> std::result::Result<ManagedDatHttpResponse, ManagedDatTransportError> {
            panic!(
                "a Redump game list must never be fetched automatically: {}",
                request.url
            );
        }

        fn reaches_the_internet(&self) -> bool {
            true
        }
    }

    /// Redump disallows automatic /datfile/ fetches: whatever is configured
    /// (manually, by Update All or by the weekly run), no request is made and
    /// the result is the guided "download in a browser, then import" state.
    #[test]
    fn no_redump_game_list_is_ever_fetched_automatically() {
        for definition in REDUMP_GAME_SYSTEM_DEFINITIONS {
            assert!(
                definition.system.fixed_url().contains("/datfile/"),
                "{:?}",
                definition.system
            );
            assert!(validate_managed_dat_http_url(definition.system.fixed_url()).is_err());
            let root = tempfile::tempdir().unwrap().path().to_path_buf();
            let outcome = check_managed_dat_update(
                &redump_games_descriptor(definition.system),
                &update_options(root),
                &LiveButMustNotBeCalled,
            )
            .unwrap();
            assert!(
                matches!(
                    outcome,
                    ManagedDatUpdateOutcome::Failed {
                        kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
                        ..
                    }
                ),
                "{:?}: {outcome:?}",
                definition.system
            );
        }
    }

    /// Compile-time proof: the only way to build a Redump game-DAT
    /// descriptor is through this closed enum.
    #[test]
    fn redump_games_constructor_takes_only_the_closed_system_enum() {
        fn assert_signature(_: fn(RedumpGameSystem) -> Result<ManagedDatSourceDescriptor>) {}
        assert_signature(ManagedDatSourceDescriptor::redump_games);
    }

    #[test]
    fn arbitrary_redump_games_source_key_fails_validation() {
        let bogus = ManagedDatSourceId {
            provider: ManagedDatProvider::RedumpGames,
            source_key: "not-a-redump-system".to_string(),
        };
        assert!(
            bogus.validate().is_err(),
            "an unreviewed system must never validate as a game-DAT source key"
        );
    }

    #[test]
    fn manual_and_disabled_policy_persist_for_all_reviewed_game_systems() {
        for definition in REDUMP_GAME_SYSTEM_DEFINITIONS {
            let system = definition.system;
            for policy in [
                ManagedDatUpdatePolicy::Manual,
                ManagedDatUpdatePolicy::Disabled,
            ] {
                let descriptor = ManagedDatSourceDescriptor::redump_games(system)
                    .unwrap()
                    .with_update_policy(policy);
                assert_eq!(descriptor.update_policy(), policy);
                descriptor.validate().unwrap();
            }
        }
    }

    #[test]
    fn valid_raw_xml_dat_is_accepted_for_each_reviewed_system() {
        for definition in REDUMP_GAME_SYSTEM_DEFINITIONS {
            let system = definition.system;
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(MANAGED_DAT_DIRECTORY);
            let body = redump_game_dat(system, "Some Game (USA)", &redump_game_bytes("raw"));
            let outcome = install_redump_games(system, root, body);
            match system.acquisition_mode() {
                RedumpAcquisitionMode::RemoteManaged => assert!(
                    matches!(outcome, ManagedDatUpdateOutcome::Updated { .. }),
                    "{system:?}: expected Updated, got {outcome:?}"
                ),
                _ => assert!(
                    matches!(
                        outcome,
                        ManagedDatUpdateOutcome::Failed {
                            kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
                            ..
                        }
                    ),
                    "{system:?}: expected unsupported acquisition, got {outcome:?}"
                ),
            }
        }
    }

    #[test]
    fn valid_zip_wrapped_dat_is_safely_unwrapped_and_the_content_hash_is_of_the_xml_not_the_zip() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::PlayStation2;
        let xml = redump_game_dat(system, "Zipped Game (Europe)", &redump_game_bytes("zip"));
        let zip_body = build_zip(&[("ps2.dat", &xml)]);
        assert_ne!(
            zip_body, xml,
            "the test must genuinely exercise the ZIP path"
        );

        let outcome = install_redump_games(system, root.clone(), zip_body);
        let sha256 = match outcome {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };
        let expected_dir = tempfile::tempdir().unwrap();
        let expected_path = expected_dir.path().join("expected.dat");
        fs::write(&expected_path, &xml).unwrap();
        let expected_sha256 = sha256_file(&expected_path).unwrap();
        assert_eq!(
            sha256, expected_sha256,
            "the published content hash must be over the unwrapped XML bytes, not the ZIP bytes"
        );

        let descriptor = redump_games_descriptor(system);
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        let parsed = parse_dat_file(
            resolve_current_managed_dat_source(&root, &state)
                .unwrap()
                .path(),
            DatLimits::default(),
        )
        .unwrap();
        assert_eq!(parsed.dat.games.len(), 1);
        assert_eq!(parsed.dat.games[0].name, "Zipped Game (Europe)");
    }

    #[test]
    fn raw_xml_and_zip_wrapped_identical_content_hash_identically() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::Xbox;
        let xml = redump_game_dat(system, "Same Game", &redump_game_bytes("same"));

        let raw_outcome = install_redump_games(system, root.clone(), xml.clone());
        let raw_sha256 = match raw_outcome {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };

        // The very next check with the ZIP-wrapped equivalent of the exact
        // same bytes must be UpToDate, never a new snapshot - proving the
        // format wrapper never affects the content-addressed identity.
        let zip_body = build_zip(&[("xbox.dat", &xml)]);
        let outcome = install_redump_games(system, root.clone(), zip_body);
        assert!(
            matches!(outcome, ManagedDatUpdateOutcome::UpToDate { .. }),
            "expected UpToDate (same content, different wrapper), got {outcome:?}"
        );
        let descriptor = redump_games_descriptor(system);
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state.current_snapshot.sha256, raw_sha256);
        assert!(state.previous_snapshot.is_none());
    }

    #[test]
    fn a_bios_dataset_is_rejected_by_the_games_provider() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::PlayStation2;
        // Genuinely a BIOS dataset - the games provider must never accept
        // this, even though it is otherwise well-formed Redump XML for the
        // same system (task requirement: "must not be a BIOS dataset").
        let body = redump_bios_dat(
            RedumpBiosSystem::PlayStation2,
            "PS2 BIOS",
            &redump_bios_bytes("cross-provider"),
        );
        let outcome = install_redump_games(system, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
                ..
            }
        ));
    }

    #[test]
    fn wrong_system_game_dataset_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = redump_game_dat(
            RedumpGameSystem::PlayStation2,
            "PS2 Game",
            &redump_game_bytes("cross-system"),
        );
        let outcome = install_redump_games(RedumpGameSystem::PlayStation, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
                ..
            }
        ));
    }

    #[test]
    fn empty_game_list_is_rejected_at_update_time() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::Xbox;
        let header = redump_game_header(system);
        let body = format!(
            r#"<?xml version="1.0"?>
<datafile><header><name>{header}</name><description>{header} Datfile</description><author>Redump.org</author></header></datafile>"#
        )
        .into_bytes();
        let outcome = install_redump_games(system, root, body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::EmptyCatalogue,
                ..
            }
        ));
    }

    #[test]
    fn html_error_page_fails_closed_never_installs_and_never_panics() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = b"<!DOCTYPE html><html><body>Please log in</body></html>".to_vec();
        let descriptor = redump_games_descriptor(RedumpGameSystem::PlayStation);
        let outcome = install_redump_games(RedumpGameSystem::PlayStation, root.clone(), body);
        // An HTML/login page is not valid XML and identifies no ecosystem -
        // it is sniffed as an empty generic DAT rather than tripping a hard
        // XML syntax error, so the exact failure kind is either `Parser` or
        // a downstream content-validation rejection (`WrongEcosystem`,
        // `EmptyCatalogue`); what matters is that it is always a structured
        // `Failed`, never `Updated`, and never a panic.
        assert!(
            matches!(
                outcome,
                ManagedDatUpdateOutcome::Failed {
                    kind: ManagedDatUpdateFailureKind::Parser
                        | ManagedDatUpdateFailureKind::WrongEcosystem
                        | ManagedDatUpdateFailureKind::EmptyCatalogue,
                    ..
                }
            ),
            "expected a structured fail-closed outcome, got {outcome:?}"
        );
        assert!(
            load_optional_managed_dat_state(&root, &descriptor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn malformed_zip_bytes_fail_closed_without_installing_anything() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        // Begins with the ZIP local-file-header signature but is otherwise
        // garbage - must never panic or silently accept partial content.
        let mut body = b"PK\x03\x04".to_vec();
        body.extend_from_slice(&[0u8; 64]);
        let outcome = install_redump_games(RedumpGameSystem::PlayStation, root.clone(), body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::InvalidResponse,
                ..
            }
        ));
        assert!(
            load_optional_managed_dat_state(
                &root,
                &redump_games_descriptor(RedumpGameSystem::PlayStation)
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn a_zip_with_more_than_one_member_is_refused_rather_than_guessed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::PlayStation;
        let xml = redump_game_dat(system, "Ambiguous", &redump_game_bytes("ambiguous"));
        let zip_body = build_zip(&[("psx.dat", &xml), ("readme.txt", b"extra file")]);
        let outcome = install_redump_games(system, root, zip_body);
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::InvalidResponse,
                ..
            }
        ));
    }

    #[test]
    fn game_dat_no_churn_on_header_only_change_with_identical_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::PlayStation;
        let descriptor = redump_games_descriptor(system);
        let bytes_v1 = redump_game_bytes("v1");
        let body_v1 = redump_game_dat(system, "Game v1", &bytes_v1);

        let outcome = install_redump_games(system, root.clone(), body_v1.clone());
        let first_sha256 = match outcome {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };

        let mut mutated_label_state = load_managed_dat_state(&root, &descriptor).unwrap();
        mutated_label_state.upstream_revision = Some("stale-label".to_string());
        save_managed_dat_state(&root, &mutated_label_state).unwrap();

        let outcome = install_redump_games(system, root.clone(), body_v1);
        assert!(
            matches!(outcome, ManagedDatUpdateOutcome::UpToDate { .. }),
            "identical downloaded bytes must never churn a snapshot"
        );
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state.current_snapshot.sha256, first_sha256);
        assert!(state.previous_snapshot.is_none());
    }

    #[test]
    fn game_dat_changed_bytes_promote_current_and_retain_previous() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::PlayStation;
        let descriptor = redump_games_descriptor(system);

        let body_v1 = redump_game_dat(system, "Game v1", &redump_game_bytes("v1"));
        let first_sha256 = match install_redump_games(system, root.clone(), body_v1) {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };

        let body_v2 = redump_game_dat(system, "Game v2", &redump_game_bytes("v2 different"));
        let second_sha256 = match install_redump_games(system, root.clone(), body_v2) {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };
        assert_ne!(first_sha256, second_sha256);
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state.current_snapshot.sha256, second_sha256);
        assert_eq!(
            state.previous_snapshot.as_ref().unwrap().sha256,
            first_sha256
        );
    }

    // -----------------------------------------------------------------
    // Local rollback to the previous snapshot
    // -----------------------------------------------------------------

    #[test]
    fn an_update_captures_the_demoted_snapshots_own_revision_and_timestamp() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let first = install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        assert!(first.previous_upstream_revision.is_none());

        let second = install(root.clone(), REV_B, mame_xml("gamecom", "second"));
        assert_eq!(second.upstream_revision.as_deref(), Some(REV_B));
        assert_eq!(second.previous_upstream_revision.as_deref(), Some(REV_A));
        assert_eq!(
            second.previous_retrieved_at_unix_seconds,
            first.retrieved_at_unix_seconds
        );
        assert_eq!(second.previous_validation_summary, first.validation_summary);
    }

    #[test]
    fn rollback_swaps_current_and_previous_with_their_own_provenance() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        let before = install(root.clone(), REV_B, mame_xml("gamecom", "second"));

        let after = rollback_managed_dat_to_previous(&root, &descriptor()).unwrap();

        assert_eq!(after.current_snapshot, before.previous_snapshot.unwrap());
        assert_eq!(after.upstream_revision.as_deref(), Some(REV_A));
        assert_eq!(after.sha256, after.current_snapshot.sha256);

        assert_eq!(after.previous_snapshot, Some(before.current_snapshot));
        assert_eq!(after.previous_upstream_revision.as_deref(), Some(REV_B));

        // Provider/ecosystem/authoritative identity describe the source as a
        // whole, not one snapshot - rollback must never touch them.
        assert_eq!(after.source_id, before.source_id);
        assert_eq!(after.parsed_ecosystem, before.parsed_ecosystem);
        assert_eq!(after.authoritative_name, before.authoritative_name);

        // Durable: an independently reloaded state agrees.
        let reloaded = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(reloaded, after);
    }

    #[test]
    fn rolling_back_twice_restores_the_exact_pre_rollback_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        let original = install(root.clone(), REV_B, mame_xml("gamecom", "second"));

        rollback_managed_dat_to_previous(&root, &descriptor()).unwrap();
        let restored = rollback_managed_dat_to_previous(&root, &descriptor()).unwrap();

        assert_eq!(
            restored, original,
            "a second rollback must restore exactly the pre-rollback state"
        );
    }

    #[test]
    fn rollback_fails_closed_with_no_previous_snapshot_and_changes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let before = install(root.clone(), REV_A, mame_xml("gamecom", "only"));

        let result = rollback_managed_dat_to_previous(&root, &descriptor());
        assert!(result.is_err());

        let after = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(after, before, "a failed rollback must not mutate state");
    }

    #[test]
    fn rollback_fails_closed_when_the_previous_object_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        let before = install(root.clone(), REV_B, mame_xml("gamecom", "second"));

        let previous_sha = before.previous_snapshot.as_ref().unwrap().sha256.clone();
        let objects = root
            .join(descriptor().source_id.storage_relative_path())
            .join(OBJECTS_DIRECTORY);
        fs::remove_file(objects.join(&previous_sha)).unwrap();

        let result = rollback_managed_dat_to_previous(&root, &descriptor());
        assert!(
            result.is_err(),
            "a missing previous object must refuse rather than swap to a dangling snapshot"
        );

        let after = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(
            after, before,
            "a failed rollback must leave the current snapshot exactly as it was"
        );
    }

    #[test]
    fn rollback_fails_closed_when_the_current_object_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        let before = install(root.clone(), REV_B, mame_xml("gamecom", "second"));

        let objects = root
            .join(descriptor().source_id.storage_relative_path())
            .join(OBJECTS_DIRECTORY);
        fs::remove_file(objects.join(&before.current_snapshot.sha256)).unwrap();

        let result = rollback_managed_dat_to_previous(&root, &descriptor());
        assert!(result.is_err());
    }

    #[test]
    fn previous_snapshot_provenance_without_a_previous_snapshot_is_rejected() {
        let mut corrupt = state();
        corrupt.previous_upstream_revision = Some(REV_A.to_string());
        assert!(
            corrupt.validate_for(&descriptor()).is_err(),
            "provenance for a previous snapshot that does not exist is ambiguous, not merely unused"
        );
    }

    #[test]
    fn rollback_never_references_a_transport_or_network_client() {
        // A structural, source-text guard (matching this codebase's existing
        // "never calls X directly" pattern - see e.g.
        // `repair_history_page`'s own fs-mutation guard test) that the
        // rollback function's body never mentions a transport, an HTTP
        // client, or a URL scheme. Combined with its signature - which,
        // unlike `check_managed_dat_update`/`update_managed_dat`, takes no
        // `&dyn ManagedDatTransport` at all - this is as close to a
        // compiler-enforced "no network" proof as a source-level test can
        // give: there is no transport value anywhere in scope for the
        // function to call.
        let source = include_str!("updates.rs");
        let start = source
            .find("pub fn rollback_managed_dat_to_previous(")
            .expect("the rollback function exists in this file");
        let end = source[start..]
            .find("/// Lists unreferenced immutable objects for one typed managed source.")
            .expect("the next documented function follows rollback in this file");
        let body = &source[start..start + end];
        assert!(
            !body.contains("fn get("),
            "sanity: this slice should not reach into the transport trait definition"
        );
        for forbidden in ["Transport", "ureq", "https://", "http://", "Agent"] {
            assert!(
                !body.contains(forbidden),
                "rollback_managed_dat_to_previous must never reference {forbidden} - it is local-only"
            );
        }
    }

    #[test]
    fn rollback_makes_the_previous_snapshots_own_dat_content_active_for_a_fresh_parse() {
        // Proves the completion-percentage feature (which always re-parses
        // whatever `resolve_current_managed_dat_source` currently names,
        // never a cached figure) will see the *restored* file's own real
        // content after a rollback, not stale or invented data: the two
        // installs below carry genuinely different catalogues (different
        // game names -> different `entry_count`), and a fresh parse of the
        // path rollback makes current must match the one that was actually
        // restored.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        install(root.clone(), REV_A, mame_xml("gamecom", "alpha"));
        install(root.clone(), REV_B, mame_xml("gamecom", "bravo"));

        let after = rollback_managed_dat_to_previous(&root, &descriptor()).unwrap();
        let resolved = resolve_current_managed_dat_source(&root, &after).unwrap();
        let parsed = parse_dat_file(resolved.path(), DatLimits::default()).unwrap();
        assert_eq!(parsed.dat.games.len(), 1);
        assert_eq!(parsed.dat.games[0].name, "alpha");
    }

    #[test]
    fn game_dat_403_404_429_and_offline_are_structured_and_do_not_create_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let descriptor = redump_games_descriptor(RedumpGameSystem::Xbox);

        for (reply, expected) in [
            (
                FakeReply::status(403),
                ManagedDatUpdateFailureKind::Forbidden,
            ),
            (
                FakeReply::status(404),
                ManagedDatUpdateFailureKind::NotFound,
            ),
        ] {
            let transport = FakeTransport::new(vec![Ok(reply)]);
            let outcome =
                update_managed_dat(&descriptor, &update_options(root.clone()), &transport).unwrap();
            assert!(matches!(
                outcome,
                ManagedDatUpdateOutcome::Failed { kind, .. } if kind == expected
            ));
            assert!(
                load_optional_managed_dat_state(&root, &descriptor)
                    .unwrap()
                    .is_none()
            );
        }

        let transport = FakeTransport::new(Vec::new());
        let mut options = update_options(root.clone());
        options.offline = true;
        let outcome = update_managed_dat(&descriptor, &options, &transport).unwrap();
        assert!(matches!(outcome, ManagedDatUpdateOutcome::Offline));
        assert!(transport.calls.borrow().is_empty());
    }

    #[test]
    fn game_dat_validation_failure_preserves_the_existing_current_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let system = RedumpGameSystem::PlayStation;
        let descriptor = redump_games_descriptor(system);
        let good_body = redump_game_dat(system, "Known Good", &redump_game_bytes("known-good"));
        let good_sha256 = match install_redump_games(system, root.clone(), good_body) {
            ManagedDatUpdateOutcome::Updated { sha256, .. } => sha256,
            other => panic!("expected Updated, got {other:?}"),
        };

        let bad_body = redump_game_dat(
            RedumpGameSystem::Xbox,
            "Wrong System",
            b"unrelated bytes for the wrong system",
        );
        let transport = FakeTransport::new(vec![Ok(FakeReply::ok(bad_body))]);
        let outcome =
            update_managed_dat(&descriptor, &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(
            outcome,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::WrongAuthoritativeName,
                ..
            }
        ));
        let state = load_managed_dat_state(&root, &descriptor).unwrap();
        assert_eq!(state.current_snapshot.sha256, good_sha256);
    }

    #[test]
    fn user_local_dat_source_entry_cannot_be_passed_to_the_updater() {
        // `check_managed_dat_update`/`update_managed_dat` accept only a
        // `&ManagedDatSourceDescriptor` - there is no overload or code path
        // that accepts a `DatSourceEntry`/local path and treats it as
        // managed-updater authority. Compile-time proof, not a runtime
        // check: this would fail to compile if such a code path existed
        // with a different signature shape.
        fn assert_signature(
            _: fn(
                &ManagedDatSourceDescriptor,
                &ManagedDatUpdateOptions,
                &dyn ManagedDatTransport,
            ) -> Result<ManagedDatUpdateOutcome>,
        ) {
        }
        assert_signature(check_managed_dat_update);
        assert_signature(update_managed_dat);
    }

    #[test]
    fn old_toml_entries_are_user_local() {
        let config: crate::dat::sources::DatSourcesConfig = toml::from_str(
            r#"[[sources]]
id = "old"
display_name = "Old"
path = "/tmp/old.dat"
kind = "file"
"#,
        )
        .unwrap();
        let (registry, problems) = DatSourceRegistry::from_config(&config);
        assert!(problems.is_empty());
        assert!(registry.entries()[0].is_user_local());
    }

    #[test]
    fn normal_new_sources_are_user_local() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("normal.dat");
        fs::write(&path, "clrmamepro ( name \"test\" )").unwrap();
        let mut registry = DatSourceRegistry::new();
        registry
            .add(DatSourceEntry::new(
                "normal".into(),
                "Normal".into(),
                path,
                DatSourceKind::File,
            ))
            .unwrap();
        assert!(registry.entries()[0].is_user_local());
    }

    #[test]
    fn origin_text_never_changes_local_ownership() {
        for origin in ["MAME", "https://github.com/mamedev/mame"] {
            let entry = DatSourceEntry {
                origin: Some(origin.into()),
                ..DatSourceEntry::new(
                    "local".into(),
                    "Local".into(),
                    PathBuf::from("/tmp/local.dat"),
                    DatSourceKind::File,
                )
            };
            assert!(entry.is_user_local());
        }
    }

    #[test]
    fn managed_source_id_is_stable_and_descriptor_is_fixed_mame_contract() {
        let descriptor = ManagedDatSourceDescriptor::mame_software_list("gamecom").unwrap();
        assert_eq!(
            descriptor.source_id().to_string(),
            "mame-software-list/gamecom"
        );
        assert_eq!(descriptor.repository(), Some(MAME_REPOSITORY));
        assert_eq!(
            descriptor.repository_relative_path(),
            Some(Path::new("hash/gamecom.xml"))
        );
        assert_eq!(
            descriptor.expected_ecosystem(),
            DatEcosystem::MAMESoftwareList
        );
        assert_eq!(descriptor.expected_softwarelist_name(), "gamecom");
        assert_eq!(descriptor.update_policy(), ManagedDatUpdatePolicy::Disabled);
        descriptor.validate().unwrap();
    }

    #[test]
    fn repository_path_rejects_traversal_and_absolute_paths() {
        assert!(validate_repository_relative_path(Path::new("hash/../gamecom.xml")).is_err());
        assert!(validate_repository_relative_path(Path::new("/etc/passwd")).is_err());
        assert!(ManagedDatSourceId::mame_software_list("../gamecom").is_err());
    }

    #[test]
    fn managed_object_path_is_below_root_and_external_paths_cannot_be_claimed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let state = state();
        let expected = write_current_object(&root, &state);
        let resolved = resolve_current_managed_dat_source(&root, &state).unwrap();
        assert!(resolved.path().starts_with(&root));
        assert_eq!(resolved.path(), expected);
        assert_eq!(resolved.ownership(), DatSourceOwnership::EmuWizManaged);

        let external = temp.path().join("outside.dat");
        fs::write(&external, "not managed").unwrap();
        let missing =
            ManagedDatState::new(&descriptor(), ManagedDatSnapshot::new(SHA_B).unwrap()).unwrap();
        assert!(resolve_current_managed_dat_source(&root, &missing).is_err());
        assert!(external.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_managed_object_is_rejected() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let state = state();
        let external = temp.path().join("outside.dat");
        fs::write(&external, "outside").unwrap();
        let target = root
            .join(state.source_id.storage_relative_path())
            .join(OBJECTS_DIRECTORY)
            .join(&state.current_snapshot.sha256);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        symlink(&external, &target).unwrap();
        assert!(resolve_current_managed_dat_source(&root, &state).is_err());
    }

    #[test]
    fn current_previous_and_provenance_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let mut state = state();
        state.previous_snapshot = Some(ManagedDatSnapshot::new(SHA_B).unwrap());
        state.upstream_revision = Some("a1b2c3d4".into());
        state.etag = Some("\"etag\"".into());
        state.last_modified = Some("Wed, 21 Oct 2015 07:28:00 GMT".into());
        state.retrieved_at_unix_seconds = Some(1_700_000_000);
        state.last_checked_at_unix_seconds = Some(1_700_000_100);
        state.validation_summary = Some("parsed cleanly".into());
        state.last_failure = Some("previous timeout".into());
        save_managed_dat_state(&root, &state).unwrap();
        let loaded = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(loaded, state);
    }

    #[test]
    fn managed_current_snapshot_is_an_ordinary_read_only_dat_input() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let state = state();
        write_current_object(&root, &state);
        let source = resolve_current_managed_dat_source(&root, &state).unwrap();
        let parsed = parse_dat_file(source.path(), DatLimits::default()).unwrap();
        assert_eq!(parsed.dat.source.ecosystem, DatEcosystem::MAMESoftwareList);
    }

    #[test]
    fn user_local_source_has_no_managed_replacement_authority() {
        let source = DatSourceEntry::new(
            "local".into(),
            "Local".into(),
            PathBuf::from("/tmp/local.dat"),
            DatSourceKind::File,
        );
        assert!(source.is_user_local());
    }

    #[test]
    fn first_install_records_exact_immutable_revision_and_sha256() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = mame_xml("gamecom", "first");
        let expected_sha = {
            let mut hasher = Sha256::new();
            hasher.update(&body);
            let digest = hasher.finalize();
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let transport = FakeTransport::new(vec![Ok(revision(REV_A)), Ok(FakeReply::ok(body))]);
        let result =
            update_managed_dat(&descriptor(), &update_options(root.clone()), &transport).unwrap();
        assert_eq!(
            result,
            ManagedDatUpdateOutcome::Updated {
                upstream_revision: REV_A.to_string(),
                sha256: expected_sha.clone(),
            }
        );
        let state = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(state.upstream_revision.as_deref(), Some(REV_A));
        assert_eq!(state.sha256, expected_sha);
        assert!(transport.calls.borrow()[1].url.contains(REV_A));
        assert!(!transport.calls.borrow()[1].url.contains("/master/"));
    }

    /// GitHub as it answers the revision question: asked for a commit's JSON
    /// description it sends the text of every file the commit changed, asked
    /// for the commit id alone it sends forty characters. The list itself
    /// comes from the address pinned to that commit. An answer over the
    /// caller's limit is refused, as the real transport refuses it.
    struct GitHubLike {
        newest: &'static str,
        changed_text_bytes: usize,
        list: Vec<u8>,
        asked: RefCell<Vec<ManagedDatHttpRequest>>,
    }

    impl ManagedDatTransport for GitHubLike {
        fn get(
            &self,
            request: &ManagedDatHttpRequest,
            maximum_bytes: u64,
            destination: &mut dyn Write,
        ) -> std::result::Result<ManagedDatHttpResponse, ManagedDatTransportError> {
            self.asked.borrow_mut().push(request.clone());
            let body = if request.url.ends_with("/commits/master") {
                let id_only = request
                    .headers
                    .iter()
                    .any(|(name, value)| name == "Accept" && value == "application/vnd.github.sha");
                if id_only {
                    self.newest.as_bytes().to_vec()
                } else {
                    format!(
                        r#"{{"sha":"{}","files":[{{"patch":"{}"}}]}}"#,
                        self.newest,
                        "+".repeat(self.changed_text_bytes)
                    )
                    .into_bytes()
                }
            } else {
                self.list.clone()
            };
            if body.len() as u64 > maximum_bytes {
                return Err(ManagedDatTransportError::new(
                    ManagedDatTransportFailureKind::InvalidResponse,
                    "response Content-Length exceeds the managed DAT limit",
                ));
            }
            destination.write_all(&body).map_err(|error| {
                ManagedDatTransportError::new(
                    ManagedDatTransportFailureKind::Destination,
                    error.to_string(),
                )
            })?;
            Ok(ManagedDatHttpResponse {
                status: 200,
                content_length: Some(body.len() as u64),
                etag: None,
                last_modified: None,
                retry_after_seconds: None,
                downloaded_bytes: body.len() as u64,
            })
        }
    }

    /// The newest MAME commit can be a large one, and its JSON description is
    /// then far over what the revision question allows (115,000 bytes here,
    /// against a limit of 65,536). The question asks for the commit id alone,
    /// so a list that is not installed yet is still fetched, from that exact
    /// commit.
    #[test]
    fn a_large_newest_commit_does_not_stop_a_first_download() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let github = GitHubLike {
            newest: REV_A,
            changed_text_bytes: 115_000,
            list: mame_xml("gamecom", "first"),
            asked: RefCell::new(Vec::new()),
        };
        let result =
            update_managed_dat(&descriptor(), &update_options(root.clone()), &github).unwrap();
        assert!(
            matches!(
                &result,
                ManagedDatUpdateOutcome::Updated { upstream_revision, .. }
                    if upstream_revision == REV_A
            ),
            "{result:?}"
        );
        let state = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(state.upstream_revision.as_deref(), Some(REV_A));
        let asked = github.asked.borrow();
        assert_eq!(asked.len(), 2, "one question and one download");
        assert!(asked[0].url.ends_with("/commits/master"));
        assert!(asked[1].url.contains(REV_A));
        assert!(!asked[1].url.contains("/master/"));
    }

    /// The answer to the revision question is a commit id or it is refused:
    /// the bare id, the `sha` of a JSON description, and nothing else.
    #[test]
    fn only_a_commit_id_is_taken_from_the_revision_answer() {
        assert_eq!(commit_id_in(REV_A.as_bytes()).as_deref(), Some(REV_A));
        assert_eq!(
            commit_id_in(format!("{REV_B}\n").as_bytes()).as_deref(),
            Some(REV_B)
        );
        assert_eq!(
            commit_id_in(format!(r#"{{"sha":"{REV_C}"}}"#).as_bytes()).as_deref(),
            Some(REV_C)
        );
        for refused in [
            "",
            "master",
            "<html>rate limit</html>",
            r#"{"sha":"master"}"#,
            r#"{"message":"Not Found"}"#,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa and more",
        ] {
            assert_eq!(commit_id_in(refused.as_bytes()), None, "{refused}");
        }
    }

    #[test]
    fn wrong_name_malformed_and_truncated_downloads_never_install() {
        let cases = vec![
            (
                FakeReply::ok(mame_xml("wrong", "game")),
                ManagedDatUpdateFailureKind::WrongAuthoritativeName,
            ),
            (
                FakeReply::ok(b"<softwarelist".to_vec()),
                ManagedDatUpdateFailureKind::Parser,
            ),
            (
                {
                    let mut reply = FakeReply::ok(mame_xml("gamecom", "game"));
                    reply.content_length = Some(reply.body.len() as u64 + 1);
                    reply
                },
                ManagedDatUpdateFailureKind::TruncatedDownload,
            ),
        ];
        for (body_reply, kind) in cases {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(MANAGED_DAT_DIRECTORY);
            let transport = FakeTransport::new(vec![Ok(revision(REV_A)), Ok(body_reply)]);
            let result =
                update_managed_dat(&descriptor(), &update_options(root.clone()), &transport)
                    .unwrap();
            assert!(
                matches!(result, ManagedDatUpdateOutcome::Failed { kind: actual, .. } if actual == kind)
            );
            assert!(
                load_optional_managed_dat_state(&root, &descriptor())
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn oversized_response_is_rejected_before_install() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let mut reply = FakeReply::ok(mame_xml("gamecom", "large"));
        reply.content_length = Some(DEFAULT_MAX_FILE_SIZE + 1);
        let transport = FakeTransport::new(vec![Ok(revision(REV_A)), Ok(reply)]);
        let result =
            update_managed_dat(&descriptor(), &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(
            result,
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::DownloadTooLarge,
                ..
            }
        ));
        assert!(
            load_optional_managed_dat_state(&root, &descriptor())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn unchanged_304_is_up_to_date_and_check_uses_conditional_headers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let mut state = install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        state.etag = Some("\"revision-etag\"".into());
        state.last_modified = Some("Wed, 21 Oct 2015 07:28:00 GMT".into());
        save_managed_dat_state(&root, &state).unwrap();
        let transport = FakeTransport::new(vec![Ok(FakeReply::status(304))]);
        let result =
            check_managed_dat_update(&descriptor(), &update_options(root.clone()), &transport)
                .unwrap();
        assert!(matches!(result, ManagedDatUpdateOutcome::UpToDate { .. }));
        let request = &transport.calls.borrow()[0];
        assert!(
            request
                .headers
                .iter()
                .any(|(name, _)| name == "If-None-Match")
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(name, _)| name == "If-Modified-Since")
        );
    }

    #[test]
    fn changed_revision_same_bytes_does_not_churn_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = mame_xml("gamecom", "same");
        let first = install(root.clone(), REV_A, body.clone());
        let transport = FakeTransport::new(vec![Ok(revision(REV_B)), Ok(FakeReply::ok(body))]);
        let result =
            update_managed_dat(&descriptor(), &update_options(root.clone()), &transport).unwrap();
        // This used to be asserted as `Updated`, which is the defect: the GUI
        // stale-marks every saved audit for the source on `Updated`, so a
        // commit elsewhere in the MAME repository un-verified a whole library
        // for a list whose bytes had not changed. Same bytes are "up to date".
        assert_eq!(
            result,
            ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: Some(REV_B.to_string()),
            }
        );
        let second = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(second.current_snapshot, first.current_snapshot);
        assert_eq!(second.previous_snapshot, first.previous_snapshot);
        assert_eq!(second.upstream_revision.as_deref(), Some(REV_B));
    }

    #[test]
    fn changed_bytes_promote_current_keep_previous_and_forget_third_old_object() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let first = install(root.clone(), REV_A, mame_xml("gamecom", "one"));
        let transport_b = FakeTransport::new(vec![
            Ok(revision(REV_B)),
            Ok(FakeReply::ok(mame_xml("gamecom", "two"))),
        ]);
        update_managed_dat(&descriptor(), &update_options(root.clone()), &transport_b).unwrap();
        let second = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(
            second.previous_snapshot.as_ref(),
            Some(&first.current_snapshot)
        );
        let transport_c = FakeTransport::new(vec![
            Ok(revision(REV_C)),
            Ok(FakeReply::ok(mame_xml("gamecom", "three"))),
        ]);
        update_managed_dat(&descriptor(), &update_options(root.clone()), &transport_c).unwrap();
        let third = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(
            third.previous_snapshot.as_ref(),
            Some(&second.current_snapshot)
        );
        let objects = root
            .join(third.source_id.storage_relative_path())
            .join(OBJECTS_DIRECTORY);
        assert!(!objects.join(first.current_snapshot.sha256).exists());
    }

    /// Every object file under this descriptor's managed source directory.
    fn object_names(root: &Path) -> Vec<String> {
        let objects = root
            .join(descriptor().source_id().storage_relative_path())
            .join(OBJECTS_DIRECTORY);
        let mut names: Vec<String> = fs::read_dir(objects)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// The MAME check compares against the newest commit of the whole MAME
    /// repository, so a commit that touched nothing in this list still makes
    /// the update path download it again. Identical bytes must come back as
    /// "up to date", never "updated": the GUI stale-marks every saved audit
    /// result for a source on `Updated`, which would un-verify a library for
    /// a catalogue that did not change.
    #[test]
    fn unchanged_mame_download_after_an_unrelated_commit_is_up_to_date_and_keeps_the_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let body = mame_xml("gamecom", "one");
        let first = install(root.clone(), REV_A, body.clone());
        assert_eq!(object_names(&root), vec![first.sha256.clone()]);

        // A newer repository commit, same list bytes, a later clock.
        let transport = FakeTransport::new(vec![Ok(revision(REV_B)), Ok(FakeReply::ok(body))]);
        let later = ManagedDatUpdateOptions::new(root.clone(), 1_700_000_500);
        let outcome = update_managed_dat(&descriptor(), &later, &transport).unwrap();
        assert_eq!(
            outcome,
            ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: Some(REV_B.to_string()),
            },
            "identical bytes must never be reported as an update"
        );

        let state = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_eq!(state.current_snapshot, first.current_snapshot);
        assert_eq!(state.sha256, first.sha256);
        assert!(state.previous_snapshot.is_none(), "no snapshot churn");
        assert_eq!(
            state.retrieved_at_unix_seconds, first.retrieved_at_unix_seconds,
            "the installed bytes were retrieved when they were first installed"
        );
        assert_eq!(state.last_checked_at_unix_seconds, Some(1_700_000_500));
        assert_eq!(
            state.upstream_revision.as_deref(),
            Some(REV_B),
            "the commit that was compared is recorded so the next check is cheap"
        );
        assert_eq!(
            object_names(&root),
            vec![first.sha256.clone()],
            "no second object and no staging file left behind"
        );

        // The next check sees the recorded commit and does not download again.
        let check = FakeTransport::new(vec![Ok(revision(REV_B))]);
        let outcome = check_managed_dat_update(&descriptor(), &later, &check).unwrap();
        assert_eq!(
            outcome,
            ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: Some(REV_B.to_string()),
            }
        );
        assert_eq!(check.calls.borrow().len(), 1, "revision lookup only");
    }

    #[test]
    fn genuinely_changed_mame_bytes_still_update_and_keep_the_previous_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let first = install(root.clone(), REV_A, mame_xml("gamecom", "one"));
        let transport = FakeTransport::new(vec![
            Ok(revision(REV_B)),
            Ok(FakeReply::ok(mame_xml("gamecom", "two"))),
        ]);
        let outcome =
            update_managed_dat(&descriptor(), &update_options(root.clone()), &transport).unwrap();
        assert!(
            matches!(outcome, ManagedDatUpdateOutcome::Updated { ref upstream_revision, .. } if upstream_revision == REV_B)
        );
        let state = load_managed_dat_state(&root, &descriptor()).unwrap();
        assert_ne!(state.sha256, first.sha256);
        assert_eq!(
            state.previous_snapshot.as_ref(),
            Some(&first.current_snapshot)
        );
        assert_eq!(object_names(&root).len(), 2);
    }

    #[test]
    fn failed_mame_download_after_a_new_commit_leaves_the_trusted_catalogue_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let first = install(root.clone(), REV_A, mame_xml("gamecom", "one"));
        for reply in [
            Ok(FakeReply::status(500)),
            Ok(FakeReply::ok(b"<softwarelist".to_vec())),
            Err(ManagedDatTransportError::new(
                ManagedDatTransportFailureKind::Network,
                "connection reset",
            )),
        ] {
            let transport = FakeTransport::new(vec![Ok(revision(REV_B)), reply]);
            let outcome =
                update_managed_dat(&descriptor(), &update_options(root.clone()), &transport)
                    .unwrap();
            assert!(
                matches!(outcome, ManagedDatUpdateOutcome::Failed { .. }),
                "{outcome:?}"
            );
            let state = load_managed_dat_state(&root, &descriptor()).unwrap();
            assert_eq!(state, first, "a failed download changes nothing");
            assert_eq!(object_names(&root), vec![first.sha256.clone()]);
            // The private staging directory may remain, but nothing in it.
            let staging = root
                .join(descriptor().source_id().storage_relative_path())
                .join(STAGING_DIRECTORY);
            let stray: Vec<String> = fs::read_dir(&staging)
                .map(|entries| {
                    entries
                        .filter_map(|entry| entry.ok())
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            assert!(stray.is_empty(), "staging files left behind: {stray:?}");
        }
    }

    #[test]
    fn identical_bytes_are_only_compared_against_the_same_lists_own_snapshot() {
        // Two software lists share a managed root. Installing one, then the
        // other for the first time, must publish the second as a fresh
        // install (there is no local catalogue to be "up to date" with) and
        // must not touch the first.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let gamecom = install(root.clone(), REV_A, mame_xml("gamecom", "one"));
        let other = ManagedDatSourceDescriptor::mame_software_list("gameboy")
            .unwrap()
            .with_update_policy(ManagedDatUpdatePolicy::Manual);
        let transport = FakeTransport::new(vec![
            Ok(revision(REV_B)),
            Ok(FakeReply::ok(mame_xml("gameboy", "one"))),
        ]);
        let outcome =
            update_managed_dat(&other, &update_options(root.clone()), &transport).unwrap();
        assert!(matches!(outcome, ManagedDatUpdateOutcome::Updated { .. }));
        assert_eq!(
            load_managed_dat_state(&root, &descriptor()).unwrap(),
            gamecom
        );
        let other_state = load_managed_dat_state(&root, &other).unwrap();
        assert_eq!(other_state.upstream_revision.as_deref(), Some(REV_B));
        assert_ne!(other_state.sha256, gamecom.sha256);
    }

    #[test]
    fn http_rate_limit_and_network_failures_preserve_current() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let before = install(root.clone(), REV_A, mame_xml("gamecom", "first"));
        let mut limited = FakeReply::status(429);
        limited.retry_after_seconds = Some(60);
        let rate_transport = FakeTransport::new(vec![Ok(limited)]);
        assert_eq!(
            update_managed_dat(
                &descriptor(),
                &update_options(root.clone()),
                &rate_transport
            )
            .unwrap(),
            ManagedDatUpdateOutcome::RateLimited {
                retry_after_seconds: Some(60)
            }
        );
        let network_transport = FakeTransport::new(vec![Err(ManagedDatTransportError::new(
            ManagedDatTransportFailureKind::Timeout,
            "timeout",
        ))]);
        assert!(matches!(
            update_managed_dat(
                &descriptor(),
                &update_options(root.clone()),
                &network_transport
            )
            .unwrap(),
            ManagedDatUpdateOutcome::Failed {
                kind: ManagedDatUpdateFailureKind::Timeout,
                ..
            }
        ));
        assert_eq!(
            load_managed_dat_state(&root, &descriptor())
                .unwrap()
                .current_snapshot,
            before.current_snapshot
        );
    }

    #[test]
    fn forbidden_and_not_found_are_structured_and_do_not_create_state() {
        for (status, expected) in [
            (403, ManagedDatUpdateFailureKind::Forbidden),
            (404, ManagedDatUpdateFailureKind::NotFound),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(MANAGED_DAT_DIRECTORY);
            let transport = FakeTransport::new(vec![Ok(FakeReply::status(status))]);
            let result =
                update_managed_dat(&descriptor(), &update_options(root.clone()), &transport)
                    .unwrap();
            assert!(
                matches!(result, ManagedDatUpdateOutcome::Failed { kind, .. } if kind == expected)
            );
            assert!(
                load_optional_managed_dat_state(&root, &descriptor())
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn offline_mode_performs_zero_requests_and_no_background_work_exists() {
        let temp = tempfile::tempdir().unwrap();
        let mut options = update_options(temp.path().join(MANAGED_DAT_DIRECTORY));
        options.offline = true;
        let transport = FakeTransport::new(Vec::new());
        assert_eq!(
            check_managed_dat_update(&descriptor(), &options, &transport).unwrap(),
            ManagedDatUpdateOutcome::Offline
        );
        assert_eq!(
            update_managed_dat(&descriptor(), &options, &transport).unwrap(),
            ManagedDatUpdateOutcome::Offline
        );
        assert!(transport.calls.borrow().is_empty());
    }

    #[test]
    fn disabled_descriptor_performs_zero_requests() {
        let temp = tempfile::tempdir().unwrap();
        let transport = FakeTransport::new(Vec::new());
        let disabled = ManagedDatSourceDescriptor::mame_software_list("gamecom").unwrap();
        let result = update_managed_dat(
            &disabled,
            &update_options(temp.path().join(MANAGED_DAT_DIRECTORY)),
            &transport,
        )
        .unwrap();
        assert_eq!(result, ManagedDatUpdateOutcome::Disabled);
        assert!(transport.calls.borrow().is_empty());
    }

    #[test]
    fn orphan_inspection_reports_only_objects_outside_current_and_previous() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let mut state = state();
        state.previous_snapshot = Some(ManagedDatSnapshot::new(SHA_B).unwrap());
        write_current_object(&root, &state);
        let previous = root
            .join(state.source_id.storage_relative_path())
            .join(OBJECTS_DIRECTORY)
            .join(SHA_B);
        fs::create_dir_all(previous.parent().unwrap()).unwrap();
        fs::write(&previous, b"previous").unwrap();
        let orphan_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let orphan = previous.with_file_name(orphan_sha);
        fs::write(&orphan, b"orphan").unwrap();
        save_managed_dat_state(&root, &state).unwrap();

        let found = list_managed_dat_orphaned_objects(&root, &descriptor()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].snapshot.sha256, orphan_sha);
        assert_eq!(found[0].path, orphan);
        assert_eq!(found[0].size_bytes, 6);
        assert!(
            previous.exists(),
            "inspection must not delete previous data"
        );
        assert!(
            root.join(state.source_id.storage_relative_path())
                .join(OBJECTS_DIRECTORY)
                .join(SHA_A)
                .exists(),
            "inspection must not delete current data"
        );
    }

    #[test]
    fn orphan_inspection_is_read_only_and_reports_objects_without_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let orphan_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let object = root
            .join(descriptor().source_id().storage_relative_path())
            .join(OBJECTS_DIRECTORY)
            .join(orphan_sha);
        fs::create_dir_all(object.parent().unwrap()).unwrap();
        fs::write(&object, b"orphan").unwrap();
        let before = fs::read(&object).unwrap();

        let found = list_managed_dat_orphaned_objects(&root, &descriptor()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, object);
        assert_eq!(fs::read(&object).unwrap(), before);
        assert!(
            load_optional_managed_dat_state(&root, &descriptor())
                .unwrap()
                .is_none(),
            "inspection must not create state"
        );
    }

    #[cfg(unix)]
    #[test]
    fn orphan_inspection_rejects_symlinked_objects() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(MANAGED_DAT_DIRECTORY);
        let object = root
            .join(descriptor().source_id().storage_relative_path())
            .join(OBJECTS_DIRECTORY)
            .join(SHA_A);
        fs::create_dir_all(object.parent().unwrap()).unwrap();
        let external = temp.path().join("external");
        fs::write(&external, b"not managed").unwrap();
        symlink(&external, &object).unwrap();

        assert!(list_managed_dat_orphaned_objects(&root, &descriptor()).is_err());
        assert!(external.exists(), "inspection must not touch external data");
    }

    // -----------------------------------------------------------------
    // Automatic updates
    // -----------------------------------------------------------------

    fn sources_with(
        policy: ManagedDatUpdatePolicy,
        system: RedumpBiosSystem,
    ) -> crate::dat::managed_sources::ManagedDatSources {
        let mut sources = crate::dat::managed_sources::ManagedDatSources::new();
        sources.add_redump_bios(system, policy).unwrap();
        sources
    }

    /// The list added for the person's library is fetched in the same run:
    /// the top-up adds it as automatic and the update that follows installs
    /// it (a local stand-in for the download), after which it is current.
    #[test]
    fn a_list_added_for_the_library_is_downloaded_in_the_same_run() {
        use crate::dat::managed_sources::{ManagedDatSources, add_lists_for_owned_systems};
        let mut sources = ManagedDatSources::new();
        let owned = std::collections::BTreeSet::from(["Amstrad GX4000".to_string()]);
        let mut offered = std::collections::BTreeSet::new();
        let added = add_lists_for_owned_systems(&mut sources, &owned, &mut offered).unwrap();
        assert_eq!(added, vec!["gx4000".to_string()]);
        let root = tempfile::tempdir().unwrap();
        let transport = FakeTransport::new(vec![
            Ok(revision("0123456789abcdef0123456789abcdef01234567")),
            Ok(FakeReply::ok(mame_xml("gx4000", "invented"))),
        ]);
        let options = update_options(root.path().to_path_buf());
        let outcomes = run_due_automatic_updates(&sources, &options, &transport).unwrap();
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert!(
            matches!(outcomes[0].1, Ok(ManagedDatUpdateOutcome::Updated { .. })),
            "{outcomes:?}"
        );
    }

    /// An automatic source that was never installed is downloaded through
    /// the ordinary verified update; a manual or disabled one is never
    /// touched, and nothing is fetched again until it is due.
    #[test]
    fn automatic_sources_update_when_due_and_manual_ones_never_do() {
        let system = RedumpBiosSystem::PlayStation;
        let body = redump_bios_dat(system, "BIOS", &redump_bios_bytes("a"));
        for policy in [
            ManagedDatUpdatePolicy::Manual,
            ManagedDatUpdatePolicy::Disabled,
        ] {
            let root = tempfile::tempdir().unwrap();
            let transport = FakeTransport::new(Vec::new());
            let outcomes = run_due_automatic_updates(
                &sources_with(policy, system),
                &update_options(root.path().to_path_buf()),
                &transport,
            )
            .unwrap();
            assert!(outcomes.is_empty(), "{policy:?}");
            assert!(transport.calls.borrow().is_empty(), "{policy:?}");
        }

        let root = tempfile::tempdir().unwrap();
        let sources = sources_with(ManagedDatUpdatePolicy::Automatic, system);
        let transport = redump_bios_transport(system, FakeReply::ok(body));
        let options = update_options(root.path().to_path_buf());
        let outcomes = run_due_automatic_updates(&sources, &options, &transport).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert!(
            matches!(outcomes[0].1, Ok(ManagedDatUpdateOutcome::Updated { .. })),
            "{outcomes:?}"
        );
        let descriptor = redump_descriptor(system);
        let state = load_managed_dat_state(root.path(), &descriptor).unwrap();

        // Just installed: not due, so nothing is fetched.
        let idle = FakeTransport::new(Vec::new());
        assert!(
            run_due_automatic_updates(&sources, &options, &idle)
                .unwrap()
                .is_empty()
        );
        assert!(idle.calls.borrow().is_empty());
        let auto = descriptor.with_update_policy(ManagedDatUpdatePolicy::Automatic);
        let installed = state
            .retrieved_at_unix_seconds
            .or(state.last_checked_at_unix_seconds);
        let at = installed.unwrap_or(options.now_unix_seconds);
        assert!(!automatic_update_due(&auto, Some(&state), at + 60));
        assert!(automatic_update_due(
            &auto,
            Some(&state),
            at + AUTOMATIC_UPDATE_INTERVAL_SECONDS
        ));
    }

    /// A source whose state file is broken gets its own error; the source
    /// installed in the same run keeps its outcome, and a manual source's
    /// broken state is never even read.
    #[test]
    fn one_broken_source_never_discards_another_sources_update() {
        let root = tempfile::tempdir().unwrap();
        let mut sources = crate::dat::managed_sources::ManagedDatSources::new();
        let good = RedumpBiosSystem::PlayStation;
        sources
            .add_redump_bios(good, ManagedDatUpdatePolicy::Automatic)
            .unwrap();
        sources
            .add_redump_bios(RedumpBiosSystem::Xbox, ManagedDatUpdatePolicy::Automatic)
            .unwrap();
        sources
            .add_redump_bios(
                RedumpBiosSystem::PlayStation2,
                ManagedDatUpdatePolicy::Manual,
            )
            .unwrap();
        for broken in [RedumpBiosSystem::Xbox, RedumpBiosSystem::PlayStation2] {
            let path =
                managed_dat_state_path(root.path(), redump_descriptor(broken).source_id()).unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"{ not json").unwrap();
        }
        let body = redump_bios_dat(good, "BIOS", &redump_bios_bytes("a"));
        let transport = redump_bios_transport(good, FakeReply::ok(body));
        let outcomes = run_due_automatic_updates(
            &sources,
            &update_options(root.path().to_path_buf()),
            &transport,
        )
        .unwrap();

        assert_eq!(outcomes.len(), 2, "{outcomes:?}");
        let of = |system| {
            let id = redump_descriptor(system).source_id().clone();
            outcomes
                .iter()
                .find(|(source, _)| *source == id)
                .map(|(_, r)| r)
        };
        assert!(matches!(
            of(good),
            Some(Ok(ManagedDatUpdateOutcome::Updated { .. }))
        ));
        assert!(matches!(of(RedumpBiosSystem::Xbox), Some(Err(_))));
        assert!(of(RedumpBiosSystem::PlayStation2).is_none());
    }

    /// Answers by URL, so the order sources are visited in never matters.
    struct RoutedTransport {
        page: Vec<u8>,
        dats: Vec<(String, Vec<u8>)>,
        calls: RefCell<Vec<String>>,
    }

    impl ManagedDatTransport for RoutedTransport {
        fn get(
            &self,
            request: &ManagedDatHttpRequest,
            _maximum_bytes: u64,
            destination: &mut dyn Write,
        ) -> std::result::Result<ManagedDatHttpResponse, ManagedDatTransportError> {
            self.calls.borrow_mut().push(request.url.clone());
            let body: Vec<u8> = if request.url == REDUMP_DOWNLOADS_URL {
                self.page.clone()
            } else if let Some((_, body)) = self.dats.iter().find(|(url, _)| *url == request.url) {
                body.clone()
            } else {
                return Err(ManagedDatTransportError::new(
                    ManagedDatTransportFailureKind::Network,
                    "unexpected URL",
                ));
            };
            destination.write_all(&body).unwrap();
            Ok(ManagedDatHttpResponse {
                status: 200,
                content_length: Some(body.len() as u64),
                etag: None,
                last_modified: None,
                retry_after_seconds: None,
                downloaded_bytes: body.len() as u64,
            })
        }
    }

    /// "Update All": a source whose download link has gone (Redump's Xbox
    /// BIOS row here) fails on its own with a plain message, and the other
    /// sources still update. Manual sources are included; disabled are not.
    /// The page uses Redump's current `/bios/<SLUG>` + "Datfile" form.
    #[test]
    fn update_all_continues_after_one_source_fails() {
        let root = tempfile::tempdir().unwrap();
        let mut sources = crate::dat::managed_sources::ManagedDatSources::new();
        sources
            .add_redump_bios(
                RedumpBiosSystem::PlayStation,
                ManagedDatUpdatePolicy::Manual,
            )
            .unwrap();
        sources
            .add_redump_bios(RedumpBiosSystem::Xbox, ManagedDatUpdatePolicy::Manual)
            .unwrap();
        sources
            .add_redump_bios(
                RedumpBiosSystem::PlayStation2,
                ManagedDatUpdatePolicy::Disabled,
            )
            .unwrap();
        let transport = RoutedTransport {
            // No Xbox row at all: the link "is unavailable".
            page: br#"<table><tr><td>Sony PlayStation</td><td>2026-06-16</td><td><a href="/bios/PSX">Datfile</a></td></tr></table>"#.to_vec(),
            dats: vec![(
                "https://redump.info/bios/PSX".to_string(),
                redump_bios_dat(
                    RedumpBiosSystem::PlayStation,
                    "BIOS",
                    &redump_bios_bytes("a"),
                ),
            )],
            calls: RefCell::new(Vec::new()),
        };
        let outcomes = update_all_managed_dats(
            &sources,
            &update_options(root.path().to_path_buf()),
            &transport,
            None,
        )
        .unwrap();
        assert_eq!(
            outcomes.len(),
            2,
            "disabled source is skipped: {outcomes:?}"
        );
        let of = |system| {
            let id = redump_descriptor(system).source_id().clone();
            outcomes
                .iter()
                .find(|(source, _)| *source == id)
                .unwrap()
                .1
                .as_ref()
        };
        assert!(matches!(
            of(RedumpBiosSystem::PlayStation),
            Ok(ManagedDatUpdateOutcome::Updated { .. })
        ));
        assert!(
            matches!(
                of(RedumpBiosSystem::Xbox),
                Ok(ManagedDatUpdateOutcome::Failed { .. })
            ),
            "{:?}",
            of(RedumpBiosSystem::Xbox)
        );
        // Nothing was installed for the failed source.
        assert!(
            load_optional_managed_dat_state(
                root.path(),
                &redump_descriptor(RedumpBiosSystem::Xbox)
            )
            .unwrap()
            .is_none()
        );

        // Retry of just that source touches only that source.
        let only = redump_descriptor(RedumpBiosSystem::Xbox)
            .source_id()
            .clone();
        transport.calls.borrow_mut().clear();
        let retry = update_all_managed_dats(
            &sources,
            &update_options(root.path().to_path_buf()),
            &transport,
            Some(&only),
        )
        .unwrap();
        assert_eq!(retry.len(), 1);
        assert!(
            !transport
                .calls
                .borrow()
                .iter()
                .any(|url| url.contains("PSX"))
        );
    }

    /// FBNeo is imported from a local file: it is never automatic.
    #[test]
    fn local_import_sources_are_never_due() {
        let fbneo = ManagedDatSourceDescriptor::fbneo()
            .unwrap()
            .with_update_policy(ManagedDatUpdatePolicy::Automatic);
        assert!(!automatic_update_due(&fbneo, None, u64::MAX));
        assert!(!ManagedDatUpdatePolicy::automatic_possible(
            ManagedDatProvider::Fbneo
        ));
    }
}
