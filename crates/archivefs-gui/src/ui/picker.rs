//! A file and folder picker that works from a controller (Controller
//! Everywhere, slice 4).
//!
//! The native dialog is blocking and not drivable with a pad, so a site asks
//! for a pick with [`request`] and collects the answer with [`take`] on a later
//! frame. While a controller is in use the pick is an in-app list made of
//! ordinary focusable buttons (so the shared controller layer drives it);
//! otherwise the native dialog runs on a worker thread, which also stops it
//! freezing the window. A cancelled pick answers nothing.
//!
//! Most pages use [`Dialog`], which reads like the native builder but takes
//! the click and answers on a later frame. Never call the native dialog from a
//! page: it stops the whole window (no redraw, clicks or closing) until it is
//! answered. An answer that arrives after the person left the page, or that
//! the page no longer asks for, is dropped.

use eframe::egui;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const PAGE: usize = 60;

#[derive(Clone, Debug)]
pub(crate) enum PickKind {
    Folder,
    /// Empty means any file.
    File(Vec<String>),
}

#[derive(Clone, Debug)]
pub(crate) struct PickRequest {
    pub(crate) kind: PickKind,
    pub(crate) title: String,
    pub(crate) start: Option<PathBuf>,
}

impl PickRequest {
    pub(crate) fn folder(title: &str) -> Self {
        Self {
            kind: PickKind::Folder,
            title: title.into(),
            start: None,
        }
    }
    pub(crate) fn file(title: &str, extensions: &[&str]) -> Self {
        Self {
            kind: PickKind::File(extensions.iter().map(|e| (*e).to_owned()).collect()),
            title: title.into(),
            start: None,
        }
    }
}

struct Active {
    slot: egui::Id,
    request: PickRequest,
    dir: PathBuf,
    entries: Vec<Entry>,
    page: usize,
    focus_first: bool,
    ids: Vec<egui::Id>,
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    name: String,
    dir: bool,
}

struct Answer {
    paths: Vec<PathBuf>,
    /// The frame it was first offered on; unclaimed soon after, it is dropped.
    offered: Option<u64>,
}

