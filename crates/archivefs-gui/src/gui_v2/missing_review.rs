//! "Missing games" review: surfaces the backend's forget-confirmed-missing
//! preview/apply/undo. Eligibility is decided entirely by the core
//! classification; this file only presents it and relays the reviewed token.
use super::{App, Route, Section, backend::Command};
use crate::ui::theme;
use archivefs_core::Database;
use archivefs_core::catalogue_health::{
    ForgetMissingEntry, ForgetMissingPlan, ForgetMissingReceiptSummary, ForgetMissingResult,
    MissingClassification, SourceHealthState, SuddenLoss, list_undoable_forget_missing_receipts,
};
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct MissingReviewState {
    pub plan: Option<Box<ForgetMissingPlan>>,
    pub job: Option<u64>,
    pub confirm: bool,
    /// The person was asked whether the games of a sudden loss are really gone.
    pub confirm_gone: bool,
    pub result: Option<String>,
    pub error: Option<String>,
    /// The receipt of the latest forget this session, kept as a fallback
    /// Undo when the durable list cannot be read.
    pub receipt: Option<PathBuf>,
    /// Receipts on disk that can still be undone (survive a restart).
    pub undoable: Vec<ForgetMissingReceiptSummary>,
    /// False until the durable list has been read, and again after every
    /// forget or undo, so the panel asks for a fresh list.
    pub undoable_loaded: bool,
    pub receipts_inflight: bool,
}

/// Groups shown, in display order. Only the first may be acted on.
pub(super) const GROUPS: [MissingClassification; 6] = [
    MissingClassification::ConfirmedMissing,
    MissingClassification::SubsumedBySet,
    MissingClassification::PossiblyMoved,
    MissingClassification::SourceUnavailable,
    MissingClassification::ScanIncomplete,
    MissingClassification::ReviewRequired,
];

pub(super) fn group_copy(class: MissingClassification) -> (&'static str, &'static str) {
    match class {
        MissingClassification::ConfirmedMissing => (
            "Confirmed missing",
            "The recorded path was absent at preview time, and the latest complete scan recorded it missing with no move candidate. Removal is rechecked before applying.",
        ),
        MissingClassification::SubsumedBySet => (
            "Listed twice",
            "The file is still there, and the library also lists it inside a game folder (such as an arcade set) that counts as one game. Only this extra entry goes; the file and the game folder stay. Removal is rechecked before applying.",
        ),
        MissingClassification::PossiblyMoved => (
            "Possibly moved",
            "At preview time, another catalogued file looked like a possible match. A matching name or size does not prove a move. Review the candidates; nothing is relinked.",
        ),
        MissingClassification::SourceUnavailable => (
            "Source unavailable for verification",
            "At preview time, this source was unavailable for verification: disconnected, disabled, no longer configured, or most of its games disappeared at once. Each entry explains why. Historical missing flags were not reverified; review the source and check again.",
        ),
        MissingClassification::ScanIncomplete => (
            "Scan coverage incomplete",
            "A complete scan does not cover this source: it may need a first scan, a new scan, or a game-scanning role. Earlier missing flags are historical evidence. Review the source and scan only when you choose.",
        ),
        _ => (
            "Needs review",
            "The evidence is not conclusive. Nothing is removed.",
        ),
    }
}

fn source_state_label(state: Option<SourceHealthState>) -> &'static str {
    match state {
        Some(SourceHealthState::Healthy) => "Reachable; recorded scan coverage complete",
        Some(SourceHealthState::SourceUnavailable) => {
            "Unavailable or disabled; entries not verified missing"
        }
        Some(SourceHealthState::NeedsScan) => "Reachable; scan needed",
        Some(SourceHealthState::PartialScan | SourceHealthState::CoverageIncomplete) => {
            "Scan coverage incomplete; entries not verified missing"
        }
        Some(SourceHealthState::RebindRequired) => "Storage identity needs review",
        Some(SourceHealthState::NotGameScanned) => "Not scanned for games",
        None => "Unknown; entries not verified missing",
    }
}

pub(super) fn entries_in(
    plan: &ForgetMissingPlan,
    class: MissingClassification,
) -> Vec<&ForgetMissingEntry> {
    plan.entries
        .iter()
        .filter(|e| e.classification == class)
        .collect()
}

pub(super) fn has_findings(plan: &ForgetMissingPlan) -> bool {
    plan.counts.total > 0
        && plan
            .entries
            .iter()
            .any(|e| e.classification != MissingClassification::NotMissing)
}

// ---- worker side (called from backend.rs) -------------------------------

fn roots() -> Vec<PathBuf> {
    archivefs_core::load_source_folder_configs_default()
        .map(|sources| sources.into_iter().map(|s| s.path).collect())
        .unwrap_or_default()
}

fn db_path() -> Result<PathBuf, String> {
    archivefs_core::default_database_path().map_err(|e| e.to_string())
}

pub(super) fn preview() -> Result<ForgetMissingPlan, String> {
    preview_at(&db_path()?, &roots())
}

/// Keeps the person's word that these games are gone, and that the storage
/// these folder links lead to is the right one, then checks again. They are
/// the ones shown; one that changed since is asked about again.
pub(super) fn confirm_gone(
    losses: &[SuddenLoss],
    storage: &[PathBuf],
) -> Result<ForgetMissingPlan, String> {
    confirm_gone_at(&db_path()?, &roots(), losses, storage)
}

fn confirm_gone_at(
    db: &Path,
    roots: &[PathBuf],
    losses: &[SuddenLoss],
    storage: &[PathBuf],
) -> Result<ForgetMissingPlan, String> {
    {
        let database = Database::open_catalogue_health_read_only(db).map_err(|e| e.to_string())?;
        for loss in losses {
            database
                .confirm_games_gone(loss)
                .map_err(|e| e.to_string())?;
        }
        for link in storage {
            database
                .accept_linked_storage(link)
                .map_err(|e| e.to_string())?;
        }
    }
    preview_at(db, roots)
}

