//! "ZIPs and loose files": the same game stored as a zip and unpacked. Core
//! decides every match; this file schedules the check and explains the result.
//! It only reports: nothing here chooses, moves or deletes a copy.
use super::{
    App, Route, Section,
    activity::CancelPolicy,
    backend::Command,
    duplicates_page::SET_NAMED_SYSTEMS,
    equivalent_duplicates::bytes,
    job_card::count,
    library::{Game, UNKNOWN_PLATFORM},
};
use crate::ui::theme;
use archivefs_core::repair::archive_loose_duplicate::{ArchiveLooseOutcome, NameAgreement};
use archivefs_core::repair::archive_loose_scan::{
    ArchiveLooseCandidate, ArchiveLooseMatch, ArchiveLooseScanReport, NotCompared,
    scan_archive_loose_copies,
};
use archivefs_core::repair::loose_checksums::{self, ChecksumRecord, ChecksumReport};
use eframe::egui::{self, RichText};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub(super) const TITLE: &str = "Comparing ZIPs with loose files";
const CHECKSUM_TITLE: &str = "Calculating missing checksums";

/// Jobs that run beside the other commands instead of in turn.
pub(super) fn runs_beside(title: &str) -> bool {
    title == TITLE || title == CHECKSUM_TITLE
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Show {
    #[default]
    Same,
    Labels,
    Title,
    Other,
    /// Candidates: nothing was proven about them.
    Unverified,
}

impl Show {
    const ALL: [Show; 5] = [
        Show::Same,
        Show::Labels,
        Show::Title,
        Show::Other,
        Show::Unverified,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Same => "Same game",
            Self::Labels => "Different label",
            Self::Title => "Different title",
            Self::Other => "Other system or type",
            Self::Unverified => "Not verified",
        }
    }
    fn of(found: &ArchiveLooseMatch) -> Self {
        match found.result.names {
            NameAgreement::DifferentLabels => Self::Labels,
            NameAgreement::DifferentTitle => Self::Title,
            NameAgreement::SameName if found.is_potentially_redundant() => Self::Same,
            NameAgreement::SameName => Self::Other,
        }
    }
    fn why(self) -> &'static str {
        match self {
            Self::Same => {
                "The ZIP holds exactly this file, the names state the same release, and both are listed under the same system."
            }
            Self::Labels => {
                "The contents are identical, but the names are labelled differently: another region, revision, language or release. They are kept apart and not counted."
            }
            Self::Title => {
                "The contents are identical, but the names are written differently, which can mean different titles. They are kept apart and not counted."
            }
            Self::Other => {
                "The contents and names agree, but the copies are listed under different systems, a system is not known, or the file types differ. They are not counted."
            }
            Self::Unverified => {
                "Nothing was proven about these, so they are only candidates. They are never counted."
            }
        }
    }
}

/// A pair listed under [`Show::Unverified`].
struct Candidate {
    text: String,
    why: String,
    systems: [Option<String>; 2],
}

/// A report with what the page shows of it, worked out when it arrives or the
/// system filter changes: the page is drawn many times a second.
pub(super) struct Shown {
    report: ArchiveLooseScanReport,
    candidates: Vec<Candidate>,
    /// Pairs read in full that turned out to differ: an answer, not a candidate.
    different: usize,
    /// The system the check was limited to.
    scope: Option<String>,
    /// The systems any listed pair has.
    systems: Vec<String>,
    filter: Option<String>,
    /// Positions in the report's matches, by [`Show`]; in `candidates` for
    /// [`Show::Unverified`].
    groups: [Vec<usize>; 5],
    saving: (u64, u64),
}

