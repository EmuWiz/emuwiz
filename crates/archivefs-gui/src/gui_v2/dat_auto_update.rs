//! Automatic DAT catalogue updates: once per session, shortly after the
//! library first loads, every managed source set to update automatically
//! that is due is checked, and updated when a newer revision exists, through
//! the same verified download as the person's own Update (the previous
//! snapshot is kept for rollback). Manual, disabled and local-import sources
//! are never touched. A changed catalogue reloads the library, so automatic
//! identification checks again against it (and takes its verified library
//! backup first, as always).
use archivefs_core::dat::auto_catalogues::{self, AutoAdded, AutoState};
use archivefs_core::dat::updates::{ManagedDatSourceId, ManagedDatUpdateOutcome};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[cfg(test)]
#[path = "dat_auto_update_tests.rs"]
mod tests;

/// Each source's own result (a source can also appear a second time with
/// the error of a follow-up step, such as marking old results stale).
type Outcomes = Result<Vec<(ManagedDatSourceId, Result<ManagedDatUpdateOutcome, String>)>, String>;

#[derive(Default)]
pub(super) struct State {
    started: bool,
    job: Option<u64>,
    receiver: Option<Receiver<Outcomes>>,
    /// The background check of the registered TOSEC packs, run beside it.
    packs: Option<Receiver<PackCheck>>,
    /// Compatible catalogues added automatically, run after the pack check.
    catalogues: Option<Receiver<CatalogueRun>>,
    /// Lists downloaded earlier that are not in the catalogue list, for a
    /// reason only the person knows. Asked in Activity until answered.
    unsure: Vec<AutoAdded>,
    /// A test's own files; otherwise the person's.
    files: Option<Files>,
}

/// The files an automatic addition is recorded in.
#[derive(Clone)]
struct Files {
    /// The catalogue list.
    list: PathBuf,
    journal: PathBuf,
}

impl Files {
    fn of_the_person() -> archivefs_core::Result<Self> {
        Ok(Self {
            list: archivefs_core::dat::sources::default_dat_sources_config_path()?,
            journal: auto_catalogues::default_state_path()?,
        })
    }

    fn registry(&self) -> PathBuf {
        self.list.with_file_name("custom_dat_sources.json")
    }
}

type CatalogueRun = Result<auto_catalogues::RunReport, String>;

/// The real run: the eligible libretro lists for the systems in the library,
/// downloaded one at a time at low priority and added only when the formats
/// they list overlap the formats of the person's files. Does nothing when the
/// person has switched the setting off.
fn production_auto_catalogues() -> CatalogueRun {
    archivefs_core::dat::auto_identify::lower_this_thread_priority();
    let files = Files::of_the_person().map_err(|e| e.to_string())?;
    let state_path = files.journal.clone();
    if !AutoState::load(&state_path)
        .map_err(|e| e.to_string())?
        .enabled
    {
        return Ok(Default::default());
    }
    // Before this run adds any. A list that cannot be read is left alone.
    let unlisted = auto_catalogues::unlisted(&state_path, &files.list).unwrap_or_default();
    let database = archivefs_core::default_database_path()
        .ok()
        .and_then(|path| archivefs_core::Database::open_read_only(path).ok())
        .ok_or_else(|| "the library could not be opened".to_string())?;
    let owned_platforms: std::collections::BTreeSet<String> = database
        .library_platform_counts()
        .map_err(|e| e.to_string())?
        .into_keys()
        .collect();
    let registry = files.registry();
    let root = archivefs_core::dat::updates::managed_dat_root()
        .map_err(|e| e.to_string())?
        .join("custom");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Nobody waits for this one, so it may take its time.
    let zips = archivefs_core::zip_open::NameReader::new(
        std::time::Duration::from_secs(600),
        std::sync::Arc::default(),
    );
    let report = auto_catalogues::run(
        &state_path,
        &registry,
        &root,
        &owned_platforms,
        &|platform| auto_catalogues::owned_formats(&database, platform, &zips),
        &archivefs_core::identity_source::net_policy::SystemResolver,
        &archivefs_core::identity_source::managed_snapshot::HttpsManagedSourceTransport::default(),
        now,
    );
    Ok(auto_catalogues::RunReport { unlisted, ..report })
}

