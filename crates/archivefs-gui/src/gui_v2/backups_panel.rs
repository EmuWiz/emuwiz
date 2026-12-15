//! Backups: the library database's upgrade backups and the copies of game
//! lists kept before a rename, with age, size, whether each was verified and
//! what can safely be done with it. Nothing here deletes by itself: Delete
//! asks for the file's name, and a copy Undo may still need is never offered.
//! Moving old upgrade backups aside (Archive) keeps them; moving one back
//! restores it. Every read and write runs on a worker.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::rom_organisation::playlist_follow::{self as follow, ListBackup};
use archivefs_core::{BackupRow, UpgradeBackupState};
use eframe::egui::{self, RichText};

use crate::ui::theme::blue;

struct Loaded {
    upgrade: Vec<BackupRow>,
    lists: Vec<ListBackup>,
    said: Option<String>,
}

enum Ask {
    Upgrade(PathBuf),
    List(PathBuf),
}

#[derive(Default)]
pub(super) struct BackupsPanel {
    /// Inert (tests) unless made live.
    live: bool,
    started: bool,
    upgrade: Vec<BackupRow>,
    lists: Vec<ListBackup>,
    checked: HashMap<PathBuf, String>,
    working: Option<Receiver<Loaded>>,
    verifying: Option<Receiver<(PathBuf, String)>>,
    said: Option<String>,
    ask: Option<Ask>,
    typed: String,
}

fn paths() -> Option<(PathBuf, PathBuf)> {
    Some((
        archivefs_core::default_database_path().ok()?,
        archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir().ok()?,
    ))
}

fn load(said: Option<String>) -> Receiver<Loaded> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let (upgrade, lists) = match paths() {
            Some((database, journal)) => (
                archivefs_core::list_backups(&database).unwrap_or_default(),
                follow::list_backups(&journal),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let _ = sender.send(Loaded {
            upgrade,
            lists,
            said,
        });
    });
    receiver
}

/// Runs `job` on a worker, then lists again with the sentence it returns.
fn run(
    job: impl FnOnce(&std::path::Path, &std::path::Path) -> String + Send + 'static,
) -> Receiver<Loaded> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let Some((database, journal)) = paths() else {
            return;
        };
        let said = job(&database, &journal);
        let upgrade = archivefs_core::list_backups(&database).unwrap_or_default();
        let lists = follow::list_backups(&journal);
        let _ = sender.send(Loaded {
            upgrade,
            lists,
            said: Some(said),
        });
    });
    receiver
}

impl BackupsPanel {
    pub(super) fn live() -> Self {
        Self {
            live: true,
            ..Self::default()
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(receiver) = &self.working {
            match receiver.try_recv() {
                Ok(loaded) => {
                    self.upgrade = loaded.upgrade;
                    self.lists = loaded.lists;
                    if loaded.said.is_some() {
                        self.said = loaded.said;
                    }
                    self.working = None;
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(150))
                }
                Err(TryRecvError::Disconnected) => self.working = None,
            }
        }
        if let Some(receiver) = &self.verifying {
            match receiver.try_recv() {
                Ok((path, text)) => {
                    self.checked.insert(path, text);
                    self.verifying = None;
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(150))
                }
                Err(TryRecvError::Disconnected) => self.verifying = None,
            }
        }
    }

    fn busy(&self) -> bool {
        self.working.is_some() || self.verifying.is_some()
    }
}

fn size_text(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= 1024.0 * MIB {
        format!("{:.1} GB", bytes as f64 / (1024.0 * MIB))
    } else {
        format!("{:.1} MB", bytes as f64 / MIB)
    }
}

fn age_text(modified_unix: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = (now - modified_unix).max(0) / 86_400;
    match days {
        0 => "today".into(),
        1 => "1 day old".into(),
        n => format!("{n} days old"),
    }
}

/// The state of a verified check, in words.
pub(super) fn verified_words(state: &UpgradeBackupState) -> String {
    match state {
        UpgradeBackupState::Verified {
            from_version,
            to_version,
            ..
        } => {
            format!("Verified (library format {from_version} before {to_version})")
        }
        UpgradeBackupState::Incomplete => "Not finished, so it cannot be used".into(),
        UpgradeBackupState::Unowned => {
            "Made by something else, so EmuWiz cannot vouch for it".into()
        }
        UpgradeBackupState::Inconsistent(_) => "Did not match its record: do not rely on it".into(),
        UpgradeBackupState::Inaccessible(_) => "Cannot be read right now".into(),
    }
}

pub(super) fn show(ui: &mut egui::Ui, panel: &mut BackupsPanel) {
    if !panel.live {
        return;
    }
    panel.poll(ui.ctx());
    let header = egui::CollapsingHeader::new(RichText::new("Backups").strong())
        .id_salt("library-backups")
        .show(ui, |ui| body(ui, panel));
    if header.fully_open() && !panel.started {
        panel.started = true;
        panel.working = Some(load(None));
    }
}

