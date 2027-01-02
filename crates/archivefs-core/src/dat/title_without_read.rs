//! The title of a PlayStation package, from a checksum EmuWiz saved without
//! the date it read the file.
//!
//! Such a game was "listed in none" when it was checked; a list installed or
//! asked since names it. The checksum is EmuWiz's own and the file is as it
//! was, so the title can be shown now. But the date of the read is not known
//! and none is made up, so this is a title and nothing more: the game is not
//! verified and is counted nowhere as such, no file is renamed by it, no
//! copies are compared by it, and nothing is saved. It is worked out when the
//! library is shown, and gone once the dated read, which comes in the normal
//! order, has given the game a result of its own.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::catalogue_recognition::{
    is_package, is_playstation, package_made_for, playstation_package_list, same_platform,
};
use super::catalogue_selection::{CatalogueInventoryInputs, ResolvedCatalogue};
use super::configured_catalogues::ConfiguredCatalogue;
use super::library_identity_summary::PersistedLibraryDatIdentity;
use super::saved_checksum::{ReadReason, reason_to_read};
use crate::bounded_paths::PathGate;
use crate::database::Database;

/// What such a title rests on, wherever the source of a title is named: a
/// saved checksum whose date is not known.
pub const SAVED_CHECKSUM_UNDATED: &str = "saved-checksum-undated";

/// The file itself says it: the WHDLoad install inside an Amiga hard-disk
/// image (see [`crate::database::SavedInsideTitle`]).
pub const INSIDE_THE_IMAGE: &str = "inside-the-image";

/// A title known for a game that is not verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleWithoutRead {
    pub title: String,
    /// The list that has it; for [`INSIDE_THE_IMAGE`], where no list does,
    /// what else the install says: publisher, install version, CD32 edition.
    pub list: String,
    /// The PlayStation the game was made for, where that is another than the
    /// one it is kept under.
    pub made_for: Option<&'static str>,
    /// [`SAVED_CHECKSUM_UNDATED`] or [`INSIDE_THE_IMAGE`]: never a source of
    /// a verified title.
    pub source: &'static str,
}

impl TitleWithoutRead {
    /// The title a file gave from inside.
    pub fn from_inside(inside: &crate::ingestion::InsideTitle) -> Self {
        let said: Vec<&str> = [
            inside.publisher.as_deref(),
            inside.install_version.as_deref(),
            inside.cd32.then_some("CD32 edition"),
        ]
        .into_iter()
        .flatten()
        .collect();
        Self {
            title: inside.title.clone(),
            list: said.join(", "),
            made_for: None,
            source: INSIDE_THE_IMAGE,
        }
    }

    /// Whether it still says something when a catalogue check found nothing:
    /// no catalogue lists hard-disk images, so "not listed" is no statement
    /// about a title the image gives itself.
    pub fn stands_beside_no_match(&self) -> bool {
        self.source == INSIDE_THE_IMAGE
    }

    /// What it rests on, for the person.
    pub fn words(&self) -> String {
        if self.source == INSIDE_THE_IMAGE {
            let said = if self.list.is_empty() {
                String::new()
            } else {
                format!(" ({})", self.list)
            };
            return format!(
                "Title read from inside the disk image{said}. Not verified: no catalogue lists Amiga hard-disk images."
            );
        }
        format!(
            "Title found by the saved checksum in {}; not yet verified with a dated read. EmuWiz reads the file once when it gets to it.",
            self.list
        )
    }
}

/// A game whose saved checksum can name it, and nothing more.
struct Undated {
    id: i64,
    platform: String,
    sha1: String,
    size_bytes: u64,
}

