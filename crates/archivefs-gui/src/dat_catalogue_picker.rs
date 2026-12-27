//! Shared, explicit DAT catalogue selection for task-oriented GUI workflows.
//!
//! The picker owns only the transient inventory/loading state.  A workflow
//! owns the selected [`CatalogueRef`], so leaving and returning to a page can
//! preserve that choice without creating a global active-DAT preference.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::dat::catalogue_selection::{
    CatalogueAvailability, CatalogueInventoryInputs, CatalogueProvenance, CatalogueRef,
    CatalogueStore, EvidenceValue, InstalledCatalogueSummary, list_installed_catalogues,
};
use archivefs_core::dat::limits::DatLimits;
use archivefs_core::dat::managed_sources::{
    ManagedDatSources, default_managed_dat_sources_config_path, load_managed_dat_sources_from,
};
use archivefs_core::dat::sources::{
    DatSourceRegistry, default_dat_sources_config_path, load_dat_sources_config_from,
};
use archivefs_core::dat::updates::managed_dat_root;
use eframe::egui;

use crate::ui::{components as widgets, theme};

pub(crate) mod listing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatCatalogueWorkflow {
    Verify,
    Repair,
    PlayingLibrary,
    MameHealth,
    MameReconstruction,
    TosecInventory,
}

impl DatCatalogueWorkflow {
    fn label(self) -> &'static str {
        match self {
            Self::Verify => "Verify Games",
            Self::Repair => "Repair Review",
            Self::PlayingLibrary => "Build Playing Library",
            Self::MameHealth => "MAME Collection Health",
            Self::MameReconstruction => "MAME Reconstruction",
            Self::TosecInventory => "TOSEC Collection Inventory",
        }
    }

    fn capability(self, summary: &InstalledCatalogueSummary) -> bool {
        match self {
            Self::Verify => summary.capabilities.verify,
            Self::Repair => summary.capabilities.repair,
            Self::PlayingLibrary => summary.capabilities.single_catalogue_1g1r,
            Self::MameHealth | Self::MameReconstruction => {
                summary.capabilities.verify
                    && (summary.ecosystem.confirmed()
                        == Some(&archivefs_core::dat::model::DatEcosystem::MAMEArcade)
                        // Local registration records no parsed ecosystem. It is
                        // a candidate only; the worker must establish listxml
                        // arcade identity before inspecting the collection.
                        || summary.store == CatalogueStore::LocalRegistry
                            && matches!(summary.ecosystem, EvidenceValue::Unknown)
                            && !matches!(summary.availability, CatalogueAvailability::AggregateFolder { .. }))
            }
            Self::TosecInventory => {
                summary.capabilities.verify
                    && matches!(
                        summary.provenance,
                        CatalogueProvenance::TosecReleasePackProjection { .. }
                    )
            }
        }
    }
}

/// Owned inputs used to resolve a selected reference after the user has
/// explicitly chosen it.  Keeping these beside the inventory means pages do
/// not reconstruct a second DAT-selection model.
#[derive(Debug, Clone)]
pub(crate) struct CatalogueInventorySnapshot {
    pub(crate) local_registry: DatSourceRegistry,
    pub(crate) managed_sources: ManagedDatSources,
    pub(crate) managed_root: PathBuf,
}

impl CatalogueInventorySnapshot {
    pub(crate) fn inputs(&self) -> CatalogueInventoryInputs<'_> {
        CatalogueInventoryInputs {
            local_registry: &self.local_registry,
            managed_sources: &self.managed_sources,
            managed_root: &self.managed_root,
            limits: DatLimits::default(),
        }
    }
}

struct LoadedInventory {
    summaries: Vec<InstalledCatalogueSummary>,
    snapshot: CatalogueInventorySnapshot,
}

enum InventoryMessage {
    Loaded(u64, Result<LoadedInventory, String>),
}

/// Transient loading and rendering state for the shared picker.
#[derive(Default)]
pub(crate) struct DatCataloguePickerState {
    summaries: Vec<InstalledCatalogueSummary>,
    snapshot: Option<CatalogueInventorySnapshot>,
    receiver: Option<Receiver<InventoryMessage>>,
    generation: u64,
    loaded: bool,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    listing: listing::State,
    listing_key: Option<(u64, usize, DatCatalogueWorkflow, Option<String>)>,
    simple_platform: Option<String>,
}

