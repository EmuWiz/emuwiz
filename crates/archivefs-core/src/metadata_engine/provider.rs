//! The interface every metadata or artwork provider implements.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::evidence::{GameEvidence, MatchBasis};
use crate::metadata_aggregation::{AssetKind, MetadataField, Provider};

/// One downloadable asset a provider offers for a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetReference {
    pub kind: AssetKind,
    /// An HTTPS address on one of the provider's approved hosts. It never
    /// carries a credential: a provider whose media needs one does not
    /// publish a reference here.
    pub url: String,
    /// Lower-case regional tag the provider gave the picture (`wor`, `eu`,
    /// `us`, `jp`, `ss`, ...), or `None` when it is not regional.
    #[serde(default)]
    pub region: Option<String>,
}

impl AssetReference {
    pub fn new(kind: AssetKind, url: String) -> Self {
        Self {
            kind,
            url,
            region: None,
        }
    }

    pub fn with_region(mut self, region: &str) -> Self {
        self.region = Some(region.trim().to_ascii_lowercase()).filter(|tag| !tag.is_empty());
        self
    }
}

/// What a provider can supply, so the engine never asks one for something it
/// does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub fields: &'static [MetadataField],
    pub assets: &'static [AssetKind],
    /// Whether the provider also returns other providers' ids for the game.
    pub provider_ids: bool,
}

impl Capabilities {
    pub fn offers_any(&self, fields: &[MetadataField], assets: &[AssetKind]) -> bool {
        fields.iter().any(|field| self.fields.contains(field))
            || assets.iter().any(|kind| self.assets.contains(kind))
    }
}

pub struct ScrapeQuery<'a> {
    pub evidence: &'a GameEvidence,
    /// Provider game ids already learned for this game from a hash lookup.
    pub provider_ids: &'a BTreeMap<Provider, String>,
    pub want_fields: &'a [MetadataField],
    pub want_assets: &'a [AssetKind],
}

/// One record a provider returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderCandidate {
    pub provider_game_id: Option<String>,
    pub title: Option<String>,
    /// Canonical EmuWiz platform id, when the provider's platform is known.
    pub platform: Option<String>,
    pub basis: Option<MatchBasis>,
    pub fields: BTreeMap<MetadataField, String>,
    pub assets: Vec<AssetReference>,
    /// Other providers' ids for the same game (hash-derived only).
    pub provider_ids: BTreeMap<Provider, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrapeOutcome {
    /// Best candidate first.
    Found(Vec<ProviderCandidate>),
    /// The provider answered and does not know the game.
    NotFound,
    /// The provider cannot be asked about this game (no hash, no platform
    /// mapping, ...). Not remembered as "not found".
    NotApplicable { detail: String },
    /// A key or setting is missing. `detail` never contains a secret.
    NotConfigured { detail: String },
    /// The provider's allowance is used up or it asked us to slow down.
    RateLimited {
        retry_after_seconds: Option<u64>,
        detail: String,
    },
    /// A network or provider failure. `detail` never contains a secret or a
    /// full request address.
    Unavailable { detail: String },
}

pub trait ScrapeProvider {
    fn id(&self) -> Provider;
    fn capabilities(&self) -> Capabilities;
    fn lookup(&self, query: &ScrapeQuery<'_>, now_unix_seconds: u64) -> ScrapeOutcome;
}
