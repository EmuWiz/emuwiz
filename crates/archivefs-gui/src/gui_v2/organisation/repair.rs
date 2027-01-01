//! Native Organisation host for the established repair controllers.
use super::*;

pub(super) fn show(app: &mut App, ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        if ui.button("Back to Organisation").clicked() {
            app.organisation.view = OrganisationView::Landing;
        }
        if ui
            .selectable_label(
                app.organisation.view == OrganisationView::RepairReview,
                "Repair Review",
            )
            .clicked()
        {
            app.organisation.view = OrganisationView::RepairReview;
        }
        if ui
            .selectable_label(
                app.organisation.view == OrganisationView::RepairHistory,
                "Repair History",
            )
            .clicked()
        {
            app.organisation.view = OrganisationView::RepairHistory;
        }
        // One place finds, moves and puts back copies.
        if ui.selectable_label(false, "Duplicates").clicked() {
            app.go(Route::Section(Section::Duplicates));
        }
        if ui
            .selectable_label(
                app.organisation.view == OrganisationView::DatNameReview,
                "DAT name review",
            )
            .clicked()
        {
            app.organisation.view = OrganisationView::DatNameReview;
        }
    });
    ui.label("Preview is read-only; Apply and Undo require confirmation. Leaving this page does not cancel accepted work.");
    let workflows = app.native_workflows.get_or_insert_with(|| {
        Box::new(super::super::native_workflows::NativeWorkflows::new(
            ui.ctx().clone(),
        ))
    });
    match app.organisation.view {
        OrganisationView::DatNameReview => workflows.show_dat_name_review(ui),
        OrganisationView::RepairHistory => workflows.show_native_repair_history(ui),
        _ => workflows.show_native_repair_review(ui),
    }
}
