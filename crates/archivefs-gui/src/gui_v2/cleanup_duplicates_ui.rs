//! What EmuWiz knows about copies, in one place for the whole program: the
//! figures on Clean Up Library and on Duplicates come from one reading through
//! [`archivefs_core::library_cleanup::duplicates`]. Presentation only: nothing
//! here deletes, moves or merges a file or a record.
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::library_cleanup::duplicates::{
    CopyEvidence, CopyKind, DuplicateFiles, NumberedPair, NumberedState, find_duplicate_files,
};
use eframe::egui;

use super::App;

enum Look {
    NotStarted,
    Reading(Receiver<Result<DuplicateFiles, String>>),
    Found(DuplicateFiles),
    Failed(String),
}

thread_local! {
    /// Only the interface thread draws or refreshes the figures.
    static LOOK: RefCell<Look> = const { RefCell::new(Look::NotStarted) };
    /// What the checks that read files found, and which results that was.
    static EVIDENCE: RefCell<Option<(Seen, CopyEvidence)>> = const { RefCell::new(None) };
}

/// Identity of the results: the library shown, each list by place and length,
/// and how many files are in quarantine.
type Seen = [(usize, usize); 5];

fn start() -> Look {
    // A test never reads the library of the machine it runs on.
    if cfg!(test) {
        return Look::Found(DuplicateFiles::default());
    }
    let evidence = EVIDENCE.with_borrow(|held| {
        held.as_ref()
            .map(|(_, evidence)| evidence.clone())
            .unwrap_or_default()
    });
    let (sender, receiver) = channel();
    super::backend::spawn_worker(move || {
        let found = archivefs_core::default_database_path()
            .map_err(|error| error.to_string())
            .and_then(|path| {
                archivefs_core::Database::open_read_only(path).map_err(|error| error.to_string())
            })
            .and_then(|db| find_duplicate_files(&db, &evidence).map_err(|error| error.to_string()));
        let _ = sender.send(found);
    });
    Look::Reading(receiver)
}

impl App {
    /// Hands the results of the checks to the shared figures when they, or the
    /// library, are others than last time. Compared by place, so it costs
    /// nothing on a frame where nothing changed.
    pub(super) fn share_copy_evidence(&self) {
        use archivefs_core::repair::GroupQuarantineReadiness as Ready;
        fn at<T>(list: Option<&Vec<T>>) -> (usize, usize) {
            list.map_or((0, 0), |list| (list.as_ptr() as usize, list.len()))
        }
        let exact = self
            .duplicate_report
            .as_ref()
            .filter(|report| report.origin == super::library::ReportOrigin::WholeLibrary)
            .map(|report| &report.exact_groups);
        let optical = self.equiv.optical.as_ref().map(|r| &r.groups);
        let n64 = self.equiv.n64.as_ref().map(|r| &r.groups);
        let seen = [
            (std::sync::Arc::as_ptr(&self.library) as usize, 0),
            at(exact),
            at(optical),
            at(n64),
            (
                super::duplicates_page::quarantined(&self.repair_history).1,
                0,
            ),
        ];
        let first = EVIDENCE.with_borrow(Option::is_none);
        if EVIDENCE.with_borrow(|held| held.as_ref().is_some_and(|(last, _)| *last == seen)) {
            return;
        }
        let mut evidence = CopyEvidence {
            compared: exact.is_some(),
            set_aside: super::quarantine_page::aside(&self.repair_history)
                .into_iter()
                .map(|one| one.from)
                .collect(),
            ..CopyEvidence::default()
        };
        for group in exact.into_iter().flatten() {
            let why = match &group.readiness {
                Ready::Blocked(why) => Some(why.clone()),
                _ => None,
            };
            let paths = group.members.iter().map(|m| m.path.clone()).collect();
            evidence.identical.push((paths, why));
        }
        // Discs are only likely the same until their comparison is strict
        // enough to move one, so they are not counted as proven copies.
        let forms = optical
            .into_iter()
            .flatten()
            .filter(|_| crate::exact_duplicate_review_page::DISC_MOVES_OFFERED)
            .map(|group| (&group.preferred, &group.quarantine_candidates))
            .chain(
                n64.into_iter()
                    .flatten()
                    .map(|group| (&group.preferred, &group.quarantine_candidates)),
            );
        for (preferred, others) in forms {
            evidence
                .disc_forms
                .push(std::iter::once(preferred).chain(others).cloned().collect());
        }
        EVIDENCE.set(Some((seen, evidence)));
        // Nothing was read yet with older results the first time.
        if !first {
            LOOK.set(Look::NotStarted);
        }
    }
}

