//! The picture book (Storyware) of a Sega Pico game, in Game Details: the
//! player chooses pictures of the pages, puts them in order and sees the page
//! the game has open. The pictures and the game's start belong to
//! [`archivefs_core::pico_storyware`]; everything that reads a file runs on a
//! worker.
use super::game_detail_blue::side_card;
use super::library::Game;
use archivefs_core::launch::unverified_media::SEGA_PICO_PLATFORM;
use archivefs_core::pico_storyware::{
    Book, Fit, LAST_PAGE, PageSet, Slot, Store, live, page_sets, titles_of,
};
use eframe::egui;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};

const INTRODUCTION: &str = "Pico cartridges came with a picture book, and the game expects you to look at it and point at its pages. Choose pictures of this game's pages (scans or photographs of the open book) and EmuWiz shows them while you play.";
const PLACES: &str = "EmuWiz keeps its own copies for this exact game. Your pictures and your game files are not changed, and nothing is put beside them.";
const IN_GAME: &str = "In the game (RetroArch with PicoDrive): press Y to put the pen on the book and see the open page, and Y again to return to the game's picture. L and R turn the page. Pictures you change here appear the next time you press Play.";
const FOLLOWING: &str =
    "Following the game: this page turns by itself when you turn the page in the game.";
const FOLLOW_LIMIT: &str = "After loading a saved state this view can be one step behind until you next turn a page, because the emulator does not announce the page then.";
const MANUAL: &str = "The game is not running from here, so turn the pages yourself. They follow the game by themselves while you play it with PicoDrive from EmuWiz.";
const ONE_PAGE: &str = "This picture is tall, so it may show only one page. The Pico's pen covers both open pages at once: a picture of the whole open book fits, a single page will not line up with the pen.";

fn applies(game: &Game) -> bool {
    game.platform == SEGA_PICO_PLATFORM
        || crate::emulator_setup::unverified_media::folder_hint(&game.archive.absolute_path)
            .is_some()
}

enum Action {
    Load,
    Folder(PathBuf),
    Files(Vec<PathBuf>),
    Set(Slot, PathBuf),
    Swap(Slot, Slot),
    Remove(Slot),
}

/// The game's identity, as soon as it is known, and what the action did. A
/// book that cannot be read must not keep the player from choosing a new one.
type Answer = (Option<String>, Result<Done, String>);

struct Done {
    book: Book,
    left_out: Vec<String>,
    /// The chosen folder holds several games' pages: the player picks one.
    offers: Vec<PageSet>,
    pictures: Vec<(String, egui::ColorImage)>,
}

/// The game's identity. Runs on a worker.
fn identify(game: &Path) -> Result<String, String> {
    let _permit = crate::storage_gate::permit_waiting(game, 0)
        .map_err(|_| "The disk holding this game is not answering.".to_string())?;
    archivefs_core::pico_storyware::game_key(game).ok_or_else(|| {
        "EmuWiz could not read this game's file, so it cannot remember a book for it.".into()
    })
}

/// Runs on a worker. `have` names the pictures the panel already shows.
fn run(
    store: &Store,
    game: &Path,
    key: &str,
    have: &[String],
    action: Action,
) -> Result<Done, String> {
    let mut left_out = Vec::new();
    let mut offers = Vec::new();
    let mut import = |files: &[PathBuf]| {
        store.import(key, files).map(|imported| {
            left_out = imported.left_out;
            imported.book
        })
    };
    let book = match action {
        Action::Load => store.load(key)?,
        Action::Folder(folder) => {
            let mut sets = page_sets(&folder, &titles_of(game))?;
            if sets.len() == 1 {
                import(&sets.remove(0).files)?
            } else {
                offers = sets;
                // A damaged book is replaced by the set the player picks.
                store.load(key).unwrap_or_default()
            }
        }
        Action::Files(files) => import(&files)?,
        Action::Set(slot, file) => store.set_picture(key, slot, &file)?,
        Action::Swap(from, to) => store.swap(key, from, to)?,
        Action::Remove(slot) => store.remove(key, slot)?,
    };
    let mut pictures = Vec::new();
    for picture in book.pictures.values() {
        let known = |id: &str| id == picture.id();
        if have.iter().any(|id| known(id)) || pictures.iter().any(|(id, _): &(String, _)| known(id))
        {
            continue;
        }
        match image::open(store.picture_path(key, picture)?) {
            Ok(decoded) => {
                let shown = decoded.thumbnail(1280, 1280).to_rgba8();
                let size = [shown.width() as usize, shown.height() as usize];
                pictures.push((
                    picture.id().to_string(),
                    egui::ColorImage::from_rgba_unmultiplied(size, shown.as_raw()),
                ));
            }
            Err(_) => left_out.push(format!(
                "EmuWiz's copy of {} is missing or damaged: choose it again",
                picture.original_name
            )),
        }
    }
    Ok(Done {
        book,
        left_out,
        offers,
        pictures,
    })
}

