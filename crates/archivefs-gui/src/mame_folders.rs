//! Extra folders where MAME looks for BIOS, device and parent sets, managed
//! on screen instead of by editing `mame_extra_rompaths.txt`.
//!
//! The file is the same one the arcade check and launch already read. Every
//! folder access happens on a worker thread: a sleeping or remote drive must
//! not freeze the window.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use archivefs_core::arcade_mame_routing::{read_extra_rompath_file, validate_extra_rompath};
use eframe::egui;

use crate::ui::page_kit;

pub(crate) const HEADING: &str = "MAME ROM and BIOS folders";
const ADD: &str = "Add a folder…";

static REVISION: AtomicU64 = AtomicU64::new(0);

/// Grows whenever the folders change, so arcade games are checked again.
pub(crate) fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

fn config_file() -> Option<PathBuf> {
    archivefs_core::app_dirs::config_path(crate::arcade_mame_probe::EXTRA_ROMPATHS_FILE).ok()
}

/// One saved folder, and why MAME cannot use it if it cannot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    path: PathBuf,
    problem: Option<String>,
}

#[derive(Clone, Debug)]
enum Change {
    Add(PathBuf),
    Remove(PathBuf),
}

struct Outcome {
    rows: Vec<Row>,
    message: Option<String>,
    changed: bool,
}

fn rows(file: &Path) -> Vec<Row> {
    read_extra_rompath_file(file)
        .into_iter()
        .map(|path| Row {
            problem: validate_extra_rompath(&path)
                .err()
                .map(|error| error.to_string()),
            path,
        })
        .collect()
}

/// Rewrites the file with one folder added or removed. Comments and every
/// other line stay as they were.
fn write(file: &Path, change: &Change) -> Result<(), String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        // Never replace a list that could not be read.
        Err(error) => return Err(format!("The folder list could not be read: {error}")),
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    match change {
        Change::Add(folder) => {
            let canonical = validate_extra_rompath(folder).map_err(|error| error.to_string())?;
            let listed = read_extra_rompath_file(file).iter().any(|line| {
                line == folder || validate_extra_rompath(line).is_ok_and(|path| path == canonical)
            });
            if listed {
                return Err("That folder is already in the list.".into());
            }
            let line = folder
                .to_str()
                .filter(|line| line.trim() == *line && !line.contains('\n'))
                .ok_or("That folder's name cannot be saved in the list.")?;
            lines.push(line.to_owned());
        }
        Change::Remove(folder) => lines.retain(|line| Path::new(line.trim()) != folder),
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let parent = file.parent().ok_or("No settings folder.")?;
    std::fs::create_dir_all(parent)
        .and_then(|()| {
            let next = file.with_extension("txt.new");
            std::fs::write(&next, text)?;
            std::fs::rename(&next, file)
        })
        .map_err(|error| format!("The folder list could not be saved: {error}"))
}

fn apply(file: &Path, change: Option<&Change>) -> Outcome {
    let mut message = None;
    let mut changed = false;
    if let Some(change) = change {
        match write(file, change) {
            Ok(()) => {
                changed = true;
                message = Some(
                    match change {
                        Change::Add(_) => "Folder added. Arcade games are being checked again.",
                        Change::Remove(_) => {
                            "Folder removed from the list; nothing on disk was touched. Arcade games are being checked again."
                        }
                    }
                    .to_owned(),
                );
            }
            Err(error) => message = Some(error),
        }
    }
    Outcome {
        rows: rows(file),
        message,
        changed,
    }
}

#[derive(Default)]
struct State {
    rows: Option<Vec<Row>>,
    message: Option<String>,
    running: Option<Receiver<Outcome>>,
    /// The frame this was last drawn: opening the screen again rereads.
    seen: u64,
}

impl State {
    fn start(&mut self, context: &egui::Context, change: Option<Change>) {
        let Some(file) = config_file() else {
            self.message = Some("EmuWiz's settings folder is unavailable.".into());
            return;
        };
        let (send, receive) = channel();
        let context = context.clone();
        self.running = Some(receive);
        std::thread::spawn(move || {
            let outcome = apply(&file, change.as_ref());
            if outcome.changed {
                REVISION.fetch_add(1, Ordering::AcqRel);
            }
            let _ = send.send(outcome);
            context.request_repaint();
        });
    }

    fn poll(&mut self) {
        if let Some(outcome) = self.running.as_ref().and_then(|r| r.try_recv().ok()) {
            self.running = None;
            self.rows = Some(outcome.rows);
            self.message = outcome.message;
        }
    }
}