impl Clone for DatCataloguePickerState {
    fn clone(&self) -> Self {
        Self {
            summaries: self.summaries.clone(),
            snapshot: self.snapshot.clone(),
            receiver: None,
            generation: self.generation,
            loaded: self.loaded,
            loading: self.loading,
            error: self.error.clone(),
            listing: self.listing.clone(),
            listing_key: self.listing_key.clone(),
            simple_platform: self.simple_platform.clone(),
        }
    }
}

impl DatCataloguePickerState {
    pub(crate) fn ensure_loaded(&mut self) {
        if !self.loaded && !self.loading && self.error.is_none() {
            self.start_load();
        }
    }

    pub(crate) fn refresh(&mut self) {
        self.start_load();
    }

    fn start_load(&mut self) {
        self.start_load_with(None);
    }

    /// Use the page's current registry, including reviewed but unsaved edits.
    pub(crate) fn ensure_loaded_with(&mut self, snapshot: CatalogueInventorySnapshot) {
        if !self.loaded && !self.loading && self.error.is_none() {
            self.start_load_with(Some(snapshot));
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.receiver = None;
        self.loaded = false;
        self.loading = false;
        self.error = None;
        self.summaries.clear();
    }

    fn start_load_with(&mut self, snapshot: Option<CatalogueInventorySnapshot>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.loaded = false;
        self.error = None;
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = match snapshot {
                Some(snapshot) => Ok(LoadedInventory {
                    summaries: list_installed_catalogues(snapshot.inputs()),
                    snapshot,
                }),
                None => load_inventory().map_err(|error| error.to_string()),
            };
            let _ = sender.send(InventoryMessage::Loaded(generation, result));
        });
    }

    /// Drain the worker and return whether the visible state changed.
    pub(crate) fn poll(&mut self) -> bool {
        let Some(receiver) = self.receiver.as_ref() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(InventoryMessage::Loaded(generation, result)) => {
                self.receiver = None;
                self.loading = false;
                if generation != self.generation {
                    return false;
                }
                match result {
                    Ok(loaded) => {
                        self.summaries = loaded.summaries;
                        self.snapshot = Some(loaded.snapshot);
                        self.error = None;
                        self.loaded = true;
                    }
                    Err(error) => self.error = Some(error),
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.loading = false;
                self.error = Some("the catalogue worker stopped unexpectedly".to_string());
                true
            }
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        // Publication is a new presentation snapshot even though the worker
        // carries the generation captured when loading started.
        self.generation
            .wrapping_mul(2)
            .wrapping_add(u64::from(self.loaded))
    }

    pub(crate) fn snapshot(&self) -> Option<CatalogueInventorySnapshot> {
        self.snapshot.clone()
    }

    pub(crate) fn summaries(&self) -> &[InstalledCatalogueSummary] {
        &self.summaries
    }

    pub(crate) fn is_usable(
        &self,
        workflow: DatCatalogueWorkflow,
        reference: &CatalogueRef,
    ) -> bool {
        let Some(summary) = self
            .summaries
            .iter()
            .find(|row| &row.reference == reference)
        else {
            return false;
        };
        summary_usable(workflow, summary)
    }

    /// Draw the same picker in any workflow.  The returned reference is only
    /// emitted by an explicit "Use selected catalogue" click; no row is ever
    /// selected implicitly.
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        workflow: DatCatalogueWorkflow,
        selected: &mut Option<CatalogueRef>,
    ) -> Option<CatalogueRef> {
        let simple = crate::simple_mode::active(ui.ctx())
            && !matches!(
                workflow,
                DatCatalogueWorkflow::MameHealth | DatCatalogueWorkflow::MameReconstruction
            );
        self.ensure_loaded();
        if self.loading {
            ui.horizontal(|ui| {
                ui.label(if simple {
                    "Loading verification data…"
                } else {
                    "Loading installed catalogues…"
                });
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
            return None;
        }
        if let Some(error) = &self.error {
            let error_text = catalogue_row_text(workflow, error);
            widgets::banner(
                ui,
                "Verification data could not be loaded",
                if simple {
                    "This preview cannot continue yet. Your games are unchanged. Open Check My Games to review the setup, then return here."
                } else {
                    &error_text
                },
                widgets::StatusTone::Blocked,
            );
            if simple {
                widgets::technical_details(ui, "picker-error", |ui| {
                    ui.label(error);
                });
            }
            return None;
        }

        if simple {
            let platforms: std::collections::BTreeSet<_> = self
                .summaries
                .iter()
                .filter_map(|row| row.platform.confirmed().cloned())
                .collect();
            if self.simple_platform.is_none() && platforms.len() == 1 {
                self.simple_platform = platforms.first().cloned();
            }
            ui.label("Choose the platform for this playing library.");
            egui::ComboBox::from_id_salt("simple-library-platform")
                .selected_text(self.simple_platform.as_deref().unwrap_or("Choose platform"))
                .show_ui(ui, |ui| {
                    for platform in platforms {
                        if ui
                            .selectable_label(
                                self.simple_platform.as_ref() == Some(&platform),
                                &platform,
                            )
                            .clicked()
                        {
                            self.simple_platform = Some(platform);
                            *selected = None;
                        }
                    }
                });
            if self.simple_platform.is_none() {
                ui.label("If your platform is not listed, open Check My Games to set up its verification data, then return here and Refresh.");
                if ui.button("Refresh").clicked() {
                    self.refresh();
                }
                return None;
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Catalogue selection · {}", workflow.label()));
            if ui.button("Refresh").clicked() {
                self.refresh();
            }
        });
        let key = (
            self.generation,
            self.summaries.len(),
            workflow,
            if simple {
                self.simple_platform.clone()
            } else {
                None
            },
        );
        if self.listing_key.as_ref() != Some(&key) {
            if self.listing_key.is_none() && !simple {
                self.listing.group = listing::Group::All;
            }
            let rows = self
                .summaries
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    !matches!(
                        workflow,
                        DatCatalogueWorkflow::MameHealth
                            | DatCatalogueWorkflow::MameReconstruction
                            | DatCatalogueWorkflow::TosecInventory
                    ) || workflow.capability(row)
                })
                .map(|(source_index, row)| {
                    let compatible = workflow.capability(row)
                        && (!simple || row.platform.confirmed() == self.simple_platform.as_ref());
                    let group = if !row.enabled {
                        listing::Group::Disabled
                    } else if !compatible {
                        listing::Group::Incompatible
                    } else if !row.availability.is_ready() {
                        listing::Group::NeedsChecking
                    } else if row.platform.confirmed().is_none() {
                        listing::Group::Unassigned
                    } else {
                        listing::Group::Compatible
                    };
                    listing::Row {
                        source_index,
                        name: row.display_name.clone(),
                        search: format!(
                            "{} {} {} {}",
                            row.display_name,
                            evidence_label(&row.platform),
                            row.store.label(),
                            provenance_label(&row.provenance)
                        )
                        .to_lowercase(),
                        group,
                    }
                })
                .collect();
            self.listing.replace(rows);
            self.listing_key = Some(key);
        }
        self.listing.controls(ui);
        ui.label(
            egui::RichText::new(if simple {
                "Choose the data matching your games. Selecting it only prepares a preview."
            } else {
                "Select a row explicitly. EmuWiz will not guess between catalogues."
            })
            .color(theme::muted(ui)),
        );

        let indices = self.listing.visible().to_vec();
        let mut visible = 0usize;
        egui::ScrollArea::vertical()
            .id_salt(("dat-catalogue-picker", workflow.label()))
            .max_height(280.0).min_scrolled_height(280.0)
            .show(ui, |ui| {
                for index in indices {
                    let summary = &self.summaries[index];
                    visible += 1;
                    let selected_row = selected.as_ref() == Some(&summary.reference);
                    let usable = summary_usable(workflow, summary);
                    let response = egui::Frame::new()
                        .fill(if selected_row {
                            ui.visuals().selection.bg_fill.gamma_multiply(0.35)
                        } else {
                            theme::card_fill(ui)
                        })
                        .stroke(theme::border(ui))
                        .corner_radius(6)
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(catalogue_row_text(workflow, &summary.display_name)).strong());
                                if !simple { ui.label(summary.store.label()); }
                                ui.label(if !summary.enabled { "Disabled" } else { availability_label(&summary.availability, usable) });
                            });
                            if !simple { ui.horizontal_wrapped(|ui| {
                                ui.label(catalogue_row_text(workflow, &platform_label(summary)));
                                ui.label(evidence_ecosystem_label(&summary.ecosystem));
                                if let Some(variant) = summary.variant.confirmed() {
                                    ui.label(variant.label());
                                }
                                if let Some(revision) = &summary.revision {
                                    ui.label(format!("revision {}", catalogue_row_text(workflow, revision)));
                                }
                                ui.label(catalogue_row_text(workflow, &provenance_label(&summary.provenance)));
                            }); }
                            if matches!(workflow, DatCatalogueWorkflow::MameHealth | DatCatalogueWorkflow::MameReconstruction) && matches!(summary.ecosystem, EvidenceValue::Unknown) {
                                ui.label("Arcade catalogue type is not recorded. Inspection must verify MAME -listxml; software lists and other DATs will be refused.");
                            }
                            if !summary.availability.is_ready() {
                                ui.label(
                                    egui::RichText::new(if simple { "This data is not ready for this preview. Review it in Check My Games, then Refresh.".to_string() } else { catalogue_row_text(workflow, summary.availability.reason()) })
                                        .color(theme::muted(ui)),
                                );
                            }
                            widgets::technical_details(
                                ui,
                                ("catalogue-technical-details", summary.reference.token()),
                                |ui| {
                                    ui.label(summary.store.label());
                                    ui.label(catalogue_row_text(workflow, &provenance_label(&summary.provenance)));
                                    if let Some(path) = &summary.technical_path {
                                        ui.label(format!("Path: {}", catalogue_row_text(workflow, &path.to_string_lossy())));
                                    }
                                    ui.label(format!("Source: {}", catalogue_row_text(workflow, &summary.reference.token())));
                                    if let Some(hash) = &summary.content_sha256 {
                                        ui.label(format!("Snapshot SHA-256: {hash}"));
                                    }
                                },
                            );
                        })
                        .response
                        .interact(egui::Sense::click());
                    if response.clicked() {
                        *selected = Some(summary.reference.clone());
                    }
                }
            });
        if visible == 0 {
            ui.label(
                egui::RichText::new(if simple { "No verification data matches. Clear the search, or use Check My Games to set it up." } else { "No catalogues match this filter." }).color(theme::muted(ui)),
            );
        }
        if let Some(reference) = selected.as_ref() {
            if !simple {
                ui.label(
                    egui::RichText::new(format!(
                        "Selected: {}",
                        catalogue_row_text(workflow, &reference.token())
                    ))
                    .color(theme::muted(ui)),
                );
            }
            let matching = self
                .summaries
                .iter()
                .find(|row| &row.reference == reference);
            if let Some(row) = matching
                && !workflow.capability(row)
            {
                ui.label(
                    egui::RichText::new("This catalogue is not available for this workflow.")
                        .color(theme::warning(ui)),
                );
            }
            if ui
                .add_enabled(
                    self.is_usable(workflow, reference),
                    egui::Button::new(if simple {
                        "Use this verification data"
                    } else {
                        "Use selected catalogue"
                    }),
                )
                .clicked()
            {
                return Some(reference.clone());
            }
        } else {
            ui.label(
                egui::RichText::new(if simple {
                    "Choose verification data above to continue."
                } else {
                    "No catalogue selected."
                })
                .color(theme::muted(ui)),
            );
        }
        None
    }
}