/// The Activity line for one list added automatically.
pub(super) fn added_text(added: &AutoAdded) -> String {
    format!(
        "Added the {} catalogue ({}, from libretro-database): {} entries, {}. Undo it under Add compatible catalogues automatically on the DATs page.",
        added.label,
        added.provider,
        added.entries,
        added
            .formats
            .iter()
            .map(|f| format!(".{f}"))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

/// What the pack check's worker hands back.
type PackCheck =
    Result<archivefs_core::dat::tosec_release_pack::background::PackCheckReport, String>;

/// The real pack check: the registered packs against their folders, for the
/// systems in the library, at low priority. Reads no game and no DAT of an
/// unchanged pack.
fn production_pack_check() -> PackCheck {
    use archivefs_core::dat::tosec_release_pack::{
        background::check_registered_packs, default_tosec_packs_path, load_tosec_packs,
    };
    archivefs_core::dat::auto_identify::lower_this_thread_priority();
    let packs_path = default_tosec_packs_path().map_err(|e| e.to_string())?;
    let packs = load_tosec_packs(&packs_path).map_err(|e| e.to_string())?;
    if packs.is_empty() {
        return Ok(Default::default());
    }
    let owned: std::collections::BTreeSet<String> = archivefs_core::default_database_path()
        .ok()
        .and_then(|path| archivefs_core::Database::open_read_only(path).ok())
        .and_then(|db| db.library_platform_counts().ok())
        .map(|counts| counts.into_keys().collect())
        .unwrap_or_default();
    let stamps = packs_path.with_file_name("tosec_pack_check.json");
    Ok(check_registered_packs(&packs, &stamps, &owned))
}

/// The one line Activity shows for a pack check that found something.
pub(super) fn pack_check_summary(
    report: &archivefs_core::dat::tosec_release_pack::background::PackCheckReport,
    applied: &Result<usize, String>,
) -> String {
    let offered: usize = report.offers.iter().map(|(_, offers)| offers.len()).sum();
    let mut parts = Vec::new();
    let adopted = matches!(applied, Ok(count) if *count > 0);
    if let Ok(applied) = applied
        && adopted
    {
        parts.push(format!(
            "{applied} TOSEC pack list(s) brought up to date with the folder"
        ));
    }
    if let Err(error) = applied {
        parts.push(format!(
            "The TOSEC pack list has changed, but could not be updated ({error}). Use Refresh catalogues under DATs & Verification"
        ));
    }
    if adopted {
        for done in &report.refreshes {
            parts.extend(done.ticks.notes());
        }
    }
    if offered > 0 && adopted {
        parts.push(format!(
            "{offered} of the new catalogue(s) are for systems in your library"
        ));
    } else if offered > 0 {
        parts.push(format!(
            "{offered} new catalogue(s) for your library are in your TOSEC pack: open DATs & Verification and use Refresh catalogues to see what each can verify"
        ));
    }
    if !report.problems.is_empty() {
        parts.push(format!(
            "{} pack(s) could not be checked in full: {}",
            report.problems.len(),
            report.problems.join(" ")
        ));
    }
    if parts.is_empty() {
        // The list changed again while it was being read.
        parts.push("The TOSEC packs were checked; nothing was changed".into());
    }
    format!("{}.", parts.join("; "))
}

/// What a finished run says in Activity: (summary, technical detail,
/// whether a catalogue changed).
pub(super) fn summary(outcomes: &Outcomes) -> (String, Option<String>, bool) {
    let outcomes = match outcomes {
        Ok(outcomes) => outcomes,
        Err(error) => {
            return (
                "DAT catalogues could not be checked for updates.".into(),
                Some(error.clone()),
                false,
            );
        }
    };
    let (mut updated, mut current, mut problems) = (0usize, 0usize, Vec::new());
    for (source, outcome) in outcomes {
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                problems.push(format!("{source}: {error}"));
                continue;
            }
        };
        match outcome {
            ManagedDatUpdateOutcome::Updated { .. } => updated += 1,
            ManagedDatUpdateOutcome::UpToDate { .. } | ManagedDatUpdateOutcome::Disabled => {
                current += 1
            }
            ManagedDatUpdateOutcome::UpdateAvailable { .. } => problems.push(format!(
                "{source}: a newer revision was found but not installed"
            )),
            ManagedDatUpdateOutcome::Offline => problems.push(format!("{source}: offline")),
            ManagedDatUpdateOutcome::RateLimited { .. } => problems.push(format!(
                "{source}: the provider asked to wait; tried again later"
            )),
            ManagedDatUpdateOutcome::Failed { detail, .. } => {
                problems.push(format!("{source}: {detail}"))
            }
        }
    }
    let mut text = if outcomes.is_empty() {
        "No DAT catalogue was due an update.".to_string()
    } else {
        format!("{updated} DAT catalogues updated, {current} already up to date.")
    };
    if !problems.is_empty() {
        text.push_str(&format!(
            " {} could not be updated now; Check and Update stay available on the DAT page.",
            problems.len()
        ));
    }
    let technical = (!problems.is_empty()).then(|| problems.join("\n"));
    (text, technical, updated > 0)
}

