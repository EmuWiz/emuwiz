//! Blue: make an editor for a game EmuWiz has no editor for (Save Editor
//! Creator, Stages 1 and 2).
//!
//! The person adds copies of one save made at different moments and says
//! what the game showed in each, or how a value moved. EmuWiz lists the
//! places in the file that agree with all of it, using the Cheat Finder's own
//! search (`archivefs_core::save_editor::template::discovery`). Each place
//! the person picks becomes a named value of a template, which is previewed
//! on every copy and kept as a file. The copies are only read, never written.
//!
//! When the game checks its save, the person can look for the checksum in
//! the same copies or describe it by hand. A checksum is kept only if it
//! matches every copy, and the template cannot be saved while one does not.
//!
//! The template is then used by the Save Editor page itself: the same values
//! view, preview, confirmation, backup and Undo as any other save.

use crate::ui::components::{ActionStyle, StatusTone, banner, status_badge};
use crate::ui::page_kit;
use crate::ui::theme;
use archivefs_core::save_editor::template::checksum::{
    self, Algorithm, Findings, Finish, Repeat, Span, TemplateChecksum,
};
use archivefs_core::save_editor::template::discovery::{
    self, Candidate, Clue, Found, Sample, Shape,
};
use archivefs_core::save_editor::template::store::{Stored, TemplateStore};
use archivefs_core::save_editor::template::{
    Bits, ByteOrder, Encoding, Kind, Template, TemplateField,
};
use archivefs_core::save_editor::{SaveDocument, commit};
use eframe::egui;
use std::path::PathBuf;

/// Most places listed at once.
const LIMIT: usize = 200;

/// What the page should do after the creator was shown.
pub(super) enum Action {
    /// A template was saved: list the templates again.
    Saved,
    /// Open this copy in the editor with this template (not yet accepted).
    Open(PathBuf, Box<Stored>),
}

/// A copy read from disk on a worker: its path and its bytes, or why it
/// could not be read.
type ReadCopy = (PathBuf, Result<Vec<u8>, String>);

#[derive(Default)]
pub(super) struct Creator {
    copies: Vec<SaveCopy>,
    sizes: Sizes,
    found: Option<Result<Found, String>>,
    naming: Option<Naming>,
    by_position: ByPosition,
    draft: Draft,
    found_sums: Option<Result<Findings, String>>,
    /// A checksum search still running on a worker thread. It can take a
    /// while with many copies, so the window never waits for it; changing
    /// the copies drops it, and its answer then goes nowhere.
    sums_running: Option<SumsJob>,
    /// Copies being read on a worker thread (the files may be on a slow or
    /// remote disk).
    reading: Option<std::sync::mpsc::Receiver<Vec<ReadCopy>>>,
    /// A checksum search over the current copies finished and found none.
    searched_none: bool,
    /// The person confirmed the game does not check its save.
    no_sum_confirmed: bool,
    by_hand: SumByHand,
    message: Option<(StatusTone, String)>,
}

/// A checksum search running on a worker thread. Dropping it (Cancel, the
/// copies changing, or leaving the page) stops the worker at its next check.
struct SumsJob {
    answer: std::sync::mpsc::Receiver<Result<Findings, String>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for SumsJob {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A checksum described by hand.
struct SumByHand {
    at: String,
    start: String,
    end: String,
    algorithm: Algorithm,
    big: bool,
    finish: Finish,
    /// The value for [`Finish::Total`], [`Finish::Offset`] or [`Finish::Xor`].
    total: String,
    /// Count the checksum's own bytes as zero.
    gap_itself: bool,
    /// Repeated for this many save slots (empty: one).
    slots: String,
    /// Bytes from one slot to the next.
    stride: String,
}

/// Whether every slot of `sum` in use in `bytes` matches.
fn matches(sum: &TemplateChecksum, bytes: &[u8]) -> bool {
    sum.in_use(bytes).iter().all(|slot| slot.ok(bytes))
}

impl Default for SumByHand {
    fn default() -> Self {
        Self {
            at: String::new(),
            start: "0".into(),
            end: String::new(),
            algorithm: Algorithm::Sum16,
            big: false,
            finish: Finish::None,
            total: "0".into(),
            gap_itself: false,
            slots: String::new(),
            stride: String::new(),
        }
    }
}

struct SaveCopy {
    path: PathBuf,
    bytes: Vec<u8>,
    /// What the game showed, as typed.
    seen: String,
    moved: Moved,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Moved {
    #[default]
    Unknown,
    Up,
    Down,
    Changed,
    Same,
}

impl Moved {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Unknown, "Not known"),
        (Self::Up, "Went up"),
        (Self::Down, "Went down"),
        (Self::Changed, "Changed"),
        (Self::Same, "Stayed the same"),
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sizes {
    #[default]
    Any,
    Small,
    Medium,
    Large,
}

impl Sizes {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Any, "Not sure: try every size"),
        (Self::Small, "Up to 255"),
        (Self::Medium, "Up to 65,535"),
        (Self::Large, "Larger"),
    ];

    fn shapes(self) -> Vec<Shape> {
        let wanted = |size: u8| match self {
            Self::Any => true,
            Self::Small => size == 1,
            Self::Medium => size == 2,
            Self::Large => size == 4,
        };
        Shape::every()
            .into_iter()
            .filter(|shape| wanted(shape.size))
            .collect()
    }
}

struct Naming {
    candidate: Candidate,
    /// For a place whose number format is uncertain: `None` while not sure
    /// (0 to 9 only), else whether it keeps decimal digits.
    digits: Option<bool>,
    label: String,
    group: String,
    min: String,
    max: String,
}

/// The highest value a found place allows as found: its full range, or 0 to
/// 9 while its number format is uncertain.
fn most(candidate: &Candidate) -> u64 {
    match candidate.field("x", "x").kind {
        Kind::Number { max, .. } => max,
        _ => 0,
    }
}

impl Naming {
    /// The candidate with the chosen number format applied, if one was chosen.
    fn chosen(&self) -> Candidate {
        match (self.candidate.uncertain, self.digits) {
            (true, Some(digits)) => self.candidate.with_format(digits),
            _ => self.candidate.clone(),
        }
    }
}

/// A value added by its position, for people who already know it.
struct ByPosition {
    at: String,
    size: u8,
    big: bool,
    digits: bool,
    /// One bit of the byte, for an on/off value; empty for a number.
    bit: String,
    label: String,
    max: String,
}

impl Default for ByPosition {
    fn default() -> Self {
        Self {
            at: String::new(),
            size: 1,
            big: false,
            digits: false,
            bit: String::new(),
            label: String::new(),
            max: String::new(),
        }
    }
}

#[derive(Default)]
struct Draft {
    /// Where it is kept, once saved.
    key: Option<String>,
    name: String,
    game: String,
    platform: String,
    notes: String,
    fields: Vec<TemplateField>,
    checksums: Vec<TemplateChecksum>,
}

impl Draft {
    fn template(&self, size: u64) -> Template {
        let mut template = Template::new(self.name.trim(), size);
        template.game = self.game.trim().into();
        template.platform = self.platform.trim().into();
        template.notes = self.notes.trim().into();
        template.fields = self.fields.clone();
        if !self.checksums.is_empty() {
            template.version = 2;
            template.checksums = self.checksums.clone();
        }
        template
    }
}

/// A whole number as people type it: `1,234`, `1 234` or `1234`; positions
/// may also be given as `0x4D2`.
fn number(text: &str) -> Option<u64> {
    let text: String = text
        .chars()
        .filter(|c| !matches!(c, ',' | ' ' | '_' | '\u{a0}'))
        .collect();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// What a copy says about the value. The first has nothing to compare with.
fn clue(seen: &str, moved: Moved, first: bool) -> Result<Clue, String> {
    if !seen.trim().is_empty() {
        return number(seen)
            .map(Clue::Is)
            .ok_or_else(|| format!("“{}” is not a whole number", seen.trim()));
    }
    Ok(match (first, moved) {
        (true, _) | (false, Moved::Unknown) => Clue::Unknown,
        (false, Moved::Up) => Clue::Increased,
        (false, Moved::Down) => Clue::Decreased,
        (false, Moved::Changed) => Clue::Changed,
        (false, Moved::Same) => Clue::Unchanged,
    })
}

/// A stable id from a name, different from every id already used.
fn unique_id(label: &str, fields: &[TemplateField]) -> String {
    let mut base: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    base = base.trim_matches('_').chars().take(40).collect();
    if base.is_empty() {
        base = "value".into();
    }
    let taken = |id: &str| fields.iter().any(|field| field.id == id);
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|id| !taken(id))
        .expect("some number is free")
}

fn stored_as(size: u8, order: ByteOrder, encoding: Encoding, bits: Option<Bits>) -> String {
    let mut text = if encoding == Encoding::Bcd {
        Shape::digits(size, order)
    } else {
        Shape::new(size, order)
    }
    .describe();
    if let Some(bits) = bits {
        text = if bits.count == 1 {
            format!("bit {} of 1 byte", bits.shift)
        } else {
            format!("bits {}–{}", bits.shift, bits.shift + bits.count - 1)
        };
    }
    text
}

impl Creator {
    fn size(&self) -> Option<u64> {
        self.copies.first().map(|copy| copy.bytes.len() as u64)
    }