/// Gives every enabled catalogue that has no current verdict one, and saves
/// it, so it is never left out of a check for want of a button press. Runs on
/// the caller's worker thread (never the GUI thread). Returns what was found;
/// a failure to read the list is not an error here, the caller's own load
/// reports it.
pub(crate) fn check_unchecked_catalogues(
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(&str),
) -> Option<archivefs_core::dat::sources::auto_validate::AutoValidation> {
    let path = default_dat_sources_config_path().ok()?;
    check_unchecked_catalogues_in(&path, cancel, progress)
}

/// [`check_unchecked_catalogues`] for the list at `path`.
pub(crate) fn check_unchecked_catalogues_in(
    path: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(&str),
) -> Option<archivefs_core::dat::sources::auto_validate::AutoValidation> {
    let mut check = || {
        archivefs_core::dat::sources::auto_validate::validate_unchecked_catalogues(
            path,
            archivefs_core::dat::limits::DatLimits::default(),
            cancel,
            progress,
        )
        .ok()
    };
    let mut result = check();
    // The list was changed meanwhile, so nothing was saved: with the new one.
    for _ in 0..2 {
        if cancel.load(std::sync::atomic::Ordering::Relaxed)
            || !result.as_ref().is_some_and(|checked| checked.not_saved)
        {
            break;
        }
        result = check();
    }
    // Pages that loaded this list earlier learn it changed on disk.
    note_check_finished(path);
    result
}

