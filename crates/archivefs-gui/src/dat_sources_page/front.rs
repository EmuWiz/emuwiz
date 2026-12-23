//! What a person needs of the catalogue page, below its status: one way to
//! add catalogues, one to bring them up to date, how each kind stays up to
//! date, and the list. Everything else is behind Details.
use super::*;
use archivefs_core::dat::catalogue_status::{Family, FamilyAction, FamilyStatus, UpdateWay};

/// Which part of the page is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatPagePart {
    /// Front and details below each other, as in the setup assistant.
    All,
    Front,
    Details,
}

pub(crate) const ADD: &str = "Add catalogues…";

pub(super) fn show(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    if let Some(error) = &view.load_error {
        widgets::banner(
            ui,
            "Catalogue list could not be loaded",
            &format!(
                "{error}\nShowing an empty list. Saving is disabled so the existing file is not \
                 overwritten."
            ),
            widgets::StatusTone::Blocked,
        );
        ui.add_space(8.0);
    }
    widgets::full_width_card(ui, |ui| {
        ui.label(egui::RichText::new("Your catalogues").size(18.0).strong());
        action = show_buttons(ui, view);
        for asked in [
            show_no_intro_question(ui, view),
            update_all::show_outcome(ui, view),
            show_last_import(ui, view, ui_state),
            put_back::show_put_back(ui, view),
        ] {
            action = action.take().or(asked);
        }
        show_errors(ui, view);
        ui.separator();
        for (status, installed) in family_status_panel::statuses(view) {
            let asked = show_family(ui, view, &status, installed);
            action = action.take().or(asked);
        }
    });
    ui.add_space(8.0);
    save_result::show(ui, &view.save_results);
    if let Some(asked) = show_unsaved(ui, view) {
        action = action.or(Some(asked));
    }
    if let Some(asked) = show_catalogue_list(ui, view, ui_state) {
        action = action.or(Some(asked));
    }
    ui.add_space(8.0);
    action
}

fn show_buttons(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let idle = !view.background_busy && view.load_error.is_none();
    ui.horizontal_wrapped(|ui| {
        let file = widgets::action_button(ui, ADD, widgets::ActionStyle::Secondary, idle)
            .on_hover_text("A pack you downloaded (ZIP) or a single DAT file, from any provider. EmuWiz finds out by itself what it is and sets the system. No game file is changed.")
            .clicked();
        if let Some(path) = crate::ui::picker::Dialog::new()
            .of("add-catalogues")
            .set_title("Choose a downloaded pack (ZIP) or a DAT file")
            .add_filter("Catalogues", &["zip", "dat", "xml"])
            .pick_file_if(ui.ctx(), file)
        {
            action = Some(DatSourcesPageAction::AddCatalogues { path });
        }
        let folder =
            widgets::action_button(ui, "Add a folder…", widgets::ActionStyle::Secondary, idle)
                .on_hover_text("An unpacked TOSEC release, or a folder of DAT files.")
                .clicked();
        if let Some(path) = crate::ui::picker::Dialog::new()
            .of("add-catalogue-folder")
            .set_title("Choose a folder of catalogues")
            .pick_folder_if(ui.ctx(), folder)
        {
            action = Some(DatSourcesPageAction::AddCatalogues { path });
        }
        if let Some(asked) = update_all::show_updates(ui, view) {
            action = Some(asked);
        }
    });
    action
}

fn show_no_intro_question(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let idle = !view.background_busy;
    if let Some(question) = view.no_intro_question {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{question} Use it instead?"));
            if widgets::action_button(ui, "Use it", widgets::ActionStyle::Secondary, idle).clicked()
            {
                action = Some(DatSourcesPageAction::ActivateNoIntroPack);
            }
            if widgets::action_button(ui, "Keep mine", widgets::ActionStyle::Quiet, true).clicked()
            {
                action = Some(DatSourcesPageAction::KeepNoIntroPack);
            }
        });
    } else if let Some((name, _)) = &view.no_intro_selected_pack
        && idle
    {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("No-Intro pack to add: {name}"));
            if widgets::action_button(ui, "Add it", widgets::ActionStyle::Secondary, true).clicked()
            {
                action = Some(DatSourcesPageAction::UseChosenNoIntroPack);
            }
        });
    }
    action
}