    /// Starts reading `paths` on a worker thread; [`Self::poll_copies`] adds
    /// them in order once read. `wake` repaints the window then.
    fn add_copies(&mut self, paths: Vec<PathBuf>, wake: egui::Context) {
        let (answer, receiver) = std::sync::mpsc::channel();
        self.reading = Some(receiver);
        super::backend::spawn_worker(move || {
            let read = paths
                .into_iter()
                .map(|path| {
                    let bytes = commit::read_bytes(&path).map_err(|error| error.to_string());
                    (path, bytes)
                })
                .collect();
            let _ = answer.send(read);
            wake.request_repaint();
        });
    }

    /// Adds the copies a finished read brought, if it has finished.
    fn poll_copies(&mut self) {
        let Some(receiver) = &self.reading else {
            return;
        };
        match receiver.try_recv() {
            Ok(read) => {
                self.reading = None;
                self.take_copies(read);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.reading = None;
                self.message = Some((
                    StatusTone::Blocked,
                    "Reading the copies stopped unexpectedly. Nothing was added; try again.".into(),
                ));
            }
        }
    }

    fn take_copies(&mut self, read: Vec<ReadCopy>) {
        for (path, bytes) in read {
            let name = path.display().to_string();
            match bytes {
                Err(error) => self.message = Some((StatusTone::Blocked, error)),
                Ok(bytes) if self.size().is_some_and(|size| size != bytes.len() as u64) => {
                    self.message = Some((
                        StatusTone::Blocked,
                        format!(
                            "{name} is not the same size as the other copies, so it cannot be a \
                             copy of the same save."
                        ),
                    ));
                }
                Ok(bytes) => {
                    self.copies.push(SaveCopy {
                        path,
                        bytes,
                        seen: String::new(),
                        moved: Moved::Unknown,
                    });
                    self.copies_changed();
                }
            }
        }
    }

    fn search(&mut self) {
        let clues: Result<Vec<Clue>, String> = self
            .copies
            .iter()
            .enumerate()
            .map(|(index, copy)| clue(&copy.seen, copy.moved, index == 0))
            .collect();
        let samples: Vec<Sample> = self
            .copies
            .iter()
            .map(|copy| Sample {
                name: copy.path.display().to_string(),
                bytes: copy.bytes.clone(),
            })
            .collect();
        self.naming = None;
        self.found = Some(clues.and_then(|clues| {
            discovery::search(&samples, &clues, &self.sizes.shapes(), LIMIT)
                .map_err(|error| error.to_string())
        }));
    }

    fn name_candidate(&mut self, candidate: Candidate) {
        let largest = most(&candidate);
        self.naming = Some(Naming {
            candidate,
            digits: None,
            label: String::new(),
            group: String::new(),
            min: "0".into(),
            max: largest.to_string(),
        });
    }

    fn add_named(&mut self) -> Result<(), String> {
        let Some(naming) = &self.naming else {
            return Ok(());
        };
        let label = naming.label.trim();
        if label.is_empty() {
            return Err("give the value a name first".into());
        }
        let min = number(&naming.min).ok_or("the lowest value is not a whole number")?;
        let max = number(&naming.max).ok_or("the highest value is not a whole number")?;
        let candidate = naming.chosen();
        let mut field = candidate.field(unique_id(label, &self.draft.fields), label);
        let largest = most(&candidate);
        if max > largest {
            return Err(if candidate.uncertain {
                format!(
                    "the number format is uncertain, so the highest allowed is {largest}: \
                     choose Plain number or Decimal digits to allow more"
                )
            } else {
                format!("the highest allowed is more than this place can hold ({largest})")
            });
        }
        field.group = naming.group.trim().into();
        field.kind = Kind::Number { min, max };
        self.push(field)?;
        self.naming = None;
        Ok(())
    }