static CHECK_GENERATIONS: std::sync::Mutex<Vec<(std::path::PathBuf, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// Says that a worker changed this catalogue list on disk.
pub(crate) fn note_check_finished(path: &std::path::Path) {
    let mut all = CHECK_GENERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(p, _)| p == path) {
        Some((_, n)) => *n += 1,
        None => all.push((path.to_path_buf(), 1)),
    }
}

/// How many background checks have finished for this catalogue list, so a
/// page that read the list before one finished can take up what it saved.
pub(crate) fn checks_finished_for(path: &std::path::Path) -> u64 {
    let all = CHECK_GENERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    all.iter().find(|(p, _)| p == path).map_or(0, |(_, n)| *n)
}

/// Once per run, shortly after the app starts, checks the catalogues nobody
/// has checked yet on a background thread.
pub(crate) fn check_unchecked_catalogues_at_startup() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let started = std::thread::Builder::new()
            .name("catalogue-startup-check".into())
            .spawn(|| {
                let cancel = std::sync::atomic::AtomicBool::new(false);
                if let Ok(path) = default_dat_sources_config_path()
                    && check_changed_verdicts(&path, &cancel)
                {
                    VERDICTS_CHANGED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                finish(&STARTUP_CHECK_DONE);
            });
        if started.is_err() {
            finish(&STARTUP_CHECK_DONE);
        }
    });
}