#[derive(Default)]
struct Hub {
    answers: HashMap<egui::Id, Answer>,
    active: Option<Active>,
    native_running: bool,
    /// The page on screen, and how often that changed: an answer to a pick
    /// started before the latest change is dropped.
    page: Option<egui::Id>,
    visit: u64,
    /// Something the person must be told about a pick, and until when.
    notice: Option<(&'static str, Option<std::time::Instant>)>,
}

/// A choice nobody is waiting for any more is not an error and changes
/// nothing; it must not look as if it had been lost by a fault either.
const NOT_USED: &str =
    "The file or folder you chose was not used, because you had moved on. Nothing was changed.";
const ALREADY_OPEN: &str = "A file window is already open. Choose or cancel there first.";
const NOTICE_TIME: std::time::Duration = std::time::Duration::from_secs(8);

impl Hub {
    fn answer(&mut self, slot: egui::Id, paths: Vec<PathBuf>, visit: u64) {
        if paths.is_empty() {
            return;
        }
        if visit != self.visit {
            self.notice = Some((NOT_USED, None));
        } else {
            self.answers.insert(
                slot,
                Answer {
                    paths,
                    offered: None,
                },
            );
        }
    }
}

/// Told every frame which page is on screen, before the pages are drawn.
/// Leaving a page forgets its picks, so a late answer never lands elsewhere.
pub(crate) fn set_page(context: &egui::Context, page: impl std::hash::Hash) {
    let page = egui::Id::new(page);
    let frame = context.cumulative_frame_nr();
    let shared = hub(context);
    let mut hub = lock(&shared);
    if hub.page != Some(page) {
        if hub.page.is_some() {
            hub.visit = hub.visit.wrapping_add(1);
            if !hub.answers.is_empty() {
                hub.answers.clear();
                hub.notice = Some((NOT_USED, None));
            }
            hub.active = None;
        }
        hub.page = Some(page);
    }
    // The control that asked is gone (its panel closed or its selection
    // changed): do not keep the answer for whatever takes its place.
    let waiting = hub.answers.len();
    hub.answers.retain(|_, answer| {
        let first = *answer.offered.get_or_insert(frame);
        frame.saturating_sub(first) <= UNCLAIMED_FRAMES
    });
    if hub.answers.len() < waiting {
        hub.notice = Some((NOT_USED, None));
    }
}

const UNCLAIMED_FRAMES: u64 = 2;

type Shared = Arc<Mutex<Hub>>;

fn hub(context: &egui::Context) -> Shared {
    let id = egui::Id::new("picker_hub");
    context.data_mut(|d| d.get_temp_mut_or_insert_with(id, Shared::default).clone())
}

fn lock(hub: &Shared) -> std::sync::MutexGuard<'_, Hub> {
    hub.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called every frame by the app: whether a controller is in use decides
/// between the in-app list and the native dialog.
pub(crate) fn set_controller_in_use(context: &egui::Context, in_use: bool) {
    context.data_mut(|d| d.insert_temp(egui::Id::new("picker_controller"), in_use));
}

fn controller_in_use(context: &egui::Context) -> bool {
    context
        .data(|d| d.get_temp::<bool>(egui::Id::new("picker_controller")))
        .unwrap_or(false)
}

/// Whether a pick is open or running for `slot`.
pub(crate) fn busy(context: &egui::Context, slot: egui::Id) -> bool {
    let hub = hub(context);
    let hub = lock(&hub);
    hub.native_running || hub.active.as_ref().is_some_and(|a| a.slot == slot)
}

pub(crate) fn request(context: &egui::Context, slot: egui::Id, request: PickRequest) {
    let shared = hub(context);
    if controller_in_use(context) {
        let dir = start_dir(request.start.as_deref());
        let mut hub = lock(&shared);
        hub.active = Some(Active {
            slot,
            entries: list(&dir, &request.kind),
            dir,
            request,
            page: 0,
            focus_first: true,
            ids: Vec::new(),
        });
        return;
    }
    let extensions = match &request.kind {
        PickKind::File(extensions) if extensions.iter().all(|e| e != "*") => extensions.clone(),
        _ => Vec::new(),
    };
    let dialog = Dialog {
        title: Some(request.title),
        start: request.start,
        file_name: None,
        filters: (!extensions.is_empty())
            .then(|| ("Files".to_owned(), extensions))
            .into_iter()
            .collect(),
        salt: None,
    };
    let ask = match request.kind {
        PickKind::Folder => Ask::Folder,
        PickKind::File(_) => Ask::File,
    };
    run_native(context, slot, dialog, ask);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    Folder,
    File,
    Files,
    Save,
}

/// Runs the native dialog on a worker thread, one at a time.
fn run_native(context: &egui::Context, slot: egui::Id, dialog: Dialog, ask: Ask) {
    let shared = hub(context);
    let visit = {
        let mut hub = lock(&shared);
        if hub.native_running {
            hub.notice = Some((ALREADY_OPEN, None));
            return;
        }
        hub.native_running = true;
        hub.answers.remove(&slot);
        hub.visit
    };
    let (worker, repaint) = (shared.clone(), context.clone());
    let started = std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            // A dialog backend that panics must not leave every picker busy.
            let paths =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| native(dialog, ask)))
                    .unwrap_or_default();
            let mut hub = lock(&worker);
            hub.native_running = false;
            hub.answer(slot, paths, visit);
            drop(hub);
            repaint.request_repaint();
        });
    if started.is_err() {
        lock(&shared).native_running = false;
    }
}

fn native(dialog: Dialog, ask: Ask) -> Vec<PathBuf> {
    #[cfg(test)]
    if let Some(answer) = tests::scripted() {
        return answer();
    }
    let mut native = rfd::FileDialog::new();
    if let Some(title) = &dialog.title {
        native = native.set_title(title);
    }
    if let Some(start) = &dialog.start {
        native = native.set_directory(start);
    }
    if let Some(name) = &dialog.file_name {
        native = native.set_file_name(name);
    }
    for (name, extensions) in &dialog.filters {
        native = native.add_filter(name, extensions);
    }
    match ask {
        Ask::Folder => native.pick_folder().into_iter().collect(),
        Ask::File => native.pick_file().into_iter().collect(),
        Ask::Files => native.pick_files().unwrap_or_default(),
        Ask::Save => native.save_file().into_iter().collect(),
    }
}

