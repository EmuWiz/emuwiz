//! Blue page: the Hex Workshop (Project HEXDEX).
//!
//! Opens any file, shows its bytes and checksums, and lets the person change
//! bytes on a copy in memory, compare with another file, and export the
//! result as a new file or as an IPS or BPS patch. Files over 64 MiB are
//! shown in sections by [`super::hex_workshop_large`]. The original is only
//! read. All file work happens on a worker thread through
//! `archivefs_core::hex_workshop`; this module owns only the page.

use super::hex_workshop_large::{self, Large};
use crate::ui::components::{ActionStyle, StatusTone, action_button, banner, card, status_badge};
use archivefs_core::Config;
use archivefs_core::hex_workshop::checksums::{self, Checksums};
use archivefs_core::hex_workshop::document::{HexDocument, HexError, MAX_DOCUMENT_BYTES};
use archivefs_core::hex_workshop::input::parse_bytes;
use archivefs_core::hex_workshop::patch_export::PatchKind;
use archivefs_core::hex_workshop::sectioned::SectionedDocument;
use archivefs_core::hex_workshop::summary::{DiffSummary, MAX_MARKED_ROWS, summarise};
use archivefs_core::safe_read::TrustedRoots;
use archivefs_core::save_editor::diff;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

enum Outcome {
    Opened(Result<(Box<HexDocument>, Checksums), String>),
    /// A file too large to copy into memory, opened in sections.
    OpenedLarge(Result<(Box<SectionedDocument>, TrustedRoots), String>),
    Compared(PathBuf, Result<Vec<u8>, String>),
    /// The revision that was written, and how it went.
    Wrote(u64, Result<String, String>),
    Summed(Checksums),
}

#[derive(Default)]
pub(super) struct State {
    document: Option<Box<HexDocument>>,
    /// A file over [`MAX_DOCUMENT_BYTES`], shown in sections instead.
    large: Option<Box<Large>>,
    /// Checksums of the original, worked out when it was opened.
    original_sums: Option<Checksums>,
    /// Checksums of the edited copy, when asked for; cleared by an edit.
    working_sums: Option<Checksums>,
    compared: Option<(PathBuf, Vec<u8>)>,
    job: Option<Receiver<Outcome>>,
    busy: Option<&'static str>,
    offset: String,
    bytes: String,
    scroll_to: Option<usize>,
    /// `true` for a success.
    message: Option<(bool, String)>,
    /// Fixed trusted roots (tests); otherwise read from the configuration.
    trusted: Option<TrustedRoots>,
    /// Bumped by every change to the working copy and by opening a file.
    revision: u64,
    /// The revision last written out as a copy or a patch.
    kept: Option<u64>,
    /// How the working copy differs from the original, for `revision`.
    changes: Option<(u64, Arc<DiffSummary>)>,
    /// How it differs from the compared file, for `revision`.
    comparison: Option<(u64, Arc<DiffSummary>)>,
}

/// Library folders a symbolic link may lead into, as configured.
fn configured_roots() -> TrustedRoots {
    Config::load_default()
        .map(|config| TrustedRoots::from_config(&config))
        .unwrap_or_else(|_| TrustedRoots::none())
}

