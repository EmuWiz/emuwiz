//! libretro-database catalogue source (opt-in by hand; the Redump, TOSEC and
//! No-Intro lists are also fetched by the automatic catalogue run, see
//! [`crate::dat::auto_catalogues`], with the owner's approval of 2026-12-28).
//!
//! libretro-database (<https://github.com/libretro/libretro-database>, licence
//! CC-BY-SA-4.0) keeps a periodic community snapshot of Redump data in its
//! `metadat/redump` folder, and of TOSEC and No-Intro data in its
//! `metadat/tosec` and `metadat/no-intro` folders (every list there carries
//! the hashes of each file, so a match is by content). This module lets a person add those lists through
//! the existing custom-source lifecycle ([`crate::dat::custom_sources`]) and
//! nothing else:
//!
//! * by hand, nothing is fetched until the person adds the lists from the
//!   catalogue page and confirms the preview ([`preview`]); no recommended,
//!   weekly or Update-All set ever includes them (they are not managed-source
//!   rows). The automatic run adds the lists of systems the library holds,
//!   with its own switch for the Redump ones;
//! * only fixed file names below those three libretro-database folders on
//!   GitHub's raw host over HTTPS are accepted ([`is_allowed_url`]); the person cannot make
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
/// The libretro snapshot of TOSEC data (opt-in, like the Redump folder).
pub const TOSEC_PATH_PREFIX: &str = "/libretro/libretro-database/master/metadat/tosec/";
/// The libretro snapshot of No-Intro data (opt-in, like the Redump folder).
pub const NO_INTRO_PATH_PREFIX: &str = "/libretro/libretro-database/master/metadat/no-intro/";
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

/// The libretro-database folder a list comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibretroFolder {
    Redump,
    Tosec,
    NoIntro,
}

impl LibretroFolder {
    const ALL: [Self; 3] = [Self::Redump, Self::Tosec, Self::NoIntro];

    /// The fixed path below [`ALLOWED_HOST`].
    pub const fn path_prefix(self) -> &'static str {
        match self {
            Self::Redump => ALLOWED_PATH_PREFIX,
            Self::Tosec => TOSEC_PATH_PREFIX,
            Self::NoIntro => NO_INTRO_PATH_PREFIX,
        }
    }

    /// The provider whose data the folder snapshots.
    pub const fn provider(self) -> &'static str {
        match self {
            Self::Redump => "Redump",
            Self::Tosec => "TOSEC",
            Self::NoIntro => "No-Intro",
        }
    }

    /// Source label shown wherever a list of this folder is named.
    pub const fn source_label(self) -> &'static str {
        match self {
            Self::Redump => SOURCE_LABEL,
            Self::Tosec => "libretro-database (TOSEC folder)",
            Self::NoIntro => "libretro-database (No-Intro folder)",
        }
    }

    /// Shown next to every list and result of this folder.
    pub const fn provenance(self) -> &'static str {
        match self {
            Self::Redump => PROVENANCE,
            Self::Tosec => "via libretro (snapshot of TOSEC data, not TOSEC-verified)",
            Self::NoIntro => "via libretro (snapshot of No-Intro data, not No-Intro-verified)",
        }
    }

    pub(crate) fn of_path(path: &str) -> Option<(Self, &str)> {
        Self::ALL.into_iter().find_map(|folder| {
            path.strip_prefix(folder.path_prefix())
                .map(|file| (folder, file))
        })
    }
}

/// One system list in a libretro-database `metadat` folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibretroSystem {
    /// The folder the list is in.
    pub folder: LibretroFolder,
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
            "https://{ALLOWED_HOST}{}{}",
            self.folder.path_prefix(),
            self.file.replace(' ', "%20")
        )
    }
}

macro_rules! systems {
    ($(($folder:expr, $file:expr, $bytes:expr)),* $(,)?) => {
        &[$(LibretroSystem { folder: $folder, file: $file, approx_bytes: $bytes }),*]
    };
}