struct Panel {
    game: Option<(i64, PathBuf)>,
    generation: u64,
    job: Option<(u64, Receiver<Answer>)>,
    /// The game's identity, once its file was read.
    key: Option<String>,
    book: Option<Book>,
    textures: HashMap<String, egui::TextureHandle>,
    left_out: Vec<String>,
    offers: Vec<PageSet>,
    error: Option<String>,
    shown: Slot,
    /// The page the game last reported, to notice a turn.
    heard: Option<u8>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            game: None,
            generation: 0,
            job: None,
            key: None,
            book: None,
            textures: HashMap::new(),
            left_out: Vec::new(),
            offers: Vec::new(),
            error: None,
            shown: Slot::Cover,
            heard: None,
        }
    }
}

impl Panel {
    fn select(&mut self, ctx: &egui::Context, game: (i64, PathBuf)) {
        if self.game.as_ref() == Some(&game) {
            return;
        }
        *self = Self {
            game: Some(game),
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
        self.start(ctx, Action::Load);
    }

    fn start(&mut self, ctx: &egui::Context, action: Action) {
        let Some((_, path)) = self.game.clone().filter(|_| self.job.is_none()) else {
            return;
        };
        let (tx, receiver) = mpsc::channel();
        self.job = Some((self.generation, receiver));
        self.error = None;
        self.left_out.clear();
        let (key, have) = (self.key.clone(), self.textures.keys().cloned().collect());
        let ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let have: Vec<String> = have;
            let answer = match key.map_or_else(|| identify(&path), Ok) {
                Ok(key) => {
                    let done = Store::open_default()
                        .and_then(|store| run(&store, &path, &key, &have, action));
                    (Some(key), done)
                }
                Err(error) => (None, Err(error)),
            };
            let _ = tx.send(answer);
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some((generation, receiver)) = &self.job else {
            return;
        };
        let (key, result) = match receiver.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                let error = "The pictures could not be read. Try again.".into();
                (None, Err(error))
            }
        };
        let current = *generation == self.generation;
        self.job = None;
        if !current {
            return;
        }
        self.key = key.or(self.key.take());
        match result {
            Ok(done) => self.take(ctx, done),
            Err(error) => self.error = Some(error),
        }
    }

    fn take(&mut self, ctx: &egui::Context, done: Done) {
        for (id, picture) in done.pictures {
            let texture = ctx.load_texture(
                format!("pico_book_{id}"),
                picture,
                egui::TextureOptions::LINEAR,
            );
            self.textures.insert(id, texture);
        }
        self.textures
            .retain(|id, _| done.book.pictures.values().any(|p| p.id() == id));
        if self.book.is_none() && !done.book.pictures.contains_key(&self.shown) {
            self.shown = done
                .book
                .pictures
                .keys()
                .next()
                .copied()
                .unwrap_or(self.shown);
        }
        self.book = Some(done.book);
        self.left_out = done.left_out;
        self.offers = done.offers;
    }

    /// Opens the page the game just turned to. Looking at another page here
    /// stays possible until the game turns again.
    fn follow(&mut self, page: Option<u8>) {
        if self.heard != page {
            self.heard = page;
            if let Some(slot) = page.and_then(Slot::for_page) {
                self.shown = slot;
            }
        }
    }
}