impl From<ArchiveLooseScanReport> for Shown {
    fn from(mut report: ArchiveLooseScanReport) -> Self {
        let pair = |zip: &Path, loose: &Path| format!("{}  /  {}", zip.display(), loose.display());
        let mut candidates = Vec::new();
        let mut different = 0;
        for found in std::mem::take(&mut report.undecided) {
            let ArchiveLooseOutcome::Unresolved { reason, .. } = found.result.outcome else {
                different += 1;
                continue;
            };
            candidates.push(Candidate {
                text: pair(
                    &found.result.pair.archive.path,
                    &found.result.pair.loose.path,
                ),
                why: format!("Same size and checksum, not proven: {reason}"),
                systems: [found.archive_system, found.loose_system],
            });
        }
        for found in std::mem::take(&mut report.unverified) {
            candidates.push(Candidate {
                text: match &found.archive {
                    Some(zip) => pair(zip, &found.loose),
                    None => found.loose.display().to_string(),
                },
                why: match found.why {
                    NotCompared::NoSavedChecksum => {
                        "Not read: no checksum is saved for it. Some ZIP holds a file of this size, which says little."
                    }
                    NotCompared::TooManyCopies => {
                        "Same size and checksum. Not compared, because there are very many copies."
                    }
                }
                .to_string(),
                systems: [found.archive_system, found.loose_system],
            });
        }
        let matched = report
            .matches
            .iter()
            .flat_map(|found| [&found.archive_system, &found.loose_system]);
        let systems: BTreeSet<String> = candidates
            .iter()
            .flat_map(|found| &found.systems)
            .chain(matched)
            .flatten()
            .cloned()
            .collect();
        let mut shown = Self {
            report,
            candidates,
            different,
            scope: None,
            systems: systems.into_iter().collect(),
            filter: None,
            groups: Default::default(),
            saving: (0, 0),
        };
        shown.show_only(None);
        shown
    }
}

impl Shown {
    fn show_only(&mut self, system: Option<String>) {
        let fits = |systems: [&Option<String>; 2]| {
            system.is_none() || systems.into_iter().any(|one| *one == system)
        };
        self.groups = Default::default();
        for (index, found) in self.report.matches.iter().enumerate() {
            if fits([&found.archive_system, &found.loose_system]) {
                self.groups[Show::of(found) as usize].push(index);
            }
        }
        for (index, found) in self.candidates.iter().enumerate() {
            if fits([&found.systems[0], &found.systems[1]]) {
                self.groups[Show::Unverified as usize].push(index);
            }
        }
        self.saving = self.report.potential_bytes(system.as_deref());
        self.filter = system;
    }
}

#[derive(Default)]
pub(super) struct State {
    pub shown: Option<Shown>,
    pub job: Option<u64>,
    pub error: Option<String>,
    /// What the last checksum calculation did.
    /// With whether it was stopped early.
    note: Option<(String, bool)>,
    /// The system the next check is limited to.
    scope: Option<String>,
    /// The system the running check is limited to.
    checking: Option<String>,
    show: Show,
    page: usize,
}

/// The library files worth comparing. Arcade sets depend on each other by
/// name and preservation recordings are always kept, so neither is offered.
pub(super) fn candidates(games: &[Game], system: Option<&str>) -> Vec<ArchiveLooseCandidate> {
    games
        .iter()
        .filter(|game| {
            !game.is_preservation_only()
                && !game.is_installed_game()
                && !SET_NAMED_SYSTEMS.contains(&game.platform.as_str())
                && game.archive.last_verified_missing_at.is_none()
                && system.is_none_or(|one| game.platform == one)
        })
        .map(|game| ArchiveLooseCandidate {
            path: game.archive.absolute_path.clone(),
            system: (game.platform != UNKNOWN_PLATFORM).then(|| game.platform.clone()),
            saved: game
                .saved_hashes
                .as_ref()
                .and_then(|hashes| Some((hashes.size_bytes?, hashes.crc32.clone()?))),
        })
        .collect()
}

pub(super) fn scan(
    files: &mut [ArchiveLooseCandidate],
    record: Option<&ChecksumRecord>,
    cancel: &AtomicBool,
    progress: &mut archivefs_core::job_progress::ProgressReporter<'_>,
) -> Result<ArchiveLooseScanReport, String> {
    if let Some(record) = record {
        loose_checksums::fill_in_saved(files, record, cancel);
    }
    scan_archive_loose_copies(files, cancel, progress)
        .map_err(|_| super::activity::CANCELLED.to_string())
}