/// The native dialog's builder, for a page: each `…_if` call opens the dialog
/// when `clicked`, and returns the choice on the later frame it arrives. Call
/// it every frame the control is shown.
///
/// Calls are told apart by their place in the source. A control drawn once
/// per row, or whose meaning depends on a selection, must add [`Dialog::of`]
/// with that row or selection, so an answer cannot reach another one.
#[derive(Clone, Debug, Default)]
pub(crate) struct Dialog {
    title: Option<String>,
    start: Option<PathBuf>,
    file_name: Option<String>,
    filters: Vec<(String, Vec<String>)>,
    salt: Option<egui::Id>,
}

impl Dialog {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn set_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
    pub(crate) fn set_directory(mut self, start: impl AsRef<Path>) -> Self {
        self.start = Some(start.as_ref().to_path_buf());
        self
    }
    pub(crate) fn set_file_name(mut self, name: impl Into<String>) -> Self {
        self.file_name = Some(name.into());
        self
    }
    pub(crate) fn add_filter(
        mut self,
        name: impl Into<String>,
        extensions: &[impl ToString],
    ) -> Self {
        self.filters.push((
            name.into(),
            extensions.iter().map(ToString::to_string).collect(),
        ));
        self
    }
    /// The row or selection this pick is for.
    pub(crate) fn of(mut self, what: impl std::hash::Hash) -> Self {
        self.salt = Some(egui::Id::new(what));
        self
    }
    #[track_caller]
    pub(crate) fn pick_folder_if(self, context: &egui::Context, clicked: bool) -> Option<PathBuf> {
        self.ask(context, clicked, Ask::Folder)?.into_iter().next()
    }
    #[track_caller]
    pub(crate) fn pick_file_if(self, context: &egui::Context, clicked: bool) -> Option<PathBuf> {
        self.ask(context, clicked, Ask::File)?.into_iter().next()
    }
    #[track_caller]
    pub(crate) fn pick_files_if(
        self,
        context: &egui::Context,
        clicked: bool,
    ) -> Option<Vec<PathBuf>> {
        self.ask(context, clicked, Ask::Files)
    }
    #[track_caller]
    pub(crate) fn save_file_if(self, context: &egui::Context, clicked: bool) -> Option<PathBuf> {
        self.ask(context, clicked, Ask::Save)?.into_iter().next()
    }

    #[track_caller]
    fn ask(self, context: &egui::Context, clicked: bool, ask: Ask) -> Option<Vec<PathBuf>> {
        let place = std::panic::Location::caller();
        let slot = egui::Id::new((place.file(), place.line(), place.column(), self.salt));
        if clicked {
            // The in-app list picks one existing file or folder; saving a new
            // file or choosing several stays with the native dialog.
            let kind = match ask {
                Ask::Folder => Some(PickKind::Folder),
                Ask::File => Some(PickKind::File(
                    self.filters.iter().flat_map(|(_, e)| e.clone()).collect(),
                )),
                Ask::Files | Ask::Save => None,
            };
            match kind.filter(|_| controller_in_use(context)) {
                Some(kind) => request(
                    context,
                    slot,
                    PickRequest {
                        kind,
                        title: self.title.unwrap_or_else(|| "Choose".into()),
                        start: self.start,
                    },
                ),
                None => run_native(context, slot, self, ask),
            }
        }
        take_all(context, slot)
    }
}

fn take_all(context: &egui::Context, slot: egui::Id) -> Option<Vec<PathBuf>> {
    lock(&hub(context)).answers.remove(&slot).map(|a| a.paths)
}

/// The path chosen for `slot`, once.
pub(crate) fn take(context: &egui::Context, slot: egui::Id) -> Option<PathBuf> {
    take_all(context, slot)?.into_iter().next()
}

