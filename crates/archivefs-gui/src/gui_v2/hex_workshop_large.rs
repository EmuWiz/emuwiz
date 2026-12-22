//! The Hex Workshop's view of a large file (over 64 MiB): one section at a
//! time, with search, comparison, checksums, copies and patches streamed
//! through the file on a worker thread so memory stays bounded.
//!
//! All file work goes through `archivefs_core::hex_workshop::sectioned`;
//! the original is only read.

use crate::ui::components::{ActionStyle, StatusTone, action_button, banner, card, status_badge};
use archivefs_core::hex_workshop::checksums::Checksums;
use archivefs_core::hex_workshop::document::HexError;
use archivefs_core::hex_workshop::input::parse_bytes;
use archivefs_core::hex_workshop::large_patch::{self, MAX_APPLY_BYTES};
use archivefs_core::hex_workshop::patch_export::PatchKind;
use archivefs_core::hex_workshop::sectioned::{
    ByteSource, FileSource, MAX_LISTED_RANGES, MAX_OVERLAY_BYTES, Originals, Progress,
    SectionedDocument, StreamDiff,
};
use archivefs_core::safe_read::TrustedRoots;
use archivefs_core::save_editor::diff;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Bytes shown at once (4,096 rows).
pub(super) const VIEW_BYTES: usize = 64 * 1024;
/// Largest file IPS can patch.
const IPS_LIMIT: u64 = 1 << 24;

enum Done {
    Found(u64, Result<Option<u64>, HexError>),
    Compared(PathBuf, Result<(Arc<FileSource>, StreamDiff), HexError>),
    /// Whether these are the original's, and the result.
    Summed(bool, Result<Checksums, HexError>),
    /// The revision that was written, and how it went.
    Wrote(u64, Result<String, String>),
    /// The original bytes under a change, read ahead.
    Prepared(Edit, Result<Originals, HexError>),
    /// A patch applied to a new copy of the original.
    Applied(Result<String, String>),
}

/// What a new file holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Copy,
    Patch(PatchKind),
    Xdelta,
}

/// A change whose original bytes are read on the worker, then made in
/// memory on the page's thread.
enum Edit {
    Set(u64, Vec<u8>),
    Undo,
}

struct Job {
    done: Receiver<Done>,
    progress: Arc<Progress>,
    what: &'static str,
}

/// What a section on screen was read for: its position, the edit revision
/// and the comparison it shows.
type Key = (u64, u64, u64);

/// The section on screen, read on a worker once per [`Key`].
struct View {
    key: Key,
    edited: Vec<u8>,
    /// Rows that differ from the original.
    changed: Vec<usize>,
    /// The compared file's bytes at the same place, and the differing rows.
    other: Option<(Vec<u8>, Vec<usize>)>,
}

/// A section being read: what for, and where the result arrives.
struct Loading {
    key: Key,
    done: Receiver<Result<Loaded, HexError>>,
}

struct Loaded {
    view: View,
    /// Worked out when the revision had none yet.
    changes: Option<StreamDiff>,
}

struct Compared {
    path: PathBuf,
    source: Arc<FileSource>,
    diff: StreamDiff,
    /// The revision the counts and places are for; an edit since makes
    /// them out of date until the person compares again.
    revision: u64,
}

pub(super) struct Large {
    document: Arc<SectionedDocument>,
    trusted: TrustedRoots,
    job: Option<Job>,
    /// The page is busy elsewhere (opening another file, whose arrival
    /// replaces this document), so nothing may be changed here.
    blocked: bool,
    start: u64,
    view: Option<View>,
    /// Sections are read off the page's thread, so slow storage never
    /// holds the page up; one read at a time.
    loading: Option<Loading>,
    /// A read that failed, kept so it is not retried every frame.
    load_error: Option<(Key, String)>,
    revision: u64,
    /// Changes whenever a comparison starts or stops.
    comparison: u64,
    /// A change read ahead, made as soon as no reader holds the document.
    pending: Option<(Edit, Originals)>,
    kept: Option<u64>,
    changes: Option<(u64, StreamDiff)>,
    offset: String,
    bytes: String,
    find: String,
    /// Where the next search starts: after the last find, or where the
    /// person last moved to.
    search_from: u64,
    /// Bring the section's first row into view on the next frame.
    scroll: bool,
    message: Option<(bool, String)>,
    original_sums: Option<Checksums>,
    working_sums: Option<Checksums>,
    compared: Option<Compared>,
    /// Whether xdelta3 was found when the file was opened.
    xdelta: bool,
}