fn preview_at(db: &Path, roots: &[PathBuf]) -> Result<ForgetMissingPlan, String> {
    Database::open_catalogue_health_read_only(db)
        .and_then(|database| {
            database.preview_forget_missing_with_set_members(roots, None, false, None)
        })
        .map_err(|e| e.to_string())
}

/// Re-previews and applies only if the fresh plan is the one the user reviewed.
pub(super) fn apply(reviewed_token: &str) -> Result<ForgetMissingResult, String> {
    apply_at(&db_path()?, &roots(), reviewed_token)
}

fn apply_at(
    db: &Path,
    roots: &[PathBuf],
    reviewed_token: &str,
) -> Result<ForgetMissingResult, String> {
    let mut database = Database::open_or_create(db).map_err(|e| e.to_string())?;
    let plan = database
        .preview_forget_missing_with_set_members(roots, None, false, None)
        .map_err(|e| e.to_string())?;
    if plan.token() != reviewed_token {
        return Err(format!(
            "{}: the library changed since you reviewed it. Nothing was removed. Review again.",
            archivefs_core::catalogue_health::FORGET_PLAN_STALE
        ));
    }
    database
        .apply_forget_confirmed_missing(&plan)
        .map_err(|e| e.to_string())
}

/// Forget receipts beside the library database that can still be undone.
/// Never fails: with no resolvable database there is nothing to list.
pub(super) fn undoable_receipts() -> Vec<ForgetMissingReceiptSummary> {
    db_path()
        .map(|db| list_undoable_forget_missing_receipts(&db))
        .unwrap_or_default()
}

pub(super) fn undo(receipt: &Path) -> Result<usize, String> {
    let mut database = Database::open_or_create(&db_path()?).map_err(|e| e.to_string())?;
    database
        .undo_forget_missing(receipt)
        .map_err(|e| e.to_string())
}

/// Heading over folders whose drive is away or not proven.
pub(super) const STORAGE_CONNECTED_HEADING: &str = "Is this storage connected?";
/// Heading over folders gone from a connected, readable drive.
/// What "These games are really gone…" does, in plain words.
pub(super) const REALLY_GONE_EXPLAINED: &str = "\"These games are really gone\" is your word that you deleted these games yourself, or moved them somewhere EmuWiz does not look. It removes nothing and touches no file: it only lets EmuWiz list them under Confirmed missing, where you review them before anything is forgotten. If the drive was only unplugged, do not use it.";
/// What "Forget confirmed-missing games" does.
pub(super) const FORGET_EXPLAINED: &str = "\"Forget\" removes these games' entries from EmuWiz's list. It deletes no file: game files, artwork, manuals, saves and save states stay exactly where they are, and play history is kept (it is stored apart from the list). Removed with each entry: its name and system as EmuWiz recorded them, its scan records, its catalogue match and any ScreenScraper details. Undo puts every entry and all of that back from the record EmuWiz writes before anything changes. Only games the latest full scan of a connected folder marked missing, with no likely new location, are included; that is checked again just before anything changes, and nothing is removed if the library or a drive changed since.";
pub(super) const FOLDERS_CHANGED_HEADING: &str = "Folders that were renamed, moved or removed";
pub(super) const FOLDERS_CHANGED_ADVICE: &str = "The drive is connected, so these games are not just unplugged. EmuWiz keeps them in your list and removes nothing: find where they went first (scan the folder they were moved to, or let Repair & Recovery look for moved games). Only if you deleted them yourself, say so below.";

