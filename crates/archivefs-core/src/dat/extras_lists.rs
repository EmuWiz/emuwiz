//! Installed lists of a system's extras that already name games the person
//! has, offered as a proposal.
//!
//! No-Intro publishes extras beside a system's main list (Game Boy Advance
//! Multiboot, Video, e-Reader, Play-Yan). They are not applied to a system by
//! recognition: only the person's own choice makes a list count for a system.
//! Games the main lists do not know may be in one of these. This module only
//! counts them, from hashes already saved with each game's earlier result
//! (SHA-1 only: an exact match), and reads no game. Applying a list is the
//! person's click, never automatic.
use std::collections::HashSet;
use std::path::Path;

use super::catalogue_selection::CatalogueInventoryInputs;
use super::configured_catalogues::{
    ConfiguredCatalogue, configured_catalogues, resolve_configured_catalogue_in,
};

/// The extras kinds No-Intro publishes beside a main list.
const EXTRAS_LABELS: &[&str] = &[
    "Multiboot",
    "Video",
    "e-Reader",
    "Play-Yan",
    "Download Play",
];

/// One installed extras list that holds games the person has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtrasProposal {
    /// The system of the list's main sibling.
    pub platform: String,
    /// The extras list to use for that system.
    pub source_id: String,
    pub list_name: String,
    /// Games with no verified result whose saved SHA-1 is in this list.
    pub games: usize,
}

/// `Main list (Label)` split into the main list's name and the label.
fn split_extras_name(name: &str) -> Option<(&str, &str)> {
    let inner = name.strip_suffix(')')?;
    let at = inner.rfind(" (")?;
    let (base, label) = (&inner[..at], &inner[at + 2..]);
    EXTRAS_LABELS.contains(&label).then_some((base, label))
}

pub fn extras_proposals(
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<Vec<ExtrasProposal>, String> {
    extras_proposals_in(&configured_catalogues(inputs), database_path, inputs)
}

/// [`extras_proposals`] with the list of installed catalogues already built.
pub(crate) fn extras_proposals_in(
    configured: &std::collections::HashMap<String, ConfiguredCatalogue>,
    database_path: &Path,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<Vec<ExtrasProposal>, String> {
    let by_name: std::collections::HashMap<&str, &str> = configured
        .values()
        .map(|c| (c.display_name.as_str(), c.source_id.as_str()))
        .collect();
    let conn = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for catalogue in configured.values() {
        super::reaudit::note_progress();
        let Some((base, _)) = split_extras_name(&catalogue.display_name) else {
            continue;
        };
        let (Some(main_id), Ok(extras)) = (
            by_name.get(base),
            resolve_configured_catalogue_in(configured, &catalogue.source_id, inputs),
        ) else {
            continue;
        };
        // Already used for a system, by anyone: nothing to propose.
        if extras.assigned_platform.is_some() {
            continue;
        }
        let Some(platform) = resolve_configured_catalogue_in(configured, main_id, inputs)
            .ok()
            .and_then(|main| main.assigned_platform)
            .and_then(|p| crate::canonical_platform_for_alias(&p).map(str::to_owned))
        else {
            continue;
        };
        let listed: HashSet<String> = extras
            .parsed
            .games
            .iter()
            .flat_map(|g| &g.roms)
            .filter_map(|r| r.sha1.as_deref().map(str::to_ascii_lowercase))
            .collect();
        if listed.is_empty() {
            continue;
        }
        let mut statement = conn
            .prepare(
                "SELECT i.facts_json FROM library_dat_identities i \
                 JOIN platform_assignments p ON p.archive_id = i.archive_id AND p.is_current = 1 \
                 JOIN archives a ON a.id = i.archive_id \
                 WHERE p.platform = ?1 AND i.verification_state = 'no_match' \
                   AND a.last_verified_missing_at IS NULL \
                   AND a.archive_kind <> 'installed_game' \
                   AND i.archive_id NOT IN (SELECT archive_id FROM library_dat_identities \
                                            WHERE verification_state = 'verified_single_match')",
            )
            .map_err(|e| e.to_string())?;
        let games = statement
            .query_map([&platform], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|json| {
                serde_json::from_str::<serde_json::Value>(json)
                    .ok()
                    .and_then(|v| {
                        v["audited_hashes"]["sha1"]
                            .as_str()
                            .map(str::to_ascii_lowercase)
                    })
                    .is_some_and(|sha| listed.contains(&sha))
            })
            .count();
        if games > 0 {
            out.push(ExtrasProposal {
                platform,
                source_id: catalogue.source_id.clone(),
                list_name: catalogue.display_name.clone(),
                games,
            });
        }
    }
    out.sort_by(|a, b| {
        b.games
            .cmp(&a.games)
            .then_with(|| a.list_name.cmp(&b.list_name))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_extras_names_of_a_main_list_are_split() {
        assert_eq!(
            split_extras_name("No-Intro: Nintendo - Game Boy Advance (Multiboot)"),
            Some(("No-Intro: Nintendo - Game Boy Advance", "Multiboot"))
        );
        assert_eq!(
            split_extras_name("No-Intro: Nintendo - Game Boy Advance"),
            None
        );
        assert_eq!(
            split_extras_name("No-Intro: Nintendo - Game Boy Advance (Bitstream)"),
            None
        );
    }
}