impl App {
    fn start_zip_loose_scan(&mut self) {
        if self.equiv.zips.job.is_some() {
            return;
        }
        let id = self.activity.queue_with(
            TITLE,
            Route::Section(Section::Duplicates),
            CancelPolicy::SafeNow,
        );
        let cancel = self.job_cancel_flag(id);
        // A system that has left the library would check nothing.
        let scope = self
            .equiv
            .zips
            .scope
            .take()
            .filter(|one| self.library.games.iter().any(|game| game.platform == *one));
        self.equiv.zips = State {
            job: Some(id),
            checking: scope.clone(),
            scope: scope.clone(),
            ..State::default()
        };
        let files = candidates(&self.library.games, scope.as_deref());
        if !self.send(id, Command::ZipLooseScan { files, cancel }) {
            self.equiv.zips.job = None;
        }
    }

    /// Reads the local files the last check could not match, to keep their
    /// checksums for the next one. Started by its button only.
    fn start_loose_checksums(&mut self) {
        let Some(shown) = &self.equiv.zips.shown else {
            return;
        };
        let files = shown.report.needs_checksum.clone();
        if self.equiv.zips.job.is_some() || files.is_empty() {
            return;
        }
        let id = self.activity.queue_with(
            CHECKSUM_TITLE,
            Route::Section(Section::Duplicates),
            CancelPolicy::SafeNow,
        );
        let cancel = self.job_cancel_flag(id);
        let zips = &mut self.equiv.zips;
        (zips.job, zips.error, zips.note) = (Some(id), None, None);
        if !self.send(id, Command::LooseChecksums { files, cancel }) {
            self.equiv.zips.job = None;
        }
    }

    pub(super) fn loose_checksums_done(&mut self, id: u64, report: ChecksumReport) {
        let mut note = format!(
            "{} checksums calculated and kept.",
            count(report.calculated as u64)
        );
        for (number, what) in [
            (report.already_kept, "were already kept and not read again"),
            (
                report.left_alone,
                "not read: not on this computer's own disks",
            ),
            (report.unreadable, "could not be read"),
        ] {
            if number > 0 {
                note += &format!(" {} {what}.", count(number as u64));
            }
        }
        if report.stopped {
            note += " Stopped early; the finished ones are kept.";
        }
        let how = match report.stopped {
            true => super::activity::Settled::Stopped,
            false => super::activity::Settled::Done,
        };
        self.activity.settle(id, note.clone(), how);
        if self.equiv.zips.job == Some(id) {
            self.equiv.zips.job = None;
            note +=
                " The result below is from before: check ZIPs and loose files again to use them.";
            self.equiv.zips.note = Some((note, report.stopped));
        }
    }

    pub(super) fn zip_loose_scan_done(&mut self, id: u64, report: ArchiveLooseScanReport) {
        // One that was dropped since describes files as they were.
        if self.equiv.zips.job == Some(id) {
            self.equiv.zips.job = None;
            let mut shown = Shown::from(report);
            shown.scope = self.equiv.zips.checking.take();
            self.equiv.zips.shown = Some(shown);
        }
    }

    pub(super) fn zip_loose_scan_failed(&mut self, id: u64, error: &str) {
        if self.equiv.zips.job == Some(id) {
            self.equiv.zips.job = None;
            self.equiv.zips.error =
                (error != super::activity::CANCELLED).then(|| error.to_string());
        }
    }

    /// Files moved or the library changed: neither a result nor a check that
    /// is still running describes them any more.
    pub(super) fn forget_zip_loose_results(&mut self) {
        // A checksum belongs to its file, not to the listing: that work goes on.
        let mut going_on = None;
        if let Some(job) = self
            .equiv
            .zips
            .job
            .and_then(|id| self.activity.jobs.get(&id))
        {
            if job.title == CHECKSUM_TITLE {
                going_on = self.equiv.zips.job;
            } else {
                job.request_cancel();
            }
        }
        self.equiv.zips = State {
            job: going_on,
            scope: self.equiv.zips.scope.take(),
            ..State::default()
        };
    }