    fn add_by_position(&mut self) -> Result<(), String> {
        let form = &self.by_position;
        let label = form.label.trim();
        if label.is_empty() {
            return Err("give the value a name first".into());
        }
        let at = number(&form.at).ok_or("the position is not a whole number")?;
        let order = if form.big {
            ByteOrder::Big
        } else {
            ByteOrder::Little
        };
        let mut field = TemplateField {
            id: unique_id(label, &self.draft.fields),
            label: label.into(),
            group: String::new(),
            at,
            size: form.size,
            order,
            encoding: if form.digits {
                Encoding::Bcd
            } else {
                Encoding::Binary
            },
            bits: None,
            kind: Kind::Number { min: 0, max: 0 },
        };
        if form.bit.trim().is_empty() {
            let largest = field.largest();
            let max = match form.max.trim() {
                "" => largest,
                text => number(text).ok_or("the highest value is not a whole number")?,
            };
            field.kind = Kind::Number { min: 0, max };
        } else {
            let bit = number(&form.bit)
                .and_then(|bit| u8::try_from(bit).ok())
                .filter(|bit| *bit < 8)
                .ok_or("the bit must be 0 to 7")?;
            field.size = 1;
            field.encoding = Encoding::Binary;
            field.bits = Some(Bits {
                shift: bit,
                count: 1,
            });
            field.kind = Kind::Toggle;
        }
        self.push(field)?;
        self.by_position = ByPosition::default();
        Ok(())
    }

    /// Adds a value only if the whole template stays valid.
    fn push(&mut self, field: TemplateField) -> Result<(), String> {
        let size = self.size().ok_or("add a copy of the save first")?;
        let mut draft = self.draft.template(size);
        if draft.name.is_empty() {
            draft.name = "Draft".into();
        }
        draft.fields.push(field.clone());
        draft.check().map_err(|error| error.0)?;
        self.draft.fields.push(field);
        Ok(())
    }

    /// Looks for checksums in the copies.
    /// What was found from the copies no longer applies once they change.
    fn copies_changed(&mut self) {
        self.found = None;
        self.found_sums = None;
        self.sums_running = None;
        self.searched_none = false;
        self.no_sum_confirmed = false;
    }

    /// Starts looking for a checksum in the copies on a worker thread;
    /// [`Self::poll_sums`] collects the answer. `wake` repaints the window
    /// when it is ready.
    fn find_sums(&mut self, wake: egui::Context) {
        let copies: Vec<Vec<u8>> = self.copies.iter().map(|c| c.bytes.clone()).collect();
        let (answer, receiver) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = std::sync::Arc::clone(&stop);
        self.found_sums = None;
        self.sums_running = Some(SumsJob {
            answer: receiver,
            stop,
        });
        super::backend::spawn_worker(move || {
            let copies: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
            let found = checksum::find_until(&copies, &worker_stop);
            if !worker_stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = answer.send(found);
                wake.request_repaint();
            }
        });
    }

    /// Keeps what a finished checksum search answered.
    fn take_sums(&mut self, found: Result<Findings, String>) {
        self.searched_none = found.as_ref().is_ok_and(|f| f.found.is_empty());
        self.found_sums = Some(found);
    }

    /// Takes the answer of a finished checksum search, if there is one.
    fn poll_sums(&mut self) {
        let Some(job) = &self.sums_running else {
            return;
        };
        match job.answer.try_recv() {
            Ok(found) => {
                self.sums_running = None;
                self.take_sums(found);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.found_sums = Some(Err(
                    "The checksum search stopped unexpectedly. Nothing was changed; try again, \
                     or describe the checksum by hand below."
                        .into(),
                ));
                self.sums_running = None;
            }
        }
    }

    /// Adds a checksum only if it matches every copy and the template stays
    /// valid.
    fn add_sum(&mut self, mut sum: TemplateChecksum) -> Result<(), String> {
        let size = self.size().ok_or("add a copy of the save first")?;
        sum.name = format!("Checksum {}", self.draft.checksums.len() + 1);
        let mut draft = self.draft.template(size);
        if draft.name.is_empty() {
            draft.name = "Draft".into();
        }
        draft.version = 2;
        draft.checksums.push(sum.clone());
        sum.check(size).map_err(|error| error.0)?;
        // With values, also that it overlaps none (saving checks it again).
        if !draft.fields.is_empty() {
            draft.check().map_err(|error| error.0)?;
        }
        if let Some(index) = self
            .copies
            .iter()
            .position(|copy| !matches(&sum, &copy.bytes))
        {
            return Err(format!(
                "that checksum does not match copy {}, so it is not the one this game uses",
                index + 1
            ));
        }
        self.draft.checksums.push(sum);
        Ok(())
    }

    fn add_sum_by_hand(&mut self) -> Result<(), String> {
        let form = &self.by_hand;
        let read = |text: &str, what: &str| {
            number(text).ok_or_else(|| format!("type the {what} as a whole number"))
        };
        let at = read(&form.at, "checksum's position")?;
        let start = read(&form.start, "first byte it covers")?;
        let end = read(&form.end, "last byte it covers")?;
        let width = form.algorithm.width() as u64;
        let finish = match form.finish {
            Finish::Total(_) => Finish::Total(read(&form.total, "total")?),
            Finish::Offset(_) => Finish::Offset(read(&form.total, "value added")?),
            Finish::Xor(_) => Finish::Xor(read(&form.total, "value its bits are flipped by")?),
            other => other,
        };
        let repeat = if form.slots.trim().is_empty() {
            None
        } else {
            Some(Repeat {
                count: u32::try_from(read(&form.slots, "number of save slots")?)
                    .map_err(|_| "too many save slots".to_string())?,
                stride: read(&form.stride, "distance from one slot to the next")?,
                marker: None,
            })
        };
        let sum = TemplateChecksum {
            name: String::new(),
            at,
            start,
            end: end + 1,
            gap: form.gap_itself.then_some(Span {
                start: at,
                end: at + width,
            }),
            algorithm: form.algorithm,
            order: if form.big {
                ByteOrder::Big
            } else {
                ByteOrder::Little
            },
            finish,
            repeat,
        };
        self.add_sum(sum)?;
        self.by_hand = SumByHand::default();
        Ok(())
    }

    /// What must hold before the draft is kept or opened on a save: with no
    /// checksum, edits are protected by none, so only after a search that
    /// found none, or the person saying the game checks nothing; and every
    /// checksum must match every copy. Saving and opening share this.
    fn check_draft(&self, template: &Template) -> Result<(), String> {
        if template.checksums.is_empty() && !self.searched_none && !self.no_sum_confirmed {
            return Err(
                "This template has no checksum. Look for one in your copies or describe it by \
                 hand, or confirm that the game does not check its save."
                    .into(),
            );
        }
        for sum in &template.checksums {
            if let Some(index) = self
                .copies
                .iter()
                .position(|copy| !matches(sum, &copy.bytes))
            {
                return Err(format!(
                    "“{}” does not match copy {}: remove it or correct it before saving",
                    sum.name,
                    index + 1
                ));
            }
        }
        Ok(())
    }