fn pick_pictures() -> crate::ui::picker::Dialog {
    crate::ui::picker::Dialog::new().add_filter("Pictures", &["png", "jpg", "jpeg", "webp"])
}

/// The panel. Draws nothing for a game of another system.
pub(super) fn show(ui: &mut egui::Ui, game: &Game) {
    if !applies(game) {
        return;
    }
    let shared = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<Panel>>>(egui::Id::new("pico_book_panel"))
            .clone()
    });
    let Ok(mut panel) = shared.lock() else {
        return;
    };
    panel.select(
        ui.ctx(),
        (game.archive.id, game.archive.absolute_path.clone()),
    );
    panel.poll(ui.ctx());
    let playing = panel.key.as_deref().map(live::state).unwrap_or_default();
    panel.follow(playing.page);
    if playing.playing {
        // The page turns on another thread.
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    } else {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    let mut action = None;
    side_card(ui, "Picture book", |ui| {
        draw(ui, &mut panel, &playing, &mut action);
    });
    if let Some(action) = action {
        panel.start(ui.ctx(), action);
    }
}

fn draw(ui: &mut egui::Ui, panel: &mut Panel, playing: &live::State, action: &mut Option<Action>) {
    let busy = panel.job.is_some();
    let empty = panel
        .book
        .as_ref()
        .is_none_or(|book| book.pictures.is_empty());
    if empty {
        ui.label(INTRODUCTION);
    }
    ui.horizontal_wrapped(|ui| {
        let enabled = !busy && panel.key.is_some();
        let (folder, files) = if empty {
            ("Choose a folder of pages", "Choose picture files")
        } else {
            ("Replace with a folder", "Replace with picture files")
        };
        let pick_clicked = ui.add_enabled(enabled, egui::Button::new(folder)).clicked();
        if let Some(folder) =
            crate::ui::picker::Dialog::new().pick_folder_if(ui.ctx(), pick_clicked)
        {
            *action = Some(Action::Folder(folder));
        }
        let clicked = ui.add_enabled(enabled, egui::Button::new(files)).clicked();
        if let Some(files) = pick_pictures()
            .of(&panel.game)
            .pick_files_if(ui.ctx(), clicked)
        {
            *action = Some(Action::Files(files));
        }
        if busy {
            ui.spinner();
            ui.label("Reading the pictures…");
        }
    });
    let warn = ui.visuals().warn_fg_color;
    if let Some(error) = &panel.error {
        ui.colored_label(warn, error);
        if panel.book.is_none() && !busy && ui.button("Try again").clicked() {
            *action = Some(Action::Load);
        }
    }
    if let Some(note) = &playing.note {
        ui.colored_label(warn, note);
    }
    for file in &panel.left_out {
        ui.colored_label(warn, format!("Not used: {file}."));
    }
    if !panel.offers.is_empty() {
        offer_sets(ui, &mut panel.offers, busy, action);
    }
    if empty {
        ui.small(PLACES);
        return;
    }
    let Some(book) = panel.book.clone() else {
        return;
    };

    ui.label(if playing.playing { FOLLOWING } else { MANUAL });
    ui.horizontal_wrapped(|ui| {
        for slot in Slot::all() {
            let mut label = slot.label();
            if !book.pictures.contains_key(&slot) {
                label.push_str(" (none)");
            }
            if playing.page.and_then(Slot::for_page) == Some(slot) {
                label.push_str(" · open in the game");
            }
            if ui.selectable_label(panel.shown == slot, label).clicked() {
                panel.shown = slot;
            }
        }
    });

    let slot = panel.shown;
    let picture = book.pictures.get(&slot);
    match picture.and_then(|picture| panel.textures.get(picture.id())) {
        Some(texture) => {
            ui.add(
                egui::Image::new(texture)
                    .max_width(ui.available_width())
                    .max_height(520.0)
                    .maintain_aspect_ratio(true),
            );
        }
        None => {
            ui.label(format!(
                "There is no picture for {} yet. The game still works; PicoDrive shows an empty page.",
                slot.label()
            ));
        }
    }
    if let Some(picture) = picture {
        ui.small(format!("{}: {}", slot.label(), picture.original_name));
        if slot != Slot::Pad && picture.looks_like_one_page() {
            ui.colored_label(warn, ONE_PAGE);
        }
    }

    ui.horizontal_wrapped(|ui| {
        let number = match slot {
            Slot::Cover => Some(0),
            Slot::Page(n) => Some(n),
            Slot::Pad => None,
        };
        let before = number
            .and_then(|n| n.checked_sub(1))
            .and_then(Slot::for_page);
        let after = number
            .filter(|n| *n < LAST_PAGE)
            .and_then(|n| Slot::for_page(n + 1));
        if ui
            .add_enabled(before.is_some(), egui::Button::new("Previous page"))
            .clicked()
            && let Some(before) = before
        {
            panel.shown = before;
        }
        if ui
            .add_enabled(after.is_some(), egui::Button::new("Next page"))
            .clicked()
            && let Some(after) = after
        {
            panel.shown = after;
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!busy, |ui| {
            if picture.is_some() {
                ui.label("Wrong place?");
                egui::ComboBox::from_id_salt("pico_book_move")
                    .selected_text("Move this picture to")
                    .show_ui(ui, |ui| {
                        for target in Slot::all().filter(|target| *target != slot) {
                            let text = if book.pictures.contains_key(&target) {
                                format!("{} (they change places)", target.label())
                            } else {
                                target.label()
                            };
                            if ui.selectable_label(false, text).clicked() {
                                *action = Some(Action::Swap(slot, target));
                                panel.shown = target;
                            }
                        }
                    });
            }
            let choose = if picture.is_some() {
                "Use another picture here"
            } else {
                "Choose a picture for this place"
            };
            let clicked = ui.button(choose).clicked();
            if let Some(file) = pick_pictures()
                .of((&panel.game, slot.label()))
                .pick_file_if(ui.ctx(), clicked)
            {
                *action = Some(Action::Set(slot, file));
            }
            if picture.is_some()
                && ui
                    .button("Remove from the book")
                    .on_hover_text("Only EmuWiz's copy goes. Your own picture file stays.")
                    .clicked()
            {
                *action = Some(Action::Remove(slot));
            }
        });
    });
    ui.add_space(4.0);
    ui.label(IN_GAME);
    if playing.playing {
        ui.small(FOLLOW_LIMIT);
    }
    ui.small(PLACES);
}

