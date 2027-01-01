//! The maintenance part of Blue's Emulator updates page: automatic-update
//! preferences, pin/rollback status, bulk and per-emulator update actions for
//! Flatpaks and distribution packages. All logic lives in
//! `archivefs_core::emulator_maintenance`; this only presents it and runs the
//! slow parts on the shared worker.

use super::{EmulatorInventoryPageState, Intent, JobDone};
use archivefs_core::emulator_maintenance::{
    self as maint, FlatpakUpdateRecord, MaintenancePrefs, UpdateLane, UpdateTrigger,
};
use archivefs_core::emulator_update::UpdateResult;
use eframe::egui;
use std::path::PathBuf;

pub(super) enum MaintIntent {
    SetAutoCheck(bool),
    SetAutoInstall(bool),
    SetOptOut(String, bool),
    Resume(String),
    UpdateFlatpak {
        app_id: String,
        emulator: String,
    },
    UpdateAllFlatpaks,
    PreviewDistribution {
        package: String,
        emulator: String,
        executable: PathBuf,
    },
    UpdateDistribution {
        package: String,
        emulator: String,
        executable: PathBuf,
        accept_no_rollback: bool,
    },
    CancelDistribution,
    RollbackFlatpak(Box<FlatpakUpdateRecord>),
    /// Ask apt (read-only) what putting the earlier version back would do.
    PreviewRollbackDistribution(Box<maint::DistributionUpdateRecord>, PathBuf),
    RollbackDistribution(
        Box<maint::DistributionUpdateRecord>,
        PathBuf,
        Box<maint::AptRollbackPreview>,
    ),
    CancelRollbackDistribution,
    RestorePending(Box<maint::PendingFlatpakUpdate>),
}

/// A package update the player has been shown and may confirm.
pub(super) struct AptPending {
    package: String,
    emulator: String,
    executable: PathBuf,
    preview: maint::AptPreview,
}

/// A package roll-back the player has been shown and may confirm.
pub(super) struct AptRollbackPending {
    record: maint::DistributionUpdateRecord,
    executable: PathBuf,
    preview: maint::AptRollbackPreview,
}

fn prefs_file() -> Option<PathBuf> {
    MaintenancePrefs::default_path()
}

/// What one Flatpak update is reported as: "updated" only when the installed
/// build really changed.
fn one_flatpak_words(emulator: &str, changed: bool) -> String {
    if changed {
        format!("{emulator} updated. Undo is available.")
    } else {
        format!("{emulator} already is the newest version. Nothing was changed.")
    }
}

