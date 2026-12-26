//! One plain row per catalogue family: how it is kept up to date and the one
//! next step, from `archivefs_core::dat::catalogue_status`. Reads only what the
//! page already holds; every button is an existing page action.
use super::*;
use archivefs_core::dat::catalogue_status::{Family, FamilyFacts, FamilyStatus, family_status};

fn installed_in(rows: &[ManagedDatSourceRowView]) -> usize {
    rows.iter()
        .filter(|row| row.configured && row.installed)
        .count()
}

fn configured_in(rows: &[ManagedDatSourceRowView]) -> bool {
    rows.iter().any(|row| row.configured)
}

/// The facts for each family, taken from the page's own view.
pub(super) fn statuses(view: &DatSourcesPageView) -> Vec<(FamilyStatus, usize)> {
    let mame: Vec<_> = view
        .managed_rows
        .iter()
        .filter(|row| row.provider == ManagedDatProvider::MameSoftwareList)
        .cloned()
        .collect();
    [
        (
            Family::NoIntro,
            false,
            usize::from(view.no_intro_installed.is_some()),
        ),
        (Family::Tosec, false, view.tosec_packs.len()),
        (
            Family::RedumpGames,
            false,
            installed_in(&view.redump_game_rows),
        ),
        (
            Family::RedumpBios,
            configured_in(&view.redump_bios_rows),
            installed_in(&view.redump_bios_rows),
        ),
        (Family::MameLists, configured_in(&mame), installed_in(&mame)),
        (Family::Fbneo, false, installed_in(&view.fbneo_rows)),
    ]
    .into_iter()
    .map(|(family, set_up, installed)| {
        let status = family_status(FamilyFacts {
            family,
            set_up,
            installed,
        });
        (status, installed)
    })
    .collect()
}