/// Why the last thing asked for was not done, whichever import it was.
fn show_errors(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    let errors: std::collections::BTreeSet<&String> = [
        &view.action_error,
        &view.no_intro_action_error,
        &view.tosec_action_error,
        &view.managed_action_error,
    ]
    .into_iter()
    .flatten()
    .collect();
    for error in errors {
        widgets::banner(
            ui,
            "That could not be done",
            error,
            widgets::StatusTone::Blocked,
        );
    }
}

/// One line for a kind of catalogue: whether it is there, how it stays up to
/// date, and at most one button.
fn show_family(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    status: &FamilyStatus,
    installed: usize,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let there = installed > 0;
    let checking = status.family == Family::NoIntro && view.no_intro_checking;
    let line = match status.way {
        _ if checking => no_intro_check::CHECKING,
        UpdateWay::Automatic if there => "Kept up to date by EmuWiz.",
        UpdateWay::Automatic => "Not downloaded yet: use Check for updates.",
        UpdateWay::AutomaticNotSetUp => {
            "Not in use. EmuWiz can download it and keep it up to date."
        }
        UpdateWay::ImportPack if there => {
            "In use. For a newer pack: download it, then add it above."
        }
        UpdateWay::ImportPack => "Not there yet. Download the pack, then add it above.",
        UpdateWay::SuppliedByYou if there => "In use. For a newer list, add its file above.",
        UpdateWay::SuppliedByYou => "Not there yet. Add its file above when you have one.",
    };
    ui.horizontal(|ui| {
        ui.set_min_height(34.0);
        let (mark, tone) = if there || checking {
            ("In use", widgets::StatusTone::Success)
        } else {
            ("Not there", widgets::StatusTone::Pending)
        };
        ui.add_sized(
            [170.0, 20.0],
            egui::Label::new(egui::RichText::new(status.name).strong()).halign(egui::Align::LEFT),
        );
        if !checking {
            widgets::status_badge(ui, mark, tone);
        }
        let label = ui.label(line);
        if let Some(note) = status.provider_note {
            label.on_hover_text(note);
        }
        let idle = !view.background_busy && view.managed_load_error.is_none();
        for next in &status.actions {
            match next {
                FamilyAction::SetUp => {
                    if widgets::action_button(
                        ui,
                        "Download and use",
                        widgets::ActionStyle::Quiet,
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
                        "Open its download page",
                        widgets::ActionStyle::Quiet,
                        true,
                    )
                    .clicked()
                    {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(*url));
                    }
                }
                // The one "Add catalogues" above takes every kind of file.
                FamilyAction::ChoosePack => {}
            }
        }
    });
    action
}

/// Changes to the list that wait for Save; nothing while there are none.
fn show_unsaved(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    if view.dirty {
        widgets::full_width_card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                widgets::status_badge(ui, "Unsaved changes", widgets::StatusTone::Warning);
                let savable = view.load_error.is_none();
                if widgets::action_button(ui, "Save", widgets::ActionStyle::Primary, savable)
                    .clicked()
                {
                    action = Some(DatSourcesPageAction::Save);
                }
                if widgets::action_button(
                    ui,
                    "Discard changes",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    action = Some(DatSourcesPageAction::Revert);
                }
            });
            ui.label("Saving will:");
            for line in &view.pending_consequences {
                ui.label(format!("  • {line}"));
            }
            ui.label(
                egui::RichText::new("Nothing is written until you save.").color(theme::muted(ui)),
            );
        });
        ui.add_space(8.0);
    }
    if let DatSaveState::Failed(message) = &view.save_state {
        widgets::banner(ui, "Save failed", message, widgets::StatusTone::Blocked);
        ui.add_space(8.0);
    }
    action
}
