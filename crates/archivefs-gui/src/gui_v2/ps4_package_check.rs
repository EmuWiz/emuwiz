//! "This package" on the page of a PlayStation 4 package: its picture, and one
//! check of the file against the checksums stored in it. The check starts only
//! when it is asked for, reads on a thread of its own and changes nothing.

use super::App;
use super::library::Game;
use crate::ui::theme;
use archivefs_core::ps4_package::{PackageCheck, check};
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

const CHECK: &str = "Check this package";
const WHAT: &str = "Reads the whole file and compares it with the checksums stored in it. This finds damage; it does not say who made the package. Nothing is changed.";

type Answer = Result<PackageCheck, String>;

struct Job {
    path: PathBuf,
    answer: Receiver<Answer>,
    cancel: Arc<AtomicBool>,
    read: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct State {
    job: Option<Job>,
    /// The last answer, and the file it is about.
    found: Option<(PathBuf, Answer)>,
}

impl State {
    fn start(&mut self, path: PathBuf) {
        let (send, answer) = channel();
        let job = Job {
            path: path.clone(),
            answer,
            cancel: Arc::default(),
            read: Arc::default(),
            total: Arc::default(),
        };
        let (cancel, read, total) = (job.cancel.clone(), job.read.clone(), job.total.clone());
        self.found = None;
        let started = std::thread::Builder::new()
            .name("ps4-package-check".into())
            .spawn(move || {
                let answer = check(&path, &cancel, &mut |now, all| {
                    read.store(now, Ordering::Relaxed);
                    total.store(all, Ordering::Relaxed);
                });
                let _ = send.send(answer);
            });
        match started {
            Ok(_) => self.job = Some(job),
            Err(why) => self.found = Some((job.path.clone(), Err(why.to_string()))),
        }
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let answer = match job.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the check ended without an answer".into()),
        };
        self.found = Some((job.path.clone(), answer));
        self.job = None;
    }
}

/// What the answer means. `true` for anything but a complete, clean check:
/// a part nobody could check is never shown as good.
pub(super) fn words(answer: &Answer) -> (bool, String) {
    let size = super::library_reconciliation::human_bytes;
    match answer {
        Ok(PackageCheck::NoDamage) => (
            false,
            "No damage found: the whole package matches the checksums stored in it.".into(),
        ),
        Ok(PackageCheck::NotAllStated(parts)) => (
            true,
            format!(
                "Only partly checked. The parts with a checksum are undamaged, but this package stores none for {}, so damage there cannot be seen this way.",
                parts.join(" and ")
            ),
        ),
        Ok(PackageCheck::Damaged(part)) => (
            true,
            format!(
                "Damaged: {part} does not match its checksum. Replace this file with a complete copy before you install it."
            ),
        ),
        Ok(PackageCheck::CutShort { stated, found }) => (
            true,
            format!(
                "Incomplete: the package should be {} but the file is {}. Copy or download it again.",
                size(*stated),
                size(*found)
            ),
        ),
        Err(why) => (true, format!("Not checked: {why}")),
    }
}

impl App {
    pub(super) fn ps4_package_section(&mut self, ui: &mut egui::Ui, game: &Game) {
        let detail = self
            .detail
            .as_ref()
            .filter(|detail| detail.game == game.archive.id);
        if detail.is_none_or(|detail| detail.package.is_none()) {
            return;
        }
        let picture = detail.and_then(|detail| detail.package_picture.clone());
        ui.add_space(theme::SPACE_SM);
        crate::ui::page_kit::section_title(ui, "This package");
        if let Some(picture) = picture {
            let id = egui::Id::new(("v2_ps4_package_picture", game.archive.id));
            let known = ui.data(|data| data.get_temp::<egui::TextureHandle>(id));
            let texture = known.unwrap_or_else(|| {
                let options = egui::TextureOptions::LINEAR;
                let made = ui.ctx().load_texture("ps4-package", picture, options);
                ui.data_mut(|data| data.insert_temp(id, made.clone()));
                made
            });
            ui.add(egui::Image::new(&texture).max_size(egui::vec2(128.0, 128.0)))
                .on_hover_text("The picture inside the package");
        }
        let state = &mut self.ps4_package_check;
        state.poll();
        let path = &game.archive.absolute_path;
        if let Some(job) = &state.job {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            if &job.path != path {
                ui.label("Another package is being checked. This one can be checked after it.");
                return;
            }
            let (read, total) = (
                job.read.load(Ordering::Relaxed),
                job.total.load(Ordering::Relaxed),
            );
            let part = if total == 0 {
                0.0
            } else {
                read as f32 / total as f32
            };
            ui.add(egui::ProgressBar::new(part).show_percentage());
            if ui.button("Stop").clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            return;
        }
        if let Some((_, answer)) = state.found.as_ref().filter(|(about, _)| about == path) {
            let (act, text) = words(answer);
            let colour = if act {
                theme::warning(ui)
            } else {
                theme::success(ui)
            };
            ui.colored_label(colour, text);
        }
        if ui.button(CHECK).on_hover_text(WHAT).clicked() {
            state.start(path.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_speaks_of_damage_and_never_of_who_made_the_package() {
        let answers: [(Answer, bool, &str); 5] = [
            (Ok(PackageCheck::NoDamage), false, "No damage found"),
            (
                Ok(PackageCheck::NotAllStated(vec!["the game data"])),
                true,
                "stores none for the game data",
            ),
            (Ok(PackageCheck::Damaged("the game data")), true, "Damaged"),
            (
                Ok(PackageCheck::CutShort {
                    stated: 2_000_000,
                    found: 1_000_000,
                }),
                true,
                "Incomplete",
            ),
            (Err("it was stopped".into()), true, "Not checked"),
        ];
        for (answer, act, part) in answers {
            let (acts, text) = words(&answer);
            assert_eq!(acts, act, "{text}");
            assert!(text.contains(part), "{text}");
            let text = text.to_lowercase();
            assert!(!text.contains("verified") && !text.contains("genuine"));
        }
    }

    #[test]
    fn a_check_runs_beside_the_page_and_its_answer_belongs_to_its_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("No package.pkg");
        std::fs::write(&path, b"not a package").unwrap();
        let mut state = State::default();
        state.start(path.clone());
        for _ in 0..400 {
            state.poll();
            if state.job.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let (about, answer) = state.found.expect("an answer");
        assert_eq!(about, path);
        assert!(words(&answer).1.contains("Not checked"));
    }
}
