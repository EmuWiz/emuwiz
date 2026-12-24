//! What the page shows about every list, worked out once and kept until one
//! of the things it is made of changes.
//!
//! With thousands of lists, making it for every picture made the page stand
//! still at each move of the mouse. There is no timer: [`MadeOf`] names every
//! input, and a list that was changed has another revision.

use super::*;
use archivefs_core::dat::sources::is_checksum;
use archivefs_core::dat::sources::recognition::RecognitionState;
use std::ops::{Deref, DerefMut};

/// Counts every change of a value: whoever may change it has changed it.
#[derive(Debug, Default)]
pub(super) struct Counted<T> {
    value: T,
    changes: u64,
}

impl<T> Counted<T> {
    pub(super) fn changes(&self) -> u64 {
        self.changes
    }

    /// What was made of it is made again: files it tells of have changed.
    pub(super) fn look_again(&mut self) {
        self.changes += 1;
    }
}

impl<T> Deref for Counted<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Counted<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.changes += 1;
        &mut self.value
    }
}

type NoIntroStatus = archivefs_core::identity_source::no_intro::ManagedNoIntroStatusReport;

/// One report is the same as another when it is the same object.
struct SameReport(Option<Arc<NoIntroStatus>>);

impl PartialEq for SameReport {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Everything [`Kept`] is made of.
#[derive(PartialEq)]
struct MadeOf {
    lists: [u64; 2],
    changes: [u64; 7],
    managed_sources: ManagedDatSources,
    /// Work that writes files of managed catalogues, or marks a row as busy.
    working: [bool; 3],
    job: Option<String>,
    mame_job: Option<String>,
    managed_job: Option<ManagedDatSourceId>,
    mame_candidate: Option<MameReplacementCandidate>,
    policy_scope: Option<String>,
    load_error: bool,
    recognition: (Option<Result<String, String>>, u32),
    no_intro: SameReport,
    tosec: (Option<String>, Option<String>),
    /// How old a check is, is told in days.
    day: u64,
}

/// What the page shows about every list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Kept {
    pub(super) rows: Vec<DatSourceRowView>,
    pub(super) recognition: RecognitionView,
    pub(super) managed_rows: Vec<ManagedDatSourceRowView>,
    pub(super) redump_bios_rows: Vec<ManagedDatSourceRowView>,
    pub(super) redump_game_rows: Vec<ManagedDatSourceRowView>,
    pub(super) fbneo_rows: Vec<ManagedDatSourceRowView>,
    pub(super) update_health: Vec<update_health::HealthRow>,
    pub(super) authority_rows: Vec<AuthorityProjectionRow>,
    pub(super) coverage_sources: Vec<SourceCoverageEntry>,
    pub(super) unresolved: Vec<UnresolvedDatRowView>,
    pub(super) pending_consequences: Vec<String>,
    pub(super) removals_wait: usize,
    pub(super) policy: DatPolicyView,
    pub(super) dirty: bool,
}

#[derive(Default)]
pub(super) struct Keeper {
    made_of: Option<MadeOf>,
    kept: Option<Kept>,
    #[cfg(test)]
    pub(super) made: usize,
}

/// No-Intro numbers the version of a list with release numbers (`#010`), and
/// dates the others.
fn version_note(version: &str) -> Option<String> {
    if version.starts_with('#') {
        return Some("with release numbers".to_string());
    }
    archivefs_core::dat::catalogue_overview::catalogue_date(version)
        .map(|date| format!("version of {date}"))
}