    fn save(&mut self, store: &TemplateStore) -> Result<Stored, String> {
        let size = self.size().ok_or("add a copy of the save first")?;
        let template = self.draft.template(size);
        self.check_draft(&template)?;
        let stored = store
            .save(&template, self.draft.key.as_deref())
            .map_err(|error| error.0)?;
        self.draft.key = Some(stored.key.clone());
        Ok(stored)
    }
}

/// The shared large page-kit buttons, greyed out when the step is not ready.
fn action_button(
    ui: &mut egui::Ui,
    label: &str,
    style: ActionStyle,
    enabled: bool,
) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| match style {
        ActionStyle::Primary => page_kit::primary_button(ui, label),
        _ => page_kit::secondary_button(ui, label),
    })
    .inner
}

pub(super) fn show(
    ui: &mut egui::Ui,
    creator: &mut Creator,
    store: Option<&TemplateStore>,
) -> Option<Action> {
    let mut action = None;
    ui.label(
        "Make your own editor for a game EmuWiz has no editor for. Keep two or more copies of one \
         save made at different moments: copy the save file after each in-game save. EmuWiz only \
         reads these copies.",
    );
    ui.label(
        egui::RichText::new(
            "What you make is a user-defined template. It is not a format EmuWiz has verified. \
             If the game checks its save, describe its checksum in step 3, or edits may not load.",
        )
        .small(),
    );
    if let Some((tone, text)) = &creator.message {
        banner(ui, "Editor creator", text, *tone);
    }
    ui.add_space(theme::SPACE_XS);
    copies(ui, creator);
    ui.add_space(theme::SPACE_XS);
    results(ui, creator);
    ui.add_space(theme::SPACE_XS);
    ui.collapsing("Add a value by its position (advanced)", |ui| {
        by_position(ui, creator);
    });
    ui.add_space(theme::SPACE_XS);
    checksums(ui, creator);
    ui.add_space(theme::SPACE_XS);
    if let Some(chosen) = draft(ui, creator, store) {
        action = Some(chosen);
    }
    action
}

fn copies(ui: &mut egui::Ui, creator: &mut Creator) {
    creator.poll_copies();
    page_kit::section_title(
        ui,
        &format!("1. Copies of the save ({})", creator.copies.len()),
    );
    let mut remove = None;
    let first_seen = creator.copies.len();
    egui::Grid::new("creator_copies")
        .num_columns(4)
        .striped(true)
        .show(ui, |ui| {
            if first_seen > 0 {
                ui.label("Copy");
                ui.label("What the game showed");
                ui.label("Or, compared with the copy before");
                ui.label("");
                ui.end_row();
            }
            for (index, copy) in creator.copies.iter_mut().enumerate() {
                let name = copy
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ui.label(format!("{}. {name}", index + 1))
                    .on_hover_text(copy.path.display().to_string());
                ui.add(
                    egui::TextEdit::singleline(&mut copy.seen)
                        .hint_text("for example 135")
                        .desired_width(120.0),
                );
                if index == 0 {
                    ui.label("—");
                } else {
                    ui.add_enabled_ui(copy.seen.trim().is_empty(), |ui| {
                        egui::ComboBox::from_id_salt(("creator_moved", index))
                            .selected_text(
                                Moved::ALL
                                    .iter()
                                    .find(|(moved, _)| *moved == copy.moved)
                                    .map_or("", |(_, text)| *text),
                            )
                            .show_ui(ui, |ui| {
                                for (moved, text) in Moved::ALL {
                                    ui.selectable_value(&mut copy.moved, moved, text);
                                }
                            });
                    });
                }
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
                ui.end_row();
            }
        });
    if let Some(index) = remove {
        creator.copies.remove(index);
        creator.copies_changed();
    }
    ui.horizontal_wrapped(|ui| {
        let pick_clicked = action_button(
            ui,
            "Add copies of the save…",
            ActionStyle::Secondary,
            creator.reading.is_none(),
        )
        .clicked();
        if let Some(paths) = crate::ui::picker::Dialog::new()
            .set_title("Choose copies of one save, oldest first")
            .pick_files_if(ui.ctx(), pick_clicked)
        {
            creator.message = None;
            creator.add_copies(paths, ui.ctx().clone());
        }
        if creator.reading.is_some() {
            ui.spinner();
            ui.label("Reading the copies…");
        }
        ui.label("Largest value you expect");
        egui::ComboBox::from_id_salt("creator_sizes")
            .selected_text(
                Sizes::ALL
                    .iter()
                    .find(|(sizes, _)| *sizes == creator.sizes)
                    .map_or("", |(_, text)| *text),
            )
            .show_ui(ui, |ui| {
                for (sizes, text) in Sizes::ALL {
                    ui.selectable_value(&mut creator.sizes, sizes, text);
                }
            });
        if action_button(
            ui,
            "Find where it is kept",
            ActionStyle::Primary,
            creator.copies.len() >= 2,
        )
        .clicked()
        {
            creator.search();
        }
    });
}