/// Checks the unchecked catalogues of the list at `path`; whether that saved
/// a verdict different from before. A catalogue that cannot be read is
/// checked again at every start and fails the same way: that is no change,
/// so the library is not read a second time for it.
fn check_changed_verdicts(path: &std::path::Path, cancel: &std::sync::atomic::AtomicBool) -> bool {
    let before = verdicts_of(path);
    let saved = check_unchecked_catalogues_in(path, cancel, &mut |_| {})
        .is_some_and(|checked| checked.checked_any() && !checked.not_saved);
    saved && verdicts_of(path) != before
}

type Verdict = (
    Option<archivefs_core::dat::sources::DatHealthState>,
    Option<String>,
    Option<u64>,
    Option<u64>,
);

/// Every catalogue's verdict (not when it was given).
fn verdicts_of(path: &std::path::Path) -> Option<std::collections::BTreeMap<String, Verdict>> {
    let config = load_dat_sources_config_from(path).ok()?;
    let (registry, _) = DatSourceRegistry::from_config(&config);
    Some(
        registry
            .entries()
            .iter()
            .map(|entry| {
                let health = &entry.health;
                let verdict = (
                    health.state,
                    health.detail.clone(),
                    health.entry_count,
                    health.file_count,
                );
                (entry.id.clone(), verdict)
            })
            .collect(),
    )
}

type DoneSignal = (std::sync::Mutex<bool>, std::sync::Condvar);

static STARTUP_CHECK_DONE: DoneSignal = (std::sync::Mutex::new(false), std::sync::Condvar::new());

/// Goes up each time the start-up check gave catalogues a verdict, so a
/// library read before then is read again (the same as after a check by hand).
static VERDICTS_CHANGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The longest the library load waits for the start-up check: long enough
/// that a quick check is in the list it reads, never long enough to keep the
/// library closed while thousands of catalogues or a silent drive are checked.
pub(crate) const STARTUP_CHECK_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

fn finish(done: &DoneSignal) {
    *done
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    done.1.notify_all();
}

/// Waits until `done` or for `limit`, whichever is first; whether it is done.
fn wait_at_most(done: &DoneSignal, limit: std::time::Duration) -> bool {
    let guard = done
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (guard, _) = done
        .1
        .wait_timeout_while(guard, limit, |finished| !*finished)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard
}

/// For the library load, on its worker thread: starts the start-up check of
/// unchecked catalogues if nothing has, and gives it at most
/// [`STARTUP_CHECK_WAIT`]. A check that takes longer changes
/// [`startup_verdicts_generation`] when it saves, and the library is then
/// read again.
pub(crate) fn wait_for_startup_catalogue_check() {
    check_unchecked_catalogues_at_startup();
    wait_at_most(&STARTUP_CHECK_DONE, STARTUP_CHECK_WAIT);
}

