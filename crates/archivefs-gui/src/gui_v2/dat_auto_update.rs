//! Automatic DAT catalogue updates: once per session, shortly after the
//! library first loads, every managed source set to update automatically
//! that is due is checked, and updated when a newer revision exists, through
//! the same verified download as the person's own Update (the previous
//! snapshot is kept for rollback). Manual, disabled and local-import sources
//! are never touched. A changed catalogue reloads the library, so automatic
//! identification checks again against it (and takes its verified library
//! backup first, as always).
use super::identity_review_page::get_catalogue::InList;
use archivefs_core::dat::auto_catalogues::{self, AutoAdded, AutoState, Entered, Wish};
use archivefs_core::dat::sources::ListChange;
use archivefs_core::dat::updates::{ManagedDatSourceId, ManagedDatUpdateOutcome};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[cfg(test)]
#[path = "dat_auto_update_tests.rs"]
mod tests;

/// A list the run added because the library has games for it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Added {
    list: String,
    /// Which catalogue, and why.
    said: String,
}

/// Each source's own result (a source can also appear a second time with
/// the error of a follow-up step, such as marking old results stale).
type Outcomes = Result<Vec<(ManagedDatSourceId, Result<ManagedDatUpdateOutcome, String>)>, String>;

pub(super) const WAITS_FOR_PAGE: &str = "A catalogue is waiting to join your list. It does once the DATs page has finished its work and its changes are saved or reverted.";

#[derive(Default)]
pub(super) struct State {
    started: bool,
    job: Option<u64>,
    receiver: Option<Receiver<Outcomes>>,
    /// The background check of the registered TOSEC packs, run beside it.
    packs: Option<Receiver<PackCheck>>,
    /// Whether the page of catalogues is needed for something it takes in.
    take_in: Option<Receiver<bool>>,
    /// Compatible catalogues added automatically, run after the pack check.
    catalogues: Option<Receiver<CatalogueRun>>,
    /// Lists downloaded earlier that are not in the catalogue list, for a
    /// reason only the person knows. Asked in Activity until answered.
    unsure: Vec<AutoAdded>,
    /// What is still to be done with downloaded lists, one at a time.
    steps: Vec<Step>,
    /// News of the step under way; it is over when its worker lets go.
    step: Option<Receiver<StepNews>>,
    /// The steps so far changed the list; the library is read again once, when
    /// they are done.
    list_changed: bool,
    /// The lists added for the library, for the DAT page's quiet lines.
    added_lines: Vec<String>,
    /// A test's own files; otherwise the person's.
    files: Option<Files>,
}

