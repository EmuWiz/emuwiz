//! What a person needs of the catalogue page, below its status: one way to
//! add catalogues, one to bring them up to date, how each kind stays up to
//! date, and the list. Everything else is behind Details.
use super::*;
use archivefs_core::dat::catalogue_recognition::same_platform;
use archivefs_core::dat::catalogue_status::{Family, FamilyAction, FamilyStatus, UpdateWay};
use archivefs_core::dat::catalogue_support::CatalogueSupport;

/// Which part of the page is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatPagePart {
    /// All below each other, as in the setup assistant.
    All,
    Front,
    /// The list of catalogues with its search.
    List,
    /// What there is for the system of the game the page was opened for.
    System,
    Details,
}

pub(crate) const ADD: &str = "Add catalogues…";

/// How to get a kind of catalogue that is not there, said in its own line; two
/// kinds can say the same.
pub(crate) const NOT_THERE: [&str; 3] = [
    "EmuWiz can download it and keep it up to date.",
    "Download the pack, then add it above.",
    "Add its file above when you have one.",
];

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
        for line in &view.added_lists {
            ui.add(egui::Label::new(egui::RichText::new(line).weak()).wrap());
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
    action
}

pub(super) fn show_list(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let action = show_catalogue_list(ui, view, ui_state);
    ui.add_space(8.0);
    action
}