    /// The check's button, beside the other "different format" checks.
    pub(super) fn zip_loose_button(&mut self, ui: &mut egui::Ui) {
        let idle = self.equiv.zips.job.is_none();
        let button = ui.add_enabled(idle, egui::Button::new("Check ZIPs and loose files"));
        if button.clicked() {
            self.start_zip_loose_scan();
        }
        // The list never wraps by itself in a wrapped row, so it starts its
        // own line instead of running past the window edge.
        ui.end_row();
        let library = &self.library;
        let scope = &mut self.equiv.zips.scope;
        // The list keeps the height it first had: not the one from before the
        // library was loaded.
        egui::ComboBox::from_id_salt(("v2_zip_loose_scope", library.games.is_empty()))
            .selected_text(scope.as_deref().unwrap_or("All systems"))
            .show_ui(ui, |ui| {
                // Only while open: a library has many games.
                let systems: BTreeSet<&str> = library
                    .games
                    .iter()
                    .map(|game| game.platform.as_str())
                    .filter(|one| *one != UNKNOWN_PLATFORM && !SET_NAMED_SYSTEMS.contains(one))
                    .collect();
                ui.selectable_value(scope, None, "All systems");
                for system in systems {
                    ui.selectable_value(scope, Some(system.to_string()), system);
                }
            })
            .response
            .on_hover_text("Which system's files to check for ZIPs and loose files");
    }

    /// A running check or its result; nothing before the first check.
    pub(super) fn zip_loose_section(&mut self, ui: &mut egui::Ui) {
        let running = self
            .equiv
            .zips
            .job
            .and_then(|id| self.activity.jobs.get(&id))
            .filter(|job| job.active());
        if running.is_none() && self.equiv.zips.shown.is_none() && self.equiv.zips.error.is_none() {
            return;
        }
        ui.separator();
        ui.strong("Results: ZIPs and loose files");
        ui.label("Pairs are picked by size and checksum, then every match is proven by reading both copies completely. This only reports: nothing is moved or deleted, and no copy is chosen for you.");
        if let Some(job) = running {
            ui.label("A large library can take a long time; you can keep browsing or cancel.");
            if super::job_card::show(ui, job, false).cancel {
                job.request_cancel();
            }
            return;
        }
        if let Some(error) = &self.equiv.zips.error {
            ui.colored_label(
                theme::warning(ui),
                "It could not finish. No game file was changed; you can try again.",
            );
            crate::ui::components::technical_details(ui, "zip_loose_error", |ui| {
                ui.label(error);
            });
        }
        if zip_loose_results(ui, &mut self.equiv.zips) {
            self.start_loose_checksums();
        }
    }
}