impl DatSourcesPageState {
    /// `None` for a short list: its files are looked at in the frame itself,
    /// so that a change on a local disk is seen at once.
    fn made_of(&self) -> Option<MadeOf> {
        if !file_looks::is_long(&self.draft) {
            return None;
        }
        Some(MadeOf {
            lists: [self.saved.revision(), self.draft.revision()],
            changes: [
                self.file_looks.changes(),
                self.managed_statuses.changes(),
                self.validations.changes(),
                self.diagnostic_groups.changes(),
                self.coverage_cache.changes(),
                self.validated_awaiting_audit.changes(),
                self.update_health.history_changes(),
            ],
            managed_sources: self.managed_sources.clone(),
            working: [
                self.update_all.job.is_some(),
                self.update_health.job.is_some(),
                self.tosec_job.is_some(),
            ],
            job: self.job.as_ref().map(|job| job.source_id.clone()),
            mame_job: self
                .mame_replacement_job
                .as_ref()
                .map(|job| job.source_id.clone()),
            managed_job: self.managed_job.as_ref().map(|job| job.source_id.clone()),
            mame_candidate: self.mame_replacement_candidate.clone(),
            policy_scope: self.policy_scope.clone(),
            load_error: self.load_error.is_some(),
            recognition: (
                self.recognition_message.clone(),
                self.recognition_checks_finished,
            ),
            no_intro: SameReport(self.no_intro_status.clone()),
            tosec: (
                self.tosec_managed_view.active_sha256.clone(),
                self.tosec_managed_view.active_release.clone(),
            ),
            day: now_unix_seconds() / 86_400,
        })
    }

    /// Takes what is kept, or makes it when something it is made of changed.
    /// [`Self::give_back`] keeps it for the next picture.
    pub(super) fn take_kept(&self) -> Kept {
        self.file_looks.is_read();
        let made_of = self.made_of();
        let mut keeper = self.keeper.borrow_mut();
        if made_of.is_some()
            && made_of == keeper.made_of
            && let Some(kept) = keeper.kept.take()
        {
            return kept;
        }
        keeper.made_of = made_of;
        #[cfg(test)]
        {
            keeper.made += 1;
        }
        drop(keeper);
        self.make_kept()
    }

    pub(super) fn keep(&self, kept: Kept) {
        let mut keeper = self.keeper.borrow_mut();
        if keeper.made_of.is_some() {
            keeper.kept = Some(kept);
        }
    }

    /// The page as it is now, to draw. Give it back when it is drawn.
    pub(crate) fn lend_view(
        &self,
        romm_summary: Option<crate::romm_source::VerifyRommSummary>,
    ) -> DatSourcesPageView {
        self.view_of(self.take_kept(), romm_summary)
    }

    pub(crate) fn give_back(&self, view: DatSourcesPageView) {
        self.keep(Kept {
            rows: view.rows,
            recognition: view.recognition,
            managed_rows: view.managed_rows,
            redump_bios_rows: view.redump_bios_rows,
            redump_game_rows: view.redump_game_rows,
            fbneo_rows: view.fbneo_rows,
            update_health: view.update_health,
            authority_rows: view.authority_rows,
            coverage_sources: view.coverage_sources,
            unresolved: view.unresolved,
            pending_consequences: view.pending_consequences,
            removals_wait: view.removals_wait,
            policy: view.policy,
            dirty: view.dirty,
        });
    }

    /// What to add to the name of each catalogue that shares it with another.
    /// No-Intro publishes many lists twice, once with release numbers in front
    /// of the games' names; only the version it wrote in them says which is
    /// which.
    fn told_apart(&self) -> std::collections::HashMap<&str, String> {
        let mut names: BTreeMap<&str, Vec<&DatSourceEntry>> = BTreeMap::new();
        for entry in self.draft.entries() {
            names.entry(&entry.display_name).or_default().push(entry);
        }
        names.retain(|_, same| same.len() > 1);
        let mut told = std::collections::HashMap::new();
        if names.is_empty() {
            return told;
        }
        let root = archivefs_core::app_dirs::data_path("no_intro_pack");
        let versions = match (&self.no_intro_status, root) {
            (Some(status), Ok(root)) => update_health::no_intro_versions(status, &root),
            _ => Default::default(),
        };
        for same in names.into_values() {
            let notes: Vec<Option<String>> = same
                .iter()
                .map(|entry| versions.get(&entry.path).and_then(|v| version_note(v)))
                .collect();
            for (at, (entry, note)) in same.iter().zip(&notes).enumerate() {
                let alone = notes.iter().filter(|other| *other == note).count() == 1;
                // A checksum tells nobody which one it is.
                let which = match is_checksum(&entry.id) {
                    true => format!("no. {}", at + 1),
                    false => format!("id {}", entry.id),
                };
                let text = match note {
                    Some(note) if alone => note.clone(),
                    Some(note) => format!("{note} · {which}"),
                    None => which,
                };
                told.insert(entry.id.as_str(), text);
            }
        }
        told
    }

