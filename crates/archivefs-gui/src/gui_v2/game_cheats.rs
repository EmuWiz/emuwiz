//! Stage B: the Cheats card on Game Details. The person's own cheats for
//! this game, from EmuWiz's permanent cheat library: tick the ones Play
//! should use, edit, describe or delete them, find new ones, and back up or
//! restore the whole collection. No RetroArch menus; RetroArch's own cheat
//! files are never needed.
//!
//! The game file is read (for its SHA-256, which names its cheats) only when
//! some game with saved cheats has exactly its size, so opening Game Details
//! never reads a large or remote-backed file for nothing.

use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::cheat_store::{
    self, CheatStore, Edit, GameKey, KIND_FREEZE, KIND_SET_ONCE, SavedCheat, Stage,
};
use archivefs_core::cheat_finder::play_cheats::SET_ONCE_IN_PLAY;
use archivefs_core::launch::cheat_runtime_retroarch::live::LiveControls;
use eframe::egui;

use super::live_cheats::Shown;
use crate::ui::{neon, page_kit, theme::blue};

/// The largest game file looked at here (matches Play's limit).
const MAX_GAME_BYTES: u64 = 8 * 1024 * 1024;

/// What the card asks the page to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CardAction {
    /// Open Mods & Patches for this game (Cheat Finder lives there).
    FindCheat,
    /// Play once without the ticked cheats.
    PlayWithoutCheats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditForm {
    id: String,
    name: String,
    description: String,
    value: String,
    freeze: bool,
    /// The value and kind it had, to warn before they change.
    was: (u32, bool),
}

#[derive(Debug, Default)]
pub(super) struct GameCheats {
    /// The file the card was loaded for, and its size and change time.
    for_file: Option<(PathBuf, u64, Option<std::time::SystemTime>)>,
    key: Option<GameKey>,
    cheats: Vec<SavedCheat>,
    error: Option<String>,
    note: Option<String>,
    editing: Option<EditForm>,
    deleting: Option<String>,
    restore_path: String,
}

#[cfg(test)]
thread_local! {
    /// Test-only: the cheat store folder, in place of the profile's.
    pub(super) static STORE_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// The folder the saved cheats are kept in; not made by asking.
pub(super) fn store_root() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(root) = STORE_ROOT.with(|root| root.borrow().clone()) {
        return Ok(root);
    }
    CheatStore::default_root()
}

fn open_store() -> Result<(PathBuf, CheatStore), String> {
    let root = store_root()?;
    let store = CheatStore::open(&root)?;
    Ok((root, store))
}

impl GameCheats {
    /// Forgets what was loaded, so the next `show` reads the store again.
    /// The cache key (the game file's path, size and change time) cannot see
    /// a cheat saved elsewhere, such as by Cheat Finder (Codex P2, #626).
    pub(super) fn invalidate(&mut self) {
        self.for_file = None;
    }

    #[cfg(test)]
    pub(super) fn load_for_test(&mut self, content: &Path) {
        self.load(content);
    }

    #[cfg(test)]
    pub(super) fn loaded_for_test(&self) -> bool {
        self.for_file.is_some()
    }