#[cfg(test)]
thread_local! {
    static TEST_VERDICTS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// See [`VERDICTS_CHANGED`]. Tests set their own value for their thread.
pub(crate) fn startup_verdicts_generation() -> u64 {
    #[cfg(test)]
    if let Some(value) = TEST_VERDICTS.with(std::cell::Cell::get) {
        return value;
    }
    VERDICTS_CHANGED.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn set_startup_verdicts_generation_for_test(value: Option<u64>) {
    TEST_VERDICTS.with(|cell| cell.set(value));
}

#[cfg(test)]
mod startup_check_wait_tests {
    use super::*;

    /// A start-up check that never finishes (thousands of catalogues, a
    /// drive that does not answer) holds the library load for the short
    /// limit only.
    #[test]
    fn a_check_that_hangs_holds_the_load_for_the_short_limit_only() {
        let never: DoneSignal = (std::sync::Mutex::new(false), std::sync::Condvar::new());
        let started = std::time::Instant::now();
        assert!(!wait_at_most(&never, STARTUP_CHECK_WAIT));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(STARTUP_CHECK_WAIT <= std::time::Duration::from_millis(500));
    }

    fn list_of(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
        use archivefs_core::dat::sources::{
            DatSourceEntry, DatSourceKind, save_dat_sources_config_to, suggest_display_name,
        };
        let dir = tempfile::tempdir().unwrap();
        let mut registry = DatSourceRegistry::new();
        for (name, body) in files {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            let entry = DatSourceEntry::new(
                registry.suggest_id(&path),
                suggest_display_name(&path),
                path,
                DatSourceKind::File,
            );
            registry.add(entry).unwrap();
        }
        let config = dir.path().join("dat_sources.toml");
        save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
        (dir, config)
    }

    const GOOD: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Fixture</name></header>
<game name="A"><rom name="a.bin" size="1" crc="00000001"/></game></datafile>"#;

    /// A first verdict is a change (the library is read again once); the
    /// next start has nothing new, and a catalogue that cannot be read
    /// fails the same way every time: no change, no second load.
    #[test]
    fn only_a_new_verdict_counts_as_a_change() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let (_good_dir, good) = list_of(&[("good.dat", GOOD)]);
        assert!(check_changed_verdicts(&good, &cancel));
        assert!(!check_changed_verdicts(&good, &cancel));
        let (_broken_dir, broken) = list_of(&[("broken.dat", "this is not a catalogue")]);
        let _first = check_changed_verdicts(&broken, &cancel);
        assert!(
            !check_changed_verdicts(&broken, &cancel),
            "same failure again"
        );
        assert!(!check_changed_verdicts(&broken, &cancel), "and again");
    }

    /// A check that finishes within the limit ends the wait at once.
    #[test]
    fn a_finished_check_ends_the_wait_at_once() {
        let done: DoneSignal = (std::sync::Mutex::new(false), std::sync::Condvar::new());
        finish(&done);
        let started = std::time::Instant::now();
        assert!(wait_at_most(&done, std::time::Duration::from_secs(30)));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}

pub(crate) fn load_inventory_snapshot() -> archivefs_core::Result<CatalogueInventorySnapshot> {
    let local_path = default_dat_sources_config_path()?;
    let local_config = load_dat_sources_config_from(&local_path)?;
    let (local_registry, _problems) = DatSourceRegistry::from_config(&local_config);
    let managed_config_path = default_managed_dat_sources_config_path()?;
    let managed_sources = load_managed_dat_sources_from(&managed_config_path)?;
    let managed_root = managed_dat_root()?;
    Ok(CatalogueInventorySnapshot {
        local_registry,
        managed_sources,
        managed_root,
    })
}

fn load_inventory() -> archivefs_core::Result<LoadedInventory> {
    let snapshot = load_inventory_snapshot()?;
    let summaries = list_installed_catalogues(snapshot.inputs());
    Ok(LoadedInventory {
        summaries,
        snapshot,
    })
}

/// What identification data is installed, for explaining unconfirmed identities.
/// Reads the same inventory as the picker and changes nothing; `None` when it
/// cannot be listed. A catalogue whose system or kind is unclear sets
/// `has_unattributed`, so "nothing is installed" is only reported when proven.
pub(crate) fn reference_inventory() -> Option<archivefs_core::identity_attention::ReferenceInventory>
{
    catalogue_inventory().map(|(inventory, _)| inventory)
}

/// The publisher a locally registered list's current, validated header names
/// (No-Intro, Redump, TOSEC, ...); `None` for a generic or unread header.
fn local_header_ecosystem(
    registry: &DatSourceRegistry,
    reference: &CatalogueRef,
) -> Option<archivefs_core::dat::model::DatEcosystem> {
    use archivefs_core::dat::model::DatEcosystem;
    let CatalogueRef::Local { source_id, .. } = reference else {
        return None;
    };
    let ecosystem = registry
        .get(source_id)?
        .health
        .current_header()?
        .ecosystem?;
    (!matches!(
        ecosystem,
        DatEcosystem::GenericLogiqx | DatEcosystem::GenericClrMamePro
    ))
    .then_some(ecosystem)
}

/// An installed, switched-on catalogue of a known system that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unusable {
    /// Canonical platform name.
    pub(crate) platform: String,
    pub(crate) name: String,
    /// Why, in a few words: "its file is no longer there", ...
    pub(crate) what: &'static str,
}

/// What [`reference_inventory`] reads, and the installed catalogues of a known
/// system that are switched on but cannot be used, from the same one read.
pub(crate) fn catalogue_inventory() -> Option<(
    archivefs_core::identity_attention::ReferenceInventory,
    Vec<Unusable>,
)> {
    let loaded = load_inventory().ok()?;
    let mut inventory = archivefs_core::identity_attention::ReferenceInventory::default();
    let mut unusable = Vec::new();
    for summary in &loaded.summaries {
        let usable = summary.enabled
            && matches!(
                summary.availability,
                CatalogueAvailability::Ready | CatalogueAvailability::NeedsValidation { .. }
            );
        if !usable {
            let what = match &summary.availability {
                CatalogueAvailability::Missing { .. } => Some("its file is no longer there"),
                CatalogueAvailability::Corrupt { .. } => Some("it is empty or cannot be read"),
                CatalogueAvailability::StaleManagedState { .. } => {
                    Some("its download is not complete")
                }
                _ => None,
            };
            if let (
                true,
                Some(what),
                EvidenceValue::Assigned(platform) | EvidenceValue::Confirmed(platform),
            ) = (summary.enabled, what, &summary.platform)
            {
                unusable.push(Unusable {
                    platform: archivefs_core::canonical_platform_for_alias(platform)
                        .unwrap_or(platform)
                        .to_string(),
                    name: summary.display_name.clone(),
                    what,
                });
            }
            continue;
        }
        // A list the person imported keeps no parsed ecosystem in its summary;
        // its validated header names the publisher, so a Redump list imported
        // by hand counts as the Redump list it is.
        let ecosystem = summary.ecosystem.confirmed().copied().or_else(|| {
            local_header_ecosystem(&loaded.snapshot.local_registry, &summary.reference)
        });
        match &summary.platform {
            EvidenceValue::Assigned(platform) | EvidenceValue::Confirmed(platform) => {
                let platform =
                    archivefs_core::canonical_platform_for_alias(platform).unwrap_or(platform);
                if let Some(ecosystem) = &ecosystem {
                    inventory.platform_ecosystems.extend(
                        archivefs_core::platform::equivalent_platform_ids(platform)
                            .into_iter()
                            .chain([platform])
                            .map(|name| (name.to_lowercase(), *ecosystem)),
                    );
                }
                // One list serves both names of a system, such as PC Engine
                // and TurboGrafx-16.
                inventory.platforms.extend(
                    archivefs_core::platform::equivalent_platform_ids(platform)
                        .into_iter()
                        .chain([platform])
                        .map(str::to_lowercase),
                );
            }
            _ => inventory.has_unattributed = true,
        }
        match &ecosystem {
            Some(ecosystem) => {
                if !inventory.ecosystems.contains(ecosystem) {
                    inventory.ecosystems.push(*ecosystem);
                }
            }
            None => inventory.has_unattributed = true,
        }
    }
    Some((inventory, unusable))
}

fn summary_usable(workflow: DatCatalogueWorkflow, summary: &InstalledCatalogueSummary) -> bool {
    summary.enabled
        && workflow.capability(summary)
        && (matches!(summary.availability, CatalogueAvailability::Ready)
            || matches!(
                workflow,
                DatCatalogueWorkflow::Verify
                    | DatCatalogueWorkflow::MameHealth
                    | DatCatalogueWorkflow::MameReconstruction
            ) && matches!(
                summary.availability,
                CatalogueAvailability::NeedsValidation { .. }
            )
            || workflow == DatCatalogueWorkflow::Verify
                && matches!(
                    summary.availability,
                    CatalogueAvailability::AggregateFolder { .. }
                ))
}

// Health displays catalogue text as data, never as an additional labelled row.
// Other workflows retain their existing presentation.
fn catalogue_row_text(workflow: DatCatalogueWorkflow, value: &str) -> String {
    if !matches!(
        workflow,
        DatCatalogueWorkflow::MameHealth | DatCatalogueWorkflow::MameReconstruction
    ) {
        return value.to_owned();
    }
    let mut text = String::new();
    for character in value.chars().take(512) {
        if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            text.extend(character.escape_default());
        } else {
            text.push(character);
        }
    }
    if value.chars().nth(512).is_some() {
        text.push_str("…");
    }
    text
}