impl State {
    fn start(
        &mut self,
        ctx: &egui::Context,
        busy: &'static str,
        work: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        self.busy = Some(busy);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let outcome = match job.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.busy = None;
                self.message = Some((false, "The work stopped unexpectedly.".into()));
                return;
            }
        };
        self.job = None;
        self.busy = None;
        match outcome {
            Outcome::Opened(Ok((document, sums))) => {
                self.large = None;
                self.document = Some(document);
                self.original_sums = Some(sums);
                self.compared = None;
                self.kept = None;
                self.edited();
                self.scroll_to = Some(0);
                self.message = None;
            }
            Outcome::Opened(Err(why)) | Outcome::OpenedLarge(Err(why)) => {
                self.message = Some((false, why))
            }
            Outcome::OpenedLarge(Ok((document, trusted))) => {
                self.document = None;
                self.original_sums = None;
                self.working_sums = None;
                self.compared = None;
                self.large = Some(Box::new(Large::new(document, trusted)));
                self.message = None;
            }
            Outcome::Compared(path, Ok(bytes)) => {
                self.compared = Some((path, bytes));
                self.comparison = None;
            }
            Outcome::Compared(_, Err(why)) => self.message = Some((false, why)),
            Outcome::Wrote(revision, result) => {
                self.message = Some(match result {
                    Ok(done) => {
                        self.kept = Some(revision);
                        (true, done)
                    }
                    Err(why) => (false, why),
                })
            }
            Outcome::Summed(sums) => self.working_sums = Some(sums),
        }
    }

    /// Opens a game's file from another page, exactly as choosing it here
    /// would: read on the worker, inside the trusted folders only.
    pub(super) fn open_game(&mut self, ctx: &egui::Context, path: PathBuf) {
        let busy = self.job.is_some() || self.large.as_ref().is_some_and(|large| large.busy());
        if !busy && !self.unsaved() {
            self.open(ctx, path);
        }
    }

    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        let trusted = self.trusted.clone();
        self.start(ctx, "Reading the file…", move || {
            let trusted = trusted.unwrap_or_else(configured_roots);
            match HexDocument::open(&path, &trusted) {
                Err(HexError::TooLarge(_)) => Outcome::OpenedLarge(
                    SectionedDocument::open(&path, &trusted)
                        .map(|document| (Box::new(document), trusted))
                        .map_err(|error| error.to_string()),
                ),
                opened => Outcome::Opened(
                    opened
                        .map(|document| {
                            let sums = checksums::of(document.original());
                            (Box::new(document), sums)
                        })
                        .map_err(|error| error.to_string()),
                ),
            }
        });
    }

    fn compare_with(&mut self, ctx: &egui::Context, path: PathBuf) {
        let trusted = self.trusted.clone();
        self.start(ctx, "Reading the other file…", move || {
            let trusted = trusted.unwrap_or_else(configured_roots);
            let result = HexDocument::open(&path, &trusted)
                .map(|other| other.original().to_vec())
                .map_err(|error| error.to_string());
            Outcome::Compared(path, result)
        });
    }

    fn sums(&mut self, ctx: &egui::Context) {
        let Some(bytes) = self.document.as_ref().map(|d| d.working().to_vec()) else {
            return;
        };
        self.start(ctx, "Working out checksums…", move || {
            Outcome::Summed(checksums::of(&bytes))
        });
    }

    fn write(&mut self, ctx: &egui::Context, destination: PathBuf, patch: Option<PatchKind>) {
        let Some(document) = self.document.clone() else {
            return;
        };
        let revision = self.revision;
        self.start(ctx, "Writing a new file…", move || {
            let result = match patch {
                Some(kind) => document.export_patch(kind, &destination),
                None => document.save_copy(&destination),
            };
            Outcome::Wrote(
                revision,
                result
                    .map(|()| format!("Created {}.", destination.display()))
                    .map_err(|error| format!("Nothing was written: {error}.")),
            )
        });
    }

    fn set(&mut self) {
        let Some(document) = self.document.as_mut() else {
            return;
        };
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
        match document.set_bytes(offset, &bytes) {
            Ok(()) => {
                self.edited();
                self.scroll_to = Some(offset / diff::ROW);
                self.message = None;
            }
            Err(error) => self.message = Some((false, error.to_string())),
        }
    }

    fn modified(&self) -> bool {
        self.document.as_ref().is_some_and(|d| d.is_modified())
    }

    /// Changes not yet written out as a copy or a patch.
    fn unsaved(&self) -> bool {
        if let Some(large) = &self.large {
            return large.unsaved();
        }
        self.modified() && self.kept != Some(self.revision)
    }

    fn edited(&mut self) {
        self.revision += 1;
        self.working_sums = None;
    }

    /// Worked out once per revision, never per frame.
    fn changes(&mut self) -> Option<Arc<DiffSummary>> {
        let document = self.document.as_ref()?;
        if self.changes.as_ref().map(|(revision, _)| *revision) != Some(self.revision) {
            let summary = summarise(document.original(), document.working());
            self.changes = Some((self.revision, Arc::new(summary)));
        }
        self.changes
            .as_ref()
            .map(|(_, summary)| Arc::clone(summary))
    }

    fn comparison(&mut self) -> Option<Arc<DiffSummary>> {
        let document = self.document.as_ref()?;
        let (_, other) = self.compared.as_ref()?;
        if self.comparison.as_ref().map(|(revision, _)| *revision) != Some(self.revision) {
            let summary = summarise(document.working(), other);
            self.comparison = Some((self.revision, Arc::new(summary)));
        }
        self.comparison
            .as_ref()
            .map(|(_, summary)| Arc::clone(summary))
    }
}