    fn load(&mut self, content: &Path) {
        // Asked off this thread unless the file is on this computer's own
        // disks; nothing is shown until its facts are known.
        let meta = crate::storage_gate::facts(content);
        let stamp = meta.as_ref().map(|m| (m.size, m.modified_time()));
        let same = matches!(
            (&self.for_file, stamp),
            (Some((p, s, t)), Some((ls, lt))) if p == content && *s == ls && *t == lt
        );
        if same {
            return;
        }
        *self = Self {
            restore_path: std::mem::take(&mut self.restore_path),
            ..Self::default()
        };
        let Some((size, time)) = stamp else {
            return;
        };
        self.for_file = Some((content.to_path_buf(), size, time));
        let plain = meta.is_some_and(|m| m.is_file());
        if !plain {
            return;
        }
        let (_, store) = match open_store() {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        match store.game_sizes() {
            Ok(sizes) if sizes.contains(&size) => {}
            Ok(_) => return,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        }
        // A cartridge is keyed by its whole file; a larger file only as a
        // PlayStation 2 disc (serial and executable CRC, a bounded read),
        // the way Cheat Finder saved its cheats. Either is found off this
        // thread, and once for an unchanged file, and by the child reader
        // unless the file is on this computer's own disks.
        let job = if size <= MAX_GAME_BYTES {
            "cheat-key"
        } else {
            "ps2-cheat-key"
        };
        let Some(key) = crate::storage_gate::job(job, &[], content) else {
            // Not known yet: looked at again on the next frame.
            self.for_file = None;
            return;
        };
        let key = match &*key {
            Ok(answer) if answer.len() == 44 => Ok(GameKey {
                sha256: answer[..32].try_into().unwrap_or_default(),
                crc32: u32::from_le_bytes(answer[32..36].try_into().unwrap_or_default()),
                size: u64::from_le_bytes(answer[36..44].try_into().unwrap_or_default()),
                basename_hint: content
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            }),
            Ok(_) => Err("the game file could not be read".to_string()),
            Err(error) => Err(error.clone()),
        };
        match &key {
            Ok(key) => {
                match store.list(key) {
                    Ok(c) => self.cheats = c,
                    Err(e) => self.error = Some(e),
                }
                self.key = Some(key.clone());
            }
            Err(e) => self.error = Some(e.clone()),
        }
    }

    /// Restores a backup and shows the game's cheats as they now are. The card
    /// is read again in full: if the store had no cheats for this game when it
    /// was first loaded, it never learnt the game's key, and a plain reload
    /// would leave the card empty after a restore that added its first ones.
    fn restore_into_card(&mut self, content: &Path, backup: &Path) {
        self.note = None;
        match restore(backup) {
            Ok(msg) => {
                // `load` starts from a clean card, so any error it leaves is
                // from reading the card just now and must stay visible beside
                // the restore result (Codex, #723).
                self.invalidate();
                self.load(content);
                self.note = Some(msg);
            }
            Err(e) => self.error = Some(e),
        }
    }

    #[cfg(test)]
    pub(super) fn restore_for_test(&mut self, content: &Path, backup: &Path) {
        self.restore_into_card(content, backup);
    }

    #[cfg(test)]
    pub(super) fn messages_for_test(&self) -> (Option<&str>, Option<&str>) {
        (self.error.as_deref(), self.note.as_deref())
    }

    #[cfg(test)]
    pub(super) fn cheat_names_for_test(&self) -> Vec<String> {
        self.cheats.iter().map(|c| c.name.clone()).collect()
    }

    fn reload(&mut self) {
        let Some(key) = &self.key else { return };
        match open_store().and_then(|(_, s)| s.list(key)) {
            Ok(c) => self.cheats = c,
            Err(e) => self.error = Some(e),
        }
    }

    /// Runs one store change and reloads, keeping its error on the card.
    fn change(&mut self, f: impl FnOnce(&CheatStore, &GameKey) -> Result<(), String>) -> bool {
        let Some(key) = self.key.clone() else {
            return false;
        };
        let r = open_store().and_then(|(_, s)| f(&s, &key));
        self.reload();
        match r {
            Ok(()) => {
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    /// How many cheats Play will try to use (on and seen working).
    fn on_count(&self) -> usize {
        self.cheats.iter().filter(|c| c.enabled).count()
    }

    /// While the game runs, `running` holds its switches: they come first and
    /// the ticks, which only the next Play reads, step back.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        content: &Path,
        running: Option<&LiveControls>,
    ) -> Option<CardAction> {
        self.load(content);
        let mut action = None;
        let mut switches = false;
        if let Some(running) = running.filter(|r| !r.states().is_empty()) {
            // `Shown::Restart` is never returned while RESTART_OFFERED is off;
            // whoever offers it must call `restart_without` for it here.
            neon::panel(ui, None, |ui| {
                switches = super::live_cheats::show_running(ui, Some(running)) != Shown::Nothing;
            });
        }
        if switches {
            ui.add_space(6.0);
            ui.collapsing("Cheats for the next Play", |ui| {
                action = self.card(ui, content);
            });
            return action;
        }
        self.card(ui, content)
    }

    fn card(&mut self, ui: &mut egui::Ui, content: &Path) -> Option<CardAction> {
        let mut action = None;
        // No cheats yet: one line, so the page is not pushed down.
        if self.cheats.is_empty() && self.error.is_none() && self.note.is_none() {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Cheats");
                ui.weak("None saved with Cheat Finder for this game yet.");
                if ui
                    .small_button("Find a cheat…")
                    .on_hover_text(
                        "Cheat Finder tries values in a separate game window and saves only \
                         what you saw work.",
                    )
                    .clicked()
                {
                    action = Some(CardAction::FindCheat);
                }
            });
            ui.collapsing("Back up or restore all cheats", |ui| {
                self.collection(ui, content)
            });
            return action;
        }
        neon::panel(ui, None, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Cheats");
                if ui.button("Find a new cheat…").clicked() {
                    action = Some(CardAction::FindCheat);
                }
            });
            if self.cheats.is_empty() {
                ui.label(
                    "No cheats are saved for this game yet. Find one with Cheat Finder: it \
                     tries values in a separate game window and saves only what you saw work.",
                );
            } else {
                ui.label(match self.on_count() {
                    0 => "Tick the cheats Play should use. All are off now.".to_string(),
                    1 => "Play uses the 1 ticked cheat. Untick it to play without.".to_string(),
                    n => format!("Play uses the {n} ticked cheats. Untick them to play without."),
                });
                if self.on_count() > 0 {
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(
                            "Before Play starts with cheats, your saves for this game are backed \
                             up first; restore them any time from the Saves page.",
                        );
                        if ui.small_button("Play without cheats").clicked() {
                            action = Some(CardAction::PlayWithoutCheats);
                        }
                    });
                }
                self.rows(ui);
            }
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().warn_fg_color, e);
            }
            if let Some(n) = &self.note {
                ui.label(n);
            }
            ui.collapsing("Back up or restore all cheats", |ui| {
                self.collection(ui, content)
            });
        });
        action
    }

    fn rows(&mut self, ui: &mut egui::Ui) {
        let cheats = self.cheats.clone();
        for c in &cheats {
            if self.editing.as_ref().is_some_and(|e| e.id == c.id) {
                self.edit_form(ui);
                continue;
            }
            self.row(ui, c);
            ui.add_space(6.0);
        }
    }

    /// One cheat: its tick and name, what it does in the person's words,
    /// how far it is proved, and Edit and Delete.
    fn row(&mut self, ui: &mut egui::Ui, c: &SavedCheat) {
        let frame = egui::Frame::new()
            .fill(blue::CARD_SURFACE_TOP)
            .stroke(egui::Stroke::new(
                1.0_f32,
                if c.enabled {
                    blue::CYAN
                } else if c.stage != Stage::BehaviourVerified {
                    blue::WARN.gamma_multiply(0.7)
                } else {
                    blue::BORDER_SUBTLE
                },
            ))
            .corner_radius(neon::CONTROL_RADIUS)
            .inner_margin(egui::Margin::symmetric(14, 10));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let usable = c.stage == Stage::BehaviourVerified;
                let mut on = c.enabled;
                let name = egui::RichText::new(&c.name).size(page_kit::BODY).strong();
                // The one control here that matters most: a clear, lit box.
                let tick = ui
                    .scope(|ui| {
                        ui.spacing_mut().icon_width = 24.0;
                        ui.spacing_mut().icon_width_inner = 14.0;
                        let accent = crate::ui::theme::accent(ui);
                        let widgets = &mut ui.visuals_mut().widgets;
                        for w in [&mut widgets.inactive, &mut widgets.hovered] {
                            w.bg_stroke = egui::Stroke::new(1.5_f32, accent);
                        }
                        ui.add_enabled(usable || on, egui::Checkbox::new(&mut on, name))
                    })
                    .inner;
                let tick = if usable {
                    tick
                } else {
                    tick.on_disabled_hover_text(
                        "Try it in Cheat Finder and answer Yes before Play can use it.",
                    )
                };
                if tick.changed() {
                    let id = c.id.clone();
                    self.change(|s, k| s.set_enabled(k, &id, on));
                }
                // Said in words as well as colour, and apart from each other:
                // whether Play uses it, and whether it was proved.
                ui.scope(|ui| {
                    // As tall as their words, not as a button.
                    ui.spacing_mut().interact_size.y = 0.0;
                    super::live_cheats::looks_or_speed_chip(ui, &c.name);
                    if c.enabled {
                        page_kit::status_chip(ui, "On", page_kit::Chip::Good);
                    } else {
                        page_kit::status_chip(ui, "Off", page_kit::Chip::Neutral);
                    }
                    if !usable {
                        page_kit::status_chip(ui, "Not verified", page_kit::Chip::Attention);
                    }
                });
                if ui.small_button("Edit").clicked() {
                    self.deleting = None;
                    self.editing = Some(EditForm {
                        id: c.id.clone(),
                        name: c.name.clone(),
                        description: c.description.clone(),
                        value: c.value.to_string(),
                        freeze: c.kind == KIND_FREEZE,
                        was: (c.value, c.kind == KIND_FREEZE),
                    });
                }
                if self.deleting.as_deref() == Some(c.id.as_str()) {
                    ui.label(format!("Delete \"{}\"?", c.name));
                    if ui.small_button("Delete").clicked() {
                        let id = c.id.clone();
                        self.deleting = None;
                        self.change(|s, k| s.delete(k, &id));
                    }
                    if ui.small_button("Keep").clicked() {
                        self.deleting = None;
                    }
                } else if ui.small_button("Delete…").clicked() {
                    self.deleting = Some(c.id.clone());
                }
            });
            if !c.description.is_empty() {
                ui.label(
                    egui::RichText::new(&c.description)
                        .size(page_kit::BODY)
                        .color(blue::BODY_TEXT),
                );
            }
            ui.weak(format!("{} · {}", c.memory_label(), c.stage_words()));
            if c.stage != Stage::BehaviourVerified {
                ui.label(
                    egui::RichText::new(
                        "Play can't use it yet. Try it in Cheat Finder and answer Yes if it works.",
                    )
                    .size(page_kit::SMALL)
                    .color(blue::WARN),
                );
            }
            if c.enabled && c.kind == KIND_SET_ONCE {
                ui.weak(format!("Not used during Play yet: {SET_ONCE_IN_PLAY}."));
            }
        });
    }

    fn edit_form(&mut self, ui: &mut egui::Ui) {
        let Some(mut form) = self.editing.clone() else {
            return;
        };
        let mut save = false;
        let mut cancel = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            egui::Grid::new(("cheat-edit", &form.id))
                .num_columns(2)
                .show(ui, |ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.name)
                            .char_limit(cheat_store::MAX_NAME_BYTES),
                    );
                    ui.end_row();
                    ui.label("Description:");
                    ui.add(
                        egui::TextEdit::multiline(&mut form.description)
                            .desired_rows(2)
                            .char_limit(cheat_store::MAX_DESCRIPTION_BYTES),
                    );
                    ui.end_row();
                    ui.label("Value:");
                    ui.add(egui::TextEdit::singleline(&mut form.value).desired_width(80.0));
                    ui.end_row();
                    ui.label("Kind:");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut form.freeze, false, "Set once");
                        ui.radio_value(&mut form.freeze, true, "Hold (freeze)");
                    });
                    ui.end_row();
                });
            let value = form.value.trim().parse::<u32>().ok();
            if value != Some(form.was.0) || form.freeze != form.was.1 {
                ui.weak(
                    "A new value or kind is a different cheat in the game: it is turned off \
                     until you try it in Cheat Finder and answer Yes.",
                );
            }
            ui.horizontal(|ui| {
                save = ui.button("Save").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel {
            self.editing = None;
            return;
        }
        if save {
            let Ok(value) = form.value.trim().parse::<u32>() else {
                self.error = Some("The value must be a whole number.".into());
                self.editing = Some(form);
                return;
            };
            let edit = Edit {
                name: Some(form.name.trim().to_string()),
                description: Some(form.description.trim().to_string()),
                value: Some(value),
                kind: Some(
                    if form.freeze {
                        KIND_FREEZE
                    } else {
                        KIND_SET_ONCE
                    }
                    .into(),
                ),
            };
            let id = form.id.clone();
            if self.change(|s, k| s.edit(k, &id, &edit)) {
                self.editing = None;
                return;
            }
        }
        self.editing = Some(form);
    }

    /// Whole-collection backup and restore.
    fn collection(&mut self, ui: &mut egui::Ui, content: &Path) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Back up all my cheats")
                .on_hover_text(
                    "Writes one new file with every game's cheats to EmuWiz's cheat export \
                     folder. An existing file is never replaced.",
                )
                .clicked()
            {
                self.note = None;
                match back_up() {
                    Ok(msg) => {
                        self.error = None;
                        self.note = Some(msg);
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            ui.label("Restore from:");
            ui.add(egui::TextEdit::singleline(&mut self.restore_path).desired_width(220.0));
            let clicked = ui.button("Choose…").clicked();
            let mut dialog =
                crate::ui::picker::Dialog::new().add_filter("EmuWiz cheat backup", &["json"]);
            {
                if clicked
                    && let Some(dir) = open_store()
                        .ok()
                        .and_then(|(root, _)| cheat_store::default_export_dir(&root).ok())
                {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(p) = dialog.pick_file_if(ui.ctx(), clicked) {
                    self.restore_path = p.display().to_string();
                }
            }
            if ui
                .add_enabled(
                    !self.restore_path.trim().is_empty(),
                    egui::Button::new("Restore"),
                )
                .clicked()
            {
                let path = PathBuf::from(self.restore_path.trim());
                self.restore_into_card(content, &path);
            }
        });
        ui.weak(
            "Restoring adds cheats that are missing and never replaces one you have. A backup \
             made by this EmuWiz keeps which cheats were seen working and which are ticked; \
             any other file comes in untried and off.",
        );
    }
}

fn back_up() -> Result<String, String> {
    let (root, store) = open_store()?;
    let (text, games, cheats) = store.export_collection()?;
    let dir = cheat_store::default_export_dir(&root)?;
    let name = format!("emuwiz-cheats-backup-{}.json", cheat_store::now_secs());
    let protected = cheat_store::protected_library_folders()?;
    let path = cheat_store::export_destination(Path::new(&name), &dir, &protected)?;
    cheat_store::write_export_file(&path, text.as_bytes())?;
    Ok(format!(
        "Backed up {cheats} cheat{} for {games} game{} to {}.",
        if cheats == 1 { "" } else { "s" },
        if games == 1 { "" } else { "s" },
        path.display()
    ))
}

fn restore(path: &Path) -> Result<String, String> {
    let (_, store) = open_store()?;
    let text = cheat_store::read_backup_file(path)?;
    let r = store.import_collection(&text)?;
    let mut msg = format!(
        "Restored {} cheat{} ({} already here) for {} game{}{}.",
        r.added,
        if r.added == 1 { "" } else { "s" },
        r.skipped,
        r.games,
        if r.games == 1 { "" } else { "s" },
        if r.sealed {
            ""
        } else {
            "; they came from another EmuWiz or were changed, so they are off and untried"
        }
    );
    for (game, name, why) in r.refused.iter().take(5) {
        msg.push_str(&format!("\nNot restored: \"{name}\" ({game}): {why}."));
    }
    if r.refused.len() > 5 {
        msg.push_str(&format!(
            "\n…and {} more not restored.",
            r.refused.len() - 5
        ));
    }
    Ok(msg)
}