/// One thing to do with downloaded lists. It waits for locks and disks, so a
/// worker does it.
enum Step {
    Enter(Vec<AutoAdded>, Why),
    LeaveOut(AutoAdded),
    /// This catalogue proved itself on a game of the system it was asked for.
    UseFor {
        source_id: String,
        platform: String,
        name: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    /// This run downloaded them.
    Downloaded,
    /// An earlier start downloaded them, and they never reached the list.
    Lost,
    /// The person pressed Add.
    Asked,
    /// The person asked for this system's list on this game's page.
    ForGame(i64),
    /// The person asked for a system's list on Rename Games.
    ForRename,
}

/// What became of one list, told as soon as it is done: a page that is being
/// edited must know of every change to the saved list.
#[derive(Default)]
struct StepNews {
    /// (title, text) for Activity.
    note: Option<(&'static str, String)>,
    change: Option<ListChange>,
    /// Whether the list a game's page asked for is there now, or why not.
    for_game: Option<(i64, Result<InList, String>)>,
    /// The same for the list Rename Games asked for.
    for_rename: Option<Result<InList, String>>,
    /// The catalogue whose system was filled in.
    used_for: Option<String>,
    /// The saved list was rewritten without a change to hand over (lists were
    /// checked and given their system): the page and the library read it again.
    list_rewritten: bool,
}

impl Step {
    /// `page_open`: the DATs page has the list open; it checks and sets up the
    /// lists it is shown by itself and takes the change handed to it, so a
    /// second rewrite of the list here would only be a change it never heard of.
    fn run(self, files: &Files, page_open: bool, tell: impl Fn(StepNews)) {
        match self {
            Self::Enter(lists, why) => {
                let wish = match why {
                    Why::Downloaded | Why::Lost => Wish::Nobody,
                    Why::Asked => Wish::Answered,
                    Why::ForGame(_) | Why::ForRename => Wish::Button,
                };
                let mut for_game = None;
                let mut for_rename: Option<Result<InList, String>> = None;
                let mut entered_any = false;
                for added in lists {
                    let outcome =
                        auto_catalogues::enter_in_list(&files.journal, &files.list, &added, wish);
                    if matches!(outcome, Entered::Failed(_)) {
                        // It may have been put in and taken out again.
                        crate::dat_catalogue_picker::note_check_finished(&files.list);
                    }
                    entered_any |= matches!(outcome, Entered::Added(_));
                    // One list that works is enough for the check.
                    let result = match &outcome {
                        Entered::Refused(reason) | Entered::Failed(reason) => Err(reason.clone()),
                        Entered::Added(_) => Ok(InList::New),
                        Entered::Settled(_) => Ok(InList::Before),
                    };
                    if let Why::ForGame(id) = why
                        && !matches!(for_game, Some((_, Ok(_))))
                    {
                        for_game = Some((id, result));
                    } else if why == Why::ForRename && !matches!(for_rename, Some(Ok(_))) {
                        for_rename = Some(result);
                    }
                    let change = match &outcome {
                        Entered::Added(change) => Some(change.clone()),
                        _ => None,
                    };
                    tell(StepNews {
                        note: entered_note(&added, why, outcome),
                        change,
                        ..StepNews::default()
                    });
                }
                if entered_any && !page_open {
                    make_usable(files, wish);
                    tell(StepNews {
                        list_rewritten: true,
                        ..StepNews::default()
                    });
                }
                if for_game.is_some() || for_rename.is_some() {
                    tell(StepNews {
                        for_game,
                        for_rename,
                        ..StepNews::default()
                    });
                }
            }
            Self::LeaveOut(added) => {
                let undone = auto_catalogues::undo(
                    &files.journal,
                    &files.registry(),
                    &files.list,
                    &added.list_key,
                );
                let text = match undone.result {
                    Ok(_) => format!("The {} catalogue stays out of your list.", added.label),
                    Err(error) => format!(
                        "Your answer about the {} catalogue could not be saved: {error}",
                        added.label
                    ),
                };
                tell(StepNews {
                    note: Some(("Catalogue left out", text)),
                    change: undone.change,
                    ..StepNews::default()
                });
            }
            Self::UseFor {
                source_id,
                platform,
                name,
            } => {
                use archivefs_core::dat::sources::recognition::apply_automatic_match_for;
                match apply_automatic_match_for(&files.list, &source_id, &platform) {
                    Ok(None) => {}
                    Ok(Some(change)) => tell(StepNews {
                        note: Some((
                            "Catalogue ready for its system",
                            format!(
                                "{name} is used for {platform} from now on: its header names that system and it verified your game. You can undo or change this on the DATs page."
                            ),
                        )),
                        change: Some(change),
                        used_for: Some(source_id),
                        ..StepNews::default()
                    }),
                    Err(refusal) => tell(StepNews {
                        note: Some((
                            "Catalogue has no system yet",
                            format!("{name} was not saved for {platform}. {refusal}"),
                        )),
                        ..StepNews::default()
                    }),
                }
            }
        }
    }
}

/// A list that has just joined the catalogue list is not used by any check
/// until it has been looked at (validated) and given its system, which the
/// DATs page does for lists it is shown. Nothing may depend on that page being
/// open, so the same two steps are done here: the lists with no verdict are
/// checked, then the systems the headers make certain are set (undoable, only
/// while the automatic setting is on, or for lists the person asked for).
fn make_usable(files: &Files, wish: Wish) {
    use std::sync::atomic::AtomicBool;
    let checked = archivefs_core::dat::sources::auto_validate::check_catalogues(
        &files.list,
        archivefs_core::dat::limits::DatLimits::default(),
        &AtomicBool::new(false),
        &mut |_, _, _| {},
    )
    .unwrap_or_default();
    if !checked.checked_any() || checked.not_saved {
        return;
    }
    let setting = || {
        wish == Wish::Answered || AutoState::load(&files.journal).is_ok_and(|state| state.enabled)
    };
    let _ =
        archivefs_core::dat::sources::recognition::apply_automatic_matches(&files.list, &setting);
}

/// What Activity says about a list that was to join the catalogue list.
fn entered_note(added: &AutoAdded, why: Why, outcome: Entered) -> Option<(&'static str, String)> {
    const NOT_ADDED: &str = "Catalogue not added";
    let label = &added.label;
    let failed = |reason: String, then: &str| {
        let text = format!(
            "EmuWiz downloaded the {label} catalogue, but did not add it to your list: {reason}.{then}"
        );
        Some((NOT_ADDED, text))
    };
    match outcome {
        Entered::Added(_) if why == Why::Downloaded => {
            Some(("Catalogue added automatically", added_text(added)))
        }
        Entered::Added(_) if matches!(why, Why::ForGame(_) | Why::ForRename) => {
            Some(("Catalogue added", added_text(added)))
        }
        // The page that asked says it.
        _ if matches!(why, Why::ForGame(_) | Why::ForRename) => None,
        Entered::Added(_) => Some((
            "Catalogue added",
            format!(
                "EmuWiz downloaded the {label} catalogue earlier, but it had not reached your list. It is there now. Undo it under Add compatible catalogues automatically on the DATs page."
            ),
        )),
        Entered::Settled(reason) => (why == Why::Asked).then(|| {
            let text = format!("Nothing was added for the {label} catalogue: {reason}.");
            (NOT_ADDED, text)
        }),
        Entered::Refused(reason) => failed(reason, ""),
        // An old record is not tried again by itself: Activity asks again.
        Entered::Failed(reason) if added.listed == Some(false) => {
            failed(reason, " It tries again the next time EmuWiz starts.")
        }
        Entered::Failed(reason) => {
            failed(reason, " Activity asks again the next time EmuWiz starts.")
        }
    }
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

pub(super) type CatalogueRun = Result<auto_catalogues::RunReport, String>;

/// The real run: the eligible libretro lists for the systems in the library,
/// downloaded one at a time at low priority and added only when the formats
/// they list overlap the formats of the person's files. Does nothing when the
/// person has switched the setting off.
fn production_auto_catalogues() -> CatalogueRun {
    production_catalogues(None)
}

/// `asked`: only this system's lists, because the person pressed a button for
/// it on [`Review identity`](super::identity_review_page).
pub(super) fn production_catalogues(asked: Option<&str>) -> CatalogueRun {
    archivefs_core::dat::auto_identify::lower_this_thread_priority();
    let files = Files::of_the_person().map_err(|e| e.to_string())?;
    let state_path = files.journal.clone();
    // Lists the person added themselves and that never reached the catalogue
    // list: whatever the automatic setting says, they asked for them.
    let adopted = archivefs_core::dat::updates::managed_dat_root()
        .ok()
        .and_then(|root| {
            auto_catalogues::adopt_activated(
                &state_path,
                &files.registry(),
                &root.join("custom"),
                &files.list,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            )
            .ok()
        })
        .unwrap_or_default();
    if asked.is_none()
        && !AutoState::load(&state_path)
            .map_err(|e| e.to_string())?
            .enabled
    {
        return Ok(auto_catalogues::RunReport {
            adopted,
            ..Default::default()
        });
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
    // Nobody waits for the automatic run, so it may take its time.
    let zips = archivefs_core::zip_open::NameReader::new(
        if asked.is_some() {
            auto_catalogues::FORMATS_TIME
        } else {
            std::time::Duration::from_secs(600)
        },
        std::sync::Arc::default(),
    );
    if let Some(platform) = asked {
        return Ok(auto_catalogues::run_asked_for(
            &state_path,
            &registry,
            &root,
            platform,
            &|platform| auto_catalogues::owned_formats(&database, platform, &zips),
            &archivefs_core::identity_source::net_policy::SystemResolver,
            &archivefs_core::identity_source::managed_snapshot::HttpsManagedSourceTransport::default(),
            now,
        ));
    }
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
    Ok(auto_catalogues::RunReport {
        unlisted,
        adopted,
        ..report
    })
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

/// Whether the page of catalogues has something to take in by itself.
fn something_to_take_in() -> bool {
    let state = archivefs_core::dat::auto_catalogues::default_state_path();
    let list = archivefs_core::dat::sources::default_dat_sources_config_path();
    let downloads =
        std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join("Downloads"));
    let (Ok(state), Ok(list)) = (state, list) else {
        return false;
    };
    crate::dat_sources_page::pack_autodetect::has_something_to_take_in(
        &state,
        &list,
        downloads.as_deref(),
    )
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
            "The TOSEC pack list has changed, but could not be updated ({error}). Use \u{201c}Read my pack folders again\u{201d} in DAT Catalogues, under Details"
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
            "{offered} new catalogue(s) for your library are in your TOSEC pack: open DAT Catalogues and use \u{201c}Read my pack folders again\u{201d} under Details to see what each can verify"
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

/// Puts the per-system MAME lists (such as the one for Amstrad GX4000) among
/// the managed sources when the library holds games of that system. Done once
/// per list: a list the person removed or turned off is never put back. A
/// library or file that cannot be read leaves the sources as they are.
fn add_lists_for_the_library() -> Vec<Added> {
    use archivefs_core::dat::managed_sources as managed;
    // The person's switch "Add compatible catalogues automatically": off
    // means nothing is added, and nothing is recorded as offered.
    let Ok(files) = Files::of_the_person() else {
        return Vec::new();
    };
    if !AutoState::load(&files.journal).is_ok_and(|state| state.enabled) {
        return Vec::new();
    }
    let Some(counts) = archivefs_core::default_database_path()
        .ok()
        .and_then(|path| archivefs_core::Database::open_read_only(path).ok())
        .and_then(|database| database.library_platform_counts().ok())
    else {
        return Vec::new();
    };
    let owned: std::collections::BTreeSet<String> = counts.keys().cloned().collect();
    let (Ok(config), Ok(offered)) = (
        managed::default_managed_dat_sources_config_path(),
        archivefs_core::app_dirs::config_path(managed::OFFERED_LISTS_FILE),
    ) else {
        return Vec::new();
    };
    match managed::top_up_lists_for_owned_systems(&config, &offered, &owned) {
        Ok(added) => added
            .into_iter()
            .filter_map(|list| {
                let said = managed::added_list_sentences(std::slice::from_ref(&list), &counts);
                said.into_iter().next().map(|said| Added { list, said })
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// What the last run added, said once in Activity with the run's own line
/// (the list is then fetched in the same run).
static ADDED_BY_THE_RUN: std::sync::Mutex<Vec<Added>> = std::sync::Mutex::new(Vec::new());

/// What the DAT page says about lists added for the library: why, and what has
/// become of each. `outcomes` is `None` while the run is still fetching them.
fn added_lines(added: &[Added], outcomes: Option<&Outcomes>) -> Vec<String> {
    use ManagedDatUpdateOutcome as O;
    let state = |one: &Added| {
        let Some(outcomes) = outcomes else {
            return "It is being downloaded now.";
        };
        let id = ManagedDatSourceId::mame_software_list(one.list.clone()).ok();
        let fetched = outcomes.as_ref().is_ok_and(|all| {
            all.iter().any(|(source, result)| {
                Some(source) == id.as_ref()
                    && matches!(result, Ok(O::Updated { .. } | O::UpToDate { .. }))
            })
        });
        if fetched {
            "It is ready."
        } else {
            "It could not be downloaded yet. EmuWiz tries again by itself."
        }
    };
    added
        .iter()
        .map(|one| format!("{} {}", one.said, state(one)))
        .collect()
}

/// The lists of the run under way; the page shows them before it ends.
fn adding_now() -> Vec<Added> {
    ADDED_BY_THE_RUN
        .lock()
        .map(|said| said.clone())
        .unwrap_or_default()
}

fn said_added_by_the_run() -> Vec<Added> {
    ADDED_BY_THE_RUN
        .lock()
        .map(|mut said| std::mem::take(&mut *said))
        .unwrap_or_default()
}

/// The real run: the person's managed sources and catalogue store, over
/// HTTPS, at low priority.
fn production_run() -> Outcomes {
    use archivefs_core::dat::updates::{
        HttpsManagedDatTransport, ManagedDatUpdateOptions, managed_dat_root,
        run_due_automatic_updates,
    };
    archivefs_core::dat::auto_identify::lower_this_thread_priority();
    let added = add_lists_for_the_library();
    if let Ok(mut said) = ADDED_BY_THE_RUN.lock() {
        said.extend(added);
    }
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
        // Not while somebody is playing: the downloads and the reading of
        // the lists wait for the game to end, then start by themselves.
        if !self.dat_auto_update.started
            && self.loaded
            && self.preferences_restored
            && (cfg!(test) || self.auto_identify.free_of_games())
        {
            self.dat_auto_update.started = true;
            // Tests never reach the network or the person's catalogues.
            if !cfg!(test) {
                self.start_dat_auto_update(production_run);
                let (sender, receiver) = mpsc::channel();
                self.dat_auto_update.packs = Some(receiver);
                super::backend::spawn_worker(move || {
                    let _ = sender.send(production_pack_check());
                });
                self.look_for_lists_to_take_in(something_to_take_in, context);
                self.start_auto_catalogues(production_auto_catalogues, context);
            }
        }
        if !cfg!(test) {
            self.start_auto_catalogues_when_turned_on(production_auto_catalogues, context);
        }
        self.poll_pack_check();
        self.poll_lists_to_take_in(context);
        self.poll_pack_notes();
        let entered = self.poll_auto_catalogues(context);
        self.show_added_lists();
        let Some(receiver) = &self.dat_auto_update.receiver else {
            return entered;
        };
        let outcomes = match receiver.try_recv() {
            Ok(outcomes) => outcomes,
            Err(TryRecvError::Empty) => {
                if self.dat_auto_update.added_lines.is_empty() {
                    self.dat_auto_update.added_lines = added_lines(&adding_now(), None);
                }
                return entered;
            }
            Err(TryRecvError::Disconnected) => Err("the update worker stopped unexpectedly".into()),
        };
        self.dat_auto_update.receiver = None;
        let (mut text, technical, changed) = summary(&outcomes);
        // A list the run added is said first, with why; then what became
        // of it (fetched, or tried again) is in the run's own line.
        let added = said_added_by_the_run();
        if !added.is_empty() {
            let said: Vec<&str> = added.iter().map(|one| one.said.as_str()).collect();
            text = format!("{} {text}", said.join(" "));
            self.dat_auto_update.added_lines = added_lines(&added, Some(&outcomes));
        }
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
        changed || entered
    }

    /// Hands the lines to the DAT page when it is open; one opened later gets
    /// them then.
    fn show_added_lists(&mut self) {
        if self.dat_auto_update.added_lines.is_empty() {
            return;
        }
        let lines = std::mem::take(&mut self.dat_auto_update.added_lines);
        if let Some(page) = self.catalogue_page() {
            page.show_added_lists(&lines);
        }
        self.dat_auto_update.added_lines = lines;
    }

    fn start_auto_catalogues(
        &mut self,
        run: impl FnOnce() -> CatalogueRun + Send + 'static,
        context: &eframe::egui::Context,
    ) {
        let (sender, receiver) = mpsc::channel();
        self.dat_auto_update.catalogues = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let _ = sender.send(run());
            context.request_repaint();
        });
    }

    /// With the switch off at the start the session's run did nothing. Turned
    /// on, it does its work then, and not only after the next start.
    fn start_auto_catalogues_when_turned_on(
        &mut self,
        run: impl FnOnce() -> CatalogueRun + Send + 'static,
        context: &eframe::egui::Context,
    ) {
        if self.dat_auto_update.started
            && self.dat_auto_update.catalogues.is_none()
            && self
                .catalogue_page()
                .is_some_and(|page| page.take_automatic_turned_on())
        {
            self.start_auto_catalogues(run, context);
        }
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

    /// Looks, on a worker, whether something waits for the page of catalogues.
    pub(super) fn look_for_lists_to_take_in(
        &mut self,
        look: impl FnOnce() -> bool + Send + 'static,
        context: &eframe::egui::Context,
    ) {
        let (sender, receiver) = mpsc::channel();
        self.dat_auto_update.take_in = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let _ = sender.send(look());
            context.request_repaint();
        });
    }

    /// Registered folders and new packs are taken in by the page of
    /// catalogues, whatever page is open: it is made here when one waits.
    fn poll_lists_to_take_in(&mut self, context: &eframe::egui::Context) {
        let Some(receiver) = &self.dat_auto_update.take_in else {
            return;
        };
        let waits = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            waits => waits.unwrap_or(false),
        };
        self.dat_auto_update.take_in = None;
        if waits {
            let workflows = self.native_workflows.get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    context.clone(),
                ))
            });
            if let Err(error) = workflows.app.ensure_dat_sources_page_loaded() {
                log::info!("catalogues to take in: {error}");
            }
            context.request_repaint();
        }
    }