impl Large {
    pub(super) fn new(document: Box<SectionedDocument>, trusted: TrustedRoots) -> Self {
        Self {
            document: Arc::from(document),
            trusted,
            job: None,
            blocked: false,
            start: 0,
            view: None,
            loading: None,
            load_error: None,
            revision: 0,
            comparison: 0,
            pending: None,
            kept: None,
            changes: None,
            offset: String::new(),
            bytes: String::new(),
            find: String::new(),
            search_from: 0,
            scroll: true,
            message: None,
            original_sums: None,
            working_sums: None,
            compared: None,
            xdelta: large_patch::xdelta_available(),
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.job.is_some() || self.pending.is_some()
    }

    /// Changes not yet written out as a copy or a patch.
    pub(super) fn unsaved(&self) -> bool {
        self.document.is_modified() && self.kept != Some(self.revision)
    }

    fn start_job(
        &mut self,
        ctx: &egui::Context,
        what: &'static str,
        work: impl FnOnce(&SectionedDocument, &Progress) -> Done + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, done) = mpsc::channel();
        let progress = Arc::new(Progress::new());
        let document = Arc::clone(&self.document);
        let shared = Arc::clone(&progress);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let outcome = work(&document, &shared);
            // Let go of the document before saying so, so the page can
            // edit it again at once.
            drop(document);
            let _ = sender.send(outcome);
            ctx.request_repaint();
        });
        self.job = Some(Job {
            done,
            progress,
            what,
        });
    }

    pub(super) fn poll(&mut self) {
        self.make_pending();
        let Some(job) = &self.job else { return };
        let outcome = match job.done.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.message = Some((false, "The work stopped unexpectedly.".into()));
                return;
            }
        };
        self.job = None;
        match outcome {
            Done::Found(_, Ok(Some(at))) => {
                self.go_to(at);
                self.search_from = at + 1;
                self.offset = format!("{at:X}");
                self.message = Some((true, format!("Found at {at:X}.")));
            }
            Done::Found(from, Ok(None)) => {
                self.message = Some((
                    false,
                    format!("Not found between {from:X} and the end of the file."),
                ))
            }
            Done::Compared(path, Ok((source, diff))) => {
                self.compared = Some(Compared {
                    path,
                    source,
                    diff,
                    revision: self.revision,
                });
                self.comparison += 1;
            }
            Done::Summed(true, Ok(sums)) => self.original_sums = Some(sums),
            Done::Summed(false, Ok(sums)) => self.working_sums = Some(sums),
            Done::Wrote(revision, result) => {
                self.message = Some(match result {
                    Ok(done) => {
                        self.kept = Some(revision);
                        (true, done)
                    }
                    Err(why) => (false, why),
                })
            }
            Done::Applied(result) => {
                self.message = Some((result.is_ok(), result.unwrap_or_else(|why| why)))
            }
            Done::Prepared(edit, Ok(originals)) => {
                self.pending = Some((edit, originals));
                self.make_pending();
            }
            Done::Found(_, Err(error))
            | Done::Compared(_, Err(error))
            | Done::Summed(_, Err(error))
            | Done::Prepared(_, Err(error)) => self.message = Some((false, failed(&error))),
        }
    }

    /// Makes a change whose bytes were read ahead; it touches no file. A
    /// section being read still holds the document, so it waits for that.
    fn make_pending(&mut self) {
        let Some((edit, originals)) = self.pending.take() else {
            return;
        };
        let Some(document) = Arc::get_mut(&mut self.document) else {
            self.pending = Some((edit, originals));
            return;
        };
        match edit {
            Edit::Set(offset, bytes) => match document.set_bytes_with(offset, &bytes, &originals) {
                Ok(()) => {
                    self.edited();
                    self.go_to(offset);
                    self.message = None;
                }
                Err(error) => self.message = Some((false, error.to_string())),
            },
            Edit::Undo => match document.undo_with(&originals) {
                Ok(true) => self.edited(),
                Ok(false) => {}
                Err(error) => self.message = Some((false, error.to_string())),
            },
        }
    }

    /// How far the view reaches: the file, or a longer compared file, so
    /// its extra tail can be shown and stepped through too.
    fn extent(&self) -> u64 {
        let other = self.compared.as_ref().map_or(0, |c| c.source.len());
        self.document.len().max(other)
    }

    fn go_to(&mut self, offset: u64) {
        let last = self.extent().saturating_sub(1);
        self.start = offset.min(last) / diff::ROW as u64 * diff::ROW as u64;
        self.search_from = self.start;
        self.scroll = true;
    }

    fn edited(&mut self) {
        self.revision += 1;
        self.working_sums = None;
    }

    fn key(&self) -> Key {
        (self.start, self.revision, self.comparison)
    }

    /// The section on screen, once it has been read for where the page is
    /// now and what it holds.
    fn view(&self) -> Option<&View> {
        self.view.as_ref().filter(|view| view.key == self.key())
    }

    /// The changed bytes of this revision, once worked out.
    fn changes(&self) -> Option<&StreamDiff> {
        self.changes
            .as_ref()
            .filter(|(revision, _)| *revision == self.revision)
            .map(|(_, changes)| changes)
    }

    /// Takes a finished read.
    fn poll_view(&mut self) {
        let Some(loading) = &self.loading else { return };
        let result = match loading.done.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err(HexError::Io("the reading stopped unexpectedly".into()))
            }
        };
        let key = loading.key;
        self.loading = None;
        match result {
            Ok(loaded) => {
                if let Some(changes) = loaded.changes {
                    self.changes = Some((key.1, changes));
                }
                self.view = Some(loaded.view);
                self.load_error = None;
            }
            Err(error) => self.load_error = Some((key, error.to_string())),
        }
    }

    /// Starts reading the section on screen when it has moved or changed,
    /// unless a read is already under way or this one has just failed.
    fn request_view(&mut self, ctx: &egui::Context) {
        let key = self.key();
        if self.loading.is_some()
            || (self.view().is_some() && self.changes().is_some())
            || self.load_error.as_ref().is_some_and(|(at, _)| *at == key)
        {
            return;
        }
        let need_changes = self.changes().is_none();
        let document = Arc::clone(&self.document);
        let other = self.compared.as_ref().map(|c| Arc::clone(&c.source));
        let (sender, done) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let loaded = load(&document, other.as_deref(), key, need_changes);
            // Let go of the document first, so the page can edit it at once.
            drop(document);
            let _ = sender.send(loaded);
            ctx.request_repaint();
        });
        self.loading = Some(Loading { key, done });
    }

    /// Whether bytes may be changed now; says why not otherwise.
    fn editable(&mut self) -> bool {
        if self.blocked || self.busy() || self.loading.is_some() {
            self.message = Some((false, "Wait for the current work to finish.".into()));
            return false;
        }
        true
    }

    /// Reads the bytes under the change on the worker; the change is made
    /// when they arrive.
    fn set(&mut self, ctx: &egui::Context) {
        if !self.editable() {
            return;
        }
        let (Some(offset), Some(bytes)) = (diff::parse_hex(&self.offset), parse_bytes(&self.bytes))
        else {
            self.message = Some((
                false,
                "Type the offset in hex (for example 1A0) and the bytes as hex pairs (for example \
                 41 42)."
                    .into(),
            ));
            return;
        };
        let offset = offset as u64;
        self.start_job(ctx, "Reading the bytes to change…", move |document, _| {
            let originals = document.originals(offset, bytes.len());
            Done::Prepared(Edit::Set(offset, bytes), originals)
        });
    }

    fn undo(&mut self, ctx: &egui::Context) {
        if !self.editable() {
            return;
        }
        let Some((offset, length)) = self.document.undo_span() else {
            return;
        };
        self.start_job(
            ctx,
            "Reading the bytes to restore…",
            move |document, _| Done::Prepared(Edit::Undo, document.originals(offset, length)),
        );
    }

    fn revert(&mut self) {
        if !self.editable() {
            return;
        }
        if let Some(document) = Arc::get_mut(&mut self.document) {
            document.revert_all();
            self.edited();
        }
    }

    fn find(&mut self, ctx: &egui::Context, text: bool) {
        let pattern = if text {
            Some(self.find.as_bytes().to_vec()).filter(|bytes| !bytes.is_empty())
        } else {
            parse_bytes(&self.find)
        };
        let Some(pattern) = pattern else {
            self.message = Some((
                false,
                "Type the bytes to find as hex pairs (for example 53 45 47 41), or text.".into(),
            ));
            return;
        };
        let from = self.search_from;
        self.start_job(ctx, "Searching…", move |document, progress| {
            Done::Found(from, document.find(&pattern, from, progress))
        });
    }

    fn compare_with(&mut self, ctx: &egui::Context, path: PathBuf) {
        let trusted = self.trusted.clone();
        self.start_job(ctx, "Comparing…", move |document, progress| {
            let result = FileSource::open(&path, &trusted).and_then(|other| {
                let diff = document.compare(&other, progress)?;
                Ok((Arc::new(other), diff))
            });
            Done::Compared(path, result)
        });
    }

    fn sums(&mut self, ctx: &egui::Context, original: bool) {
        self.start_job(
            ctx,
            "Working out checksums…",
            move |document, progress| {
                Done::Summed(original, document.checksums(original, progress))
            },
        );
    }

    fn write(&mut self, ctx: &egui::Context, destination: PathBuf, output: Output) {
        let revision = self.revision;
        let what = match output {
            Output::Xdelta => "Writing an xdelta patch, then checking it against your changes…",
            _ => "Writing a new file…",
        };
        self.start_job(ctx, what, move |document, progress| {
            let result = match output {
                Output::Patch(kind) => document.export_patch(kind, &destination, progress),
                Output::Xdelta => document.export_xdelta(&destination, progress),
                Output::Copy => document.save_copy(&destination, progress),
            };
            Done::Wrote(
                revision,
                result
                    .map(|()| format!("Created {}.", destination.display()))
                    .map_err(|error| failed(&error)),
            )
        });
    }

    /// Applies a BPS or xdelta patch to the original on disk, writing the
    /// result as a new file. Changes made here are not part of it.
    fn apply_patch(&mut self, ctx: &egui::Context, patch: PathBuf, destination: PathBuf) {
        let Some(base) = self.document.source().map(Path::to_path_buf) else {
            return;
        };
        let trusted = self.trusted.clone();
        self.start_job(
            ctx,
            "Applying the patch to a new copy…",
            move |_, progress| {
                let result = FileSource::open(&base, &trusted).and_then(|base| {
                    large_patch::apply_to_copy(&base, &patch, &trusted, &destination, progress)
                });
                Done::Applied(
                    result
                        .map(|applied| {
                            format!(
                                "Applied the {} patch to a new copy, {} ({} bytes, CRC-32 {}, \
                                 SHA-256 {}). The original is unchanged.",
                                applied.format.name(),
                                destination.display(),
                                applied.length,
                                applied.sums.crc32,
                                applied.sums.sha256
                            )
                        })
                        .map_err(|error| failed(&error)),
                )
            },
        );
    }

    /// The next listed difference after the section's first row.
    fn next_difference(&self) -> Option<u64> {
        let compared = self
            .compared
            .as_ref()
            .filter(|c| c.revision == self.revision)?;
        let after = self.start + diff::ROW as u64;
        compared
            .diff
            .ranges
            .iter()
            .find(|range| range.end > after)
            .map(|range| range.start.max(after))
    }
}