fn start_dir(start: Option<&Path>) -> PathBuf {
    start
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
        })
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn list(dir: &Path, kind: &PickKind) -> Vec<Entry> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = entry.path();
            let is_dir = path.is_dir();
            let show = match kind {
                PickKind::Folder => is_dir,
                PickKind::File(extensions) => {
                    is_dir
                        || extensions.is_empty()
                        || extensions.iter().any(|e| {
                            e == "*"
                                || path
                                    .extension()
                                    .is_some_and(|x| x.to_string_lossy().eq_ignore_ascii_case(e))
                        })
                }
            };
            show.then_some(Entry {
                path,
                name,
                dir: is_dir,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

fn shortcuts() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        out.push(("Home".to_owned(), home));
    }
    for root in ["/run/media", "/media", "/mnt"] {
        let path = PathBuf::from(root);
        if path.is_dir() {
            out.push((root.to_owned(), path));
        }
    }
    out.push(("Computer".to_owned(), PathBuf::from("/")));
    out
}

enum Step {
    Open(PathBuf),
    Choose(PathBuf),
    Page(isize),
    Cancel,
}

/// One line at the foot of the window, for a few seconds.
fn show_notice(context: &egui::Context) {
    let shared = hub(context);
    let text = {
        let mut hub = lock(&shared);
        let Some((text, until)) = &mut hub.notice else {
            return;
        };
        let now = std::time::Instant::now();
        let left = until
            .get_or_insert(now + NOTICE_TIME)
            .saturating_duration_since(now);
        let text = *text;
        if left.is_zero() {
            hub.notice = None;
            return;
        }
        context.request_repaint_after(left);
        text
    };
    egui::Area::new(egui::Id::new("picker_notice"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .interactable(false)
        .show(context, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text));
        });
}

/// Draw the in-app picker, if one is open. Call once a frame, before the pages.
pub(crate) fn show(context: &egui::Context) {
    show_notice(context);
    let shared = hub(context);
    let Some(mut active) = lock(&shared).active.take() else {
        return;
    };
    // Keep focus inside the picker: the pad moves focus in tab order, which
    // would otherwise wander onto the page behind it.
    let focused = context.memory(|m| m.focused());
    if focused.is_none_or(|f| !active.ids.contains(&f)) && !active.ids.is_empty() {
        context.memory_mut(|m| m.request_focus(active.ids[0]));
    }
    let escape = context.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let mut step = escape.then_some(Step::Cancel);
    let mut ids = Vec::new();
    let mut want_focus = std::mem::take(&mut active.focus_first);
    let modal = egui::Modal::new(egui::Id::new("picker_modal")).show(context, |ui| {
        ui.set_width(720.0);
        ui.label(
            egui::RichText::new(&active.request.title)
                .strong()
                .size(20.0),
        );
        ui.label(active.dir.display().to_string());
        ui.add_space(6.0);
        let mut row = |ui: &mut egui::Ui, text: &str| -> bool {
            let response = ui.add_sized(
                [ui.available_width(), 38.0],
                egui::Button::new(egui::RichText::new(text).size(17.0))
                    .wrap_mode(egui::TextWrapMode::Truncate),
            );
            ids.push(response.id);
            if std::mem::take(&mut want_focus) {
                response.request_focus();
            }
            if response.gained_focus() {
                response.scroll_to_me(None);
            }
            response.clicked()
        };
        ui.horizontal_wrapped(|ui| {
            for (name, path) in shortcuts() {
                if ui.button(&name).clicked() {
                    step = Some(Step::Open(path));
                }
            }
        });
        let is_folder = matches!(active.request.kind, PickKind::Folder);
        if is_folder && row(ui, "✔ Use this folder") {
            step = Some(Step::Choose(active.dir.clone()));
        }
        egui::ScrollArea::vertical()
            .max_height(380.0)
            .show(ui, |ui| {
                if let Some(parent) = active.dir.parent()
                    && row(ui, "⬆ Up one folder")
                {
                    step = Some(Step::Open(parent.to_path_buf()));
                }
                if active.page > 0 && row(ui, "◀ Previous page") {
                    step = Some(Step::Page(-1));
                }
                let from = active.page * PAGE;
                for entry in active.entries.iter().skip(from).take(PAGE) {
                    let label = if entry.dir {
                        format!("📁 {}", entry.name)
                    } else {
                        entry.name.clone()
                    };
                    if row(ui, &label) {
                        step = Some(if entry.dir {
                            Step::Open(entry.path.clone())
                        } else {
                            Step::Choose(entry.path.clone())
                        });
                    }
                }
                if from + PAGE < active.entries.len() && row(ui, "Next page ▶") {
                    step = Some(Step::Page(1));
                }
                if active.entries.is_empty() {
                    ui.label("Nothing to show here.");
                }
            });
        ui.add_space(6.0);
        if row(ui, "Cancel") {
            step = Some(Step::Cancel);
        }
    });
    if modal.should_close() && step.is_none() {
        step = Some(Step::Cancel);
    }
    active.ids = ids;
    match step {
        None => lock(&shared).active = Some(active),
        Some(Step::Cancel) => {}
        Some(Step::Choose(path)) => {
            let mut hub = lock(&shared);
            let visit = hub.visit;
            hub.answer(active.slot, vec![path], visit);
        }
        Some(Step::Open(dir)) => {
            active.entries = list(&dir, &active.request.kind);
            active.dir = dir;
            active.page = 0;
            active.focus_first = true;
            lock(&shared).active = Some(active);
        }
        Some(Step::Page(delta)) => {
            active.page = active.page.saturating_add_signed(delta);
            active.focus_first = true;
            lock(&shared).active = Some(active);
        }
    }
    context.request_repaint();
}