    /// It is not known yet whether the page is needed: results may still wait to
    /// be carried over, and a check must not read those games.
    pub(super) fn lists_to_take_in_are_looked_for(&self) -> bool {
        self.dat_auto_update.take_in.is_some()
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

    /// Takes the automatic catalogue run's answer and has a worker put its lists
    /// in the catalogue list. True, once at the end, when the library is to be
    /// read again for it.
    fn poll_auto_catalogues(&mut self, context: &eframe::egui::Context) -> bool {
        let state = &mut self.dat_auto_update;
        if let Some(receiver) = &state.catalogues {
            let report = match receiver.try_recv() {
                Ok(report) => Some(report),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("the catalogue worker stopped".into())),
            };
            if let Some(report) = report {
                state.catalogues = None;
                if let Ok(report) = report {
                    for (lists, why) in [
                        (report.added, Why::Downloaded),
                        (report.unlisted.lost, Why::Lost),
                        (report.adopted, Why::Asked),
                    ] {
                        if !lists.is_empty() {
                            state.steps.push(Step::Enter(lists, why));
                        }
                    }
                    state.unsure = report.unlisted.unsure;
                }
            }
        }
        while let Some(news) = self.dat_auto_update.step.as_ref().map(|r| r.try_recv()) {
            match news {
                Ok(news) => {
                    self.dat_auto_update.list_changed |=
                        news.change.is_some() || news.list_rewritten;
                    if let (Some(change), Some(page)) = (news.change, self.catalogue_page()) {
                        page.hand_over_change(change);
                    }
                    if let Some(source_id) = &news.used_for {
                        self.game_dat_check.system_was_saved(source_id);
                    }
                    if let Some((id, result)) = news.for_game {
                        self.catalogue_entered(id, result);
                    }
                    if let Some(result) = news.for_rename {
                        self.rename_list_entered(result);
                    }
                    if let Some((title, text)) = news.note {
                        self.note_catalogue(title, text);
                    }
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => self.dat_auto_update.step = None,
            }
        }
        self.start_catalogue_step(context);
        // A worker that died, or a list that could not be opened, must not
        // leave the game's page waiting.
        let state = &self.dat_auto_update;
        let for_game = |step: &Step| matches!(step, Step::Enter(_, Why::ForGame(_)));
        if state.step.is_none()
            && !state.steps.iter().any(for_game)
            && let Some(id) = self.review.get_catalogue.entering()
        {
            let why = "your catalogue list could not be changed";
            self.catalogue_entered(id, Err(why.into()));
        }
        let state = &self.dat_auto_update;
        let for_rename = |step: &Step| matches!(step, Step::Enter(_, Why::ForRename));
        if state.step.is_none()
            && !state.steps.iter().any(for_rename)
            && self.rename_rule.entering_list()
        {
            let why = "your catalogue list could not be changed";
            self.rename_list_entered(Err(why.into()));
        }
        if self.dat_auto_update.step.is_some()
            || !std::mem::take(&mut self.dat_auto_update.list_changed)
        {
            return false;
        }
        // An open page that saw the changes asks for it itself.
        self.catalogue_page()
            .is_none_or(|page| !page.list_changes_over())
    }

    pub(super) fn catalogue_page(
        &mut self,
    ) -> Option<&mut crate::dat_sources_page::DatSourcesPageState> {
        self.native_workflows
            .as_mut()
            .and_then(|workflows| workflows.app.sources_ui.dat_sources_page.as_mut())
    }

    /// Has downloaded lists put in the catalogue list for a game's page;
    /// `catalogue_entered` hears when that is done.
    pub(super) fn enter_catalogues_for_game(&mut self, id: i64, lists: Vec<AutoAdded>) {
        let steps = &mut self.dat_auto_update.steps;
        steps.push(Step::Enter(lists, Why::ForGame(id)));
    }

    /// The same for the list Rename Games asked for; `rename_list_entered`
    /// hears when that is done.
    pub(super) fn enter_catalogues_for_rename(&mut self, lists: Vec<AutoAdded>) {
        let steps = &mut self.dat_auto_update.steps;
        steps.push(Step::Enter(lists, Why::ForRename));
    }

    /// Has the system of a catalogue that verified a game saved, by a worker.
    pub(super) fn use_catalogue_for(&mut self, source_id: String, platform: String, name: String) {
        self.dat_auto_update.steps.push(Step::UseFor {
            source_id,
            platform,
            name,
        });
    }

    /// The list is not changed under a page that is working with it or has
    /// changes that are not saved: its own save would be refused.
    pub(super) fn catalogue_page_is_free(&self) -> bool {
        self.native_workflows
            .as_ref()
            .and_then(|workflows| workflows.app.sources_ui.dat_sources_page.as_ref())
            .is_none_or(|page| !page.is_busy() && !page.is_dirty())
    }

    fn start_catalogue_step(&mut self, context: &eframe::egui::Context) {
        if self.dat_auto_update.steps.is_empty() {
            return;
        }
        let free = self.catalogue_page_is_free();
        let steps = &mut self.dat_auto_update.steps;
        let Some(next) = steps
            .iter()
            .position(|step| free || matches!(step, Step::LeaveOut(_)))
        else {
            return;
        };
        let step = steps.remove(next);
        let Ok(files) = self.catalogue_files() else {
            return;
        };
        let page_open = self.catalogue_page().is_some();
        let (sender, receiver) = mpsc::channel();
        self.dat_auto_update.step = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            step.run(&files, page_open, |news| {
                let _ = sender.send(news);
                context.request_repaint();
            });
            drop(sender);
            context.request_repaint();
        });
    }

    fn catalogue_files(&self) -> archivefs_core::Result<Files> {
        match &self.dat_auto_update.files {
            Some(files) => Ok(files.clone()),
            None => Files::of_the_person(),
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
            self.answer_unlisted_catalogue(index, add);
        }
        let joins = |step: &Step| matches!(step, Step::Enter(..));
        if self.dat_auto_update.steps.iter().any(joins) && !self.catalogue_page_is_free() {
            ui.label(WAITS_FOR_PAGE);
        }
    }

    /// Both answers are kept: an added list is recorded as being in the list,
    /// one left out as undone, which is never added again by itself.
    fn answer_unlisted_catalogue(&mut self, index: usize, add: bool) {
        let state = &mut self.dat_auto_update;
        let added = state.unsure.remove(index);
        state.steps.push(if add {
            Step::Enter(vec![added], Why::Asked)
        } else {
            Step::LeaveOut(added)
        });
    }
}