/// Reads one section (and the revision's changes, when asked) on a worker.
fn load(
    document: &SectionedDocument,
    other: Option<&FileSource>,
    key: Key,
    need_changes: bool,
) -> Result<Loaded, HexError> {
    let start = key.0;
    // Past this file's end (in a longer compared file) it has no bytes.
    let (edited, original) = if start < document.len() {
        (
            document.read(start, VIEW_BYTES)?,
            document.read_original(start, VIEW_BYTES)?,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let changed = differing_rows(&edited, &original);
    let other = match other {
        Some(source) => {
            let length = source.len().saturating_sub(start).min(VIEW_BYTES as u64) as usize;
            let mut bytes = vec![0; length];
            source.read_at(start, &mut bytes)?;
            let rows = differing_rows(&edited, &bytes);
            Some((bytes, rows))
        }
        None => None,
    };
    let changes = if need_changes {
        Some(document.changes()?)
    } else {
        None
    };
    Ok(Loaded {
        view: View {
            key,
            edited,
            changed,
            other,
        },
        changes,
    })
}

fn failed(error: &HexError) -> String {
    format!("Nothing was kept: {error}.")
}

/// Rows (of the section) where the two differ; a row past the end of the
/// shorter one differs.
fn differing_rows(left: &[u8], right: &[u8]) -> Vec<usize> {
    let rows = left.len().max(right.len()).div_ceil(diff::ROW);
    (0..rows)
        .filter(|row| {
            let span = row * diff::ROW..(row + 1) * diff::ROW;
            left.get(span.start..span.end.min(left.len()))
                != right.get(span.start..span.end.min(right.len()))
        })
        .collect()
}

fn suggested_name(path: Option<&Path>, suffix: &str) -> String {
    let stem = path
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "edited".into());
    format!("{stem}{suffix}")
}

/// What the large-file actions can and cannot do, in words.
fn limits_text(xdelta: bool) -> String {
    format!(
        "A copy, patch or patched copy is always a new file; an existing file is never replaced \
         and the original is never changed. Free space is checked before writing. BPS and \
         xdelta patches cover files up to 4 GiB; a patch itself may be up to 128 MiB. Applying \
         a patch uses the file on disk, not unsaved changes made here. IPS cannot reach past \
         16 MiB, so it is offered only for smaller files; IPS, UPS and PPF patches apply on the \
         Patches page, to files up to {} MiB. {}",
        MAX_APPLY_BYTES >> 20,
        if xdelta {
            "xdelta3 checks each part of its result; an xdelta patch does not record which file \
             it was made for."
        } else {
            "xdelta needs the xdelta3 program, which was not found."
        }
    )
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// `page_busy`: the page is doing other work (opening another file) that
/// will replace this document, so editing is off until it is done.
pub(super) fn show(ui: &mut egui::Ui, large: &mut Large, page_busy: bool) {
    let ctx = ui.ctx().clone();
    large.poll();
    large.poll_view();
    large.blocked = page_busy;
    large.request_view(&ctx);
    let idle = large.job.is_none() && large.loading.is_none() && !page_busy;
    if let Some(job) = &large.job {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(job.what);
            if let Some(fraction) = job.progress.fraction() {
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .desired_width(200.0)
                        .show_percentage(),
                );
            }
            if action_button(ui, "Stop", ActionStyle::Quiet, true).clicked() {
                job.progress.cancel();
            }
        });
    }
    if let Some((ok, text)) = &large.message {
        if *ok {
            banner(ui, "Done", text, StatusTone::Success);
        } else {
            banner(ui, "Not done", text, StatusTone::Blocked);
        }
    }
    if let Some(note) = large.document.note() {
        banner(ui, "About this file", note, StatusTone::Warning);
    }
    if let Some((_, why)) = &large.load_error {
        banner(ui, "Cannot read here", why, StatusTone::Blocked);
        if action_button(ui, "Try again", ActionStyle::Secondary, true).clicked() {
            large.load_error = None;
        }
    }
    let changes = large.changes().cloned();
    let differing = changes.as_ref().map(|c| c.differing);
    let length = large.document.len();
    let mut actions = Actions::default();
    // Whether the section was drawn, so a pending scroll waits for it.
    let mut drawn = false;
    card(ui, |ui| {
        if let Some(source) = large.document.source() {
            ui.strong(source.display().to_string());
        }
        ui.horizontal_wrapped(|ui| {
            status_badge(
                ui,
                format!("{length} bytes ({})", mib(length)),
                StatusTone::Info,
            );
            status_badge(ui, "Large file: shown in sections", StatusTone::Info);
            if let Some(changes) = changes.as_ref().filter(|c| c.differing > 0) {
                status_badge(
                    ui,
                    format!(
                        "{} byte(s) changed in {}{} place(s)",
                        changes.differing,
                        changes.ranges.len(),
                        if changes.truncated { "+" } else { "" }
                    ),
                    StatusTone::Warning,
                );
            } else if differing.is_some() {
                status_badge(ui, "Unchanged", StatusTone::Success);
            } else {
                status_badge(ui, "Counting changes…", StatusTone::Info);
            }
        });
        ui.label(format!(
            "The file is read a section at a time and never changed. Changes are kept in memory, \
             up to {} of changed bytes.",
            mib(MAX_OVERLAY_BYTES as u64)
        ));
        if let Some(sums) = &large.original_sums {
            super::hex_workshop::sums_grid(ui, "hex_large_original_sums", "Original", sums);
        }
        if let Some(sums) = &large.working_sums {
            super::hex_workshop::sums_grid(ui, "hex_large_working_sums", "Edited copy", sums);
        }
        ui.horizontal_wrapped(|ui| {
            let can = idle && large.original_sums.is_none();
            if action_button(ui, "Checksums of the original", ActionStyle::Quiet, can).clicked() {
                actions.sums = Some(true);
            }
            let can = idle && differing.unwrap_or(0) > 0 && large.working_sums.is_none();
            if action_button(ui, "Checksums of the edited copy", ActionStyle::Quiet, can).clicked()
            {
                actions.sums = Some(false);
            }
        });
    });
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("Offset");
            ui.add(egui::TextEdit::singleline(&mut large.offset).desired_width(110.0));
            if action_button(ui, "Go to", ActionStyle::Quiet, true).clicked() {
                actions.go_to = true;
            }
            ui.label("Bytes");
            ui.add(egui::TextEdit::singleline(&mut large.bytes).desired_width(180.0));
            if action_button(ui, "Change", ActionStyle::Secondary, idle).clicked() {
                actions.set = true;
            }
            let can_undo = idle && large.document.can_undo();
            if action_button(ui, "Undo", ActionStyle::Quiet, can_undo).clicked() {
                actions.undo = true;
            }
            let can_revert = idle && large.document.is_modified();
            if action_button(ui, "Revert all", ActionStyle::Quiet, can_revert).clicked() {
                actions.revert = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Find");
            ui.add(egui::TextEdit::singleline(&mut large.find).desired_width(200.0));
            if action_button(ui, "Find hex", ActionStyle::Quiet, idle).clicked() {
                actions.find = Some(false);
            }
            if action_button(ui, "Find text", ActionStyle::Quiet, idle).clicked() {
                actions.find = Some(true);
            }
        });
        let extent = large.extent();
        ui.horizontal_wrapped(|ui| {
            let step = VIEW_BYTES as u64;
            if action_button(ui, "Start", ActionStyle::Quiet, large.start > 0).clicked() {
                actions.move_to = Some(0);
            }
            if action_button(ui, "Previous section", ActionStyle::Quiet, large.start > 0).clicked()
            {
                actions.move_to = Some(large.start.saturating_sub(step));
            }
            let more = large.start + step < extent;
            if action_button(ui, "Next section", ActionStyle::Quiet, more).clicked() {
                actions.move_to = Some(large.start + step);
            }
            if action_button(ui, "End", ActionStyle::Quiet, more).clicked() {
                actions.move_to = Some(extent.saturating_sub(step));
            }
            ui.label(format!(
                "Showing {:X}–{:X} · 2048-byte sector {} · 2352-byte sector {}",
                large.start,
                (large.start + step).min(extent).saturating_sub(1),
                large.start / 2048,
                large.start / 2352
            ));
        });
        if large.document.history_trimmed() {
            ui.label("Undo keeps the most recent 16 MiB of changes; older ones stay.");
        }
        let start = large.start;
        let compared = large.compared.is_some();
        let scroll = large.scroll.then_some(0);
        match large.view() {
            Some(view) if !compared => {
                ui.label("Changed rows are highlighted. The original file is never changed.");
                super::hex_view::rows_from(
                    ui,
                    start,
                    &view.edited,
                    "hex_large_rows",
                    &view.changed,
                    scroll,
                );
                drawn = true;
            }
            Some(_) => {}
            None if large.loading.is_some() => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading this section…");
                });
            }
            None => {}
        }
    });
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let can_write = idle && differing.unwrap_or(0) > 0;
            let source = large.document.source();
            let clicked =
                action_button(ui, "Save a copy…", ActionStyle::Primary, can_write).clicked();
            if can_write
                && let Some(path) = crate::ui::picker::Dialog::new()
                    .of(source)
                    .set_title("Save the edited copy as a new file")
                    .set_file_name(suggested_name(source, "-edited.bin"))
                    .save_file_if(ui.ctx(), clicked)
            {
                actions.write = Some((path, Output::Copy));
            }
            for kind in [PatchKind::Bps, PatchKind::Ips] {
                let possible = kind == PatchKind::Bps || length <= IPS_LIMIT;
                let label = format!("Export {} patch…", kind.extension().to_uppercase());
                let can_export = can_write && possible;
                let clicked =
                    action_button(ui, label, ActionStyle::Secondary, can_export).clicked();
                if can_export
                    && let Some(path) = crate::ui::picker::Dialog::new()
                        .of((source, kind.extension()))
                        .set_title("Export the changes as a patch")
                        .set_file_name(suggested_name(source, &format!(".{}", kind.extension())))
                        .save_file_if(ui.ctx(), clicked)
                {
                    actions.write = Some((path, Output::Patch(kind)));
                }
            }
            let can_xdelta = can_write && large.xdelta;
            let clicked = action_button(
                ui,
                "Export xdelta patch…",
                ActionStyle::Secondary,
                can_xdelta,
            )
            .clicked();
            if can_xdelta
                && let Some(path) = crate::ui::picker::Dialog::new()
                    .of(source)
                    .set_title("Export the changes as an xdelta patch")
                    .set_file_name(suggested_name(source, ".xdelta"))
                    .save_file_if(ui.ctx(), clicked)
            {
                actions.write = Some((path, Output::Xdelta));
            }
            let can_apply = idle && source.is_some();
            let clicked = action_button(
                ui,
                "Apply a patch to a copy…",
                ActionStyle::Quiet,
                can_apply,
            )
            .clicked();
            {
                // The second dialog opens only once a patch was chosen, and
                // both answers belong to this file.
                let patch_id = egui::Id::new(("hex-large-apply-patch", source));
                let patch = crate::ui::picker::Dialog::new()
                    .of(source)
                    .set_title("Choose a BPS or xdelta patch for this file")
                    .add_filter("BPS or xdelta patch", &["bps", "xdelta", "vcdiff", "delta"])
                    .pick_file_if(ui.ctx(), clicked);
                let ask_place = patch.is_some();
                if let Some(patch) = patch {
                    ui.ctx().data_mut(|data| data.insert_temp(patch_id, patch));
                }
                if let Some(destination) = crate::ui::picker::Dialog::new()
                    .of(source)
                    .set_title("Save the patched copy as a new file")
                    .set_file_name(suggested_name(source, "-patched.bin"))
                    .save_file_if(ui.ctx(), ask_place)
                    && can_apply
                    && let Some(patch) = ui
                        .ctx()
                        .data_mut(|data| data.remove_temp::<PathBuf>(patch_id))
                {
                    actions.apply = Some((patch, destination));
                }
            }
            let clicked =
                action_button(ui, "Compare with another file…", ActionStyle::Quiet, idle).clicked();
            actions.compare = crate::ui::picker::Dialog::new()
                .of(source)
                .set_title("Choose a file to compare with")
                .pick_file_if(ui.ctx(), clicked)
                .filter(|_| idle);
        });
        ui.label(limits_text(large.xdelta));
    });
    if large.compared.is_some() {
        let start = large.start;
        let scroll = large.scroll.then_some(0);
        let next = large.next_difference();
        card(ui, |ui| {
            if let Some(compared) = &large.compared {
                let diff = &compared.diff;
                if compared.revision != large.revision {
                    ui.label(format!(
                        "Compared with {}. You changed bytes since then, so the count and Next \
                         difference are out of date: compare again to update them.",
                        compared.path.display()
                    ));
                    if action_button(ui, "Compare again", ActionStyle::Secondary, idle).clicked() {
                        actions.compare = Some(compared.path.clone());
                    }
                } else {
                    ui.label(format!(
                        "Compared with {} ({} bytes): {} byte(s) differ.",
                        compared.path.display(),
                        diff.right_len,
                        diff.differing
                    ));
                }
                if diff.truncated {
                    ui.label(format!(
                        "Only the first {MAX_LISTED_RANGES} places are listed for Next difference."
                    ));
                }
            }
            ui.horizontal_wrapped(|ui| {
                if action_button(ui, "Next difference", ActionStyle::Quiet, next.is_some())
                    .clicked()
                {
                    actions.move_to = next;
                }
                if action_button(ui, "Stop comparing", ActionStyle::Quiet, true).clicked() {
                    actions.forget_comparison = true;
                }
            });
            if large.view().is_none() && large.loading.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading this section…");
                });
            }
            if let Some(view) = large.view()
                && let Some((other, rows)) = &view.other
            {
                drawn = true;
                ui.columns(2, |columns| {
                    columns[0].strong("This file");
                    super::hex_view::rows_from(
                        &mut columns[0],
                        start,
                        &view.edited,
                        "hex_large_left",
                        rows,
                        scroll,
                    );
                    columns[1].strong("The other file");
                    super::hex_view::rows_from(
                        &mut columns[1],
                        start,
                        other,
                        "hex_large_right",
                        rows,
                        scroll,
                    );
                });
            }
        });
    }
    if drawn {
        large.scroll = false;
    }
    actions.apply(large, &ctx);
}

