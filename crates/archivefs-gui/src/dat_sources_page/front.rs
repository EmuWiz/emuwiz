//! What a person needs of the catalogue page, below its status: one way to
//! add catalogues, one to bring them up to date, how each kind stays up to
//! date, and the list. Everything else is behind Details.
use super::*;
use archivefs_core::dat::catalogue_recognition::same_platform;
use archivefs_core::dat::catalogue_status::{Family, FamilyAction, FamilyStatus, UpdateWay};
use archivefs_core::dat::catalogue_support::CatalogueSupport;
use archivefs_core::dat::model::DatEcosystem;

/// Which part of the page is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatPagePart {
    /// All below each other, as in the setup assistant.
    All,
    /// "Your systems", above everything else.
    Systems,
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
        if let Some(asked) = show_summary(ui, view) {
            action = action.take().or(Some(asked));
        }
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

/// The list a system still needs although another of its lists is there.
pub(crate) fn needed_sentence(
    needed: &archivefs_core::dat::catalogue_support::NeededCatalogue,
) -> String {
    let mut name = needed.name.clone();
    if let Some(first) = name.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    format!("{name} is not there yet. {}", needed.why)
}

/// Said when EmuWiz knows no catalogue for the system at all.
const NO_CATALOGUE_KNOWN: &str = "EmuWiz knows no catalogue for this system, so there is nothing to get here. The game can still be played.";

