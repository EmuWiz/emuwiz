//! Optional, opt-in libretro-database catalogue source.
//!
//! libretro-database (<https://github.com/libretro/libretro-database>, licence
//! CC-BY-SA-4.0) keeps a periodic community snapshot of Redump data in its
//! `metadat/redump` folder. This module lets a person add those lists through
//! the existing custom-source lifecycle ([`crate::dat::custom_sources`]) and
//! nothing else:
//!
//! * nothing is fetched until the person adds the lists from the catalogue
//!   page and confirms the preview ([`preview`]); no recommended, weekly or
//!   Update-All set ever includes them (they are not managed-source rows);
//! * only fixed file names below the libretro-database folder on GitHub's raw
//!   host over HTTPS are accepted ([`is_allowed_url`]); the person cannot make
//!   this module fetch from any other address, and it never touches
//!   redump.org (whose robots.txt forbids automatic downloads);
//! * the lists are never official Redump data: trust stays user-provided and
//!   [`provenance`] names them as "via libretro".
//!
//! Hash fields (crc, md5, sha1, size) come from libretro's snapshot, which can
//! lag behind Redump. They are evidence, not Redump verification.

use url::Url;

use crate::dat::custom_sources::{
    CustomDatCandidate, CustomDatLifecycle, CustomDatSource, CustomDatSourceKind,
};
use crate::identity_source::managed_snapshot::{ManagedSourceReference, ManagedSourceTransport};
use crate::identity_source::net_policy::HostResolver;
use crate::{ArchiveFsError, Result};

/// The only host this source may be fetched from.
pub const ALLOWED_HOST: &str = "raw.githubusercontent.com";
/// The only folder (on [`ALLOWED_HOST`]) it may be fetched from.
pub const ALLOWED_PATH_PREFIX: &str = "/libretro/libretro-database/master/metadat/redump/";
/// Source label shown wherever the lists are named.
pub const SOURCE_LABEL: &str = "libretro-database (Redump folder)";
/// Shown next to every list and result that came from this source.
pub const PROVENANCE: &str = "via libretro (snapshot of Redump data, not Redump-verified)";
pub const LICENCE: &str = "CC-BY-SA-4.0";
/// In-app attribution text.
pub const ATTRIBUTION: &str = "libretro-database, CC-BY-SA-4.0";
pub const ATTRIBUTION_URL: &str = "https://github.com/libretro/libretro-database";
pub const LICENCE_URL: &str = "https://creativecommons.org/licenses/by-sa/4.0/";
pub const FOLDER_URL: &str =
    "https://github.com/libretro/libretro-database/tree/master/metadat/redump";

/// One system list in libretro-database's `metadat/redump` folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibretroSystem {
    /// File name in the folder, also the display label without `.dat`.
    pub file: &'static str,
    /// Approximate size when the table was written (2026-11-14 snapshot).
    pub approx_bytes: u64,
}

impl LibretroSystem {
    /// Plain system label, e.g. "Sony - PlayStation".
    pub fn label(&self) -> &'static str {
        self.file.strip_suffix(".dat").unwrap_or(self.file)
    }

    /// The fixed download address (file name percent-encoded).
    pub fn url(&self) -> String {
        format!(
            "https://{ALLOWED_HOST}{ALLOWED_PATH_PREFIX}{}",
            self.file.replace(' ', "%20")
        )
    }
}

macro_rules! systems {
    ($(($file:expr, $bytes:expr)),* $(,)?) => {
        &[$(LibretroSystem { file: $file, approx_bytes: $bytes }),*]
    };
}