    fn make_kept(&self) -> Kept {
        let recognition = self.recognition_view();
        let mut uses: std::collections::HashMap<&str, CatalogueUse> = recognition
            .rows
            .iter()
            .map(|row| (row.source_id.as_str(), row.catalogue_use()))
            .collect();
        // What a refused catalogue could be used for: only a header that names
        // one system for certain says so.
        let mut named: std::collections::HashMap<&str, &'static str> = recognition
            .rows
            .iter()
            .filter(|row| matches!(row.catalogue_use(), CatalogueUse::Refused { .. }))
            .filter_map(|row| match &row.state {
                RecognitionState::Recognised(header) => {
                    Some((row.source_id.as_str(), header.safe_platform()?))
                }
                _ => None,
            })
            .collect();
        let mut covers: std::collections::HashMap<&str, suggested::Covers> = recognition
            .rows
            .iter()
            .filter_map(|row| match &row.state {
                RecognitionState::Recognised(header) => {
                    Some((row.source_id.as_str(), suggested::covers(header)?))
                }
                _ => None,
            })
            .collect();
        let mut apart = self.told_apart();
        let saved = by_id(&self.saved);
        let rows: Vec<DatSourceRowView> = self
            .draft
            .sorted_all()
            .into_iter()
            .map(|entry| DatSourceRowView {
                catalogue_use: uses.remove(entry.id.as_str()).unwrap_or_default(),
                named_system: named.remove(entry.id.as_str()),
                covers: covers.remove(entry.id.as_str()),
                told_apart: apart.remove(entry.id.as_str()),
                ..self.row_view(entry, saved.get(entry.id.as_str()).copied())
            })
            .collect();
        let drafted = by_id(&self.draft);
        let removals_wait = saved.keys().filter(|id| !drafted.contains_key(*id)).count();
        let managed_rows = self.managed_rows_view();
        let redump_bios_rows = self.redump_bios_rows_view();
        let redump_game_rows = self.redump_game_rows_view();
        let fbneo_rows = self.fbneo_rows_view();
        Kept {
            update_health: self.health_rows(
                &managed_rows,
                &redump_bios_rows,
                &redump_game_rows,
                &fbneo_rows,
            ),
            authority_rows: self.authority_projection_view(&redump_game_rows, &fbneo_rows),
            coverage_sources: self.coverage_sources_view(),
            unresolved: self
                .draft
                .unresolved_settings()
                .iter()
                .map(|setting: &UnresolvedDatSetting| UnresolvedDatRowView {
                    explanation: setting.describe(),
                })
                .collect(),
            pending_consequences: self.pending_consequences(&rows),
            removals_wait,
            policy: self.policy_view(),
            dirty: self.is_dirty(),
            rows,
            recognition,
            managed_rows,
            redump_bios_rows,
            redump_game_rows,
            fbneo_rows,
        }
    }

    /// The files of managed catalogues the page tells about. Another part of
    /// EmuWiz may write them.
    pub(super) fn managed_state_files(&self) -> Vec<PathBuf> {
        let keeper = self.keeper.borrow();
        let Some(kept) = &keeper.kept else {
            return Vec::new();
        };
        [
            &kept.managed_rows,
            &kept.redump_bios_rows,
            &kept.redump_game_rows,
            &kept.fbneo_rows,
        ]
        .into_iter()
        .flatten()
        .filter_map(|row| {
            archivefs_core::dat::updates::managed_dat_state_path(&self.managed_root, &row.source_id)
                .ok()
        })
        .collect()
    }
}

#[cfg(test)]
mod tests;

#[test]
fn a_version_tells_the_numbered_list_from_the_dated_one() {
    let note = |version| version_note(version);
    assert_eq!(note("#010 + z002").as_deref(), Some("with release numbers"));
    assert_eq!(
        note("20260613-202423").as_deref(),
        Some("version of 2026-06-13")
    );
    assert_eq!(note("beta"), None);
}