/// "1.2 GB" style sizes.
/// One system's savings in words: proven and unproven apart, zero left out.
pub(super) fn system_line(
    line: &archivefs_core::library_cleanup::duplicates::SystemSavings,
) -> String {
    let name = archivefs_core::platform::display_name_for(&line.system);
    let mut parts = Vec::new();
    if line.proven_files > 0 {
        parts.push(format!(
            "{} in {} proven extra {}",
            size_words(line.proven_bytes),
            line.proven_files,
            if line.proven_files == 1 {
                "copy"
            } else {
                "copies"
            }
        ));
    }
    if line.unproven_files > 0 {
        parts.push(format!(
            "{} in {} not proven",
            size_words(line.unproven_bytes),
            line.unproven_files
        ));
    }
    format!("{name}: {}", parts.join("; "))
}

pub(super) fn size_words(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Nothing was compared, and no saved checksum tells of identical files.
fn not_compared(found: &DuplicateFiles, kind: CopyKind) -> bool {
    kind == CopyKind::Identical && !found.compared && found.of(kind).next().is_none()
}

/// One kind's figure in words.
pub(super) fn figure_line(found: &DuplicateFiles, kind: CopyKind) -> String {
    let figure = found.figure(kind);
    if not_compared(found, kind) {
        return format!("{}: not compared yet", kind.label());
    }
    let files = if figure.files == 1 { "file" } else { "files" };
    let mut line = format!(
        "{}: {} {files} in {} group{}",
        kind.label(),
        figure.files,
        figure.groups,
        if figure.groups == 1 { "" } else { "s" },
    );
    if figure.files > 0 && (kind.is_extra() || kind == CopyKind::Unproven) {
        line.push_str(&format!(
            ", {} beyond one of each",
            size_words(figure.extra_bytes)
        ));
    }
    line
}

/// The figure on its button: how many files.
fn figure_chip(found: &DuplicateFiles, kind: CopyKind) -> String {
    if not_compared(found, kind) {
        return figure_line(found, kind);
    }
    format!("{}: {}", kind.label(), found.figure(kind).files)
}

/// Shows `found`, for tests of the window it is in.
#[cfg(test)]
pub(super) fn show_for_test(found: DuplicateFiles) {
    LOOK.set(Look::Found(found));
}

fn wanted() -> egui::Id {
    egui::Id::new("v2_copies_of_kind")
}

/// Opens Duplicates on the files known to be the same.
pub(super) fn want_identical(context: &egui::Context) {
    context.data_mut(|data| data.insert_temp(wanted(), CopyKind::Identical));
}

/// The kind whose files the person asked to see on Duplicates.
pub(super) fn take_wanted(context: &egui::Context) -> Option<CopyKind> {
    context.data_mut(|data| data.remove_temp::<CopyKind>(wanted()))
}

/// The figures, each a button that shows its files on Duplicates.
/// `chosen` is the one shown there now.
pub(super) fn figures(ui: &mut egui::Ui, chosen: Option<CopyKind>) {
    LOOK.with_borrow_mut(|look| figures_of(ui, chosen, look));
}

fn figures_of(ui: &mut egui::Ui, chosen: Option<CopyKind>, look: &mut Look) {
    if matches!(*look, Look::NotStarted) {
        *look = start();
    }
    if let Look::Reading(receiver) = &*look {
        match receiver.try_recv() {
            Ok(Ok(found)) => *look = Look::Found(found),
            Ok(Err(why)) => *look = Look::Failed(why),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(300));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                *look = Look::Failed("the look stopped unexpectedly".into())
            }
        }
    }
    match &*look {
        Look::NotStarted | Look::Reading(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for copies of the same game…");
            });
        }
        Look::Failed(why) => {
            ui.label(format!("Could not look for duplicate files: {why}"));
        }
        Look::Found(found) => {
            if found.groups.is_empty() && found.numbered.is_empty() && chosen.is_none() {
                ui.label(if found.compared {
                    "No copies found."
                } else {
                    "No copies known so far. The files have not been compared yet."
                });
                return;
            }
            // Side by side, so the page's own actions stay in view.
            ui.horizontal_wrapped(|ui| {
                for kind in CopyKind::ALL {
                    let clicked = ui
                        .selectable_label(chosen == Some(kind), figure_chip(found, kind))
                        .on_hover_text(format!("{}\n{}", figure_line(found, kind), kind.meaning()))
                        .clicked();
                    if clicked {
                        ui.ctx().data_mut(|data| data.insert_temp(wanted(), kind));
                    }
                }
            });
            if let Some(kind) = chosen {
                files_of(ui, found, kind);
            }
            numbered(ui, &found.numbered);
        }
    }
}