/// Whether the in-app picker is on screen (the page behind must stay inert).
pub(crate) fn open(context: &egui::Context) -> bool {
    lock(&hub(context)).active.is_some()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    type Scripted = Box<dyn FnOnce() -> Vec<PathBuf> + Send>;
    static SCRIPT: Mutex<Vec<Scripted>> = Mutex::new(Vec::new());
    /// One test at a time answers dialogs.
    static ONE: Mutex<()> = Mutex::new(());

    pub(super) fn scripted() -> Option<Scripted> {
        SCRIPT.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    /// A dialog that stays open until the test answers it.
    fn open_dialog() -> mpsc::Sender<Vec<PathBuf>> {
        let (answer, waiting) = mpsc::channel();
        SCRIPT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(move || waiting.recv().unwrap_or_default()));
        answer
    }

    fn frame(context: &egui::Context, page: &str, row: u32, clicked: bool) -> Option<PathBuf> {
        let mut got = None;
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            set_page(ui.ctx(), page);
            got = got
                .take()
                .or_else(|| Dialog::new().of(row).pick_folder_if(ui.ctx(), clicked));
        });
        got
    }

    /// The worker has taken the dialog the test prepared.
    fn wait_until_asked() {
        let until = Instant::now() + Duration::from_secs(20);
        while !SCRIPT.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            assert!(Instant::now() < until, "no dialog was opened");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn settle(context: &egui::Context) {
        let until = Instant::now() + Duration::from_secs(20);
        while lock(&hub(context)).native_running {
            assert!(Instant::now() < until, "the dialog worker did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn frames_keep_drawing_while_a_dialog_is_open_and_the_choice_arrives_once() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let context = egui::Context::default();
        let answer = open_dialog();
        // The old direct call would not return from this frame.
        assert_eq!(frame(&context, "dat", 1, true), None);
        for _ in 0..50 {
            assert_eq!(frame(&context, "dat", 1, false), None);
        }
        wait_until_asked();
        // A second click while it is open opens nothing more.
        let second = open_dialog();
        assert_eq!(frame(&context, "dat", 1, true), None);
        assert_eq!(frame(&context, "dat", 2, true), None);
        assert_eq!(SCRIPT.lock().unwrap().len(), 1, "a second dialog opened");
        SCRIPT.lock().unwrap().clear();
        drop(second);
        answer.send(vec!["/picked".into()]).unwrap();
        settle(&context);
        assert_eq!(frame(&context, "dat", 1, false), Some("/picked".into()));
        assert_eq!(frame(&context, "dat", 1, false), None);
    }

    #[test]
    fn cancel_changes_nothing_and_the_button_works_again() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let context = egui::Context::default();
        let answer = open_dialog();
        assert_eq!(frame(&context, "dat", 1, true), None);
        answer.send(Vec::new()).unwrap();
        settle(&context);
        assert_eq!(frame(&context, "dat", 1, false), None);
        let answer = open_dialog();
        assert_eq!(frame(&context, "dat", 1, true), None);
        answer.send(vec!["/again".into()]).unwrap();
        settle(&context);
        assert_eq!(frame(&context, "dat", 1, false), Some("/again".into()));
    }

    #[test]
    fn a_choice_made_after_leaving_the_page_is_dropped_even_on_return() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let context = egui::Context::default();
        let answer = open_dialog();
        assert_eq!(frame(&context, "dat", 1, true), None);
        assert_eq!(frame(&context, "saves", 1, false), None);
        assert_eq!(frame(&context, "dat", 1, false), None);
        answer.send(vec!["/late".into()]).unwrap();
        settle(&context);
        for _ in 0..5 {
            assert_eq!(frame(&context, "dat", 1, false), None);
        }
    }

    #[test]
    fn a_choice_for_another_row_never_reaches_this_one() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let context = egui::Context::default();
        let answer = open_dialog();
        assert_eq!(frame(&context, "dat", 1, true), None);
        answer.send(vec!["/for-one".into()]).unwrap();
        settle(&context);
        for _ in 0..5 {
            assert_eq!(frame(&context, "dat", 2, false), None);
        }
        // Nor is it kept for when the first row comes back.
        assert_eq!(frame(&context, "dat", 1, false), None);
    }

    /// Files that still call the native dialog directly, and how often. Calls
    /// on a worker thread do not hold the window up; the others do, and wait
    /// to be moved to [`Dialog`]. The numbers may only go down.
    const DIRECT: &[(&str, usize)] = &[
        // Already on their own worker thread.
        ("cheats_mods/flycast.rs", 1),
        ("cheats_mods/melonds.rs", 1),
        ("cheats_mods/mgba.rs", 1),
        ("dolphin_texture_mod_page.rs", 4),
        ("gui_v2/save_manager.rs", 2),
        ("local_mod_package_page.rs", 6),
        ("pcsx2_texture_mod_page.rs", 1),
        ("platform_artwork_manager.rs", 1),
        ("ppsspp_texture_mod_page.rs", 1),
        // Drawn only by the old `--legacy` shell.
        ("administration_pages.rs", 1),
        ("app_shell.rs", 1),
        // Still on the window's thread.
        ("dat_sources_page.rs", 11),
        ("dat_sources_page/family_status_panel.rs", 2),
        ("dat_sources_page/update_all.rs", 2),
    ];

    #[test]
    fn no_page_opens_the_native_dialog_itself() {
        fn visit(dir: &Path, root: &Path, found: &mut std::collections::BTreeMap<String, usize>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, root, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let calls = std::fs::read_to_string(&path)
                        .unwrap()
                        .lines()
                        .filter(|line| !line.trim_start().starts_with("//"))
                        .map(|line| line.matches(concat!("rfd::", "FileDialog::new")).count())
                        .sum::<usize>();
                    if calls > 0 {
                        let name = path.strip_prefix(root).unwrap().display().to_string();
                        found.insert(name, calls);
                    }
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = std::collections::BTreeMap::new();
        visit(&root, &root, &mut found);
        assert_eq!(found.remove("ui/picker.rs"), Some(1), "the one real call");
        let allowed: std::collections::BTreeMap<String, usize> = DIRECT
            .iter()
            .map(|(name, calls)| ((*name).to_owned(), *calls))
            .collect();
        assert_eq!(
            found, allowed,
            "use crate::ui::picker::Dialog in a page: the native dialog freezes the window. \
             If a listed call was removed, lower its number here."
        );
    }
}