fn body(ui: &mut egui::Ui, panel: &mut BackupsPanel) {
    ui.add(egui::Label::new(
        "Copies EmuWiz keeps so a library upgrade or a rename can be put back. Older ones can be moved aside without deleting them.",
    ).wrap());
    if let Some(said) = &panel.said {
        ui.label(RichText::new(said).color(blue::OK));
    }
    if panel.working.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Working…");
        });
    }
    let mut verify: Option<PathBuf> = None;
    let mut archive = false;
    let mut restore: Option<String> = None;
    let mut ask: Option<Ask> = None;
    ui.add_space(4.0);
    ui.label(RichText::new("Library upgrade backups").strong());
    if panel.upgrade.is_empty() {
        ui.label("None yet. One is made, and checked, before every library upgrade.");
    }
    let busy = panel.busy();
    let newest_beside = panel.upgrade.iter().position(|row| !row.archived);
    for (at, row) in panel.upgrade.iter().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.label(row.name());
            ui.weak(format!(
                "{} · {}{}",
                size_text(row.size),
                age_text(row.modified_unix),
                if row.archived { " · archived" } else { "" }
            ));
            if let Some(text) = panel.checked.get(&row.path) {
                ui.label(text);
            }
            ui.add_enabled_ui(!busy, |ui| {
                if ui.button("Verify").clicked() {
                    verify = Some(row.path.clone());
                }
                if row.archived {
                    if ui.button("Restore").clicked() {
                        restore = Some(row.name());
                    }
                }
                if Some(at) != newest_beside && ui.button("Delete…").clicked() {
                    ask = Some(Ask::Upgrade(row.path.clone()));
                }
            });
        });
    }
    let beside = panel.upgrade.iter().filter(|r| !r.archived).count();
    if beside > archivefs_core::KEEP_LATEST_UPGRADE_BACKUPS {
        ui.add_enabled_ui(!busy, |ui| {
            if ui
                .button("Archive older backups")
                .on_hover_text("Moves all but the newest verified backups into an archive folder beside them. Nothing is deleted; Restore moves one back.")
                .clicked()
            {
                archive = true;
            }
        });
    }
    ui.weak("To go back to a backup by hand: close EmuWiz, then copy the backup over the library database file (keep the current one aside first).");
    ui.add_space(6.0);
    ui.label(RichText::new("Copies kept before renames").strong());
    if panel.lists.is_empty() {
        ui.label(
            "None. These are copies of game lists and playlists made before a rename changed them.",
        );
    }
    for backup in &panel.lists {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                backup
                    .backup
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
            ui.weak(format!(
                "{} · {}",
                size_text(backup.size),
                age_text(backup.modified_unix)
            ));
            if backup.needed_for_undo {
                ui.label("Needed for Undo");
            } else {
                ui.add_enabled_ui(!busy, |ui| {
                    if ui.button("Delete…").clicked() {
                        ask = Some(Ask::List(backup.backup.clone()));
                    }
                });
            }
        });
    }
    if let Some(path) = verify {
        let (sender, receiver) = channel();
        let target = path.clone();
        std::thread::spawn(move || {
            let text = match paths() {
                Some((database, _)) => {
                    verified_words(&archivefs_core::verify_backup(&database, &target))
                }
                None => "Could not find the library".into(),
            };
            let _ = sender.send((target, text));
        });
        panel.checked.insert(path, "Checking…".into());
        panel.verifying = Some(receiver);
    }
    if archive {
        panel.working = Some(run(
            |database, _| match archivefs_core::archive_older_backups(
                database,
                archivefs_core::KEEP_LATEST_UPGRADE_BACKUPS,
            ) {
                Ok(report) => report.plain(),
                Err(error) => format!("Nothing was moved: {error}"),
            },
        ));
    }
    if let Some(name) = restore {
        panel.working = Some(run(
            move |database, _| match archivefs_core::restore_archived(database, &name) {
                Ok(()) => format!("Moved {name} back beside the library."),
                Err(error) => format!("Not restored: {error}"),
            },
        ));
    }
    if ask.is_some() {
        panel.ask = ask;
        panel.typed.clear();
    }
    confirm_delete(ui.ctx(), panel);
}

fn confirm_delete(ctx: &egui::Context, panel: &mut BackupsPanel) {
    let Some(ask) = &panel.ask else { return };
    let path = match ask {
        Ask::Upgrade(p) | Ask::List(p) => p.clone(),
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("delete-backup")).show(ctx, |ui| {
        ui.set_max_width(520.0);
        ui.heading("Delete this backup?");
        ui.label(&name);
        ui.add(
            egui::Label::new("This cannot be undone. To be sure, type the file name above.").wrap(),
        );
        ui.text_edit_singleline(&mut panel.typed);
        ui.horizontal(|ui| {
            let matches = panel.typed == name;
            ui.add_enabled_ui(matches, |ui| {
                if ui.button("Delete it").clicked() {
                    answer = Some(true);
                }
            });
            if ui.button("Cancel").clicked() {
                answer = Some(false);
            }
        });
    });
    if modal.should_close() && answer.is_none() {
        answer = Some(false);
    }
    match answer {
        Some(true) => {
            let typed = std::mem::take(&mut panel.typed);
            let is_upgrade = matches!(panel.ask, Some(Ask::Upgrade(_)));
            panel.working = Some(run(move |database, journal| {
                let done = if is_upgrade {
                    archivefs_core::delete_backup(database, &path, &typed)
                        .map_err(|e| e.to_string())
                } else {
                    follow::delete_list_backup(journal, &path, &typed)
                };
                match done {
                    Ok(()) => format!("Deleted {typed}."),
                    Err(why) => why,
                }
            }));
            panel.ask = None;
        }
        Some(false) => panel.ask = None,
        None => {}
    }
}