fn results(ui: &mut egui::Ui, creator: &mut Creator) {
    let mut chosen = None;
    match &creator.found {
        None => return,
        Some(Err(error)) => {
            ui.colored_label(theme::warning(ui), error);
            return;
        }
        Some(Ok(found)) => {
            page_kit::section_title(ui, &format!("2. Places that agree ({})", found.total));
            match found.total {
                0 => {
                    ui.label(
                        "None. Check the numbers you typed, try “Not sure” for the size, or the \
                         game may keep this value in a way that cannot be searched yet.",
                    );
                }
                1 => {
                    ui.label("Exactly one place agrees with everything you said.");
                }
                _ => match found.one_place_several_widths() {
                    Some(narrow) => {
                        ui.label(format!(
                            "One place agrees: position {}. It fits more than one size, because \
                             the bytes after the value were 0 in every copy. Another copy cannot \
                             settle the size unless the game shows more than {} there. The \
                             smallest size is recommended: it changes nothing beside the value. \
                             Choose a wider one only if you know the game counts higher.",
                            narrow.at,
                            most(narrow)
                        ));
                    }
                    None => {
                        ui.label(
                            "Several places agree. Add another copy and type the value the game \
                             showed then, to narrow the list.",
                        );
                    }
                },
            }
            if found.total > found.candidates.len() as u64 {
                ui.label(format!("The first {} are listed.", found.candidates.len()));
            }
            egui::ScrollArea::vertical()
                .id_salt("creator_results")
                // Inside the page's own scrolling, egui would otherwise
                // show about one row (its 64-point minimum).
                .min_scrolled_height(240.0)
                .max_height(240.0)
                .show(ui, |ui| {
                    egui::Grid::new("creator_found")
                        .num_columns(4)
                        .striped(true)
                        .show(ui, |ui| {
                            for candidate in &found.candidates {
                                ui.label(format!("Position {}", candidate.at));
                                ui.label(candidate.describe());
                                ui.label(
                                    candidate
                                        .values
                                        .iter()
                                        .map(u64::to_string)
                                        .collect::<Vec<_>>()
                                        .join(" › "),
                                );
                                let (text, badge) = if candidate.wider_than.is_some() {
                                    (
                                        "Use the wider size",
                                        Some("Wider: may overwrite what follows"),
                                    )
                                } else if candidate.narrowest {
                                    ("Use this", Some("Recommended size, not proven"))
                                } else {
                                    ("Use this", None)
                                };
                                let button = ui.small_button(text);
                                let button = match candidate.width_note() {
                                    Some(note) => button.on_hover_text(note),
                                    None => button,
                                };
                                if button.clicked() {
                                    chosen = Some(candidate.clone());
                                }
                                ui.end_row();
                                // On a row of its own, under the size it is
                                // about, so it is never cut off at the edge.
                                if let Some(badge) = badge {
                                    ui.label("");
                                    status_badge(
                                        ui,
                                        badge,
                                        if candidate.narrowest {
                                            StatusTone::Info
                                        } else {
                                            StatusTone::Warning
                                        },
                                    );
                                    ui.end_row();
                                }
                            }
                        });
                });
            // The whole of each size warning, wrapped to the page width.
            for candidate in &found.candidates {
                if let Some(note) = candidate.width_note() {
                    let text = format!(
                        "Position {}, {} bytes: {note}",
                        candidate.at, candidate.shape.size
                    );
                    if candidate.wider_than.is_some() {
                        ui.colored_label(theme::warning(ui), text);
                    } else {
                        ui.label(text);
                    }
                }
            }
        }
    }
    if let Some(candidate) = chosen {
        creator.name_candidate(candidate);
    }
    let mut add = false;
    let mut cancel = false;
    if let Some(naming) = &mut creator.naming {
        ui.add_space(theme::SPACE_XS);
        ui.strong(format!(
            "Name the value at position {} ({})",
            naming.candidate.at,
            naming.chosen().describe()
        ));
        egui::Grid::new("creator_naming")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(
                    egui::TextEdit::singleline(&mut naming.label).hint_text("for example Coins"),
                );
                ui.end_row();
                ui.label("Group (optional)");
                ui.text_edit_singleline(&mut naming.group);
                ui.end_row();
                if naming.candidate.uncertain {
                    let before = naming.digits;
                    ui.label("Number format");
                    ui.vertical(|ui| {
                        ui.radio_value(&mut naming.digits, None, "Not sure (0 to 9 only)");
                        ui.radio_value(&mut naming.digits, Some(false), "Plain number");
                        ui.radio_value(
                            &mut naming.digits,
                            Some(true),
                            "Decimal digits (as some older games keep on-screen numbers)",
                        );
                    });
                    ui.end_row();
                    if naming.digits != before {
                        naming.max = most(&naming.chosen()).to_string();
                    }
                }
                ui.label("Lowest allowed");
                ui.text_edit_singleline(&mut naming.min);
                ui.end_row();
                ui.label("Highest allowed");
                ui.text_edit_singleline(&mut naming.max);
                ui.end_row();
            });
        ui.horizontal(|ui| {
            add = action_button(ui, "Add to my editor", ActionStyle::Primary, true).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    }
    if add && let Err(why) = creator.add_named() {
        creator.message = Some((StatusTone::Blocked, why));
    }
    if cancel {
        creator.naming = None;
    }
}

fn checksums(ui: &mut egui::Ui, creator: &mut Creator) {
    page_kit::section_title(
        ui,
        &format!(
            "3. Checksums ({}), if the game checks its save",
            creator.draft.checksums.len()
        ),
    );
    ui.label(
        egui::RichText::new(
            "Many games keep a number worked out from the rest of the save, and refuse a save \
             where it is wrong. EmuWiz can look for one in your copies; the more copies, the \
             surer the match. A checksum is kept only if it matches every copy.",
        )
        .small(),
    );
    let mut remove = None;
    for (index, sum) in creator.draft.checksums.iter().enumerate() {
        let matching = creator
            .copies
            .iter()
            .filter(|c| matches(sum, &c.bytes))
            .count();
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{}: {}", sum.name, sum.summary()))
                .on_hover_text(sum.describe());
            if matching == creator.copies.len() {
                status_badge(ui, "Matches every copy", StatusTone::Success);
            } else {
                status_badge(
                    ui,
                    format!("Matches {matching} of {} copies", creator.copies.len()),
                    StatusTone::Warning,
                );
            }
            if ui.small_button("Remove").clicked() {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        creator.draft.checksums.remove(index);
    }
    creator.poll_sums();
    if action_button(
        ui,
        "Look for a checksum in my copies",
        ActionStyle::Secondary,
        creator.copies.len() >= 2 && creator.sums_running.is_none(),
    )
    .clicked()
    {
        creator.find_sums(ui.ctx().clone());
    }
    if creator.sums_running.is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(
                "Looking for a checksum in your copies. With many copies this can take a \
                 minute; you can carry on meanwhile.",
            );
            if ui.button("Cancel").clicked() {
                creator.sums_running = None;
                creator.message = Some((
                    StatusTone::Info,
                    "Checksum search cancelled. Nothing was changed.".into(),
                ));
            }
        });
    }
    let mut chosen = None;
    match &creator.found_sums {
        None => {}
        Some(Err(why)) => {
            ui.colored_label(theme::warning(ui), why);
        }
        Some(Ok(findings)) => {
            for limit in &findings.limits {
                ui.colored_label(theme::warning(ui), limit);
            }
            if findings.found.is_empty() {
                ui.label(
                    "No checksum found. The game may not use one, or uses one EmuWiz cannot \
                     find from these copies: edits are then not protected by one. If you know \
                     where it is, describe it by hand below.",
                );
            } else {
                ui.label(format!("{} possible checksums:", findings.found.len()));
            }
            egui::ScrollArea::vertical()
                .id_salt("creator_sums")
                .max_height(240.0)
                .min_scrolled_height(240.0)
                .show(ui, |ui| {
                    for (index, one) in findings.found.iter().enumerate() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(one.checksum.summary())
                                .on_hover_text(one.checksum.describe());
                            if one.assumed_place {
                                status_badge(
                                    ui,
                                    "Position assumed, not verified",
                                    StatusTone::Warning,
                                );
                            } else if one.unplaceable {
                                status_badge(
                                    ui,
                                    "Position cannot be found from copies",
                                    StatusTone::Warning,
                                );
                            } else if one.ambiguous {
                                status_badge(
                                    ui,
                                    "Another rule fits too: add a copy",
                                    StatusTone::Warning,
                                );
                            } else if one.weak {
                                status_badge(
                                    ui,
                                    "Could be chance: add another copy",
                                    StatusTone::Warning,
                                );
                            } else {
                                status_badge(ui, "Matches every copy", StatusTone::Success);
                            }
                            if ui
                                .add_enabled(
                                    !one.ambiguous || one.assumed_place,
                                    egui::Button::new(if one.assumed_place {
                                        "Use the assumed position"
                                    } else {
                                        "Use this"
                                    })
                                    .small(),
                                )
                                .on_disabled_hover_text(if one.unplaceable {
                                    "This rule fits wherever in its range the checksum is kept, \
                                     so more copies cannot settle it. If you know the position, \
                                     use \"Describe a checksum by hand\" below."
                                } else {
                                    "These copies fit more than one rule here, so EmuWiz does \
                                     not choose: add a copy made after a different change."
                                })
                                .clicked()
                            {
                                chosen = Some(index);
                            }
                        });
                        if let Some(span) = one.uncertain {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Its exact edge is not certain: bytes {} to {} are blank in \
                                     every copy. EmuWiz uses the widest range; a later save that \
                                     no longer matches cannot be edited with it.",
                                    span.start, span.end
                                ))
                                .small(),
                            );
                        }
                        for note in &one.notes {
                            ui.label(egui::RichText::new(note).small());
                        }
                    }
                });
        }
    }
    if let Some(index) = chosen
        && let Some(Ok(findings)) = &creator.found_sums
    {
        let sum = findings.found[index].checksum.clone();
        match creator.add_sum(sum) {
            Ok(()) => creator.found_sums = None,
            Err(why) => creator.message = Some((StatusTone::Blocked, why)),
        }
    }
    ui.collapsing("Describe a checksum by hand (advanced)", |ui| {
        sum_by_hand(ui, creator);
    });
}