fn suggested_name(document: &HexDocument, suffix: &str) -> String {
    let stem = document
        .source()
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "edited".into());
    format!("{stem}{suffix}")
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    let ctx = ui.ctx().clone();
    state.poll();
    let idle = state.job.is_none() && !state.large.as_ref().is_some_and(|large| large.busy());
    let mut open = None;
    let mut compare = None;
    ui.horizontal_wrapped(|ui| {
        let can_open = idle && !state.unsaved();
        let clicked = action_button(ui, "Open a file…", ActionStyle::Primary, can_open).clicked();
        // Changes made while the chooser was open are never thrown away.
        open = crate::ui::picker::Dialog::new()
            .set_title("Choose a file to look at")
            .pick_file_if(ui.ctx(), clicked)
            .filter(|_| can_open);
        if state.unsaved() {
            ui.label("Save a copy, export a patch or revert before opening another file.");
        }
        if let Some(busy) = state.busy {
            ui.spinner();
            ui.label(busy);
        }
    });
    if let Some((ok, text)) = &state.message {
        if *ok {
            banner(ui, "Done", text, StatusTone::Success);
        } else {
            banner(ui, "Not done", text, StatusTone::Blocked);
        }
    }
    if state.document.is_none() && state.large.is_none() {
        card(ui, |ui| {
            ui.label(format!(
                "Open a ROM, a save, a disc image or any other file. EmuWiz only reads it: \
                 changes are made on a copy in memory and leave as a new file or as a patch. \
                 Files over {} MiB are shown a section at a time.",
                MAX_DOCUMENT_BYTES / (1024 * 1024)
            ));
        });
    }
    if let Some(path) = open {
        state.open(&ctx, path);
    }
    if let Some(large) = state.large.as_mut() {
        hex_workshop_large::show(ui, large, state.job.is_some());
        return;
    }
    let (Some(changes), comparison) = (state.changes(), state.comparison()) else {
        return;
    };
    let Some(document) = state.document.as_deref() else {
        return;
    };
    let changed = changes.bytes;
    card(ui, |ui| {
        if let Some(source) = document.source() {
            ui.strong(source.display().to_string());
        }
        ui.horizontal_wrapped(|ui| {
            status_badge(ui, format!("{} bytes", document.len()), StatusTone::Info);
            if changed == 0 {
                status_badge(ui, "Unchanged", StatusTone::Success);
            } else {
                status_badge(
                    ui,
                    format!("{changed} byte(s) changed in {} place(s)", changes.places),
                    StatusTone::Warning,
                );
            }
        });
        if let Some(sums) = &state.original_sums {
            sums_grid(ui, "hex_workshop_original_sums", "Original", sums);
        }
        if let Some(sums) = &state.working_sums {
            sums_grid(ui, "hex_workshop_working_sums", "Edited copy", sums);
        }
    });
    let mut actions = Actions::default();
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("Offset");
            ui.add(egui::TextEdit::singleline(&mut state.offset).desired_width(90.0));
            if action_button(ui, "Go to", ActionStyle::Quiet, true).clicked() {
                actions.go_to = true;
            }
            ui.label("Bytes");
            ui.add(egui::TextEdit::singleline(&mut state.bytes).desired_width(180.0));
            if action_button(ui, "Change", ActionStyle::Secondary, idle).clicked() {
                actions.set = true;
            }
            if action_button(ui, "Undo", ActionStyle::Quiet, idle && document.can_undo()).clicked()
            {
                actions.undo = true;
            }
            if action_button(ui, "Revert all", ActionStyle::Quiet, idle && changed > 0).clicked() {
                actions.revert = true;
            }
        });
        ui.label("Changed rows are highlighted. The original file is never changed.");
        if changes.rows_truncated {
            ui.label(format!(
                "Only the first {MAX_MARKED_ROWS} changed rows are highlighted."
            ));
        }
        super::hex_view::rows(
            ui,
            document.working(),
            "hex_workshop_rows",
            &changes.rows,
            state.scroll_to,
        );
    });
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let can_write = idle && changed > 0;
            let clicked =
                action_button(ui, "Save a copy…", ActionStyle::Primary, can_write).clicked();
            if can_write
                && let Some(path) = crate::ui::picker::Dialog::new()
                    .of(document.source())
                    .set_title("Save the edited copy as a new file")
                    .set_file_name(suggested_name(document, "-edited.bin"))
                    .save_file_if(ui.ctx(), clicked)
            {
                actions.write = Some((path, None));
            }
            for kind in [PatchKind::Ips, PatchKind::Bps] {
                let label = format!("Export {} patch…", kind.extension().to_uppercase());
                let clicked = action_button(ui, label, ActionStyle::Secondary, can_write).clicked();
                if can_write
                    && let Some(path) = crate::ui::picker::Dialog::new()
                        .of((document.source(), kind.extension()))
                        .set_title("Export the changes as a patch")
                        .set_file_name(suggested_name(document, &format!(".{}", kind.extension())))
                        .save_file_if(ui.ctx(), clicked)
                {
                    actions.write = Some((path, Some(kind)));
                }
            }
            if action_button(
                ui,
                "Checksums of the edited copy",
                ActionStyle::Quiet,
                idle && changed > 0 && state.working_sums.is_none(),
            )
            .clicked()
            {
                actions.sums = true;
            }
            let clicked =
                action_button(ui, "Compare with another file…", ActionStyle::Quiet, idle).clicked();
            compare = crate::ui::picker::Dialog::new()
                .of(document.source())
                .set_title("Choose a file to compare with")
                .pick_file_if(ui.ctx(), clicked)
                .filter(|_| idle);
        });
        ui.label("A copy or patch is always a new file; an existing file is never replaced.");
    });
    if let (Some((path, other)), Some(comparison)) = (&state.compared, &comparison) {
        card(ui, |ui| {
            ui.label(format!(
                "Compared with {}: {} byte(s) differ, in {} place(s).",
                path.display(),
                comparison.bytes,
                comparison.places
            ));
            let rows = &comparison.rows;
            ui.columns(2, |columns| {
                columns[0].strong("This file");
                super::hex_view::rows(
                    &mut columns[0],
                    document.working(),
                    "hex_workshop_left",
                    rows,
                    None,
                );
                columns[1].strong("The other file");
                super::hex_view::rows(&mut columns[1], other, "hex_workshop_right", rows, None);
            });
        });
    }
    state.scroll_to = None;
    actions.apply(state, &ctx);
    if let Some(path) = compare {
        state.compare_with(&ctx, path);
    }
}