/// "Catalogue: Redump." or "Catalogues: Redump and No-Intro." for the system.
fn catalogue_names(ecosystems: &[DatEcosystem]) -> Option<String> {
    let names: Vec<&str> = ecosystems.iter().map(|e| e.label()).collect();
    match names.as_slice() {
        [] => None,
        [one] => Some(format!("Catalogue: {one}.")),
        many => Some(format!("Catalogues: {}.", many.join(" and "))),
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
            if let Some(names) = catalogue_names(&row.support.ecosystems) {
                ui.strong(names);
            }
            ui.label(&row.support.explanation);
            if let Some(needed) = &row.needed {
                ui.label(needed_sentence(needed));
            }
            if !row.lists.asked.is_empty() || !row.lists.left_out.is_empty() {
                your_systems::show_lists(ui, &system, &row.lists);
            }
        }
        None if view.coverage_loading => {
            ui.weak("Looking up what there is for this system\u{2026}");
        }
        None => {
            ui.label(NO_CATALOGUE_KNOWN);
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
        } else if let Some(link) = row
            .needed
            .as_ref()
            .and_then(|needed| needed.source_link)
            .or(row.support.source_link)
            .filter(|_| {
                row.needed.is_some() || row.support.state != CatalogueSupport::InstalledWorking
            })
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
/// The three groups the rows below fall into, in one line each: what works,
/// what needs the person, and what EmuWiz does by itself. Counts only what
/// the page already holds; every family has its own row and button below.
pub(super) struct Summary {
    pub working: Vec<&'static str>,
    /// Things that need a press or a decision now.
    pub needs_you: Vec<String>,
    /// Kinds with no catalogue yet that only the person can supply.
    pub to_set_up: Vec<&'static str>,
    /// Kinds EmuWiz fetches itself.
    pub by_itself: Vec<&'static str>,
}

pub(super) fn summary(view: &DatSourcesPageView) -> Summary {
    use archivefs_core::dat::catalogue_status::{Family, UpdateWay};
    let mut summary = Summary {
        working: Vec::new(),
        needs_you: Vec::new(),
        to_set_up: Vec::new(),
        by_itself: Vec::new(),
    };
    for (status, installed) in family_status_panel::statuses(view) {
        let ready = view.ready_pack.is_some() && status.family == Family::Tosec;
        if installed > 0 {
            summary.working.push(status.name);
        }
        if ready {
            summary.needs_you.push(format!(
                "{}: a downloaded pack is ready to use (press Use it below)",
                status.name
            ));
        } else if installed == 0 {
            match status.way {
                UpdateWay::Automatic | UpdateWay::AutomaticNotSetUp => {
                    summary.by_itself.push(status.name)
                }
                UpdateWay::ImportPack | UpdateWay::SuppliedByYou => {
                    summary.to_set_up.push(status.name)
                }
            }
        }
    }
    if view.load_error.is_some() {
        summary
            .needs_you
            .push("The catalogue list could not be loaded".to_string());
    }
    summary
}

/// The first line of the summary when no family row is working: a catalogue in
/// the list that is valid, switched on and set to a system is in use, so the
/// line must not say none is. `None` when a family row says what works.
pub(super) fn in_use_line(no_family_working: bool, in_use_in_list: usize) -> Option<String> {
    match (no_family_working, in_use_in_list) {
        (false, _) => None,
        (true, 0) => Some("No catalogue is in use yet.".to_string()),
        (true, 1) => Some("1 catalogue is in use (see the list of catalogues below).".to_string()),
        (true, n) => Some(format!(
            "{n} catalogues are in use (see the list of catalogues below)."
        )),
    }
}

fn show_summary(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let summary = summary(view);
    let line = |ui: &mut egui::Ui, mark: &str, tone, text: String| {
        ui.horizontal_wrapped(|ui| {
            widgets::status_badge(ui, mark, tone);
            ui.add(egui::Label::new(text).wrap());
        });
    };
    // A "Working" mark beside "nothing is in use" would read as a
    // contradiction: with nothing in use the line is plain words.
    // A catalogue added as a single file is in use too, though no family
    // row counts it: the list below says so, so this line must not deny it.
    let in_use_in_list = view
        .rows
        .iter()
        .filter(|row| {
            row.enabled
                && row.platform_id.is_some()
                && matches!(
                    row.health_state,
                    DatHealthState::Valid | DatHealthState::ValidWithWarnings
                )
        })
        .count();
    if let Some(said) = in_use_line(summary.working.is_empty(), in_use_in_list) {
        ui.label(said);
    } else {
        line(
            ui,
            "Working",
            widgets::StatusTone::Success,
            summary.working.join(", "),
        );
    }
    if !summary.needs_you.is_empty() {
        line(
            ui,
            "Needs you",
            widgets::StatusTone::Warning,
            summary.needs_you.join(" · "),
        );
    }
    if !summary.to_set_up.is_empty() {
        line(
            ui,
            "To set up",
            widgets::StatusTone::Pending,
            format!(
                "{} (add a downloaded pack or file for each you want)",
                summary.to_set_up.join(", ")
            ),
        );
    }
    if !summary.by_itself.is_empty() {
        ui.horizontal_wrapped(|ui| {
            widgets::status_badge(ui, "EmuWiz can do it", widgets::StatusTone::Info);
            let when = if update_all::weekly_by_itself(view) {
                "EmuWiz fetches these by itself every week"
            } else {
                "EmuWiz can fetch these"
            };
            ui.label(format!("{}: {when}.", summary.by_itself.join(", ")));
            if widgets::action_button(
                ui,
                "Fetch now",
                widgets::ActionStyle::Secondary,
                !view.background_busy && view.managed_load_error.is_none(),
            )
            .clicked()
            {
                action = Some(DatSourcesPageAction::UpdateAllManagedDats);
            }
        });
    }
    action
}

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
mod system_catalogue_tests {
    use super::*;
    use archivefs_core::dat::catalogue_support::platform_catalogue_support;

    #[test]
    fn the_catalogue_is_named_and_several_are_all_named() {
        assert_eq!(catalogue_names(&[]), None);
        assert_eq!(
            catalogue_names(&[DatEcosystem::Redump]).as_deref(),
            Some("Catalogue: Redump.")
        );
        assert_eq!(
            catalogue_names(&[DatEcosystem::Redump, DatEcosystem::NoIntro]).as_deref(),
            Some("Catalogues: Redump and No-Intro.")
        );
    }

    #[test]
    fn a_system_with_no_known_catalogue_is_told_so_instead_of_an_empty_page() {
        let support =
            platform_catalogue_support("Thomson MO", &Default::default(), &Default::default());
        assert!(support.ecosystems.is_empty());
        assert!(catalogue_names(&support.ecosystems).is_none());
        assert!(NO_CATALOGUE_KNOWN.contains("no catalogue"));
    }

    #[test]
    fn the_names_shown_come_from_the_existing_assignment() {
        let support = platform_catalogue_support("PSX", &Default::default(), &Default::default());
        let names = catalogue_names(&support.ecosystems).unwrap();
        assert!(names.contains("Redump"), "{names}");
    }
}