fn sum_by_hand(ui: &mut egui::Ui, creator: &mut Creator) {
    let form = &mut creator.by_hand;
    egui::Grid::new("creator_sum_by_hand")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Kept at position");
            ui.text_edit_singleline(&mut form.at);
            ui.end_row();
            ui.label("Covers bytes from");
            ui.text_edit_singleline(&mut form.start);
            ui.end_row();
            ui.label("to (included)");
            ui.text_edit_singleline(&mut form.end);
            ui.end_row();
            ui.label("Worked out as");
            egui::ComboBox::from_id_salt("creator_sum_algorithm")
                .selected_text(form.algorithm.describe())
                .show_ui(ui, |ui| {
                    for algorithm in Algorithm::ALL {
                        ui.selectable_value(&mut form.algorithm, algorithm, algorithm.describe());
                    }
                });
            ui.end_row();
            ui.label("Stored");
            ui.horizontal(|ui| {
                ui.checkbox(&mut form.big, "highest byte first");
                ui.checkbox(&mut form.gap_itself, "counting itself as zero");
            });
            ui.end_row();
            ui.label("Then");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut form.finish, Finish::None, "as it is");
                ui.selectable_value(&mut form.finish, Finish::Invert, "inverted");
                let choices = [
                    (Finish::Total(0), "subtracted from a total"),
                    (Finish::Offset(0), "plus a value"),
                    (Finish::Xor(0), "bits flipped by a value"),
                ];
                for (finish, label) in choices {
                    let chosen =
                        std::mem::discriminant(&form.finish) == std::mem::discriminant(&finish);
                    if ui.selectable_label(chosen, label).clicked() {
                        form.finish = finish;
                    }
                }
                if matches!(
                    form.finish,
                    Finish::Total(_) | Finish::Offset(_) | Finish::Xor(_)
                ) {
                    ui.add(egui::TextEdit::singleline(&mut form.total).desired_width(70.0));
                }
            });
            ui.end_row();
            ui.label("Save slots (optional)");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut form.slots).desired_width(40.0));
                ui.label("slots, each");
                ui.add(egui::TextEdit::singleline(&mut form.stride).desired_width(70.0));
                ui.label("bytes after the last");
            });
            ui.end_row();
        });
    if action_button(ui, "Add the checksum", ActionStyle::Secondary, true).clicked()
        && let Err(why) = creator.add_sum_by_hand()
    {
        creator.message = Some((StatusTone::Blocked, why));
    }
}

fn by_position(ui: &mut egui::Ui, creator: &mut Creator) {
    let form = &mut creator.by_position;
    egui::Grid::new("creator_by_position")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut form.label);
            ui.end_row();
            ui.label("Position (bytes from the start)");
            ui.add(egui::TextEdit::singleline(&mut form.at).hint_text("for example 418 or 0x1A2"));
            ui.end_row();
            ui.label("Bytes");
            ui.horizontal(|ui| {
                for size in 1..=4u8 {
                    ui.selectable_value(&mut form.size, size, size.to_string());
                }
            });
            ui.end_row();
            ui.label("Stored");
            ui.horizontal(|ui| {
                ui.checkbox(&mut form.big, "highest byte first");
                ui.checkbox(&mut form.digits, "as decimal digits");
            });
            ui.end_row();
            ui.label("On/off: bit 0–7 (optional)");
            ui.add(egui::TextEdit::singleline(&mut form.bit).desired_width(40.0));
            ui.end_row();
            ui.label("Highest allowed (optional)");
            ui.text_edit_singleline(&mut form.max);
            ui.end_row();
        });
    if action_button(ui, "Add to my editor", ActionStyle::Secondary, true).clicked()
        && let Err(why) = creator.add_by_position()
    {
        creator.message = Some((StatusTone::Blocked, why));
    }
}