/// The real run: the person's managed sources and catalogue store, over
/// HTTPS, at low priority.
fn production_run() -> Outcomes {
    use archivefs_core::dat::updates::{
        HttpsManagedDatTransport, ManagedDatUpdateOptions, managed_dat_root,
        run_due_automatic_updates,
    };
    archivefs_core::dat::auto_identify::lower_this_thread_priority();
    let sources = archivefs_core::dat::managed_sources::load_managed_dat_sources_default()
        .map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let options = ManagedDatUpdateOptions::new(managed_dat_root().map_err(|e| e.to_string())?, now);
    let outcomes =
        run_due_automatic_updates(&sources, &options, &HttpsManagedDatTransport::default())
            .map_err(|e| e.to_string())?;
    let database = archivefs_core::default_database_path().map_err(|e| e.to_string());
    Ok(with_old_results_marked_stale(outcomes, |source, result| {
        let database = database.as_ref().map_err(Clone::clone)?;
        crate::dat_sources_page::mark_stale_after_managed_update(database, source, result)
            .map_err(|e| e.to_string())
    }))
}

/// Marks the results saved against every catalogue that was replaced stale
/// (through `mark`, the DAT page's own step), so nothing checked against
/// the old revision still counts as current. A source whose marking fails
/// keeps its "updated" outcome and gains the error beside it.
fn with_old_results_marked_stale(
    outcomes: Vec<(
        ManagedDatSourceId,
        archivefs_core::Result<ManagedDatUpdateOutcome>,
    )>,
    mut mark: impl FnMut(
        &ManagedDatSourceId,
        &archivefs_core::Result<ManagedDatUpdateOutcome>,
    ) -> Result<(), String>,
) -> Vec<(ManagedDatSourceId, Result<ManagedDatUpdateOutcome, String>)> {
    let mut reported = Vec::with_capacity(outcomes.len());
    for (source, result) in outcomes {
        let marked = mark(&source, &result);
        reported.push((source.clone(), result.map_err(|e| e.to_string())));
        if let Err(error) = marked {
            reported.push((
                source,
                Err(format!(
                    "updated, but results checked against the old revision could not be marked stale: {error}"
                )),
            ));
        }
    }
    reported
}

impl super::App {
    /// Called every frame: starts the session's one run once the library and
    /// preferences are ready, and reports it when it ends.
    pub(super) fn poll_dat_auto_update(&mut self, context: &eframe::egui::Context) -> bool {
        if !self.dat_auto_update.started && self.loaded && self.preferences_restored {
            self.dat_auto_update.started = true;
            // Tests never reach the network or the person's catalogues.
            if !cfg!(test) {
                self.start_dat_auto_update(production_run);
                let (sender, receiver) = mpsc::channel();
                self.dat_auto_update.packs = Some(receiver);
                super::backend::spawn_worker(move || {
                    let _ = sender.send(production_pack_check());
                });
                let (sender, receiver) = mpsc::channel();
                self.dat_auto_update.catalogues = Some(receiver);
                super::backend::spawn_worker(move || {
                    let _ = sender.send(production_auto_catalogues());
                });
            }
        }
        self.poll_pack_check();
        self.poll_pack_notes();
        self.poll_auto_catalogues(context);
        let Some(receiver) = &self.dat_auto_update.receiver else {
            return false;
        };
        let outcomes = match receiver.try_recv() {
            Ok(outcomes) => outcomes,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("the update worker stopped unexpectedly".into()),
        };
        self.dat_auto_update.receiver = None;
        let (text, technical, changed) = summary(&outcomes);
        if let Some(job) = self.dat_auto_update.job.take() {
            if technical.is_some() && !changed {
                self.activity.finish_minor(
                    job,
                    "DAT catalogue updates",
                    text,
                    technical.unwrap_or_default(),
                );
            } else {
                self.activity.finish(job, text, None);
            }
        }
        changed
    }

