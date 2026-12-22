//! One plain row per catalogue family: how it is kept up to date and the one
//! next step, from `archivefs_core::dat::catalogue_status`. Reads only what the
//! page already holds; every button is an existing page action.
use super::*;
use archivefs_core::dat::catalogue_status::{
    Family, FamilyAction, FamilyFacts, FamilyStatus, UpdateWay, family_status, top_line,
};

fn installed_in(rows: &[ManagedDatSourceRowView]) -> usize {
    rows.iter()
        .filter(|row| row.configured && row.installed)
        .count()
}

fn configured_in(rows: &[ManagedDatSourceRowView]) -> bool {
    rows.iter().any(|row| row.configured)
}

/// The facts for each family, taken from the page's own view.
pub(super) fn statuses(view: &DatSourcesPageView) -> Vec<FamilyStatus> {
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
        family_status(FamilyFacts {
            family,
            set_up,
            installed,
        })
    })
    .collect()
}

/// A short label for the way a family updates.
fn way_label(way: UpdateWay) -> &'static str {
    match way {
        UpdateWay::Automatic => "Updates itself",
        UpdateWay::AutomaticNotSetUp => "Can update itself",
        UpdateWay::ImportPack => "You download a pack",
        UpdateWay::SuppliedByYou => "You supply the file",
    }
}

pub(super) fn show(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let list = statuses(view);
    let idle = !view.background_busy && view.managed_load_error.is_none();
    widgets::full_width_card(ui, |ui| {
        ui.strong("How each catalogue family stays up to date");
        ui.label(top_line(&list));
        for status in &list {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(status.name);
                ui.weak(way_label(status.way));
            });
            if status.family == Family::NoIntro && view.no_intro_checking {
                ui.label(super::no_intro_check::CHECKING);
            } else {
                ui.label(&status.plain);
            }
            if let Some(note) = status.provider_note {
                ui.weak(note);
            }
            ui.horizontal_wrapped(|ui| {
                for next in &status.actions {
                    match next {
                        FamilyAction::SetUp => {
                            if widgets::action_button(
                                ui,
                                "Set up and download",
                                widgets::ActionStyle::Primary,
                                idle,
                            )
                            .clicked()
                            {
                                action = Some(DatSourcesPageAction::SetUpCatalogueFamily {
                                    family: status.family,
                                });
                            }
                        }
                        FamilyAction::OpenProviderPage(url) => {
                            if widgets::action_button(
                                ui,
                                "Open provider page",
                                widgets::ActionStyle::Secondary,
                                true,
                            )
                            .clicked()
                            {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(*url));
                            }
                        }
                        FamilyAction::ChoosePack => {
                            if let Some(chosen) = choose_pack(ui, status.family, idle) {
                                action = Some(chosen);
                            }
                        }
                    }
                }
            });
        }
    });
    action
}

/// The existing import for a family. Families whose import lives further down
/// the page say so rather than offering a second way in.
fn choose_pack(ui: &mut egui::Ui, family: Family, idle: bool) -> Option<DatSourcesPageAction> {
    match family {
        Family::Tosec => {
            let clicked = widgets::action_button(
                ui,
                "Choose the downloaded pack…",
                widgets::ActionStyle::Primary,
                idle,
            )
            .clicked();
            if let Some(path) = crate::ui::picker::Dialog::new()
                .set_title("Choose the TOSEC release pack ZIP")
                .add_filter("ZIP", &["zip"])
                .pick_file_if(ui.ctx(), clicked)
            {
                return Some(DatSourcesPageAction::ImportTosecPackOneStep { path });
            }
        }
        Family::Fbneo => {
            let clicked = widgets::action_button(
                ui,
                "Choose the FBNeo DAT…",
                widgets::ActionStyle::Primary,
                idle,
            )
            .clicked();
            if let Some(path) = crate::ui::picker::Dialog::new()
                .set_title("Choose an FBNeo DAT")
                .pick_file_if(ui.ctx(), clicked)
            {
                return Some(DatSourcesPageAction::ImportManagedFbneo { path });
            }
        }
        _ => {
            ui.weak("Use the import below to choose the downloaded file.");
        }
    }
    None
}