fn draft(
    ui: &mut egui::Ui,
    creator: &mut Creator,
    store: Option<&TemplateStore>,
) -> Option<Action> {
    let mut action = None;
    page_kit::section_title(
        ui,
        &format!("4. Your editor ({} values)", creator.draft.fields.len()),
    );
    status_badge(ui, "User-defined template", StatusTone::Warning);
    let mut remove = None;
    let size = creator.size();
    let template = size.map(|size| creator.draft.template(size));
    // How each copy reads with the template as it is now.
    let documents: Vec<Result<SaveDocument, String>> = template
        .as_ref()
        .filter(|template| !template.fields.is_empty())
        .map(|template| {
            let mut preview = template.clone();
            if preview.name.trim().is_empty() {
                preview.name = "Draft".into();
            }
            creator
                .copies
                .iter()
                .map(|copy| {
                    SaveDocument::open_with_template(copy.bytes.clone(), &preview, false)
                        .map_err(|error| error.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    egui::Grid::new("creator_draft")
        .num_columns(3 + documents.len())
        .striped(true)
        .show(ui, |ui| {
            if !creator.draft.fields.is_empty() {
                ui.label("Value");
                ui.label("Where");
                for index in 0..documents.len() {
                    ui.label(format!("Copy {}", index + 1));
                }
                ui.label("");
                ui.end_row();
            }
            for (index, field) in creator.draft.fields.iter().enumerate() {
                let name = if field.group.is_empty() {
                    field.label.clone()
                } else {
                    format!("{}: {}", field.group, field.label)
                };
                ui.label(name);
                ui.label(format!(
                    "position {}, {}",
                    field.at,
                    stored_as(field.size, field.order, field.encoding, field.bits)
                ));
                for document in &documents {
                    match document {
                        Ok(document) => {
                            let shown = document
                                .fields()
                                .into_iter()
                                .find(|shown| shown.id == field.id)
                                .map(|shown| shown.display())
                                .unwrap_or_default();
                            ui.label(shown);
                        }
                        Err(_) => {
                            ui.label("—");
                        }
                    }
                }
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
                ui.end_row();
            }
        });
    for error in documents
        .iter()
        .filter_map(|document| document.as_ref().err())
    {
        ui.colored_label(theme::warning(ui), error);
    }
    if let Some(index) = remove {
        creator.draft.fields.remove(index);
    }
    egui::Grid::new("creator_details")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Template name");
            ui.add(
                egui::TextEdit::singleline(&mut creator.draft.name)
                    .hint_text("for example Metroid II: energy and missiles"),
            );
            ui.end_row();
            ui.label("Game");
            ui.text_edit_singleline(&mut creator.draft.game);
            ui.end_row();
            ui.label("Platform");
            ui.text_edit_singleline(&mut creator.draft.platform);
            ui.end_row();
            ui.label("Notes");
            ui.text_edit_multiline(&mut creator.draft.notes);
            ui.end_row();
        });
    if let Some(size) = size {
        ui.label(egui::RichText::new(format!("Fits saves of exactly {size} bytes.")).small());
    }
    if creator.draft.checksums.is_empty() {
        if creator.searched_none {
            ui.label(
                "No checksum: the search found none in your copies. Edits made with this template \
                 are not protected by one.",
            );
        } else {
            ui.checkbox(
                &mut creator.no_sum_confirmed,
                "This game does not check its save (no checksum). Edits will not be protected \
                 by one.",
            );
        }
    }
    let ready = store.is_some() && !creator.draft.fields.is_empty();
    ui.horizontal_wrapped(|ui| {
        let label = if creator.draft.key.is_some() {
            "Save the template again"
        } else {
            "Save the template"
        };
        if action_button(ui, label, ActionStyle::Primary, ready).clicked()
            && let Some(store) = store
        {
            match creator.save(store) {
                Ok(stored) => {
                    creator.message = Some((
                        StatusTone::Success,
                        format!(
                            "Saved as {}. Open a save with it, then accept it before the first edit.",
                            stored.path.display()
                        ),
                    ));
                    action = Some(Action::Saved);
                }
                Err(why) => creator.message = Some((StatusTone::Blocked, why)),
            }
        }
        let newest = creator.copies.last().map(|copy| copy.path.clone());
        if action_button(
            ui,
            "Open the newest copy with it",
            ActionStyle::Secondary,
            ready && newest.is_some(),
        )
        .on_hover_text(
            "Shows the copy in the editor with this template. It stays view only until you accept \
             the template; an edited copy can then be written to a new file to try in the game.",
        )
        .clicked()
            && let (Some(path), Some(template)) = (newest, template)
        {
            match creator.check_draft(&template) {
                Ok(()) => {
                    action = Some(Action::Open(
                        path.clone(),
                        Box::new(Stored {
                            key: creator.draft.key.clone().unwrap_or_default(),
                            path,
                            template,
                        }),
                    ));
                }
                Err(why) => creator.message = Some((StatusTone::Blocked, why)),
            }
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_people_type_them() {
        assert_eq!(number("1,234"), Some(1234));
        assert_eq!(number(" 1 234 "), Some(1234));
        assert_eq!(number("0x1A2"), Some(418));
        assert_eq!(number("12a"), None);
        assert_eq!(number(""), None);
    }

    #[test]
    fn each_copy_says_what_is_known_and_the_first_compares_with_nothing() {
        assert_eq!(clue("135", Moved::Down, false), Ok(Clue::Is(135)));
        assert_eq!(clue("", Moved::Down, false), Ok(Clue::Decreased));
        assert_eq!(clue("", Moved::Up, true), Ok(Clue::Unknown));
        assert_eq!(clue("", Moved::Same, false), Ok(Clue::Unchanged));
        assert!(clue("lots", Moved::Unknown, false).is_err());
    }

    #[test]
    fn ids_follow_names_and_never_repeat() {
        let mut fields = Vec::new();
        let id = unique_id("Coins (total)", &fields);
        assert_eq!(id, "coins__total");
        let candidate = Candidate {
            at: 3,
            shape: Shape::new(1, ByteOrder::Little),
            values: vec![1, 2],
            uncertain: false,
            wider_than: None,
            narrowest: false,
        };
        fields.push(candidate.field(id, "Coins"));
        assert_eq!(unique_id("Coins (total)", &fields), "coins__total_2");
        assert_eq!(unique_id("!!!", &fields), "value");
    }

    fn creator_with_copies() -> Creator {
        let mut creator = Creator::default();
        for (index, lives) in [5u8, 4].into_iter().enumerate() {
            let mut bytes = vec![0x5Au8; 512];
            bytes[100] = lives;
            creator.copies.push(SaveCopy {
                path: PathBuf::from(format!("copy{index}.srm")),
                bytes,
                seen: lives.to_string(),
                moved: Moved::Unknown,
            });
        }
        creator
    }

    /// Runs the checksum search as the page does, on its worker, and waits
    /// for the answer the page would collect on a later frame.
    fn find_sums_and_wait(creator: &mut Creator) {
        creator.find_sums(egui::Context::default());
        assert!(
            creator.found_sums.is_none(),
            "the search runs off the window's thread"
        );
        let job = creator.sums_running.take().expect("a running search");
        let found = job
            .answer
            .recv_timeout(std::time::Duration::from_secs(120))
            .expect("the search finishes");
        creator.take_sums(found);
    }

    #[test]
    fn changing_the_copies_stops_a_running_checksum_search() {
        let mut creator = creator_with_copies();
        creator.find_sums(egui::Context::default());
        let stop = std::sync::Arc::clone(&creator.sums_running.as_ref().unwrap().stop);
        assert!(!stop.load(std::sync::atomic::Ordering::Relaxed));
        creator.copies.pop();
        creator.copies_changed();
        assert!(creator.sums_running.is_none());
        assert!(
            stop.load(std::sync::atomic::Ordering::Relaxed),
            "the worker is told to stop"
        );
        creator.poll_sums();
        assert!(
            creator.found_sums.is_none(),
            "no answer for copies that changed"
        );
    }

    #[test]
    fn opening_a_draft_needs_the_same_checksum_answer_as_saving_it() {
        // "Open the newest copy with it" skipped the no-checksum gate that
        // saving applies; both now go through `check_draft`.
        let mut creator = creator_with_copies();
        let size = creator.size().unwrap();
        let template = creator.draft.template(size);
        let why = creator.check_draft(&template).unwrap_err();
        assert!(why.contains("has no checksum"), "{why}");
        creator.no_sum_confirmed = true;
        assert!(creator.check_draft(&template).is_ok());
        creator.no_sum_confirmed = false;
        creator.searched_none = true;
        assert!(creator.check_draft(&template).is_ok());
    }

    #[test]
    fn a_no_checksum_confirmation_does_not_carry_over_to_other_copies() {
        let mut creator = creator_with_copies();
        creator.no_sum_confirmed = true;
        creator.copies.pop();
        creator.copies_changed();
        assert!(
            !creator.no_sum_confirmed,
            "the tick belongs to the copies it was given for"
        );
    }

    #[test]
    fn a_checksum_is_found_in_the_copies_and_kept_only_if_it_matches_every_one() {
        let mut creator = creator_with_copies();
        for copy in &mut creator.copies {
            let sum: u16 = copy.bytes[..510]
                .iter()
                .map(|b| u16::from(*b))
                .fold(0, u16::wrapping_add);
            copy.bytes[510..].copy_from_slice(&sum.to_le_bytes());
        }
        find_sums_and_wait(&mut creator);
        let found = creator.found_sums.clone().unwrap().unwrap().found;
        let wanted = found
            .iter()
            .find(|f| f.checksum.at == 510 && f.checksum.end == 510)
            .expect("the sum before it")
            .checksum
            .clone();
        creator.add_sum(wanted).unwrap();
        assert_eq!(creator.draft.checksums[0].name, "Checksum 1");

        // Described wrongly by hand: refused, nothing kept.
        creator.by_hand.at = "508".into();
        creator.by_hand.end = "507".into();
        let why = creator.add_sum_by_hand().unwrap_err();
        assert!(why.contains("does not match copy 1"), "{why}");
        assert_eq!(creator.draft.checksums.len(), 1);

        // Saving checks it on the copies again.
        let folder = tempfile::tempdir().unwrap();
        let store = TemplateStore::at(folder.path().join("save-templates"));
        creator.draft.name = "Lives".into();
        creator.by_position.at = "100".into();
        creator.by_position.label = "Lives".into();
        creator.add_by_position().unwrap();
        let stored = creator.save(&store).unwrap();
        assert_eq!(stored.template.version, 2);
        assert_eq!(stored.template.checksums.len(), 1);
        creator.copies[1].bytes[510] ^= 1;
        let why = creator.save(&store).unwrap_err();
        assert!(why.contains("does not match copy 2"), "{why}");
    }

    #[test]
    fn a_found_place_becomes_a_named_value_and_a_saved_template() {
        let mut creator = creator_with_copies();
        creator.sizes = Sizes::Small;
        creator.search();
        let found = creator.found.clone().unwrap().unwrap();
        assert_eq!(found.total, 1);
        creator.name_candidate(found.candidates[0].clone());
        assert!(creator.add_named().is_err(), "a value needs a name");
        // 5 and 4 read the same as plain bytes and as decimal digits.
        assert!(found.candidates[0].uncertain);
        assert_eq!(creator.naming.as_ref().unwrap().max, "9");
        let naming = creator.naming.as_mut().unwrap();
        naming.label = "Lives".into();
        naming.max = "99".into();
        let why = creator.add_named().unwrap_err();
        assert!(why.contains("number format is uncertain"), "{why}");
        creator.naming.as_mut().unwrap().digits = Some(false);
        creator.add_named().unwrap();
        assert_eq!(creator.draft.fields[0].at, 100);
        assert_eq!(creator.draft.fields[0].encoding, Encoding::Binary);
        assert_eq!(
            creator.draft.fields[0].kind,
            Kind::Number { min: 0, max: 99 }
        );
        // The same place twice would overwrite itself: refused.
        creator.name_candidate(found.candidates[0].clone());
        creator.naming.as_mut().unwrap().label = "Again".into();
        assert!(creator.add_named().unwrap_err().contains("overlaps"));

        let dir = tempfile::tempdir().unwrap();
        let store = TemplateStore::at(dir.path());
        assert!(creator.save(&store).is_err(), "a template needs a name");
        creator.draft.name = "My game".into();
        // No checksum: refused until a search found none or the person
        // confirms the game checks nothing.
        let why = creator.save(&store).unwrap_err();
        assert!(why.contains("has no checksum"), "{why}");
        assert!(store.list().templates.is_empty());
        // A finished search records whether it found none.
        find_sums_and_wait(&mut creator);
        let none = creator
            .found_sums
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .found
            .is_empty();
        assert_eq!(creator.searched_none, none);
        // Found none: saving is allowed; changing the copies forgets that.
        creator.searched_none = true;
        let other = TemplateStore::at(dir.path().join("other"));
        assert!(creator.save(&other).is_ok());
        creator.draft.key = None;
        creator.copies_changed();
        assert!(!creator.searched_none);
        assert!(
            creator
                .save(&store)
                .unwrap_err()
                .contains("has no checksum")
        );
        // Or the person confirms it.
        creator.no_sum_confirmed = true;
        let stored = creator.save(&store).unwrap();
        assert_eq!(stored.key, "my-game");
        creator.draft.notes = "lives only".into();
        assert_eq!(
            creator.save(&store).unwrap().key,
            "my-game",
            "saved again in place"
        );
        assert_eq!(store.list().templates.len(), 1);
        assert!(!store.accepted(&stored.template), "saving is not accepting");
    }

    #[test]
    fn a_value_by_position_can_be_one_bit() {
        let mut creator = creator_with_copies();
        creator.by_position = ByPosition {
            at: "0x10".into(),
            bit: "3".into(),
            label: "Has map".into(),
            ..ByPosition::default()
        };
        creator.add_by_position().unwrap();
        let field = &creator.draft.fields[0];
        assert_eq!((field.at, field.kind.clone()), (16, Kind::Toggle));
        assert_eq!(field.bits, Some(Bits { shift: 3, count: 1 }));
        creator.by_position = ByPosition {
            at: "16".into(),
            bit: "9".into(),
            label: "Bad".into(),
            ..ByPosition::default()
        };
        assert!(creator.add_by_position().is_err());
    }

    #[test]
    fn a_copy_of_another_size_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.srm"), dir.path().join("b.srm"));
        std::fs::write(&a, [1u8; 64]).unwrap();
        std::fs::write(&b, [1u8; 65]).unwrap();
        let mut creator = Creator::default();
        creator.add_copies(vec![a, b], egui::Context::default());
        let read = creator
            .reading
            .take()
            .expect("read off the window's thread")
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        creator.take_copies(read);
        assert_eq!(creator.copies.len(), 1);
        assert!(creator.message.is_some());
    }
}