/// The result of "Update all": each group is named only when it has members.
fn all_flatpaks_words(
    done: &[String],
    current: &[String],
    failed: &[String],
) -> Result<String, String> {
    let mut words = Vec::new();
    if !done.is_empty() {
        words.push(format!("Updated: {}.", done.join(", ")));
    }
    if !current.is_empty() {
        words.push(format!(
            "Already the newest version: {}.",
            current.join(", ")
        ));
    }
    if failed.is_empty() {
        if words.is_empty() {
            words.push("Nothing needed an update.".into());
        }
        return Ok(words.join(" "));
    }
    words.push(format!("Not updated: {}", failed.join("; ")));
    Err(words.join(" "))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl EmulatorInventoryPageState {
    fn prefs(&mut self) -> &MaintenancePrefs {
        self.blue.prefs.get_or_insert_with(|| {
            prefs_file()
                .map(|p| MaintenancePrefs::load(&p))
                .unwrap_or_default()
        })
    }

    /// A check finished: remember when, and refresh the Undo list.
    pub(super) fn note_check_finished(&mut self) {
        if let Some(file) = prefs_file() {
            self.blue.prefs = MaintenancePrefs::update(&file, |p| p.last_check_unix = now()).ok();
        }
        self.refresh_maintenance_records();
    }

    /// Reads the Undo records and unfinished-update markers from disk. Done
    /// when the page opens and after every action.
    pub(super) fn refresh_maintenance_records(&mut self) {
        let dir = maint::default_record_dir();
        self.blue.flatpak_records = dir
            .as_deref()
            .map(maint::latest_flatpak_records)
            .unwrap_or_default();
        self.blue.apt_records = dir
            .as_deref()
            .map(maint::latest_distribution_records)
            .unwrap_or_default();
        self.blue.pending = dir
            .as_deref()
            .map(maint::pending_flatpak_updates)
            .unwrap_or_default();
    }

    pub(super) fn blue_maintenance(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        intent: &mut Option<Intent>,
    ) {
        let prefs = self.prefs().clone();
        ui.separator();
        ui.strong("Automatic maintenance");
        if let Some(report) = maint::latest_scheduled_report() {
            let done = if report.installed.is_empty() {
                "none".to_string()
            } else {
                report.installed.join(", ")
            };
            ui.small(format!(
                "Last automatic check found {} update(s); installed automatically: {done}.",
                report.plan.len()
            ));
        }
        let mut auto_check = prefs.auto_check;
        if ui
            .checkbox(
                &mut auto_check,
                "Look for emulator updates automatically (once a day)",
            )
            .changed()
        {
            *intent = Some(Intent::Maint(MaintIntent::SetAutoCheck(auto_check)));
        }
        let mut auto_install = prefs.auto_install;
        if ui
            .checkbox(
                &mut auto_install,
                "Install safe updates automatically (your own Flatpaks; always with Undo)",
            )
            .changed()
        {
            *intent = Some(Intent::Maint(MaintIntent::SetAutoInstall(auto_install)));
        }
        ui.small(
            "Turning these off never stops you updating, rolling back or recovering by hand. \
             Programs installed by your Linux system always ask for your password and are never automatic.",
        );
        for (emulator, version) in &prefs.held_back {
            if crate::gui_v2::setup_target::hides(ui.ctx(), emulator) {
                continue;
            }
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 178, 76),
                    format!(
                        "{emulator}: rolled back from {version}; pinned. Newer versions are still looked for."
                    ),
                );
                if ui
                    .add_enabled(!busy, egui::Button::new("Resume automatic updates"))
                    .clicked()
                {
                    *intent = Some(Intent::Maint(MaintIntent::Resume(emulator.clone())));
                }
            });
        }
        let mut names: Vec<String> = self
            .inventory
            .iter()
            .flat_map(|i| {
                i.installations
                    .iter()
                    .map(|x| x.emulator.label().to_string())
            })
            .chain(self.blue.plan.iter().map(|p| p.emulator.clone()))
            .collect();
        names.sort_unstable();
        names.dedup();
        names.retain(|name| !crate::gui_v2::setup_target::hides(ui.ctx(), name));
        for name in names {
            let name = name.as_str();
            let mut opted_out = prefs.opted_out.contains(name);
            if ui
                .checkbox(&mut opted_out, format!("Never update {name} automatically"))
                .changed()
            {
                *intent = Some(Intent::Maint(MaintIntent::SetOptOut(
                    name.to_string(),
                    opted_out,
                )));
            }
        }
        let flatpaks = self
            .blue
            .plan
            .iter()
            .filter(|p| {
                matches!(p.lane, UpdateLane::FlatpakUser { .. })
                    && !prefs.is_held(&p.emulator, &p.to)
            })
            .count();
        if flatpaks > 0
            && !crate::gui_v2::setup_target::is_alone(ui.ctx())
            && ui
                .add_enabled(
                    !busy,
                    egui::Button::new(format!("Update all my Flatpak emulators ({flatpaks})")),
                )
                .on_hover_text("Each one is recorded first so it can be rolled back.")
                .clicked()
        {
            *intent = Some(Intent::Maint(MaintIntent::UpdateAllFlatpaks));
        }
        for record in &self.blue.flatpak_records {
            if crate::gui_v2::setup_target::hides(ui.ctx(), &record.emulator) {
                continue;
            }
            let label = record.emulator.clone();
            let from = record
                .from_version
                .clone()
                .unwrap_or_else(|| "the earlier version".into());
            if ui
                .add_enabled(!busy, egui::Button::new(format!("Roll back {label} to {from}")))
                .on_hover_text("Puts the previous version back and pins it so it is not reinstalled by itself.")
                .clicked()
            {
                *intent = Some(Intent::Maint(MaintIntent::RollbackFlatpak(Box::new(record.clone()))));
            }
        }
        for rec in &self.blue.apt_records {
            if crate::gui_v2::setup_target::hides(ui.ctx(), &rec.emulator) {
                continue;
            }
            let exe = self
                .inventory
                .iter()
                .flat_map(|i| i.installations.iter())
                .find(|x| x.emulator.label() == rec.emulator)
                .map(|x| x.executable_path.clone());
            let text = format!(
                "Roll back {} to {} (system package)",
                rec.emulator, rec.from_version
            );
            let tip = "Shows exactly what would change first, then asks for your password and puts the earlier package version back. Only possible while the repositories still carry it, and never if anything would have to be removed.";
            match exe {
                Some(exe) => {
                    if ui
                        .add_enabled(!busy, egui::Button::new(text))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        *intent = Some(Intent::Maint(MaintIntent::PreviewRollbackDistribution(
                            Box::new(rec.clone()),
                            exe,
                        )));
                    }
                }
                None => {
                    ui.add_enabled(false, egui::Button::new(text))
                        .on_hover_text("EmuWiz cannot find this program right now, so it cannot check that it is closed.");
                }
            }
        }
        for p in &self.blue.pending {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 178, 76),
                    format!("{}: an update did not finish.", p.app_id),
                );
                if ui
                    .add_enabled(!busy, egui::Button::new("Put back"))
                    .on_hover_text("Returns it to the version it had before the update started.")
                    .clicked()
                {
                    *intent = Some(Intent::Maint(MaintIntent::RestorePending(Box::new(
                        p.clone(),
                    ))));
                }
            });
        }
        self.apt_confirmation(ui, busy, intent);
        self.apt_rollback_confirmation(ui, busy, intent);
        ui.separator();
    }

    /// Per-row actions under an available update.
    pub(super) fn maintenance_actions(
        &self,
        ui: &mut egui::Ui,
        busy: bool,
        result: &UpdateResult,
        intent: &mut Option<Intent>,
    ) {
        let Some(planned) = self
            .blue
            .plan
            .iter()
            .find(|p| p.executable_path == result.executable_path)
        else {
            return;
        };
        if self
            .blue
            .prefs
            .as_ref()
            .is_some_and(|p| p.is_held(&planned.emulator, &planned.to))
        {
            ui.small("You rolled back from this version, so it is not installed automatically.");
        }
        match &planned.lane {
            UpdateLane::FlatpakUser { app_id } => {
                if ui
                    .add_enabled(!busy, egui::Button::new("Update this Flatpak"))
                    .on_hover_text("Uses Flatpak; the earlier version is recorded for Undo.")
                    .clicked()
                {
                    *intent = Some(Intent::Maint(MaintIntent::UpdateFlatpak {
                        app_id: app_id.clone(),
                        emulator: planned.emulator.clone(),
                    }));
                }
            }
            UpdateLane::DistributionPackage {
                package,
                command,
                in_app,
            } => {
                ui.small(format!(
                    "Installed by your Linux system (package {package}); newest version it offers: {}.",
                    planned.to
                ));
                ui.horizontal_wrapped(|ui| {
                    if *in_app
                        && ui
                            .add_enabled(
                                !busy,
                                egui::Button::new("Review update via system packages"),
                            )
                            .on_hover_text(
                                "Asks for your password through the system's own prompt.",
                            )
                            .clicked()
                    {
                        *intent = Some(Intent::Maint(MaintIntent::PreviewDistribution {
                            package: package.clone(),
                            emulator: planned.emulator.clone(),
                            executable: planned.executable_path.clone(),
                        }));
                    }
                    if ui.button("Copy the command").clicked() {
                        ui.ctx().copy_text(command.clone());
                    }
                });
                if !*in_app {
                    ui.small(format!(
                        "This computer has no system password prompt EmuWiz can use, so the update needs a terminal: {command}"
                    ));
                }
            }
            UpdateLane::DistributionCommand { command } => {
                ui.small(command);
            }
            UpdateLane::SelfManaged | UpdateLane::Manual { .. } => {}
        }
    }

    pub(super) fn start_maintenance(&mut self, ctx: &egui::Context, action: MaintIntent) {
        let file = prefs_file();
        let apply = |change: &dyn Fn(&mut MaintenancePrefs)| -> Option<MaintenancePrefs> {
            file.as_deref()
                .and_then(|f| MaintenancePrefs::update(f, change).ok())
        };
        match action {
            MaintIntent::SetAutoCheck(on) => self.blue.prefs = apply(&|p| p.auto_check = on),
            MaintIntent::SetAutoInstall(on) => self.blue.prefs = apply(&|p| p.auto_install = on),
            MaintIntent::SetOptOut(name, out) => {
                self.blue.prefs = apply(&|p| {
                    if out {
                        p.opted_out.insert(name.clone());
                    } else {
                        p.opted_out.remove(&name);
                    }
                });
            }
            MaintIntent::Resume(name) => {
                self.blue.prefs = apply(&|p| {
                    p.resume_automatic(&name);
                });
            }
            MaintIntent::UpdateFlatpak { app_id, emulator } => {
                let Some(dir) = maint::default_record_dir() else {
                    self.error = Some("The folder for Undo records is not available.".into());
                    return;
                };
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Updating through Flatpak…",
                    move |_| {
                        JobDone::Maintenance(
                            maint::flatpak_update_user(
                                &app_id,
                                &emulator,
                                &dir,
                                UpdateTrigger::User,
                            )
                            .map(|record| one_flatpak_words(&emulator, record.changed()))
                            .map_err(|e| format!("{emulator} was not updated: {e}")),
                        )
                    },
                );
            }
            MaintIntent::UpdateAllFlatpaks => {
                let Some(dir) = maint::default_record_dir() else {
                    return;
                };
                let prefs = self.prefs().clone();
                let jobs: Vec<(String, String)> = self
                    .blue
                    .plan
                    .iter()
                    .filter_map(|p| match &p.lane {
                        UpdateLane::FlatpakUser { app_id }
                            if !prefs.is_held(&p.emulator, &p.to) =>
                        {
                            Some((app_id.clone(), p.emulator.clone()))
                        }
                        _ => None,
                    })
                    .collect();
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Updating your Flatpak emulators…",
                    move |_| {
                        let mut done = Vec::new();
                        let mut current = Vec::new();
                        let mut failed = Vec::new();
                        for (app_id, emulator) in jobs {
                            match maint::flatpak_update_user(
                                &app_id,
                                &emulator,
                                &dir,
                                UpdateTrigger::User,
                            ) {
                                Ok(record) if record.changed() => done.push(emulator),
                                Ok(_) => current.push(emulator),
                                Err(e) => failed.push(format!("{emulator}: {e}")),
                            }
                        }
                        JobDone::Maintenance(all_flatpaks_words(&done, &current, &failed))
                    },
                );
            }
            MaintIntent::CancelDistribution => {
                self.blue.apt_pending = None;
                self.blue.apt_accept_no_rollback = false;
            }
            MaintIntent::PreviewDistribution {
                package,
                emulator,
                executable,
            } => {
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Asking the package manager what would change…",
                    move |_| {
                        JobDone::AptPreview(maint::apt_preview(&package).map(|preview| {
                            AptPending {
                                package,
                                emulator,
                                executable,
                                preview,
                            }
                        }))
                    },
                );
            }
            MaintIntent::UpdateDistribution {
                package,
                emulator,
                executable,
                accept_no_rollback,
            } => {
                let Some(approved) = self.blue.apt_pending.take().map(|p| p.preview) else {
                    return;
                };
                self.blue.apt_accept_no_rollback = false;
                let Some(dir) = maint::default_record_dir() else {
                    return;
                };
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Waiting for the system password prompt and the package manager…",
                    move |_| {
                        JobDone::Maintenance(
                            maint::distribution_update(
                                &package,
                                &emulator,
                                &executable,
                                &dir,
                                UpdateTrigger::User,
                                &approved,
                                accept_no_rollback,
                            )
                            .map(|r| {
                                format!(
                                    "{emulator} updated to {} through the package manager.",
                                    r.to_version
                                )
                            })
                            .map_err(|e| format!("{emulator} was not updated: {e}")),
                        )
                    },
                );
            }
            MaintIntent::CancelRollbackDistribution => {
                self.blue.apt_rollback_pending = None;
            }
            MaintIntent::PreviewRollbackDistribution(record, executable) => {
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Asking the package manager what putting the earlier version back would change…",
                    move |_| {
                        JobDone::AptRollbackPreview(maint::apt_rollback_preview(&record).map(
                            |preview| AptRollbackPending {
                                record: *record,
                                executable,
                                preview,
                            },
                        ))
                    },
                );
            }
            MaintIntent::RollbackDistribution(record, executable, approved) => {
                self.blue.apt_rollback_pending = None;
                let Some(dir) = maint::default_record_dir() else {
                    return;
                };
                let file = prefs_file();
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Waiting for the system password prompt and the package manager…",
                    move |_| {
                        JobDone::Maintenance(
                            maint::distribution_rollback(
                                &record,
                                &executable,
                                &approved,
                                file.as_deref(),
                                &dir,
                            )
                            .map(|()| format!("{} was rolled back and pinned.", record.emulator))
                            .map_err(|e| format!("Rollback did not happen: {e}")),
                        )
                    },
                );
            }
            MaintIntent::RestorePending(pending) => {
                let Some(dir) = maint::default_record_dir() else {
                    return;
                };
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Putting the earlier version back…",
                    move |_| {
                        JobDone::Maintenance(
                            maint::flatpak_restore_pending(&pending, &dir)
                                .map(|()| {
                                    format!(
                                        "{} is back to the version it had before.",
                                        pending.app_id
                                    )
                                })
                                .map_err(|e| format!("Could not put it back: {e}")),
                        )
                    },
                );
            }
            MaintIntent::RollbackFlatpak(record) => {
                let Some(dir) = maint::default_record_dir() else {
                    return;
                };
                let file = prefs_file();
                self.spawn(
                    ctx,
                    PathBuf::new(),
                    "Putting the earlier version back…",
                    move |_| {
                        JobDone::Maintenance(
                            maint::flatpak_rollback_user(&record, file.as_deref(), &dir)
                                .map(|()| {
                                    format!("{} was rolled back and pinned.", record.emulator)
                                })
                                .map_err(|e| format!("Rollback did not happen: {e}")),
                        )
                    },
                );
            }
        }
    }

    pub(super) fn finish_apt_preview(&mut self, result: Result<AptPending, String>) {
        match result {
            Ok(pending) => {
                self.error = None;
                self.blue.apt_accept_no_rollback = false;
                self.blue.apt_pending = Some(pending);
            }
            Err(e) => {
                self.error = Some(format!("Could not check what the update would change: {e}"));
            }
        }
    }

    pub(super) fn finish_apt_rollback_preview(
        &mut self,
        result: Result<AptRollbackPending, String>,
    ) {
        match result {
            Ok(pending) => {
                self.error = None;
                self.blue.apt_rollback_pending = Some(pending);
            }
            Err(e) => {
                self.blue.apt_rollback_pending = None;
                self.error = Some(format!("The earlier version was not put back: {e}"));
            }
        }
    }

    /// Every change putting an earlier package version back would make, shown
    /// before the password prompt.
    fn apt_rollback_confirmation(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        intent: &mut Option<Intent>,
    ) {
        let Some(p) = &self.blue.apt_rollback_pending else {
            return;
        };
        ui.group(|ui| {
            ui.strong(format!(
                "{}: roll back {} to {}",
                p.record.emulator, p.preview.to_version, p.preview.from_version
            ));
            ui.label(format!("Would put back: {}", p.preview.put_back.join(", ")));
            ui.label(format!("Would change: {}", p.preview.changed.join(", ")));
            if !p.preview.left_in_place.is_empty() {
                ui.label(format!(
                    "Left in place (the update installed {}; they are never removed automatically)",
                    p.preview.left_in_place.join(", ")
                ));
            }
            if !p.preview.newly_installed.is_empty() {
                ui.label(format!(
                    "Would also install: {}",
                    p.preview.newly_installed.join(", ")
                ));
            }
            ui.label("Nothing would be removed.");
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Roll back (asks for your password)"),
                    )
                    .clicked()
                {
                    *intent = Some(Intent::Maint(MaintIntent::RollbackDistribution(
                        Box::new(p.record.clone()),
                        p.executable.clone(),
                        Box::new(p.preview.clone()),
                    )));
                }
                if ui.button("Cancel").clicked() {
                    *intent = Some(Intent::Maint(MaintIntent::CancelRollbackDistribution));
                }
            });
        });
    }

    fn apt_confirmation(&mut self, ui: &mut egui::Ui, busy: bool, intent: &mut Option<Intent>) {
        let Some(p) = &self.blue.apt_pending else {
            return;
        };
        let v = &p.preview;
        let mut accept = self.blue.apt_accept_no_rollback;
        ui.group(|ui| {
            ui.strong(format!(
                "{}: {} to {}",
                p.emulator, v.installed_version, v.candidate_version
            ));
            ui.label(format!("Would upgrade: {}", v.upgraded.join(", ")));
            if !v.newly_installed.is_empty() {
                ui.label(format!(
                    "Would also install: {}",
                    v.newly_installed.join(", ")
                ));
            }
            if !v.removed.is_empty() {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 120, 100),
                    format!(
                        "Would REMOVE: {}. EmuWiz will not do this; use a terminal.",
                        v.removed.join(", ")
                    ),
                );
            }
            let colour = if v.rollback_available {
                egui::Color32::from_rgb(110, 190, 120)
            } else {
                egui::Color32::from_rgb(235, 178, 76)
            };
            ui.colored_label(colour, &v.rollback_note);
            if !v.rollback_available {
                ui.checkbox(
                    &mut accept,
                    "I understand this cannot be undone from EmuWiz",
                );
            }
            let ready = v.removed.is_empty() && (v.rollback_available || accept);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !busy && ready,
                        egui::Button::new("Install (asks for your password)"),
                    )
                    .clicked()
                {
                    *intent = Some(Intent::Maint(MaintIntent::UpdateDistribution {
                        package: p.package.clone(),
                        emulator: p.emulator.clone(),
                        executable: p.executable.clone(),
                        accept_no_rollback: accept,
                    }));
                }
                if ui.button("Cancel").clicked() {
                    *intent = Some(Intent::Maint(MaintIntent::CancelDistribution));
                }
            });
        });
        self.blue.apt_accept_no_rollback = accept;
    }

    pub(super) fn finish_maintenance(&mut self, result: Result<String, String>) {
        match result {
            Ok(message) => {
                self.error = None;
                self.feedback = Some(message);
            }
            Err(message) => {
                self.feedback = None;
                self.error = Some(message);
            }
        }
        // Prefs may have changed (a rollback pins); look again.
        self.blue.prefs = None;
        self.update_report = None;
        // What was planned is out of date after any action.
        self.blue.plan.clear();
        self.refresh_maintenance_records();
        // The card's version comes from a fresh read made after the action.
        self.read_installations_again();
    }
}

#[cfg(test)]
mod words_tests {
    use super::{all_flatpaks_words, one_flatpak_words};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn a_flatpak_is_called_updated_only_when_its_build_changed() {
        assert!(one_flatpak_words("Stella", true).contains("updated. Undo"));
        let same = one_flatpak_words("Stella", false);
        assert!(
            !same.contains("updated") && !same.contains("Undo"),
            "{same}"
        );

        let all = all_flatpaks_words(&names(&["A"]), &names(&["B"]), &[]).unwrap();
        assert_eq!(all, "Updated: A. Already the newest version: B.");
        let none = all_flatpaks_words(&[], &[], &names(&["C: no connection"])).unwrap_err();
        assert_eq!(none, "Not updated: C: no connection");
    }
}