/// What the person asked for this frame, applied once the page is drawn.
#[derive(Default)]
struct Actions {
    go_to: bool,
    move_to: Option<u64>,
    set: bool,
    undo: bool,
    revert: bool,
    find: Option<bool>,
    sums: Option<bool>,
    compare: Option<PathBuf>,
    forget_comparison: bool,
    write: Option<(PathBuf, Output)>,
    /// A patch, and where its patched copy goes.
    apply: Option<(PathBuf, PathBuf)>,
}

impl Actions {
    fn apply(self, large: &mut Large, ctx: &egui::Context) {
        if self.go_to {
            match diff::parse_hex(&large.offset) {
                Some(offset) if (offset as u64) < large.document.len() => {
                    large.go_to(offset as u64)
                }
                _ => {
                    large.message = Some((
                        false,
                        "Type an offset inside the file, in hex (for example 1A0).".into(),
                    ))
                }
            }
        }
        if let Some(offset) = self.move_to {
            large.go_to(offset);
        }
        if self.set {
            large.set(ctx);
        }
        if self.undo {
            large.undo(ctx);
        }
        if self.revert {
            large.revert();
        }
        if self.forget_comparison {
            large.compared = None;
            large.comparison += 1;
        }
        if let Some(text) = self.find {
            large.find(ctx, text);
        }
        if let Some(original) = self.sums {
            large.sums(ctx, original);
        }
        if let Some(path) = self.compare {
            large.compare_with(ctx, path);
        }
        if let Some((path, output)) = self.write {
            large.write(ctx, path, output);
        }
        if let Some((patch, destination)) = self.apply {
            large.apply_patch(ctx, patch, destination);
        }
    }
}

#[cfg(test)]
#[path = "hex_workshop_large_tests.rs"]
mod tests;