    pub(super) fn start_dat_auto_update(
        &mut self,
        run: impl FnOnce() -> Outcomes + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let job = self.activity.queue(
            "Checking DAT catalogues for updates",
            super::routes::Route::Section(super::routes::Section::Setup),
            false,
        );
        self.activity.start(job);
        self.dat_auto_update.job = Some(job);
        self.dat_auto_update.receiver = Some(receiver);
        super::backend::spawn_worker(move || {
            let _ = sender.send(run());
        });
    }

    /// Takes the pack check's answer: refreshed lists are adopted (into the
    /// open DAT page, or the saved file when the page is not open), offers
    /// are announced. Nothing is ticked or added, no result is touched.
    fn poll_pack_check(&mut self) {
        let Some(receiver) = &self.dat_auto_update.packs else {
            return;
        };
        let report = match receiver.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the pack check stopped unexpectedly".into()),
        };
        self.dat_auto_update.packs = None;
        let Ok(report) = report else { return };
        if report.is_quiet() {
            return;
        }
        let applied = if report.refreshes.is_empty() {
            Ok(0)
        } else if let Some(workflows) = self.native_workflows.as_mut() {
            match workflows.app.sources_ui.dat_sources_page.as_mut() {
                Some(page) => page.apply_background_pack_refreshes(&report.refreshes),
                None => archivefs_core::dat::tosec_release_pack::default_tosec_packs_path()
                    .and_then(|path| {
                        archivefs_core::dat::tosec_release_pack::background::apply_refreshes_to_file(
                            &path,
                            &report.refreshes,
                        )
                    })
                    .map_err(|error| error.to_string()),
            }
        } else {
            Ok(0)
        };
        let job = self.activity.queue(
            "TOSEC catalogue packs",
            super::routes::Route::Section(super::routes::Section::Setup),
            false,
        );
        self.activity.start(job);
        self.activity
            .finish(job, pack_check_summary(&report, &applied), None);
    }

    /// Shows in Activity what a pack import or refresh on the DAT page did to
    /// the person's choices, so it is still there after the page moves on.
    fn poll_pack_notes(&mut self) {
        let Some(page) = self
            .native_workflows
            .as_mut()
            .and_then(|workflows| workflows.app.sources_ui.dat_sources_page.as_mut())
        else {
            return;
        };
        for note in page.take_activity_notes() {
            let job = self.activity.queue(
                "TOSEC catalogue packs",
                super::routes::Route::Section(super::routes::Section::Setup),
                false,
            );
            self.activity.start(job);
            self.activity.finish(job, note, None);
        }
    }

    /// Takes the automatic catalogue run's answer: each list it registered
    /// joins the catalogue list and is reported in Activity.
    fn poll_auto_catalogues(&mut self, context: &eframe::egui::Context) {
        let Some(receiver) = &self.dat_auto_update.catalogues else {
            return;
        };
        let report = match receiver.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the catalogue worker stopped".into()),
        };
        self.dat_auto_update.catalogues = None;
        let Ok(report) = report else { return };
        self.adopt_added_catalogues(context, &report.added, false);
        self.adopt_added_catalogues(context, &report.unlisted.lost, true);
        self.dat_auto_update.unsure = report.unlisted.unsure;
    }

    fn catalogue_files(&self) -> archivefs_core::Result<Files> {
        match &self.dat_auto_update.files {
            Some(files) => Ok(files.clone()),
            None => Files::of_the_person(),
        }
    }

    /// Puts downloaded lists in the catalogue list, records that they are
    /// there and says so in Activity. `again`: an earlier start downloaded
    /// them. A list undone meanwhile is left out.
    ///
    /// The workflows are made when no page needed them yet: without them the
    /// lists would be on disk, recorded as added, and never used.
    fn adopt_added_catalogues(
        &mut self,
        context: &eframe::egui::Context,
        lists: &[AutoAdded],
        again: bool,
    ) {
        if lists.is_empty() {
            return;
        }
        let Ok(files) = self.catalogue_files() else {
            return;
        };
        let undone: Vec<String> = AutoState::load(&files.journal)
            .map(|state| state.added)
            .unwrap_or_default()
            .into_iter()
            .filter(|added| added.undone)
            .map(|added| added.list_key)
            .collect();
        let lists: Vec<&AutoAdded> = lists
            .iter()
            .filter(|added| !undone.contains(&added.list_key))
            .collect();
        let app = &mut self
            .native_workflows
            .get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    context.clone(),
                ))
            })
            .app;
        if app.sources_ui.dat_sources_page.is_none() {
            app.load_dat_sources_page(files.list.clone());
        }
        let Some(page) = app.sources_ui.dat_sources_page.as_mut() else {
            return;
        };
        let paths: Vec<PathBuf> = lists.iter().map(|added| added.dat_path.clone()).collect();
        page.adopt_auto_added(&paths);
        let (there, missing): (Vec<&AutoAdded>, Vec<&AutoAdded>) = lists
            .into_iter()
            .partition(|added| page.has_saved_catalogue(&added.dat_path));
        let keys: Vec<String> = there.iter().map(|added| added.list_key.clone()).collect();
        // Not recorded: the next start sees them in the list and does it then.
        let _ = auto_catalogues::mark_listed(&files.journal, &keys);
        for added in there {
            let text = if again {
                format!(
                    "EmuWiz downloaded the {} catalogue earlier, but it had not reached your list. It is there now. Undo it under Add compatible catalogues automatically on the DATs page.",
                    added.label
                )
            } else {
                added_text(added)
            };
            self.note_catalogue("Catalogue added automatically", text);
        }
        for added in missing {
            self.note_catalogue(
                "Catalogue not added yet",
                format!(
                    "EmuWiz downloaded the {} catalogue, but could not save it in your list. It tries again the next time EmuWiz starts.",
                    added.label
                ),
            );
        }
    }

    fn note_catalogue(&mut self, title: &str, text: String) {
        let job = self.activity.queue(
            title,
            super::routes::Route::Section(super::routes::Section::Dat),
            false,
        );
        self.activity.start(job);
        self.activity.finish(job, text, None);
    }

    /// Activity's question about lists downloaded earlier that are not in the
    /// catalogue list: only the person knows whether they took them out.
    pub(super) fn show_unlisted_catalogues(&mut self, ui: &mut eframe::egui::Ui) {
        let mut answer = None;
        for (index, added) in self.dat_auto_update.unsure.iter().enumerate() {
            ui.push_id(("unlisted-catalogue", index), |ui| {
                ui.group(|ui| {
                    ui.label(format!(
                        "EmuWiz downloaded the {} catalogue, but it isn't in your list.",
                        added.label
                    ));
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Add").clicked() {
                            answer = Some((index, true));
                        }
                        if ui.button("Leave it out").clicked() {
                            answer = Some((index, false));
                        }
                    });
                });
            });
        }
        if let Some((index, add)) = answer {
            self.answer_unlisted_catalogue(ui.ctx(), index, add);
        }
    }

    /// Both answers are kept: an added list is recorded as being in the list,
    /// one left out as undone, which is never added again by itself.
    fn answer_unlisted_catalogue(
        &mut self,
        context: &eframe::egui::Context,
        index: usize,
        add: bool,
    ) {
        let added = self.dat_auto_update.unsure.remove(index);
        if add {
            self.adopt_added_catalogues(context, &[added], true);
            return;
        }
        let left_out = self.catalogue_files().and_then(|files| {
            auto_catalogues::undo(&files.journal, &files.registry(), &added.list_key)
        });
        let text = match left_out {
            Ok(_) => format!("The {} catalogue stays out of your list.", added.label),
            Err(error) => format!(
                "Your answer about the {} catalogue could not be saved: {error}",
                added.label
            ),
        };
        self.note_catalogue("Catalogue left out", text);
    }
}