fn open_flag() -> egui::Id {
    egui::Id::new("mame_folders_open")
}

/// Bring the folder list into view the next time it is drawn.
pub(crate) fn request_focus(context: &egui::Context) {
    context.data_mut(|data| data.insert_temp(open_flag(), true));
}

pub(crate) fn show(ui: &mut egui::Ui) {
    let context = ui.ctx().clone();
    let id = egui::Id::new("mame_folders");
    let state = context.data_mut(|data| {
        data.get_temp_mut_or_insert_with(id, Arc::<Mutex<State>>::default)
            .clone()
    });
    let mut state = state.lock().unwrap_or_else(|poison| poison.into_inner());
    state.poll();
    let frame = context.cumulative_pass_nr();
    if state.running.is_none() && (state.rows.is_none() || frame > state.seen + 1) {
        state.message = None;
        state.start(&context, None);
    }
    state.seen = frame;

    let slot = egui::Id::new("mame_folders_pick");
    if let Some(folder) = crate::ui::picker::take(&context, slot)
        && state.running.is_none()
    {
        state.start(&context, Some(Change::Add(folder)));
    }

    let heading = ui.label(egui::RichText::new(HEADING).size(page_kit::H3).strong());
    if context.data_mut(|data| data.remove_temp::<bool>(open_flag())) == Some(true) {
        heading.scroll_to_me(Some(egui::Align::TOP));
    }
    ui.label(
        "MAME already looks beside each game. If BIOS or parent sets are kept somewhere else, add that folder here. EmuWiz only reads it.",
    );
    let mut remove = None;
    match &state.rows {
        None => {
            ui.spinner();
        }
        Some(rows) if rows.is_empty() => {
            ui.label(egui::RichText::new("No extra folders.").weak());
        }
        Some(rows) => {
            for row in rows {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(state.running.is_none(), egui::Button::new("Remove"))
                        .clicked()
                    {
                        remove = Some(row.path.clone());
                    }
                    ui.label(row.path.display().to_string());
                });
                if let Some(problem) = &row.problem {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("Not used: {problem}"));
                }
            }
        }
    }
    if let Some(folder) = remove {
        state.start(&context, Some(Change::Remove(folder)));
    }
    let idle = state.running.is_none() && !crate::ui::picker::busy(&context, slot);
    if ui.add_enabled(idle, egui::Button::new(ADD)).clicked() {
        crate::ui::picker::request(
            &context,
            slot,
            crate::ui::picker::PickRequest::folder("Choose a folder of MAME ROM or BIOS sets"),
        );
    }
    if let Some(message) = &state.message {
        ui.label(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_added_and_removed_without_losing_the_rest_of_the_file() {
        let root = tempfile::tempdir().unwrap();
        let (bios, parents) = (root.path().join("bios"), root.path().join("parents"));
        std::fs::create_dir_all(&bios).unwrap();
        std::fs::create_dir_all(&parents).unwrap();
        let file = root.path().join("config/list.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# mine\n/gone\n").unwrap();

        assert!(apply(&file, Some(&Change::Add(bios.clone()))).changed);
        let both = apply(&file, Some(&Change::Add(parents.clone())));
        assert_eq!(
            both.rows.iter().map(|r| &r.path).collect::<Vec<_>>(),
            [&PathBuf::from("/gone"), &bios, &parents]
        );
        assert!(both.rows[0].problem.is_some() && both.rows[1].problem.is_none());

        // The same folder by another spelling, and a file, are refused.
        assert!(!apply(&file, Some(&Change::Add(parents.join("../bios")))).changed);
        std::fs::write(root.path().join("a.zip"), b"x").unwrap();
        assert!(!apply(&file, Some(&Change::Add(root.path().join("a.zip")))).changed);

        let after = apply(&file, Some(&Change::Remove(bios.clone())));
        assert!(after.changed);
        assert_eq!(after.rows.len(), 2);
        assert!(bios.is_dir(), "removing only forgets the folder");
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .starts_with("# mine\n")
        );
    }

    #[test]
    fn an_unreadable_list_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("list.txt");
        std::fs::write(&file, [0xff, 0xfe, b'\n']).unwrap();
        let folder = root.path().to_path_buf();
        assert!(!apply(&file, Some(&Change::Add(folder))).changed);
        assert_eq!(std::fs::read(&file).unwrap(), [0xff, 0xfe, b'\n']);
    }
}
