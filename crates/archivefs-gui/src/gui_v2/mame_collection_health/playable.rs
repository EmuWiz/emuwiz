//! "Which arcade games can I play?": every set in the library's arcade
//! folders against the installed MAME, at the top of the MAME page.
//!
//! The work runs on a background worker; the last result is kept in the cache
//! folder, so opening the page shows it without looking at any game again.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};

use archivefs_core::arcade_set_correction::ArcadeSetCondition as Condition;
use archivefs_core::arcade_set_correction::overview::{
    Overview, OverviewRequest, OverviewRow, label, overview,
};
use eframe::egui;

use crate::ui::{components as widgets, theme};

const PAGE_SIZE: usize = 50;
const KEPT: &str = "overview.json";

/// The order they are shown in: what can be played, then what needs help.
const CONDITIONS: [Condition; 9] = [
    Condition::Ready,
    Condition::Corrected,
    Condition::SharedBiosMissing,
    Condition::ParentOrDeviceMissing,
    Condition::WrongRevision,
    Condition::ChdMissing,
    Condition::Incomplete,
    Condition::NeedsOtherMame,
    Condition::NotChecked,
];

enum Message {
    Kept(Option<Overview>),
    Doing(String),
    Done(Result<Overview, String>),
}

/// Where the arcade games are and which MAME plays them.
#[derive(Clone, Debug, Default)]
pub(in crate::gui_v2) struct Setup {
    pub(in crate::gui_v2) executable: Option<PathBuf>,
    pub(in crate::gui_v2) collections: Vec<PathBuf>,
}

#[derive(Default)]
pub(in crate::gui_v2) struct Playable {
    job: Option<(Receiver<Message>, Arc<AtomicBool>)>,
    asked_for_kept: bool,
    doing: Option<String>,
    problem: Option<String>,
    result: Option<Arc<Overview>>,
    filter: Option<Condition>,
    query: String,
    offset: usize,
}

impl Drop for Playable {
    fn drop(&mut self) {
        if let Some((_, cancel)) = &self.job {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn kept_file(folder: &Path) -> PathBuf {
    folder.join(KEPT)
}

fn keep(folder: &Path, result: &Overview) {
    let next = kept_file(folder).with_extension("json.new");
    if serde_json::to_vec(result).is_ok_and(|bytes| std::fs::write(&next, bytes).is_ok()) {
        let _ = std::fs::rename(&next, kept_file(folder));
    }
}

impl Playable {
    fn start(&mut self, setup: Option<Setup>, context: &egui::Context) {
        let (send, receive) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some((receive, cancel.clone()));
        self.problem = None;
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let tell = |message| {
                let _ = send.send(message);
                context.request_repaint();
            };
            let folder = archivefs_core::arcade_set_correction::play_folder();
            let Some(setup) = setup else {
                let kept = folder
                    .ok()
                    .and_then(|folder| std::fs::read(kept_file(&folder)).ok())
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok());
                tell(Message::Kept(kept));
                return;
            };
            let result = folder.and_then(|folder| {
                let executable = setup
                    .executable
                    .ok_or("Choose the MAME program in Emulator Setup first.")?;
                let (extras, _) = crate::arcade_mame_probe::configured_extra_rompaths();
                let library = archivefs_core::default_database_path()
                    .ok()
                    .filter(|path| path.is_file());
                let result = overview(
                    &OverviewRequest {
                        executable: &executable,
                        folder: &folder,
                        library: library.as_deref(),
                        collections: &setup.collections,
                        extra_rompaths: &extras,
                        cancel: &cancel,
                    },
                    &mut |doing| tell(Message::Doing(doing.to_string())),
                )?;
                keep(&folder, &result);
                Ok(result)
            });
            tell(Message::Done(result));
        });
    }