/// The Forget preview, line by line: how many entries by system, what goes
/// with them, what stays, and how Undo works.
pub(super) fn forget_preview_lines(plan: &ForgetMissingPlan) -> Vec<String> {
    let mut systems: std::collections::BTreeMap<String, usize> = Default::default();
    let mut removed = (0, 0, 0, 0);
    for entry in plan.removable() {
        let system = entry
            .platform
            .as_deref()
            .map(archivefs_core::platform::display_name_for)
            .unwrap_or("No system")
            .to_string();
        *systems.entry(system).or_default() += 1;
        removed.0 += entry.removes.scan_observations;
        removed.1 += entry.removes.platform_assignments;
        removed.2 += entry.removes.dat_identities + entry.removes.verified_identity_facts;
        removed.3 += entry.removes.screenscraper_enrichments;
    }
    let by_system = systems
        .iter()
        .map(|(system, count)| format!("{system}: {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        format!("Entries: {} ({by_system}).", plural(forgettable(plan))),
        format!(
            "Removed with them: their recorded names and systems, {} scan record(s), {} system choice(s), {} catalogue match record(s), {} ScreenScraper record(s).",
            removed.0, removed.1, removed.2, removed.3
        ),
        "No game file is touched. Artwork, manuals, saves, save states and play history stay as they are.".into(),
        "Undo on this page restores every entry and record exactly as it was.".into(),
    ]
}

/// The one number the page leads with, and what it is made of. Every listed
/// entry is in exactly one group, so the groups add up to it; it is split by
/// whether a scan ever marked the entry missing, because entries on storage
/// that could not be checked were often never marked missing at all.
pub(super) fn headline(plan: &ForgetMissingPlan) -> Vec<String> {
    let listed: Vec<&ForgetMissingEntry> = plan
        .entries
        .iter()
        .filter(|e| e.classification != MissingClassification::NotMissing)
        .collect();
    let marked = listed
        .iter()
        .filter(|e| e.historical_missing_at.is_some())
        .count();
    let mut lines = vec![format!(
        "{} library entries are not confirmed where EmuWiz last saw them. Each is in exactly one group below, and the groups add up to this number.",
        group_number(listed.len())
    )];
    if marked != listed.len() {
        lines.push(format!(
            "{} of them were marked missing by a scan. The other {} were never marked missing: EmuWiz could not check their folder now, so it does not know.",
            group_number(marked),
            group_number(listed.len() - marked)
        ));
    }
    lines
}

/// A count with thousands separators, as on the rest of the page.
fn group_number(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---- UI side -------------------------------------------------------------

/// The games of one kind as a result card: counts by system, and the lines grouped
/// by system so a long list can be searched and saved instead of scrolled through.
fn missing_card(entries: &[&ForgetMissingEntry]) -> crate::ui::result_card::Summary {
    use crate::ui::result_card::{Group, Summary};
    let mut by_system: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for entry in entries {
        let system = entry
            .platform
            .as_deref()
            .map(|id| archivefs_core::platform::display_name_for(id).to_string())
            .unwrap_or_else(|| "No system".to_string());
        by_system.entry(system).or_default().push(format!(
            "{} — {} ({} Storage: {}. Last seen in the catalogue {}.)",
            entry.display_name,
            entry.absolute_path.display(),
            entry.reason,
            source_state_label(entry.source_health),
            entry.last_seen_at
        ));
    }
    let mut systems: Vec<_> = by_system.into_iter().collect();
    // The biggest first, then by name.
    systems.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    Summary {
        headline: format!(
            "{} in {}",
            plural(entries.len()),
            systems_word(systems.len())
        ),
        outcomes: systems
            .iter()
            .map(|(system, lines)| (system.clone(), lines.len()))
            .collect(),
        groups: systems
            .into_iter()
            .map(|(title, lines)| Group { title, lines })
            .collect(),
    }
}

fn systems_word(count: usize) -> String {
    if count == 1 {
        "1 system".to_string()
    } else {
        format!("{count} systems")
    }
}

/// What Forget on this page removes: confirmed missing entries and entries
/// listed twice.
pub(super) fn forgettable(plan: &ForgetMissingPlan) -> usize {
    plan.removable().count()
}

fn plural(n: usize) -> String {
    format!("{n} {}", if n == 1 { "entry" } else { "entries" })
}

impl App {
    pub(super) fn start_missing_preview(&mut self) {
        if self.missing.job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Checking which games are really missing",
            Route::Section(Section::Problems),
            false,
        );
        self.missing.confirm = false;
        self.missing.plan = None;
        self.missing.job = Some(id);
        self.send(id, Command::MissingPreview);
    }

    fn start_confirm_gone(&mut self, losses: Vec<SuddenLoss>, storage: Vec<PathBuf>) {
        if self.missing.job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Checking which games are really missing",
            Route::Section(Section::Problems),
            false,
        );
        self.missing.job = Some(id);
        self.missing.plan = None;
        self.send(id, Command::MissingGone { losses, storage });
    }

    /// Folders that lost most of their games at once: nothing is offered for
    /// removal until the person has looked.
    fn sudden_loss_notice(&mut self, ui: &mut egui::Ui, losses: &[SuddenLoss]) {
        if losses.is_empty() {
            return;
        }
        let known: Vec<SuddenLoss> = losses
            .iter()
            .filter(|loss| loss.place != archivefs_core::catalogue_health::LossPlace::NotAnswered)
            .cloned()
            .collect();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            // Only a drive that is away or unproven is asked about; a folder
            // gone from a connected drive was renamed, moved or removed.
            // One whose drive did not answer in time is not asked about at all:
            // nobody can say yet whether its games are there.
            let maybe_away = known.iter().any(SuddenLoss::maybe_not_connected);
            ui.strong(if known.is_empty() {
                "A drive is busy"
            } else if maybe_away {
                STORAGE_CONNECTED_HEADING
            } else {
                FOLDERS_CHANGED_HEADING
            });
            for loss in losses {
                ui.label(format!("{}.", loss.describe()));
            }
            if known.is_empty() {
                ui.label("Nothing is known about these games yet, so nothing is offered for them. Look again in a moment.");
                return;
            }
            ui.label(if maybe_away {
                "EmuWiz keeps these games in your list and offers no removal for them. Connect the storage and scan the folder again: the games come back by themselves."
            } else {
                FOLDERS_CHANGED_ADVICE
            });
            ui.label(RichText::new(REALLY_GONE_EXPLAINED).color(theme::muted(ui)));
            if ui
                .add_enabled(
                    self.missing.job.is_none(),
                    egui::Button::new("These games are really gone…"),
                )
                .clicked()
            {
                self.missing.confirm_gone = true;
            }
        });
        if self.missing.confirm_gone {
            egui::Window::new("Are these games really gone?")
                .collapsible(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .default_width(420.0)
                .show(ui.ctx(), |ui| {
                    ui.label("Only say yes when the storage is connected and you deleted or moved these games yourself. Nothing is removed yet: they are then listed as confirmed missing, for you to review.");
                    if ui.button("Cancel").clicked() {
                        self.missing.confirm_gone = false;
                    }
                    if ui.button("Yes, they are gone").clicked() {
                        self.missing.confirm_gone = false;
                        self.start_confirm_gone(known.clone(), Vec::new());
                    }
                });
        }
    }

    /// Folder links that lead to another disk than was scanned: the games of
    /// the first one stay until the person says the new one is right.
    fn other_storage_notice(&mut self, ui: &mut egui::Ui, links: &[PathBuf]) {
        if links.is_empty() {
            return;
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("Other storage than before");
            for link in links {
                ui.label(format!(
                    "{} leads to other storage than the one EmuWiz scanned.",
                    link.display()
                ));
            }
            ui.label("EmuWiz keeps the games of the storage that was there before. If it is only disconnected, connect it. If you replaced it, say so and scan the folder again: games that are not on it are then listed as missing.");
            if ui
                .add_enabled(
                    self.missing.job.is_none(),
                    egui::Button::new("I replaced this storage"),
                )
                .clicked()
            {
                self.start_confirm_gone(Vec::new(), links.to_vec());
            }
        });
    }

    fn start_missing_apply(&mut self, token: String) {
        if self.missing.job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Forgetting confirmed-missing catalogue entries",
            Route::Section(Section::Problems),
            false,
        );
        self.missing.job = Some(id);
        self.missing.confirm = false;
        self.send(id, Command::MissingApply { token });
    }

    fn start_missing_undo(&mut self, receipt: PathBuf) {
        if self.missing.job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Restoring forgotten catalogue entries",
            Route::Section(Section::Problems),
            false,
        );
        self.missing.job = Some(id);
        self.send(id, Command::MissingUndo { receipt });
    }

    /// Reads the durable Undo list (untracked: it is housekeeping, not an
    /// operation the person asked for).
    fn start_missing_receipts(&mut self) {
        if self.missing.receipts_inflight {
            return;
        }
        self.missing.receipts_inflight = true;
        if !self.send(0, Command::MissingReceipts) {
            self.missing.receipts_inflight = false;
            self.missing.undoable_loaded = true;
        }
    }

    /// The untracked receipts job (id 0) ended without an answer: give up for
    /// now, so the panel does not re-request it every frame; the next forget
    /// or undo asks again.
    pub(super) fn missing_receipts_failed(&mut self) {
        self.missing.receipts_inflight = false;
        self.missing.undoable_loaded = true;
    }

    pub(super) fn missing_receipts_loaded(&mut self, receipts: Vec<ForgetMissingReceiptSummary>) {
        self.missing.receipts_inflight = false;
        self.missing.undoable_loaded = true;
        self.missing.undoable = receipts;
    }

    /// Called from the event loop when a missing-review job fails.
    pub(super) fn missing_failed(&mut self, error: &str) {
        self.missing.job = None;
        self.missing.confirm = false;
        // A stale/failed apply must show a fresh preview, not the old one.
        self.missing.plan = None;
        self.missing.error = Some(error.to_string());
    }

    pub(super) fn missing_review_panel(&mut self, ui: &mut egui::Ui) {
        if !self.missing.undoable_loaded {
            self.start_missing_receipts();
        }
        if self.missing.plan.is_none() && self.missing.job.is_none() && self.missing.error.is_none()
        {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Missing games review");
                ui.label("Saved missing flags describe earlier scans. Opening this page does not reverify them. Request a read-only check of recorded paths and source availability when you are ready.");
                if ui.button("Check missing-game evidence").clicked() {
                    self.start_missing_preview();
                }
            });
        }
        if let Some(error) = self.missing.error.clone() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Missing games review");
                ui.colored_label(theme::warning(ui), "The missing-game operation could not finish. Check the source drive and review Activity before trying again.");
                crate::ui::components::technical_details(ui, "missing_review_error", |ui| { ui.label(&error); });
                if ui.button("Review game folders").clicked() { self.go(Route::Section(Section::Sources)); }
                if ui.button("Open Activity details").clicked() { self.go(Route::Section(Section::Activity)); }
                if ui.add_enabled(self.missing.job.is_none(), egui::Button::new("Check again")).clicked() {
                    self.missing.error = None;
                    self.missing.plan = None;
                    self.start_missing_preview();
                }
            });
        }
        if let Some(message) = self.missing.result.clone() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Missing games");
                ui.label(message);
                // The durable list below offers this receipt too; the
                // in-memory button is only a fallback when it does not.
                let listed = self.missing.receipt.as_ref().is_some_and(|receipt| {
                    self.missing
                        .undoable
                        .iter()
                        .any(|entry| &entry.receipt_path == receipt)
                });
                if let Some(receipt) = self.missing.receipt.clone().filter(|_| !listed) {
                    if ui
                        .add_enabled(
                            self.missing.job.is_none(),
                            egui::Button::new("Undo — restore these entries"),
                        )
                        .clicked()
                    {
                        self.start_missing_undo(receipt.clone());
                    }
                    ui.collapsing("Details", |ui| {
                        ui.monospace(format!("Undo receipt: {}", receipt.display()));
                    });
                }
            });
        }
        if !self.missing.undoable.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Forgotten games you can restore");
                ui.label("Each forget is journalled beside the library database, so Undo stays available after a restart. Undo puts the catalogue entries back; no game files are created or changed.");
                for entry in self.missing.undoable.clone() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} · {}", entry.created_at, plural(entry.forgotten)));
                        if ui
                            .add_enabled(
                                self.missing.job.is_none(),
                                egui::Button::new(format!("Undo — restore {}", plural(entry.forgotten))),
                            )
                            .clicked()
                        {
                            self.start_missing_undo(entry.receipt_path.clone());
                        }
                    });
                    ui.collapsing(format!("Details — {}", entry.created_at), |ui| {
                        ui.monospace(format!("Undo receipt: {}", entry.receipt_path.display()));
                    });
                }
            });
        }
        if self.missing.job.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.small("Checking or updating the game list… No game files are deleted.");
            });
        }
        // The review appears once its evidence is available.
        let Some(plan) = self.missing.plan.clone() else {
            return;
        };
        ui.small(format!("Evidence preview completed: {}", plan.checked_at));
        ui.label("This is a snapshot of the check, not a live monitor. Historical scan dates below are unchanged; unreachable or incompletely scanned records have not been freshly verified missing.");
        if ui
            .add_enabled(
                self.missing.job.is_none(),
                egui::Button::new("Check evidence again"),
            )
            .clicked()
        {
            self.start_missing_preview();
            return;
        }
        self.sudden_loss_notice(ui, &plan.unconfirmed_losses);
        self.other_storage_notice(ui, &plan.other_storage);
        if !has_findings(&plan) {
            ui.label("No missing-game findings in this preview.");
            return;
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.heading("Missing games");
            for line in headline(&plan) {
                ui.strong(line);
            }
            ui.label("This preview combines recorded scan evidence with path and source checks made at preview time. Only confirmed-missing entries and entries listed twice are eligible for removal, with another check before applying. Your game files, artwork, saves and manuals are never touched.");
            for class in GROUPS {
                let entries = entries_in(&plan, class);
                if entries.is_empty() {
                    continue;
                }
                let (title, why) = group_copy(class);
                ui.add_space(6.0);
                egui::CollapsingHeader::new(RichText::new(format!("{title} ({})", entries.len())).strong())
                    .id_salt(("missing_group", title))
                    .default_open(class == MissingClassification::ConfirmedMissing)
                    .show(ui, |ui| {
                        ui.label(why);
                        // Counts by system, the games behind one collapsed disclosure that
                        // can be searched and saved, never one endless list.
                        let card = missing_card(&entries);
                        crate::ui::result_card::show(ui, ("missing_card", title), &card, false);
                    });
            }
            let confirmed = forgettable(&plan);
            if confirmed == 0 {
                ui.add_space(6.0);
                ui.label("Nothing can be removed safely right now.");
            } else {
                let removes = plan.removable().fold((0, 0, 0), |a, e| {
                    (
                        a.0 + e.removes.platform_assignments + e.removes.scan_observations,
                        a.1 + e.removes.dat_identities + e.removes.verified_identity_facts,
                        a.2 + e.removes.screenscraper_enrichments,
                    )
                });
                ui.add_space(6.0);
                ui.label(FORGET_EXPLAINED);
                ui.label(format!(
                    "Removing them also clears {} scan/platform record(s), {} identity record(s) and {} ScreenScraper record(s). You can undo this.",
                    removes.0, removes.1, removes.2
                ));
                ui.add_enabled_ui(self.missing.job.is_none(), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(if plan.counts.subsumed_by_set == 0 {
                                    format!("Forget {confirmed} confirmed-missing games…")
                                } else {
                                    format!("Forget {}…", plural(confirmed))
                                })
                                .strong(),
                            )
                            .fill(theme::primary_action_fill(ui))
                            .min_size(egui::vec2(180.0, 44.0)),
                        )
                        .clicked()
                    {
                        // The previous forget's result and Undo stay visible:
                        // opening (or cancelling) the dialog changes nothing.
                        self.missing.confirm = true;
                    }
                });
            }
        });
        if self.missing.confirm {
            let confirmed = forgettable(&plan);
            crate::ui::components::centered_window("Forget missing games?")
                .collapsible(false)
                .resizable(true)
                .default_width(420.0)
                .max_width((ui.ctx().content_rect().width() - 40.0).max(240.0))
                .vscroll(true)
                .show(ui.ctx(), |ui| {
                    ui.label(format!(
                        "Remove {} from EmuWiz's catalogue? No game files are deleted, and you can undo this.",
                        plural(confirmed)
                    ));
                    for line in forget_preview_lines(&plan) {
                        ui.label(line);
                    }
                    ui.label("The check is repeated just before anything changes. If the library changed since you reviewed it, nothing is removed.");
                    if ui.button("Cancel").clicked() {
                        self.missing.confirm = false;
                    }
                    if ui.button(format!("Forget {}", plural(confirmed))).clicked() {
                        let token = plan.token();
                        self.start_missing_apply(token);
                    }
                });
        }
    }

    pub(super) fn missing_apply_done(&mut self, result: ForgetMissingResult) {
        self.missing.job = None;
        self.missing.plan = None;
        self.missing.error = None;
        self.missing.result = Some(match &result.receipt_path {
            Some(_) => format!(
                "Forgot {}. No files were deleted.",
                plural(result.forgotten)
            ),
            None if result.not_checked.is_empty() => "Nothing to forget.".into(),
            None => "Nothing was forgotten.".into(),
        });
        if !result.not_checked.is_empty()
            && let Some(said) = &mut self.missing.result
        {
            said.push_str(&format!(
                " Left as they were, because their drive gave no clear answer: {}.",
                plural(result.not_checked.len())
            ));
        }
        // "Nothing to forget" wrote no receipt: the earlier one is still the
        // one that can be undone.
        if let Some(receipt) = result.receipt_path {
            self.missing.receipt = Some(receipt);
        }
        self.missing.undoable_loaded = false;
        self.load(false);
    }

    pub(super) fn missing_undo_done(&mut self, restored: usize) {
        self.missing.job = None;
        self.missing.plan = None;
        self.missing.receipt = None;
        self.missing.undoable_loaded = false;
        self.missing.result = Some(format!(
            "Restored {} to EmuWiz's game list. No game files were recreated or changed.",
            plural(restored)
        ));
        self.load(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::{Archive, Config, scan_and_persist};
    use std::fs;

    struct Fixture {
        temp: tempfile::TempDir,
        roots: Vec<PathBuf>,
        db: Database,
    }
    impl Fixture {
        fn db_path(&self) -> PathBuf {
            self.temp.path().join("library.sqlite3")
        }
        fn scan(&mut self) {
            scan_and_persist(
                &mut self.db,
                &Config {
                    configured_source_roots: Some(self.roots.clone()),
                    source_folders: self.roots.clone(),
                    mount_root: self.temp.path().join("mounts"),
                    ratarmount_bin: "ratarmount".into(),
                    master_rom_root: None,
                },
                "test",
            )
            .unwrap();
        }
        fn count(&self) -> i64 {
            rusqlite::Connection::open(self.db_path())
                .unwrap()
                .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
                .unwrap()
        }
    }

    /// `gone.zip` was scanned then deleted (confirmed missing); `kept.zip` stays.
    fn fixture() -> (Fixture, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        fs::create_dir_all(&root).unwrap();
        let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let sid = db.list_source_folders().unwrap()[0].id;
        let mut gone = PathBuf::new();
        for name in ["gone.zip", "kept.zip"] {
            let p = root.join(name);
            fs::write(&p, b"rom bytes").unwrap();
            let a = Archive::from_path_in_root(&p, &root).unwrap();
            db.upsert_archive(sid, &root, &a).unwrap();
            if name == "gone.zip" {
                gone = p;
            }
        }
        let mut f = Fixture {
            temp,
            roots: vec![root],
            db,
        };
        f.scan();
        fs::remove_file(&gone).unwrap();
        f.scan();
        (f, gone)
    }

    fn panel_frame(context: &egui::Context, app: &mut App, size: [f32; 2]) -> egui::FullOutput {
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0], size[1]),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.missing_review_panel(ui));
            },
        )
    }

    #[test]
    fn the_page_leads_with_one_number_its_groups_add_up_to_and_says_which_were_never_marked() {
        let (mut f, _) = fixture();
        // A second folder with an entry that no scan ever marked missing,
        // whose storage is then away.
        let away = f.temp.path().join("away");
        fs::create_dir_all(&away).unwrap();
        f.db.register_source_folders(&[f.roots[0].clone(), away.clone()])
            .unwrap();
        let sid =
            f.db.list_source_folders()
                .unwrap()
                .into_iter()
                .find(|s| s.path == away)
                .unwrap()
                .id;
        let p = away.join("never-marked.zip");
        fs::write(&p, b"rom bytes").unwrap();
        let a = Archive::from_path_in_root(&p, &away).unwrap();
        f.db.upsert_archive(sid, &away, &a).unwrap();
        fs::remove_file(&p).unwrap();
        fs::remove_dir(&away).unwrap();
        f.roots.push(away);
        let plan = f.db.preview_forget_confirmed_missing(&f.roots).unwrap();
        let listed = plan
            .entries
            .iter()
            .filter(|e| e.classification != MissingClassification::NotMissing)
            .count();
        let grouped: usize = GROUPS.iter().map(|c| entries_in(&plan, *c).len()).sum();
        let other = plan
            .entries
            .iter()
            .filter(|e| {
                e.classification != MissingClassification::NotMissing
                    && !GROUPS.contains(&e.classification)
            })
            .count();
        assert_eq!(other, 0, "the page shows a group for every listed entry");
        assert_eq!(grouped, listed, "every entry is in exactly one group");
        let lines = headline(&plan);
        assert!(
            lines[0].starts_with(&format!("{listed} library entries")),
            "{lines:?}"
        );
        let marked = plan
            .entries
            .iter()
            .filter(|e| e.historical_missing_at.is_some())
            .count();
        assert!(marked >= 1 && marked < listed, "{marked} of {listed}");
        assert!(
            lines[1].starts_with(&format!("{marked} of them were marked missing"))
                && lines[1].contains(&format!(
                    "The other {} were never marked missing",
                    listed - marked
                )),
            "{lines:?}"
        );
        assert_eq!(group_number(37356), "37,356");
        assert_eq!(group_number(999), "999");
    }

    #[test]
    fn opening_review_does_not_start_a_filesystem_preview() {
        for size in [[1024.0, 600.0], [1440.0, 900.0]] {
            let context = egui::Context::default();
            context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
            let mut app = super::super::tests::fixture(&context);
            panel_frame(&context, &mut app, size);
            let output = panel_frame(&context, &mut app, size);
            assert!(app.missing.job.is_none());
            assert!(super::super::tests::page_reachability::visible_text(
                &output,
                "Check missing-game evidence"
            ));
        }
    }

    #[test]
    fn offline_snapshot_shows_its_age_and_no_removal_action_at_both_window_sizes() {
        use super::super::tests::page_reachability::visible_text;
        let (f, _) = fixture();
        fs::rename(&f.roots[0], f.temp.path().join("offline")).unwrap();
        let mut plan = preview_at(&f.db_path(), &f.roots).unwrap();
        plan.checked_at = "2026-10-26 10:00:00 UTC".into();
        for size in [[1024.0, 600.0], [1440.0, 900.0]] {
            let context = egui::Context::default();
            context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
            let mut app = super::super::tests::fixture(&context);
            app.missing.plan = Some(Box::new(plan.clone()));
            panel_frame(&context, &mut app, size);
            let output = panel_frame(&context, &mut app, size);
            assert!(visible_text(&output, "2026-10-26 10:00:00 UTC"));
            assert!(visible_text(&output, "not been freshly verified missing"));
            assert!(visible_text(
                &output,
                "Source unavailable for verification (2)"
            ));
            assert!(visible_text(
                &output,
                "Nothing can be removed safely right now."
            ));
            assert!(visible_text(&output, "Check evidence again"));
            assert!(!visible_text(&output, "Forget 1 confirmed-missing"));
            assert!(app.missing.job.is_none());
            assert!(!app.missing.confirm);
        }
        assert_eq!(f.count(), 2);
    }

    #[test]
    fn disabled_but_reachable_source_is_explained_without_claiming_it_is_offline() {
        let (mut f, _) = fixture();
        assert!(f.roots[0].is_dir());
        f.db.sync_source_enablement(&[(f.roots[0].clone(), false)])
            .unwrap();
        let plan = preview_at(&f.db_path(), &f.roots).unwrap();
        assert_eq!(plan.counts.confirmed_missing, 0);
        let entries = entries_in(&plan, MissingClassification::SourceUnavailable);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].reason.contains("disabled"));
        let (title, copy) = group_copy(entries[0].classification);
        assert_eq!(title, "Source unavailable for verification");
        assert!(copy.contains("disabled"));
        assert!(!copy.contains("could not be reached"));
        assert_eq!(f.count(), 2);
    }

    #[test]
    fn incomplete_coverage_heading_does_not_invent_a_failed_scan() {
        assert_eq!(
            group_copy(MissingClassification::ScanIncomplete).0,
            "Scan coverage incomplete"
        );
    }

    #[test]
    fn confirmed_group_holds_only_the_vanished_game() {
        let (f, _) = fixture();
        let plan = preview_at(&f.db_path(), &f.roots).unwrap();
        assert!(has_findings(&plan));
        let confirmed = entries_in(&plan, MissingClassification::ConfirmedMissing);
        assert_eq!(confirmed.len(), 1);
        assert!(confirmed[0].absolute_path.ends_with("gone.zip"));
        assert!(entries_in(&plan, MissingClassification::PossiblyMoved).is_empty());
    }

    #[test]
    fn unreachable_source_offers_nothing_to_forget() {
        let (f, _) = fixture();
        fs::rename(&f.roots[0], f.temp.path().join("offline")).unwrap();
        let plan = preview_at(&f.db_path(), &f.roots).unwrap();
        assert_eq!(plan.counts.confirmed_missing, 0);
        assert_eq!(
            entries_in(&plan, MissingClassification::SourceUnavailable).len(),
            2
        );
    }

    #[test]
    fn stale_token_removes_nothing() {
        let (mut f, gone) = fixture();
        let token = preview_at(&f.db_path(), &f.roots).unwrap().token();
        fs::write(&gone, b"rom bytes").unwrap(); // user restored the file
        f.scan();
        let error = apply_at(&f.db_path(), &f.roots, &token).unwrap_err();
        assert!(error.starts_with(archivefs_core::catalogue_health::FORGET_PLAN_STALE));
        assert_eq!(f.count(), 2);
    }

    #[test]
    fn apply_then_undo_round_trips_and_keeps_files() {
        let (f, _) = fixture();
        let token = preview_at(&f.db_path(), &f.roots).unwrap().token();
        let result = apply_at(&f.db_path(), &f.roots, &token).unwrap();
        assert_eq!(result.forgotten, 1);
        assert_eq!(f.count(), 1);
        assert!(f.roots[0].join("kept.zip").exists());
        let receipt = result.receipt_path.unwrap();
        // a second apply of the same token has nothing left to forget
        assert!(apply_at(&f.db_path(), &f.roots, &token).is_err());
        let mut db = Database::open_or_create(f.db_path()).unwrap();
        assert_eq!(db.undo_forget_missing(&receipt).unwrap(), 1);
        assert_eq!(f.count(), 2);
    }

    const PANEL: [f32; 2] = [1280.0, 1200.0];

    fn click_text(context: &egui::Context, app: &mut App, label: &str) {
        context.style_mut(|style| style.animation_time = 0.0);
        panel_frame(context, app, PANEL);
        let layout = panel_frame(context, app, PANEL);
        let point = super::super::tests::text_bounds(&layout, label)
            .first()
            .unwrap_or_else(|| {
                panic!(
                    "{label} not on screen: {:?}",
                    super::super::tests::text(&layout)
                )
            })
            .center();
        for pressed in [true, false] {
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(PANEL[0], PANEL[1]),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(point),
                        egui::Event::PointerButton {
                            pos: point,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.missing_review_panel(ui));
                },
            );
        }
        panel_frame(context, app, PANEL);
    }

    fn forgot(receipt: Option<PathBuf>, forgotten: usize) -> ForgetMissingResult {
        ForgetMissingResult {
            forgotten,
            archive_ids: Vec::new(),
            removed: Default::default(),
            not_checked: Vec::new(),
            receipt_path: receipt,
        }
    }

    /// NW2-B-02: opening the "Forget…" dialog, and cancelling it, must not
    /// hide the previous forget's Undo.
    #[test]
    fn nw2_b02_undo_stays_offered_after_forget_is_clicked_and_cancelled() {
        use super::super::tests::page_reachability::visible_text;
        let (f, _) = fixture();
        let plan = preview_at(&f.db_path(), &f.roots).unwrap();
        let context = egui::Context::default();
        context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
        let mut app = super::super::tests::fixture(&context);
        app.missing.undoable_loaded = true;
        let receipt = f
            .temp
            .path()
            .join("library.sqlite3.forget-missing-earlier.json");
        app.missing_apply_done(forgot(Some(receipt.clone()), 1));
        assert_eq!(app.missing.receipt.as_deref(), Some(receipt.as_path()));
        app.missing.undoable_loaded = true;
        app.missing.plan = Some(Box::new(plan));
        let output = panel_frame(&context, &mut app, PANEL);
        assert!(visible_text(&output, "Undo — restore these entries"));

        click_text(&context, &mut app, "Forget 1 confirmed-missing games…");
        assert!(app.missing.confirm, "the dialog opened");
        let output = panel_frame(&context, &mut app, PANEL);
        assert!(
            app.missing.result.is_some(),
            "the previous result was cleared"
        );
        assert!(visible_text(&output, "Undo — restore these entries"));
        // Before applying: what goes, what stays, and Undo.
        assert!(visible_text(&output, "Entries: 1 entry ("));
        assert!(visible_text(
            &output,
            "No game file is touched. Artwork, manuals, saves, save states and play history stay as they are."
        ));
        assert!(visible_text(
            &output,
            "Undo on this page restores every entry and record exactly as it was."
        ));

        click_text(&context, &mut app, "Cancel");
        assert!(!app.missing.confirm, "the dialog closed");
        let output = panel_frame(&context, &mut app, PANEL);
        assert!(visible_text(&output, "Undo — restore these entries"));
        assert_eq!(app.missing.receipt.as_deref(), Some(receipt.as_path()));
        assert_eq!(f.count(), 2, "nothing was forgotten");
    }

    /// NW2-B-02: a later apply with nothing to forget writes no receipt and
    /// must not discard the earlier one.
    #[test]
    fn nw2_b02_nothing_to_forget_keeps_the_earlier_undo_receipt() {
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.missing.undoable_loaded = true;
        let earlier = PathBuf::from("/library/library.sqlite3.forget-missing-earlier.json");
        app.missing_apply_done(forgot(Some(earlier.clone()), 3));
        assert!(!app.missing.undoable_loaded, "the durable list is re-read");
        app.missing.undoable_loaded = true;
        app.missing_apply_done(forgot(None, 0));
        assert_eq!(app.missing.receipt.as_deref(), Some(earlier.as_path()));
        assert_eq!(app.missing.result.as_deref(), Some("Nothing to forget."));
        assert!(!app.missing.undoable_loaded);
    }

    /// NW2-B-02: after a restart, the receipt journalled beside the database
    /// is listed from disk and Undo is offered; once undone it is not.
    #[test]
    fn nw2_b02_fresh_app_offers_undo_for_receipts_found_on_disk() {
        use super::super::tests::page_reachability::visible_text;
        let (f, _) = fixture();
        let token = preview_at(&f.db_path(), &f.roots).unwrap().token();
        let result = apply_at(&f.db_path(), &f.roots, &token).unwrap();
        let receipt = result.receipt_path.clone().unwrap();
        assert_eq!(f.count(), 1);
        // A stray file that only resembles a receipt, and a symlink, are skipped.
        fs::write(
            f.temp
                .path()
                .join("library.sqlite3.forget-missing-garbage.json"),
            b"not a receipt",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            &receipt,
            f.temp
                .path()
                .join("library.sqlite3.forget-missing-link.json"),
        )
        .unwrap();

        let listed = list_undoable_forget_missing_receipts(&f.db_path());
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].receipt_path, receipt);
        assert_eq!(listed[0].forgotten, 1);
        assert!(!listed[0].created_at.is_empty());

        // A fresh app, as after a restart: only what the worker read from disk.
        let context = egui::Context::default();
        context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
        let mut app = super::super::tests::fixture(&context);
        app.missing.receipts_inflight = true;
        app.missing_receipts_loaded(listed);
        assert!(app.missing.undoable_loaded);
        assert!(!app.missing.receipts_inflight);
        panel_frame(&context, &mut app, PANEL);
        let output = panel_frame(&context, &mut app, PANEL);
        assert!(visible_text(&output, "Forgotten games you can restore"));
        assert!(visible_text(&output, "Undo — restore 1 entry"));
        assert!(visible_text(&output, "Check missing-game evidence"));

        click_text(&context, &mut app, "Undo — restore 1 entry");
        assert!(
            app.missing.job.is_some(),
            "Undo started from the durable list"
        );

        // Once undone, the receipt is marked and no longer listed.
        let mut db = Database::open_or_create(f.db_path()).unwrap();
        assert_eq!(db.undo_forget_missing(&receipt).unwrap(), 1);
        assert_eq!(f.count(), 2);
        assert!(list_undoable_forget_missing_receipts(&f.db_path()).is_empty());
        // Another database's receipt is never offered here.
        assert!(
            list_undoable_forget_missing_receipts(&f.temp.path().join("other.sqlite3")).is_empty()
        );
    }

    /// Review of NW2-B-02: if the untracked receipts job dies, the panel
    /// stops waiting for it (no re-request every frame) and the next forget
    /// or undo asks again.
    #[test]
    fn nw2_b02_worker_death_releases_the_receipts_request() {
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.missing.receipts_inflight = true;
        app.missing.undoable_loaded = false;
        let (sender, receiver) = std::sync::mpsc::channel();
        app.backend.rx = receiver;
        sender
            .send(super::super::backend::Event::Finished {
                id: 0,
                outcome: Err("The background operation stopped unexpectedly.".into()),
            })
            .unwrap();
        app.poll(&context);
        assert!(!app.missing.receipts_inflight);
        assert!(app.missing.undoable_loaded, "not re-requested every frame");
        app.missing_apply_done(forgot(None, 0));
        assert!(
            !app.missing.undoable_loaded,
            "asked again after the next apply"
        );
    }

    #[test]
    fn a_folder_that_lost_most_games_asks_about_its_storage_before_any_removal() {
        let (mut f, _) = fixture();
        // Marks are told apart by the second they were made in.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let folder = f.roots[0].join("atari2600");
        fs::create_dir(&folder).unwrap();
        for number in 0..12 {
            fs::write(
                folder.join(format!("Game {number}.zip")),
                format!("{number}"),
            )
            .unwrap();
        }
        f.scan();
        let before = preview_at(&f.db_path(), &f.roots).unwrap();
        use super::super::tests::page_reachability::visible_text;
        // The disk behind the folder is not connected: only its place is there.
        fs::rename(&folder, f.temp.path().join("disk")).unwrap();
        fs::create_dir(&folder).unwrap();
        f.scan();
        let plan = preview_at(&f.db_path(), &f.roots).unwrap();
        assert_eq!(
            plan.counts.confirmed_missing, before.counts.confirmed_missing,
            "none of the twelve is offered"
        );
        assert_eq!(plan.unconfirmed_losses.len(), 1);

        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.missing.undoable_loaded = true;
        app.missing.plan = Some(Box::new(plan.clone()));
        panel_frame(&context, &mut app, PANEL);
        let output = panel_frame(&context, &mut app, PANEL);
        assert!(visible_text(&output, "Is this storage connected?"));
        assert!(visible_text(&output, "12 of 13 games"));
        click_text(&context, &mut app, "These games are really gone…");
        assert!(
            app.missing.confirm_gone,
            "asked once more, nothing done yet"
        );
        assert!(app.missing.job.is_none());

        let after = confirm_gone_at(&f.db_path(), &f.roots, &plan.unconfirmed_losses, &[]).unwrap();
        assert!(after.unconfirmed_losses.is_empty());
        assert_eq!(
            after.counts.confirmed_missing,
            before.counts.confirmed_missing + 12
        );

        // A folder link onto another disk is asked about by itself.
        app.missing.confirm_gone = false;
        let mut plan = after;
        plan.other_storage = vec!["/emuwiz-test/games/nes".into()];
        app.missing.plan = Some(Box::new(plan));
        let output = panel_frame(&context, &mut app, PANEL);
        assert!(visible_text(&output, "Other storage than before"));
        click_text(&context, &mut app, "I replaced this storage");
        assert!(app.missing.job.is_some());
    }

    #[test]
    fn clean_library_has_no_findings() {
        let (mut f, gone) = fixture();
        fs::write(&gone, b"rom bytes").unwrap();
        f.scan();
        assert!(!has_findings(&preview_at(&f.db_path(), &f.roots).unwrap()));
    }
}