const SYSTEMS: &[LibretroSystem] = systems![
    ("Atari - Jaguar CD.dat", 8_073),
    ("Commodore - CD32.dat", 52_399),
    ("Commodore - CDTV.dat", 16_808),
    ("Fujitsu - FM Towns.dat", 265_191),
    ("Microsoft - Xbox 360.dat", 1_313_674),
    ("Microsoft - Xbox.dat", 761_059),
    ("NEC - PC Engine CD - TurboGrafx-CD.dat", 141_019),
    ("NEC - PC-98.dat", 39_041),
    ("NEC - PC-FX.dat", 27_183),
    ("Nintendo - GameCube.dat", 646_171),
    ("Nintendo - Wii.dat", 1_268_318),
    ("Philips - CD-i.dat", 844_710),
    ("SNK - Neo Geo CD.dat", 50_952),
    ("Sega - Dreamcast.dat", 572_392),
    ("Sega - Mega-CD - Sega CD.dat", 150_366),
    ("Sega - Naomi 2.dat", 4_053),
    ("Sega - Naomi.dat", 15_461),
    ("Sega - Saturn.dat", 770_144),
    ("Sony - PlayStation 2.dat", 4_209_602),
    ("Sony - PlayStation 3.dat", 1_999_794),
    ("Sony - PlayStation Portable.dat", 1_272_702),
    ("Sony - PlayStation.dat", 3_945_098),
    ("The 3DO Company - 3DO.dat", 183_976),
];

/// Every list EmuWiz knows how to offer.
pub fn systems() -> &'static [LibretroSystem] {
    SYSTEMS
}

/// True only for an https address on [`ALLOWED_HOST`] inside the libretro
/// `metadat/redump` folder naming one `.dat` file: no credentials, no port,
/// no query, no fragment, no path tricks.
pub fn is_allowed_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    if url.scheme() != "https"
        || url.host_str() != Some(ALLOWED_HOST)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(file) = url.path().strip_prefix(ALLOWED_PATH_PREFIX) else {
        return false;
    };
    !file.is_empty()
        && !file.contains('/')
        && !file.contains("%2f")
        && !file.contains("%2F")
        && !file.contains("..")
        && file.to_ascii_lowercase().ends_with(".dat")
}

/// The registrable source for one list. Trust is user-provided, never official.
pub fn source_for(system: &LibretroSystem) -> Result<CustomDatSource> {
    let url = system.url();
    if !is_allowed_url(&url) {
        return Err(ArchiveFsError::Config(
            "the libretro list address is not allowed".into(),
        ));
    }
    CustomDatSource::github(&url, format!("{SOURCE_LABEL}: {}", system.label()))
}

/// "via libretro ..." when the source is one of these lists, else `None`.
/// Lists are never merged into Redump results: this is their own provenance.
pub fn provenance(source: &CustomDatSource) -> Option<&'static str> {
    match (&source.kind, &source.reference) {
        (CustomDatSourceKind::Github, ManagedSourceReference::RemoteUrl(url))
            if is_allowed_url(url) =>
        {
            Some(PROVENANCE)
        }
        _ => None,
    }
}

/// What the person sees before anything is fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub systems: Vec<&'static str>,
    pub approx_total_bytes: u64,
    pub licence_text: String,
}

/// Side-effect-free description of adding `chosen` (no network, no files).
pub fn preview(chosen: &[LibretroSystem]) -> Preview {
    Preview {
        systems: chosen.iter().map(LibretroSystem::label).collect(),
        approx_total_bytes: chosen.iter().map(|s| s.approx_bytes).sum(),
        licence_text: format!(
            "{ATTRIBUTION}. These lists are a community snapshot of Redump data, shared under the \
             {LICENCE} licence (you may copy and share them if you credit libretro-database and keep \
             the same licence). They are not Redump-verified and may lag behind Redump. Nothing is \
             downloaded until you confirm."
        ),
    }
}

/// Downloads and validates one list. Refuses before any network use unless the
/// source is one of these lists. The caller activates it explicitly through
/// [`CustomDatLifecycle::activate`] after the person confirmed the preview.
pub fn download_with(
    source: &CustomDatSource,
    root: &std::path::Path,
    resolver: &impl HostResolver,
    transport: &dyn ManagedSourceTransport,
) -> Result<CustomDatCandidate> {
    if provenance(source).is_none() {
        return Err(ArchiveFsError::Config(
            "only the libretro-database lists may be fetched here".into(),
        ));
    }
    CustomDatLifecycle::new(source, root)?.download_with(resolver, transport)
}

#[cfg(test)]
mod tests;