    fn poll(&mut self) {
        while let Some((receive, _)) = &self.job {
            match receive.try_recv() {
                Ok(Message::Doing(doing)) => self.doing = Some(doing),
                Ok(Message::Kept(kept)) => {
                    self.result = kept.map(Arc::new);
                    self.job = None;
                }
                Ok(Message::Done(result)) => {
                    match result {
                        Ok(result) => {
                            self.result = Some(Arc::new(result));
                            self.offset = 0;
                        }
                        Err(problem) => self.problem = Some(problem),
                    }
                    self.doing = None;
                    self.job = None;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.problem = Some("The check stopped unexpectedly. Try again.".into());
                    self.doing = None;
                    self.job = None;
                }
            }
        }
    }

    /// `setup` is asked for only when the check is started.
    pub(in crate::gui_v2) fn show(&mut self, ui: &mut egui::Ui, setup: impl FnOnce() -> Setup) {
        self.poll();
        if !self.asked_for_kept {
            self.asked_for_kept = true;
            self.start(None, ui.ctx());
        }
        widgets::section_header(
            ui,
            "Which arcade games can I play?",
            Some(
                "Compares your arcade folders with what your own MAME needs. Games are never changed.",
            ),
        );
        let running = self.job.is_some();
        ui.horizontal_wrapped(|ui| {
            let label = if self.result.is_some() {
                "Check my arcade games again"
            } else {
                "Check my arcade games"
            };
            if ui
                .add_enabled(
                    !running,
                    egui::Button::new(label).fill(theme::primary_action_fill(ui)),
                )
                .clicked()
            {
                let setup = setup();
                if setup.collections.is_empty() {
                    self.problem = Some(
                        "There are no arcade games in your library yet. Add their folder first."
                            .into(),
                    );
                } else {
                    self.start(Some(setup), ui.ctx());
                }
            }
            if let (Some((_, cancel)), Some(doing)) = (&self.job, &self.doing) {
                ui.spinner();
                ui.label(format!("{doing}…"));
                if ui.button("Stop").clicked() {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        });
        if let Some(problem) = &self.problem {
            ui.colored_label(ui.visuals().warn_fg_color, problem);
        }
        if let Some(result) = self.result.clone() {
            self.show_result(ui, &result);
        }
        ui.separator();
    }

    fn show_result(&mut self, ui: &mut egui::Ui, result: &Overview) {
        let ready = result.rows.iter().filter(|row| row.ready()).count();
        let repairable = result.rows.iter().filter(|row| row.repairable()).count();
        ui.strong(format!(
            "{ready} of {} games look ready to play with your MAME {}; {repairable} more should be repairable",
            result.rows.len(),
            result.mame
        ));
        ui.label("This is a forecast from file names, sizes and checksums. When you open a game, MAME checks it, and EmuWiz repairs what it can. A repaired game that MAME marks as not working yet still may not play.");
        let counts = result.counts();
        ui.horizontal_wrapped(|ui| {
            let mut choose = |ui: &mut egui::Ui, filter: Option<Condition>, label: String| {
                if ui.selectable_label(self.filter == filter, label).clicked() {
                    self.filter = filter;
                    self.offset = 0;
                }
            };
            choose(ui, None, format!("All {}", result.rows.len()));
            for condition in CONDITIONS {
                if let Some(count) = counts.get(label(condition)) {
                    choose(ui, Some(condition), chip(label(condition), *count));
                }
            }
        });
        if self.filter == Some(Condition::NotChecked) {
            ui.label("These have files under other names that were never read. Open a game, or scan your library, and EmuWiz checks them.");
        }
        let search = ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Find an arcade game")
                .desired_width(ui.available_width().min(280.0)),
        );
        if search.changed() {
            self.offset = 0;
        }
        let matching = matching(&result.rows, self.filter, &self.query);
        self.offset = self
            .offset
            .min(matching.len().saturating_sub(1) / PAGE_SIZE * PAGE_SIZE);
        for row in matching.iter().skip(self.offset).take(PAGE_SIZE) {
            ui.horizontal_wrapped(|ui| {
                ui.strong(super::view::text(&row.title));
                ui.weak(&row.set);
                ui.label(explain(row));
            });
        }
        if matching.len() > PAGE_SIZE {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(self.offset > 0, egui::Button::new("Previous games"))
                    .clicked()
                {
                    self.offset = self.offset.saturating_sub(PAGE_SIZE);
                }
                let more = self.offset + PAGE_SIZE < matching.len();
                if ui
                    .add_enabled(more, egui::Button::new("Next games"))
                    .clicked()
                {
                    self.offset += PAGE_SIZE;
                }
                ui.label(format!(
                    "{}–{} of {}",
                    self.offset + 1,
                    (self.offset + PAGE_SIZE).min(matching.len()),
                    matching.len()
                ));
            });
        }
    }
}

