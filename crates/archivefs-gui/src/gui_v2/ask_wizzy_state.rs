//! What Mr Wizzy knows about the person's library, for his next-step advice.
//! Reads only counts the loaded library already holds: no scan, no disk or
//! network access, nothing that can block the window. Anything not yet read is
//! left unset, so Mr Wizzy says nothing about it instead of guessing.
use archivefs_core::facts::CollectionSummary;

use super::library::Library;

/// The collection as the loaded library describes it. Before a library is
/// loaded everything stays unset.
pub(super) fn collection_summary(library: &Library) -> CollectionSummary {
    if library.games.is_empty() && library.sources == 0 {
        return CollectionSummary::default();
    }
    let v = &library.verification;
    CollectionSummary {
        games: Some(library.total()),
        verified_games: Some(v.verified),
        // Not known before storage has been looked at.
        unavailable_games: (!library.games.iter().any(|game| game.storage_pending))
            .then(|| library.unavailable.values().sum()),
        systems_without_catalogue: systems_without_catalogue(library),
        // Emulators and unlinked saves live elsewhere in the app: left unset
        // until their owners pass them in.
        ..Default::default()
    }
}

/// How many of the library's systems have no installed catalogue. Unknown when
/// the catalogue list could not be read or has an entry that cannot be placed:
/// "none installed" is then not provable.
fn systems_without_catalogue(library: &Library) -> Option<usize> {
    let inventory = library.identity_context.inventory.as_ref()?;
    if inventory.has_unattributed {
        return None;
    }
    Some(
        library
            .platforms
            .keys()
            .filter(|name| !inventory.platforms.contains(&name.to_lowercase()))
            .count(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::library::IdentityContext;
    use super::*;
    use archivefs_core::identity_attention::ReferenceInventory;

    #[test]
    fn nothing_is_said_before_a_library_is_loaded() {
        let s = collection_summary(&Library::default());
        assert_eq!(s.games, None);
        assert_eq!(s.unavailable_games, None);
        assert!(!s.emulators_known);
    }

    #[test]
    fn the_counts_come_straight_from_the_loaded_library() {
        let library = Library {
            sources: 1,
            unavailable: [("NES".to_string(), 3), ("SNES".to_string(), 2)]
                .into_iter()
                .collect(),
            platforms: [("NES".to_string(), 10), ("Saturn".to_string(), 4)]
                .into_iter()
                .collect(),
            identity_context: IdentityContext {
                inventory: Some(ReferenceInventory {
                    platforms: ["nes".to_string()].into_iter().collect(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let s = collection_summary(&library);
        assert_eq!(s.unavailable_games, Some(5));
        assert_eq!(s.systems_without_catalogue, Some(1));
    }

    #[test]
    fn an_unreadable_or_unplaceable_catalogue_list_proves_nothing() {
        let mut library = Library {
            sources: 1,
            platforms: [("NES".to_string(), 1)].into_iter().collect(),
            ..Default::default()
        };
        assert_eq!(collection_summary(&library).systems_without_catalogue, None);
        library.identity_context.inventory = Some(ReferenceInventory {
            has_unattributed: true,
            ..Default::default()
        });
        assert_eq!(collection_summary(&library).systems_without_catalogue, None);
    }
}