fn show_buttons(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let idle = !view.background_busy && view.load_error.is_none();
    ui.horizontal_wrapped(|ui| {
        let file = widgets::action_button(ui, ADD, widgets::ActionStyle::Secondary, idle)
            .on_hover_text("A pack you downloaded (ZIP) or the file of one catalogue (DAT), from any provider: No-Intro, TOSEC, Redump, MAME, FBNeo or the Amiga's WHDLoad list. EmuWiz finds out by itself what it is and sets the system. No game file is changed.")
            .clicked();
        if let Some(path) = crate::ui::picker::Dialog::new()
            .of("add-catalogues")
            .set_title("Choose a downloaded pack (ZIP) or a catalogue file")
            .add_filter("Catalogues", &["zip", "dat", "xml"])
            .pick_file_if(ui.ctx(), file)
        {
            action = Some(DatSourcesPageAction::AddCatalogues { path });
        }
        let folder =
            widgets::action_button(ui, "Add a folder…", widgets::ActionStyle::Secondary, idle)
                .on_hover_text("An unpacked TOSEC release, or a folder of catalogue files.")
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

/// Said when EmuWiz has no entry for the system at all.
pub(crate) const NONE_KNOWN: &str = "EmuWiz knows no catalogue for this system, so there is nothing to download here. If you have a catalogue file for it, add it with \u{201c}Add catalogues\u{2026}\u{201d} below; the games can still be played and organised.";

/// One sentence on what a kind of catalogue is, for choosing between two.
pub(crate) fn kind_in_words(ecosystem: archivefs_core::dat::model::DatEcosystem) -> &'static str {
    use archivefs_core::dat::model::DatEcosystem::*;
    match ecosystem {
        NoIntro => "No-Intro: exact copies of cartridge and ROM games, one entry per release.",
        Redump => "Redump: exact images of disc games, checked against the original discs.",
        Tosec => "TOSEC: home-computer and older formats, with many versions and variants.",
        MAMESoftwareList | MAMEArcade => {
            "MAME: lists made for the MAME emulator; names are short codes."
        }
        FBNeo => "FinalBurn Neo: arcade lists made for the FinalBurn Neo emulator.",
        GenericLogiqx | GenericClrMamePro => "A general catalogue file of known games.",
    }
}

/// The system of the game the person came from: what checks it now, and the
/// next step when nothing does.
pub(super) fn show_system(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let system = ui_state.for_system.clone()?;
    let mut action = None;
    let its: Vec<_> = view
        .rows
        .iter()
        .filter(|row| {
            row.enabled
                && row
                    .platform_id
                    .as_deref()
                    .is_some_and(|of| same_platform(of, &system))
        })
        .collect();
    let there = its.len();
    if there > 0 {
        ui.label(if there == 1 {
            "1 catalogue is there for this system.".to_string()
        } else {
            format!("{there} catalogues are there for this system.")
        });
    }
    let known = view
        .catalogue_coverage
        .iter()
        .find(|row| same_platform(&row.support.platform, &system));
    match known {
        Some(row) => {
            ui.label(&row.support.explanation);
            // Two kinds of catalogue fit one system: each is named, with what
            // makes it different.
            if row.support.ecosystems.len() > 1 {
                ui.label("More than one catalogue fits this system:");
                for ecosystem in &row.support.ecosystems {
                    ui.label(kind_in_words(*ecosystem));
                }
            }
        }
        None if view.coverage_loading => {
            ui.weak("Looking up what there is for this system\u{2026}");
        }
        None => {
            ui.label(NONE_KNOWN);
        }
    }
    ui.horizontal_wrapped(|ui| {
        if there > 0
            && widgets::action_button(
                ui,
                "Show them in the list",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked()
        {
            let shown = its.iter().find_map(|row| row.platform_display.as_deref());
            ui_state.show_entry(shown.unwrap_or(&system));
        }
        let Some(row) = known else { return };
        let idle = !view.background_busy && view.managed_load_error.is_none();
        if row.support.state == CatalogueSupport::AvailableNotInstalled
            && widgets::action_button(ui, "Download and use", widgets::ActionStyle::Primary, idle)
                .clicked()
        {
            action = Some(DatSourcesPageAction::SetUpSystemCatalogue {
                platform: system.clone(),
            });
        } else if row.support.state != CatalogueSupport::InstalledWorking
            && let Some(link) = row.support.source_link
        {
            if widgets::action_button(
                ui,
                "Open its download page",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(link));
            }
            ui.label(format!(
                "Then add the file with \u{201c}{ADD}\u{201d} below."
            ));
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
    if view.no_intro_replaced {
        ui.horizontal_wrapped(|ui| {
            ui.label("The new No-Intro pack is used now.");
            if widgets::action_button(ui, "Undo", widgets::ActionStyle::Secondary, idle).clicked() {
                action = Some(DatSourcesPageAction::RollbackNoIntroPack);
            }
        });
    }
    // One that was read in an earlier session and never taken into use.
    let left = (view.no_intro_staged.is_some() && idle)
        .then_some(view.no_intro_staged_comparison)
        .flatten()
        .filter(|is| *is == NoIntroPackComparison::NoActiveSnapshot)
        .map(|_| "A No-Intro pack was read, but is not used yet.");
    if let Some(question) = view.no_intro_question.as_deref().or(left) {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{question} Do you want to use it?"));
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
    let ready = view
        .ready_pack
        .as_ref()
        .filter(|_| status.family == Family::Tosec);
    let ready_line = ready.map(|pack| pack.line(installed));
    let line = match status.way {
        _ if ready_line.is_some() => ready_line.as_deref().unwrap_or_default(),
        _ if checking => no_intro_check::CHECKING,
        UpdateWay::Automatic if there => "Kept up to date by EmuWiz.",
        UpdateWay::Automatic => "Not downloaded yet: use Check for updates.",
        UpdateWay::AutomaticNotSetUp => NOT_THERE[0],
        UpdateWay::ImportPack if there => "For a newer pack: download it, then add it above.",
        UpdateWay::ImportPack => NOT_THERE[1],
        UpdateWay::SuppliedByYou if there => "For a newer list, add its file above.",
        UpdateWay::SuppliedByYou => NOT_THERE[2],
    };
    // In a narrow window what does not fit goes on the next line.
    ui.horizontal_wrapped(|ui| {
        let (mark, tone) = if there || checking {
            ("In use", widgets::StatusTone::Success)
        } else if ready.is_some() {
            ("Not in use yet", widgets::StatusTone::Pending)
        } else {
            ("Not there", widgets::StatusTone::Pending)
        };
        let column = |ui: &mut egui::Ui, width: f32, add: &dyn Fn(&mut egui::Ui)| {
            ui.allocate_ui_with_layout(
                egui::vec2(width, 24.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(width);
                    add(ui);
                },
            );
        };
        column(ui, 180.0, &|ui| {
            ui.strong(status.name);
        });
        if !checking {
            column(ui, 84.0, &|ui| widgets::status_badge(ui, mark, tone));
        }
        let label = ui.label(line);
        if let Some(note) = status.provider_note {
            label.on_hover_text(note);
        }
        if let Some(pack) = ready
            && widgets::action_button(
                ui,
                "Use it",
                widgets::ActionStyle::Secondary,
                !view.background_busy,
            )
            .on_hover_text("Your games are then checked again, and some results can change. You can undo this.")
            .clicked()
        {
            action = Some(DatSourcesPageAction::UseImportedPack {
                pack_id: pack.pack_id.clone(),
            });
        }
        let idle = !view.background_busy && view.managed_load_error.is_none();
        for next in &status.actions {
            match next {
                FamilyAction::SetUp => {
                    if widgets::action_button(
                        ui,
                        "Download and use",
                        widgets::ActionStyle::Secondary,
                        idle,
                    )
                    .clicked()
                    {
                        action = Some(DatSourcesPageAction::SetUpCatalogueFamily {
                            family: status.family,
                        });
                    }
                }
                // First the pack that is here already.
                FamilyAction::OpenProviderPage(_) if ready.is_some() => {}
                FamilyAction::OpenProviderPage(url) => {
                    if widgets::action_button(
                        ui,
                        "Open its download page",
                        widgets::ActionStyle::Secondary,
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
        action = action.or(show_read_again(ui, view, message));
        ui.add_space(8.0);
    }
    action
}

#[cfg(test)]
mod system_words_tests {
    use super::{NONE_KNOWN, kind_in_words};
    use archivefs_core::dat::model::DatEcosystem;

    #[test]
    fn two_kinds_of_catalogue_are_told_apart_in_one_sentence_each() {
        let no_intro = kind_in_words(DatEcosystem::NoIntro);
        let redump = kind_in_words(DatEcosystem::Redump);
        assert!(no_intro.starts_with("No-Intro"));
        assert!(redump.starts_with("Redump"));
        assert_ne!(no_intro, redump);
    }

    #[test]
    fn a_system_with_no_known_catalogue_is_told_so_plainly() {
        assert!(NONE_KNOWN.contains("knows no catalogue for this system"));
        assert!(NONE_KNOWN.contains("Add catalogues"));
    }
}