/// The titles of the packages in `database` this applies to, by game. Looks
/// at each file's metadata through `gate`, never at its contents; reads the
/// lists of packages only when there is such a game.
pub fn titles_without_read(
    database: &Database,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    gate: &PathGate,
) -> crate::Result<HashMap<i64, TitleWithoutRead>> {
    let mut lists: Vec<&str> = catalogues
        .values()
        .filter(|one| playstation_package_list(&one.display_name).is_some())
        .map(|one| one.source_id.as_str())
        .collect();
    if lists.is_empty() {
        return Ok(HashMap::new());
    }
    lists.sort_unstable();
    let mut games = Vec::new();
    for (id, record) in database.catalogue_set_no_matches()? {
        if !is_playstation(&record.platform)
            || !is_package(&record.path)
            || crate::attention::receipt_utc_seconds(&record.facts.audited_at).is_some()
        {
            continue;
        }
        if let Some((sha1, size_bytes)) = still_named_by(gate, record.path, record.facts) {
            games.push(Undated {
                id,
                platform: record.platform,
                sha1,
                size_bytes,
            });
        }
    }
    if games.is_empty() {
        return Ok(HashMap::new());
    }
    let wanted: HashSet<&str> = games.iter().map(|game| game.sha1.as_str()).collect();
    // Checksum and size: what each list calls it.
    let mut named: HashMap<(String, u64), Vec<(String, String)>> = HashMap::new();
    for source in lists {
        let Ok(list) = resolve(source) else {
            continue;
        };
        // By the list's own header, never by the name somebody gave it.
        let Some(name) = list
            .parsed
            .source
            .name
            .as_deref()
            .filter(|name| playstation_package_list(name).is_some())
        else {
            continue;
        };
        for game in &list.parsed.games {
            for rom in &game.roms {
                let (Some(sha1), Some(size)) = (&rom.sha1, rom.size_bytes) else {
                    continue;
                };
                let sha1 = sha1.to_ascii_lowercase();
                if wanted.contains(sha1.as_str()) {
                    named
                        .entry((sha1, size))
                        .or_default()
                        .push((game.name.clone(), name.to_string()));
                }
            }
        }
    }
    Ok(games
        .into_iter()
        .filter_map(|game| {
            let names = named.get(&(game.sha1, game.size_bytes))?;
            let (title, list) = the_one_title(names, &game.platform)?;
            Some((
                game.id,
                TitleWithoutRead {
                    title: title.clone(),
                    list: list.clone(),
                    made_for: package_made_for(Some(&game.platform), [list.as_str()]),
                    source: SAVED_CHECKSUM_UNDATED,
                },
            ))
        })
        .collect())
}

/// [`titles_without_read`] with the lists this computer has.
pub fn titles_without_read_here(
    database: &Database,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    gate: &PathGate,
) -> crate::Result<HashMap<i64, TitleWithoutRead>> {
    let inputs = std::cell::OnceCell::new();
    let resolve = |source: &str| {
        // Only when there is a game to name.
        let (local, managed, root) = inputs
            .get_or_init(|| {
                let config =
                    super::sources::config::load_dat_sources_config_default().unwrap_or_default();
                let (local, _) = super::sources::DatSourceRegistry::from_config(&config);
                let managed =
                    super::managed_sources::load_managed_dat_sources_default().unwrap_or_default();
                Some((local, managed, super::updates::managed_dat_root().ok()?))
            })
            .as_ref()
            .ok_or("the installed catalogues cannot be found")?;
        super::configured_catalogues::resolve_configured_catalogue_in(
            catalogues,
            source,
            CatalogueInventoryInputs {
                local_registry: local,
                managed_sources: managed,
                managed_root: root,
                limits: super::limits::DatLimits::default(),
            },
        )
    };
    let found = titles_without_read(database, catalogues, &resolve, gate)?;
    if !found.is_empty() {
        log::info!(
            "{} titles known by a saved checksum, not verified: no file was read",
            found.len()
        );
    }
    Ok(found)
}

/// The checksum and size the file still has: everything that makes a saved
/// checksum stand in for a read holds, except that its date is not known.
fn still_named_by(
    gate: &PathGate,
    path: PathBuf,
    facts: PersistedLibraryDatIdentity,
) -> Option<(String, u64)> {
    let at = path.clone();
    gate.ask(&at, move || {
        (reason_to_read(&path, &facts) == Some(ReadReason::NoReadDate)).then(|| {
            let sha1 = facts.audited_hashes.sha1?;
            Some((sha1.to_ascii_lowercase(), facts.audited_hashes.size_bytes?))
        })?
    })?
}

/// The title the lists agree on. The lists of the system the package is kept
/// under decide where they have it; names that contradict each other are no
/// title.
fn the_one_title<'a>(
    names: &'a [(String, String)],
    platform: &str,
) -> Option<&'a (String, String)> {
    let own: Vec<_> = names
        .iter()
        .filter(|(_, list)| {
            playstation_package_list(list).is_some_and(|system| same_platform(system, platform))
        })
        .collect();
    let names = if own.is_empty() {
        names.iter().collect()
    } else {
        own
    };
    let first = *names.first()?;
    names
        .iter()
        .all(|(name, _)| super::release_names::compatible_release_names(&first.0, name))
        .then_some(first)
}