fn matching<'a>(
    rows: &'a [OverviewRow],
    filter: Option<Condition>,
    query: &str,
) -> Vec<&'a OverviewRow> {
    let query = query.trim().to_lowercase();
    rows.iter()
        .filter(|row| filter.is_none_or(|filter| row.condition == filter))
        .filter(|row| {
            query.is_empty()
                || row.set.contains(&query)
                || row.title.to_lowercase().contains(&query)
        })
        .collect()
}

fn chip(label: &str, (sets, preliminary): (usize, usize)) -> String {
    match preliminary {
        0 => format!("{label} {sets}"),
        _ => format!("{label} {sets} ({preliminary} not working in this MAME yet)"),
    }
}

fn explain(row: &OverviewRow) -> String {
    let said = missing(row);
    if row.preliminary {
        return format!("{said}. Not working in this MAME yet");
    }
    said
}

fn missing(row: &OverviewRow) -> String {
    let label = row.label();
    if row.missing.is_empty() {
        return label.to_string();
    }
    let shown = row.missing.iter().take(3).cloned().collect::<Vec<_>>();
    let shown = shown.join(", ");
    match row.missing.len().saturating_sub(3) {
        0 => format!("{label}: {shown}"),
        more => format!("{label}: {shown} and {more} more"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(set: &str, title: &str, condition: Condition, missing: &[&str]) -> OverviewRow {
        OverviewRow {
            set: set.into(),
            title: title.into(),
            condition,
            missing: missing.iter().map(|name| name.to_string()).collect(),
            preliminary: false,
        }
    }

    #[test]
    fn games_are_found_by_condition_and_title_and_say_what_is_missing() {
        let rows = [
            row("mk2", "Mortal Kombat II", Condition::Corrected, &[]),
            row(
                "umk3",
                "Ultimate Mortal Kombat 3",
                Condition::Incomplete,
                &["a", "b", "c", "d"],
            ),
        ];
        assert_eq!(matching(&rows, None, "kombat").len(), 2);
        assert_eq!(matching(&rows, Some(Condition::Corrected), "").len(), 1);
        assert_eq!(explain(&rows[0]), "Should be repairable");
        let early = OverviewRow {
            preliminary: true,
            ..rows[0].clone()
        };
        assert_eq!(
            explain(&early),
            "Should be repairable. Not working in this MAME yet"
        );
        assert_eq!(
            chip("Should be repairable", (1642, 659)),
            "Should be repairable 1642 (659 not working in this MAME yet)"
        );
        assert_eq!(explain(&rows[1]), "Files missing: a, b, c and 1 more");
    }

    #[test]
    fn every_condition_has_a_place_and_the_page_shows_the_counts() {
        let rows: Vec<_> = CONDITIONS
            .iter()
            .enumerate()
            .map(|(at, condition)| row(&format!("g{at}"), "Game", *condition, &[]))
            .collect();
        let result = Overview {
            mame: "0.264".into(),
            rows,
        };
        assert_eq!(
            result.counts().len(),
            CONDITIONS.len(),
            "labels are distinct"
        );
        let context = egui::Context::default();
        let mut page = Playable {
            asked_for_kept: true,
            result: Some(Arc::new(result)),
            ..Default::default()
        };
        let output = context.run_ui(egui::RawInput::default(), |ui| {
            page.show(ui, Setup::default);
        });
        let text = format!("{:?}", output.shapes);
        assert!(text.contains(
            "1 of 9 games look ready to play with your MAME 0.264; 1 more should be repairable"
        ));
    }
}