/// The files a rename kept with a number, each with what is known of it.
fn numbered(ui: &mut egui::Ui, pairs: &[NumberedPair]) {
    if pairs.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("Kept with a number ({})", pairs.len()))
        .id_salt("copies-kept-with-a-number")
        .show(ui, |ui| {
            ui.label("A rename gave these files a number, because another file already had the name. Both files were kept.");
            if pairs.iter().any(|pair| pair.state == NumberedState::NotCompared) {
                ui.label("Find duplicates on the Duplicates page compares files; only identical ones can be moved to quarantine there.");
            }
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::both()
                .id_salt("copies-kept-with-a-number-list")
                .max_height(260.0)
                .auto_shrink([false, true])
                .show_rows(ui, height, pairs.len(), |ui, rows| {
                    for pair in &pairs[rows] {
                        ui.add(
                            egui::Label::new(format!(
                                "{}: {}  \u{2014} beside {}",
                                pair.state.label(),
                                pair.path.display(),
                                pair.beside.display()
                            ))
                            .extend(),
                        );
                    }
                });
        });
}

/// The files of one kind, drawn only where the list is looked at.
fn files_of(ui: &mut egui::Ui, found: &DuplicateFiles, kind: CopyKind) {
    ui.separator();
    ui.strong(figure_line(found, kind));
    ui.label(kind.meaning());
    ui.label("Each file is counted once. Moving a copy to quarantine frees nothing yet.");
    if kind == CopyKind::Identical && !found.compared {
        ui.label("Choose Find duplicates on the Duplicates page to compare the files.");
    }
    if not_compared(found, kind) {
        return;
    }
    let groups: Vec<_> = found.of(kind).collect();
    if groups.is_empty() {
        ui.label("There are none.");
        return;
    }
    let mut lines: Vec<(usize, usize)> = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        lines.extend((0..group.files.len()).map(|file| (index, file)));
    }
    let height = ui.text_style_height(&egui::TextStyle::Body);
    egui::ScrollArea::both()
        .id_salt("copies-of-kind")
        .max_height(260.0)
        .auto_shrink([false, true])
        .show_rows(ui, height, lines.len(), |ui, rows| {
            for (group, file) in &lines[rows] {
                let (path, size) = &groups[*group].files[*file];
                let lead = if *file == 0 { "\u{2022}" } else { "   =" };
                let why = match (&groups[*group].why, file) {
                    (Some(why), 0) => format!("  \u{2014} {why}"),
                    (None, 0) if groups[*group].by_checksum => {
                        "  \u{2014} by their saved checksums".to_owned()
                    }
                    _ => String::new(),
                };
                ui.add(
                    egui::Label::new(format!(
                        "{lead} {}  ({}){why}",
                        path.display(),
                        size_words(*size)
                    ))
                    .extend(),
                );
            }
        });
}

/// The card on Clean Up Library.
pub(super) fn card(ui: &mut egui::Ui) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Review duplicate files");
        figures(ui, None);
        let systems = LOOK.with_borrow(|look| match look {
            Look::Found(found) => Some(found.by_system()),
            _ => None,
        });
        if let Some(systems) = systems.filter(|systems| !systems.is_empty()) {
            egui::CollapsingHeader::new(format!("By system ({})", systems.len()))
                .id_salt("cleanup-duplicates-by-system")
                .show(ui, |ui| {
                    for line in &systems {
                        ui.label(system_line(line));
                    }
                });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::library_cleanup::duplicates::DuplicateGroup;
    use std::path::PathBuf;

    #[test]
    fn a_figure_says_what_was_found_and_never_what_was_not_compared() {
        let mut found = DuplicateFiles {
            groups: vec![DuplicateGroup {
                kind: CopyKind::Container,
                files: vec![
                    (PathBuf::from("/a/x.zip"), 3_000_000),
                    (PathBuf::from("/b/x.7z"), 1_500_000),
                ],
                system: None,
                why: None,
                by_checksum: false,
            }],
            compared: false,
            numbered: Vec::new(),
        };
        assert_eq!(
            figure_line(&found, CopyKind::Container),
            "Same game contents, packed differently: 2 files in 1 group, 1.5 MB beyond one of each"
        );
        assert_eq!(
            figure_line(&found, CopyKind::Identical),
            "Identical files: not compared yet"
        );
        found.compared = true;
        assert_eq!(
            figure_line(&found, CopyKind::Identical),
            "Identical files: 0 files in 0 groups"
        );
    }
}