/// Whether the person asked to calculate the missing checksums.
fn zip_loose_results(ui: &mut egui::Ui, state: &mut State) -> bool {
    let Some(shown) = &mut state.shown else {
        return false;
    };
    let mut filter = shown.filter.clone();
    if shown.systems.len() > 1 {
        egui::ComboBox::from_id_salt("v2_zip_loose_filter")
            .selected_text(filter.as_deref().unwrap_or("Show all systems"))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut filter, None, "Show all systems");
                for system in &shown.systems {
                    ui.selectable_value(&mut filter, Some(system.clone()), system);
                }
            });
    }
    if filter != shown.filter {
        shown.show_only(filter);
        state.page = 0;
    }
    let Shown {
        report,
        candidates,
        different,
        scope,
        groups,
        saving: (zips, loose),
        ..
    } = shown;
    ui.label(format!(
        "Checked: {}. Totals are for the whole check: {} ZIPs and {} loose cartridge files found · {} pairs compared completely",
        scope.as_deref().unwrap_or("all systems"),
        count(report.zips_examined as u64),
        count(report.loose_examined as u64),
        count(report.compared as u64),
    ));
    if !groups[Show::Same as usize].is_empty() {
        ui.strong(format!(
            "Possible saving: {} if you kept only the loose files, or {} if you kept only the ZIPs. It is one or the other, never both.",
            bytes(*zips),
            bytes(*loose)
        ));
        ui.label(
            RichText::new("Counts only the \u{201c}Same game\u{201d} matches, as they were at this check. A published library, playlist or link may still use one of these files. EmuWiz does not move or remove any of them.")
                .color(theme::muted(ui)),
        );
    }
    let mut calculate = false;
    if let Some((note, _)) = &state.note {
        ui.strong(note);
    }
    let finished = state.note.as_ref().is_some_and(|(_, stopped)| !stopped);
    if !report.needs_checksum.is_empty() && !finished {
        ui.colored_label(
            theme::warning(ui),
            format!(
                "Coverage is incomplete: {} loose files have the size of a zipped game but no saved checksum, so renamed copies among them are not found. The saving is a minimum.",
                count(report.needs_checksum.len() as u64)
            ),
        );
        ui.horizontal_wrapped(|ui| {
            calculate = ui.button("Calculate missing checksums").clicked();
            ui.label(format!(
                "Reads these {} on this computer's own disks once and keeps their checksums. Remote folders and mounted archives are not read; no game file is changed.",
                bytes(report.needs_checksum_bytes)
            ));
        });
    }
    let left_out = [
        (
            report.zips_with_other_contents,
            "ZIPs not holding exactly one plain file",
        ),
        (
            report.left_alone,
            "files outside this computer's own disks, or links",
        ),
        (
            report.unreadable,
            "files that were missing, changed or could not be read",
        ),
        (
            *different,
            "pairs with the same size and checksum whose contents differ",
        ),
        (
            report.too_many_copies,
            "pairs not compared, because one game has very many copies",
        ),
        (
            report.no_saved_checksum,
            "loose files of a matching size that were not read, because no checksum is saved for them",
        ),
    ];
    let left_out: Vec<String> = left_out
        .iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, what)| format!("{} {what}", count(*number as u64)))
        .collect();
    if !left_out.is_empty() {
        ui.label(format!("Not matched: {}", left_out.join(" · ")));
    }
    if report.matches.is_empty() {
        ui.label("No match was proven among the cartridge files that could be checked.");
    }
    if report.matches.is_empty() && candidates.is_empty() {
        return calculate;
    }
    let before = state.show;
    ui.horizontal_wrapped(|ui| {
        for show in Show::ALL {
            let number = groups[show as usize].len() as u64;
            let text = format!("{} ({})", show.label(), count(number));
            ui.selectable_value(&mut state.show, show, text);
        }
    });
    if state.show != before {
        state.page = 0;
    }
    ui.label(state.show.why());
    let rows = &groups[state.show as usize];
    const PAGE: usize = super::duplicates_page::PAGE_SIZE;
    let page = rows.iter().skip(state.page * PAGE).take(PAGE);
    if state.show == Show::Unverified {
        for found in page.filter_map(|index| candidates.get(*index)) {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(&found.text);
                ui.label(RichText::new(&found.why).color(theme::muted(ui)));
            });
        }
        if report.no_saved_checksum > 0 || report.too_many_copies > 0 {
            ui.label("A file without a saved checksum is read only when a ZIP has its name and holds a file of its size. Only the first ones are listed here; the totals above count them all.");
        }
    } else {
        for found in page.filter_map(|index| report.matches.get(*index)) {
            let pair = &found.result.pair;
            ui.push_id(("zip-loose", &pair.archive.path, &pair.loose.path), |ui| {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    zip_loose_card(ui, found);
                });
            });
        }
    }
    if let Some(page) = super::duplicates_page::pager(ui, state.page, rows.len(), "entries") {
        state.page = page;
    }
    calculate
}

fn zip_loose_card(ui: &mut egui::Ui, found: &ArchiveLooseMatch) {
    let pair = &found.result.pair;
    let name = |path: &Path| {
        path.file_stem().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let title = name(&pair.archive.path);
    ui.strong(match name(&pair.loose.path) {
        other if other == title => title,
        other => format!("{title}  /  {other}"),
    });
    for (kind, path, size, system) in [
        (
            "ZIP",
            &pair.archive.path,
            pair.archive.size_bytes,
            &found.archive_system,
        ),
        (
            "Loose file",
            &pair.loose.path,
            pair.loose.size_bytes,
            &found.loose_system,
        ),
    ] {
        let system = system.as_deref().unwrap_or(UNKNOWN_PLATFORM);
        ui.label(format!(
            "{kind} · {system} · {} · {}",
            bytes(size),
            path.display()
        ));
    }
    let member = found.result.member.as_deref();
    if let Some(inside) =
        member.filter(|inside| name(Path::new(inside)) != name(&pair.archive.path))
    {
        ui.label(format!("The file inside the ZIP is named {inside}"));
    }
    ui.collapsing("Details", |ui| {
        if let Some(member) = member {
            ui.label(format!("File inside the ZIP: {member}"));
        }
        if let ArchiveLooseOutcome::SameContents { sha256, size_bytes } = &found.result.outcome {
            ui.label(format!(
                "{size_bytes} bytes, read completely from both copies"
            ));
            ui.monospace(format!("SHA-256 {sha256}"));
        }
    });
}

#[cfg(test)]
mod tests;