/// What the person asked for this frame, applied once the page is drawn.
#[derive(Default)]
struct Actions {
    go_to: bool,
    set: bool,
    undo: bool,
    revert: bool,
    sums: bool,
    write: Option<(PathBuf, Option<PatchKind>)>,
}

impl Actions {
    fn apply(self, state: &mut State, ctx: &egui::Context) {
        if self.go_to {
            match diff::parse_hex(&state.offset) {
                Some(offset) => state.scroll_to = Some(offset / diff::ROW),
                None => {
                    state.message = Some((false, "Type the offset in hex, for example 1A0.".into()))
                }
            }
        }
        if self.set {
            state.set();
        }
        if self.undo
            && state
                .document
                .as_mut()
                .is_some_and(|document| document.undo())
        {
            state.edited();
        }
        if self.revert
            && let Some(document) = state.document.as_mut()
        {
            document.revert_all();
            state.edited();
        }
        if self.sums {
            state.sums(ctx);
        }
        if let Some((path, patch)) = self.write {
            state.write(ctx, path, patch);
        }
    }
}

pub(super) fn sums_grid(ui: &mut egui::Ui, id: &str, title: &str, sums: &Checksums) {
    ui.strong(title);
    egui::Grid::new(id).num_columns(2).show(ui, |ui| {
        for (name, value) in [
            ("CRC32", &sums.crc32),
            ("MD5", &sums.md5),
            ("SHA-1", &sums.sha1),
            ("SHA-256", &sums.sha256),
        ] {
            ui.label(name);
            ui.add(egui::Label::new(egui::RichText::new(value).monospace()).selectable(true));
            ui.end_row();
        }
    });
}

#[cfg(test)]
#[path = "hex_workshop_tests.rs"]
mod tests;