/// The platform with who set it, so a system set by "Apply all safe
/// matches" or saved without a record never reads as the person's choice.
pub(crate) fn platform_label(summary: &InstalledCatalogueSummary) -> String {
    use archivefs_core::dat::sources::PlatformProvenance;
    let label = evidence_label(&summary.platform);
    match (&summary.platform, summary.platform_origin) {
        (EvidenceValue::Assigned(_), PlatformProvenance::ChosenByPerson) => {
            format!("{label} (your choice)")
        }
        (EvidenceValue::Assigned(_), PlatformProvenance::AppliedFromRecognition) => {
            format!("{label} (set from the catalogue\u{2019}s own name)")
        }
        (EvidenceValue::Assigned(_), PlatformProvenance::Unrecorded) => {
            format!("{label} (not recorded who set it)")
        }
        _ => label,
    }
}

fn evidence_label(value: &EvidenceValue<String>) -> String {
    match value {
        EvidenceValue::Assigned(value) | EvidenceValue::Confirmed(value) => value.clone(),
        EvidenceValue::Ambiguous(values) => format!("Ambiguous: {}", values.join(", ")),
        EvidenceValue::Unknown => "Platform unknown".to_string(),
        EvidenceValue::Unavailable => "Platform unavailable".to_string(),
    }
}

