//! Setup & Doctor: "N games point to files that were moved", with a button
//! to the existing "Repair links" tab.
//!
//! The number comes from what the last library scan or link check kept
//! (`archivefs_core::repair::link_check`), read on a worker thread; nothing
//! here lists a folder. Links into storage that is not connected are named
//! as that, and never counted as broken.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::repair::link_check::{self, LinkFindings};
use eframe::egui;

use super::collection_reconcile::thousands;
use super::{App, Route};
use crate::ui::components::{ActionStyle, action_button, card};

/// How old the answer may be when the page is drawn.
const REFRESH: Duration = Duration::from_secs(10);
/// How many folders are named.
const FOLDERS_NAMED: usize = 4;

/// Where the saved results are.
#[derive(Clone)]
struct Places {
    store: PathBuf,
    records: Option<PathBuf>,
    folders: Vec<PathBuf>,
}

fn live_places() -> Option<Places> {
    Some(Places {
        store: link_check::store_path(&archivefs_core::default_database_path().ok()?),
        records: archivefs_core::repair::link_repair::default_link_repair_dir().ok(),
        folders: archivefs_core::load_source_folder_configs_default()
            .ok()?
            .into_iter()
            .map(|source| source.path)
            .collect(),
    })
}

#[derive(Default)]
enum Source {
    /// Reads nothing (tests and previews).
    #[default]
    Off,
    Live,
    #[cfg(test)]
    Fixed(Places),
}

#[derive(Default)]
pub(super) struct State {
    source: Source,
    found: LinkFindings,
    receiver: Option<Receiver<LinkFindings>>,
    last_started: Option<Instant>,
}

impl State {
    pub(super) fn live() -> Self {
        Self {
            source: Source::Live,
            ..Self::default()
        }
    }

    /// Takes a finished read and starts the next one when due.
    fn poll(&mut self, context: &egui::Context) {
        if let Some(receiver) = &self.receiver {
            match receiver.try_recv() {
                Ok(found) => {
                    self.found = found;
                    self.receiver = None;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.receiver = None,
            }
        }
        if self
            .last_started
            .is_some_and(|last| last.elapsed() < REFRESH)
        {
            return;
        }
        let places: Box<dyn FnOnce() -> Option<Places> + Send> = match &self.source {
            Source::Off => return,
            Source::Live => Box::new(live_places),
            #[cfg(test)]
            Source::Fixed(places) => {
                let places = places.clone();
                Box::new(move || Some(places))
            }
        };
        self.last_started = Some(Instant::now());
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let found = places().map_or_else(LinkFindings::default, |places| {
                link_check::findings(&places.store, places.records.as_deref(), &places.folders)
            });
            let _ = sender.send(found);
            context.request_repaint();
        });
    }
}

fn headline(moved: u64) -> String {
    if moved == 1 {
        "1 game points to a file that was moved".into()
    } else {
        format!("{} games point to files that were moved", thousands(moved))
    }
}

/// "atari-st: 5,899, atari2600: 2,147 and 3 more folders"
fn by_folder(found: &LinkFindings) -> String {
    let mut text = found
        .moved_by_folder
        .iter()
        .take(FOLDERS_NAMED)
        .map(|(folder, links)| {
            let name = folder.file_name().unwrap_or(folder.as_os_str());
            format!("{}: {}", name.to_string_lossy(), thousands(*links))
        })
        .collect::<Vec<_>>()
        .join(", ");
    match found.moved_by_folder.len().saturating_sub(FOLDERS_NAMED) {
        0 => {}
        1 => text.push_str(" and 1 more folder"),
        more => text.push_str(&format!(" and {more} more folders")),
    }
    text
}

fn unavailable_line(location: &str, links: u64) -> String {
    format!(
        "{} {} to {location}, which is not connected (or is empty). {} not counted as broken.",
        thousands(links),
        if links == 1 {
            "link leads"
        } else {
            "links lead"
        },
        if links == 1 { "It is" } else { "They are" },
    )
}

impl App {
    /// Doctor's finding about links, when there is one.
    pub(super) fn doctor_links_card(&mut self, ui: &mut egui::Ui) {
        self.tools.broken_links.poll(ui.ctx());
        let found = &self.tools.broken_links.found;
        let mut open = false;
        if found.moved > 0 {
            card(ui, |ui| {
                ui.strong(headline(found.moved));
                ui.label(by_folder(found));
                ui.label("These games are links, and the files they lead to are now in another folder. EmuWiz knows where, and can point the links there again. No game file is changed, and one Undo puts every link back.");
                ui.small(
                    "Each link counts once, so a game on several disks counts once for each disk.",
                );
                open |=
                    action_button(ui, "Open Repair links", ActionStyle::Primary, true).clicked();
            });
            ui.add_space(8.0);
        }
        if !found.unavailable.is_empty() {
            card(ui, |ui| {
                ui.strong("Some links lead to storage that is not connected");
                for (location, links) in found.unavailable.iter().take(FOLDERS_NAMED) {
                    ui.label(unavailable_line(location, *links));
                }
                if let Some(more @ 1..) = found.unavailable.len().checked_sub(FOLDERS_NAMED) {
                    ui.label(format!("And {more} more places."));
                }
                ui.label("Connect the drive or folder, then scan your library again.");
            });
            ui.add_space(8.0);
        }
        if open {
            self.go(Route::LibraryFiles);
            self.reconcile.evidence_open = true;
            self.reconcile.evidence.open_repair(ui.ctx());
        }
    }
}

#[cfg(test)]
#[path = "doctor_links_tests.rs"]
mod tests;