const SYSTEMS: &[LibretroSystem] = systems![
    (LibretroFolder::Redump, "Atari - Jaguar CD.dat", 8_073),
    (LibretroFolder::Redump, "Commodore - CD32.dat", 52_399),
    (LibretroFolder::Redump, "Commodore - CDTV.dat", 16_808),
    (LibretroFolder::Redump, "Fujitsu - FM Towns.dat", 265_191),
    (
        LibretroFolder::Redump,
        "Microsoft - Xbox 360.dat",
        1_313_674
    ),
    (LibretroFolder::Redump, "Microsoft - Xbox.dat", 761_059),
    (
        LibretroFolder::Redump,
        "NEC - PC Engine CD - TurboGrafx-CD.dat",
        141_019
    ),
    (LibretroFolder::Redump, "NEC - PC-98.dat", 39_041),
    (LibretroFolder::Redump, "NEC - PC-FX.dat", 27_183),
    (LibretroFolder::Redump, "Nintendo - GameCube.dat", 646_171),
    (LibretroFolder::Redump, "Nintendo - Wii.dat", 1_268_318),
    (LibretroFolder::Redump, "Philips - CD-i.dat", 844_710),
    (LibretroFolder::Redump, "SNK - Neo Geo CD.dat", 50_952),
    (LibretroFolder::Redump, "Sega - Dreamcast.dat", 572_392),
    (
        LibretroFolder::Redump,
        "Sega - Mega-CD - Sega CD.dat",
        150_366
    ),
    (LibretroFolder::Redump, "Sega - Naomi 2.dat", 4_053),
    (LibretroFolder::Redump, "Sega - Naomi.dat", 15_461),
    (LibretroFolder::Redump, "Sega - Saturn.dat", 770_144),
    (
        LibretroFolder::Redump,
        "Sony - PlayStation 2.dat",
        4_209_602
    ),
    (
        LibretroFolder::Redump,
        "Sony - PlayStation 3.dat",
        1_999_794
    ),
    (
        LibretroFolder::Redump,
        "Sony - PlayStation Portable.dat",
        1_272_702
    ),
    (LibretroFolder::Redump, "Sony - PlayStation.dat", 3_945_098),
    (LibretroFolder::Redump, "The 3DO Company - 3DO.dat", 183_976),
    // The one list that holds `.dim` disk images for the Sharp X68000 (the
    // installed TOSEC and No-Intro lists name flux dumps only).
    (LibretroFolder::Tosec, "Sharp - X68000.dat", 831_106),
];

/// Every list EmuWiz knows how to offer.
pub fn systems() -> &'static [LibretroSystem] {
    SYSTEMS
}

/// True only for an https address on [`ALLOWED_HOST`] inside the libretro
/// `metadat/redump`, `metadat/tosec` or `metadat/no-intro` folder naming one `.dat` file: no credentials, no port,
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
    let Some((_, file)) = LibretroFolder::of_path(url.path()) else {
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
    CustomDatSource::github(
        &url,
        format!("{}: {}", system.folder.source_label(), system.label()),
    )
}

/// "via libretro ..." when the source is one of these lists, else `None`.
/// Lists are never merged into Redump results: this is their own provenance.
pub fn provenance(source: &CustomDatSource) -> Option<&'static str> {
    match (&source.kind, &source.reference) {
        (CustomDatSourceKind::Github, ManagedSourceReference::RemoteUrl(url))
            if is_allowed_url(url) =>
        {
            let path = Url::parse(url).ok()?;
            LibretroFolder::of_path(path.path()).map(|(folder, _)| folder.provenance())
        }
        _ => None,
    }
}

/// The digest of the list at `path`, when EmuWiz itself downloaded it from
/// libretro's TOSEC folder: it is in the store below `custom_root` that belongs
/// to one of the fixed addresses, with the record of that download, and still
/// has the bytes recorded. Nothing the list says about itself counts.
pub(crate) fn tosec_download(
    path: &std::path::Path,
    custom_root: &std::path::Path,
) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let digest = path.file_name()?.to_str()?;
    let lists = systems()
        .iter()
        .filter(|system| system.folder == LibretroFolder::Tosec);
    for system in lists {
        let source = source_for(system).ok()?;
        let Ok(lifecycle) = CustomDatLifecycle::new(&source, custom_root) else {
            continue;
        };
        let store = lifecycle.store();
        if store.object_path(digest).canonicalize().ok().as_ref() != Some(&path) {
            continue;
        }
        return store
            .snapshot(digest)
            .ok()
            .filter(|snapshot| snapshot.source == source.reference)
            .map(|snapshot| snapshot.sha256);
    }
    None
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
    let mut providers: Vec<&'static str> = chosen.iter().map(|s| s.folder.provider()).collect();
    providers.sort_unstable();
    providers.dedup();
    if providers.is_empty() {
        providers.push("Redump");
    }
    let not_verified = providers
        .iter()
        .map(|provider| format!("{provider}-verified"))
        .collect::<Vec<_>>()
        .join(" or ");
    let providers = providers.join(" and ");
    Preview {
        systems: chosen.iter().map(LibretroSystem::label).collect(),
        approx_total_bytes: chosen.iter().map(|s| s.approx_bytes).sum(),
        licence_text: format!(
            "{ATTRIBUTION}. These lists are a community snapshot of {providers} data, shared under the \
             {LICENCE} licence (you may copy and share them if you credit libretro-database and keep \
             the same licence). They are not {not_verified} and may lag behind {providers}. Nothing is \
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