fn evidence_ecosystem_label(
    value: &EvidenceValue<archivefs_core::dat::model::DatEcosystem>,
) -> String {
    match value {
        EvidenceValue::Assigned(value) | EvidenceValue::Confirmed(value) => {
            value.label().to_string()
        }
        EvidenceValue::Ambiguous(_) => "Ecosystem ambiguous".to_string(),
        EvidenceValue::Unknown => "Ecosystem unknown".to_string(),
        EvidenceValue::Unavailable => "Ecosystem unavailable".to_string(),
    }
}

pub(crate) fn provenance_label(provenance: &CatalogueProvenance) -> String {
    match provenance {
        CatalogueProvenance::UserRegistered => "User registered".to_string(),
        CatalogueProvenance::NoIntroPackProjection => "No-Intro projection".to_string(),
        CatalogueProvenance::TosecReleasePackProjection { pack_id } => {
            format!("TOSEC release pack {pack_id}")
        }
        CatalogueProvenance::EmuWizManaged { provider } => {
            format!("Managed · {provider:?}")
        }
    }
}

fn availability_label(availability: &CatalogueAvailability, usable: bool) -> &'static str {
    if usable && matches!(availability, CatalogueAvailability::Ready) {
        return "Ready";
    }
    match availability {
        CatalogueAvailability::Ready => "Not supported here",
        CatalogueAvailability::Missing { .. } => "Missing",
        CatalogueAvailability::NeedsValidation { .. } => "Needs validation",
        CatalogueAvailability::Corrupt { .. } => "Corrupt",
        CatalogueAvailability::StaleManagedState { .. } => "Stale",
        CatalogueAvailability::AggregateFolder { .. } => "Folder containing multiple catalogues",
        CatalogueAvailability::Unregistered { .. } => "Unregistered",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_starts_without_an_implicit_selection() {
        let picker = DatCataloguePickerState::default();
        assert!(picker.summaries.is_empty());
    }

    #[test]
    fn selection_is_a_typed_reference_not_a_row_index() {
        let reference = CatalogueRef::local("source");
        let selected = Some(reference.clone());
        assert_eq!(selected, Some(reference));
    }

    #[test]
    fn unavailable_state_is_rendered_as_a_reason() {
        let state = CatalogueAvailability::StaleManagedState {
            reason: "snapshot is no longer current".to_string(),
        };
        assert_eq!(availability_label(&state, false), "Stale");
        assert_eq!(state.reason(), "snapshot is no longer current");
    }

    #[test]
    fn health_catalogue_labels_escape_spoofed_rows_without_changing_other_workflows() {
        let name = "Arcade\nGood: 999\t\u{2028}é";
        let safe = catalogue_row_text(DatCatalogueWorkflow::MameHealth, name);
        assert!(!safe.chars().any(|c| c.is_control() || c == '\u{2028}'));
        assert!(safe.contains("\\nGood: 999"));
        assert!(safe.ends_with('é'));
        assert_eq!(catalogue_row_text(DatCatalogueWorkflow::Verify, name), name);
    }
}

#[cfg(test)]
mod performance;