/// Which of a collection's sets belongs to this game. Names only suggest, so
/// nothing is taken until the player says so.
fn offer_sets(
    ui: &mut egui::Ui,
    offers: &mut Vec<PageSet>,
    busy: bool,
    action: &mut Option<Action>,
) {
    ui.label(format!(
        "This folder has pages for {} games. Choose the ones for this game:",
        offers.len()
    ));
    let row = |ui: &mut egui::Ui, set: &PageSet, action: &mut Option<Action>| {
        let pictures = match set.files.len() {
            1 => "1 picture".to_string(),
            count => format!("{count} pictures"),
        };
        let hint = match set.fit {
            Fit::Same => " · same name as this game",
            Fit::Similar => " · similar name, please check",
            Fit::Other => "",
        };
        let text = format!("{} ({pictures}){hint}", set.name);
        if ui.add_enabled(!busy, egui::Button::new(text)).clicked() {
            *action = Some(Action::Files(set.files.clone()));
        }
    };
    let likely = offers.iter().filter(|set| set.fit != Fit::Other).count();
    for set in &offers[..likely] {
        row(ui, set, action);
    }
    if likely == 0 {
        ui.label("None of them is named like this game.");
    }
    if likely < offers.len() {
        egui::CollapsingHeader::new("All other games in the folder")
            .id_salt("pico_book_other_sets")
            .default_open(likely == 0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("pico_book_other_sets_list")
                    .max_height(260.0)
                    .min_scrolled_height(260.0)
                    .show(ui, |ui| {
                        for set in &offers[likely..] {
                            row(ui, set, action);
                        }
                    });
            });
    }
    ui.small("All of one game? Choose its picture files instead, and select them together.");
    if ui.button("Cancel").clicked() {
        offers.clear();
    }
}

#[cfg(test)]
#[path = "pico_book_tests.rs"]
mod tests;
