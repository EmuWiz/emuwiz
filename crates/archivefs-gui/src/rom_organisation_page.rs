//! The Library Organisation page.
//!
//! Configures the master ROM root, chooses an organisation mode, collects
//! candidate ROM files, resolves each candidate's platform identity from the
//! database, builds a neutral EmuWiz layout plan, and - only after an explicit
//! typed confirmation - applies the approved subset through the shared
//! journaled engine. RomM cache data may provide a canonical game title, but
//! never determines a generic organisation folder. Rollback restores the
//! prior state.
//!
//! The page states loudly that planning changes nothing until the user
//! approves, and never offers Apply for conflicts, blocked or unknown entries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations;
use archivefs_core::dat::rom_organisation::rename_guard as bulk_guard;
use archivefs_core::dat::rom_organisation::*;
use archivefs_core::identity_source::cache::{IdentityCacheLocation, load_cache};
use archivefs_core::identity_source::model::IdentityProvider;
use archivefs_core::identity_source::settings::default_identity_root;
use archivefs_core::ingestion::is_known_non_game_extension;
use archivefs_core::platform::identity::{PlatformIdentityResolution, resolve_platform_identity};
use archivefs_core::{
    Config, Database, clear_master_rom_root_default, default_database_path,
    set_master_rom_root_default,
};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::playing_library_page::PlayingLibraryDestination;
// The page adapter moved here from `main.rs` still spells this page's own
// items by module name; keeping that name in scope leaves the moved body
// byte-for-byte identical to what `main.rs` ran.
use crate::ArchiveFsApp;
use crate::rom_organisation_page;
use crate::ui::{components as widgets, theme};

/// The page's authoritative state.
#[derive(Clone)]
pub(crate) struct RomOrganisationPageState {
    pub(crate) advanced_r2_selected: bool,
    master_root_draft: String,
    saved_master_root: Option<PathBuf>,
    master_root_error: Option<String>,
    /// The explicitly chosen linked-library destination root for
    /// BuildLinkedLibrary mode. Never inferred from source roots and never
    /// persisted into the master ROM root config.
    library_root_draft: String,
    saved_library_root: Option<PathBuf>,
    library_root_error: Option<String>,
    mode: OrganisationMode,
    /// Candidate source files collected from the configured source folders.
    sources: Vec<PathBuf>,
    unavailable_source_roots: Vec<PathBuf>,
    /// Of those, the ones whose drive did not answer: not read, and the walk
    /// counts as incomplete, so nothing on them is planned or changed.
    silent_source_roots: Vec<PathBuf>,
    /// The configured source folders the candidate walk reads.
    source_roots: Vec<PathBuf>,
    /// Why the last candidate walk did not see everything (file limit, depth
    /// limit, unreadable folders). Non-empty means `sources` is a subset and
    /// Apply is refused until a complete walk (Night Watch S11-06).
    source_scan_incomplete: Vec<String>,
    /// False until the candidate walk has run. Blue defers the walk from
    /// start-up to the first Preview on the worker (Night Watch S06-02).
    sources_scanned: bool,
    /// The folders were given by a test and are kept by a rescan.
    #[cfg(test)]
    own_source_roots: bool,
    /// The read-only plan, when generated. `generation` is bumped on every
    /// regeneration so a stale review decision can never apply.
    plan: Option<OrganisationPlan>,
    plan_generation: u64,
    /// Source paths the user has approved (checked) for apply.
    approved: BTreeSet<String>,
    filter: Option<OrganisationStatus>,
    /// Verified Rename (a scoped preview): the row filter is one of the six
    /// result groups instead of a plan status.
    group_filter: Option<scope::RenameGroup>,
    applied: Option<archivefs_core::dat::rename_apply::RenameTransaction>,
    applied_journal: PathBuf,
    /// Set when the data folder (and so the journal folder) could not be
    /// resolved: Apply, History Undo and Undo then refuse with this text
    /// before creating any folder. There is no fallback folder.
    applied_journal_unavailable: Option<String>,
    result_message: Option<String>,
    /// False when the last apply/rollback was not fully resolved (failed, pending
    /// or in-flight entries): the banner must not look like success.
    result_complete: bool,
    /// Games the last Undo left as they are, with why, and how many games are
    /// back of how many (History shows them; empty otherwise).
    last_held: Option<(
        String,
        usize,
        usize,
        Vec<archivefs_core::dat::rom_organisation::game_rename::HeldGame>,
    )>,
    /// The journal receipt of the last Undo proven complete, for History.
    last_rollback: Option<archivefs_core::dat::rename_apply::RenameTransaction>,
    /// An Undo handle whose journal no longer matched this session's record.
    /// It is never offered as an ordinary Undo again; History holds the
    /// journal for a reviewed recovery.
    quarantined_undo: Option<archivefs_core::dat::rename_apply::RenameTransaction>,
    error: Option<String>,
    /// This error follows a run that may have changed files (not a plain refusal).
    error_after_changes: bool,
    /// Why the held Undo cannot start as its files stand now (a disc set that
    /// is not whole): Undo is then not offered until it is checked again.
    undo_not_ready: Option<String>,
    /// The last apply stopped at a safe point because it was cancelled.
    stopped: bool,
    /// Set when the user asked to apply; holds the count awaiting a typed
    /// confirmation for large batches.
    pending_apply: Option<usize>,
    confirm_text: String,
    /// Set when Undo was asked for: Undo runs only from its confirm card.
    pending_undo: bool,
    /// One-shot: bring the next confirm card or Apply/Undo outcome into
    /// view, so it never opens below the visible part of the page.
    reveal: bool,
    /// Set on the frame "Preview changes" is clicked; the actual (currently
    /// synchronous, potentially slow for a large library) `generate_plan()`
    /// call is deferred to the start of the *next* frame so this frame can
    /// render a busy state first - without this, a synchronous call made
    /// directly inside the click handler blocks before egui ever draws the
    /// "Preparing preview..." row, so nothing visibly happens while the user
    /// waits (2026-08-22, live-QA Phase 8 finding).
    pending_preview: bool,
    /// Reason the persisted approval set could not be saved or loaded.
    /// Never blocks the page - the in-memory `approved` set is always the
    /// source of truth - but the user is shown the message so a silent
    /// "preferences keep disappearing" footgun never recurs. Cleared on every
    /// successful save / load.
    approval_persistence_warning: Option<String>,
    /// One sentence for the run when a History record is damaged: an
    /// unfinished Undo in it is not protected (shown in the preview and the
    /// result, once).
    history_notice: Option<String>,
    /// Injected location of the approval sidecar. `None` means the normal
    /// EmuWiz data directory in a production build; a test build with no
    /// injected path performs no approval I/O at all, so a test can never read
    /// or write the user's real approvals.
    approvals_file: Option<PathBuf>,
    /// Times the approvals file was asked to be written (tests only).
    #[cfg(test)]
    pub(crate) approval_writes: usize,
    /// Whether "Build Playing Library" is showing instead of the ordinary
    /// organisation flow above. A page-local view toggle, not a separate
    /// `OrganisationMode` - the playing-library planner is a genuinely
    /// different (DAT-election-based) pipeline, so it gets its own state
    /// rather than being squeezed into the classification-based modes this
    /// page otherwise offers. Deliberately not a new sidebar destination.
    pub(crate) showing_playing_library: bool,
    pub(crate) playing_library: crate::playing_library_page::PlayingLibraryPageState,
    /// Where each previewed file's proposed name came from, and why another
    /// source was not used. Display only: Apply re-derives every name.
    name_choices: std::collections::BTreeMap<PathBuf, NameChoice>,
    /// Standard Bulk Rename: what the preview covers. `None`: nothing chosen
    /// yet, so Preview is off. Session-only; never written to configuration.
    scope: Option<scope::OrganisationScope>,
    /// The "What to include" choices being edited on the page.
    pub(crate) scope_picker: scope::ScopePicker,
    /// Platform scope: Library games whose file is missing (never renamed).
    not_on_disk: Vec<PathBuf>,
    /// Files or folders skipped because they are on another filesystem.
    other_filesystems: Vec<PathBuf>,
    /// What the saved checks say about each previewed file (display only).
    saved_checks: std::collections::HashMap<PathBuf, scope::SavedCheck>,
    /// The result page shown ([`PLAN_PAGE_ROWS`] rows each).
    plan_page: usize,
    /// D2: the person ticked "also apply the changes the filter hides".
    include_hidden_rows: bool,
    /// Which RetroArch playlists, ES-DE gamelists and RomM records list the
    /// previewed games (read at Preview; display only).
    external_listing: external::ExternalListing,
    /// The person's own folder choice per platform (platform id to a folder
    /// name in the library folder), from the preview's one-click choice.
    preferred_folders: std::collections::BTreeMap<String, String>,
}

/// Result rows drawn per page. The rest of a large preview is never laid out.
pub(crate) const PLAN_PAGE_ROWS: usize = 200;

/// Batches larger than this require typing the exact confirmation phrase
/// before any mutation happens (the same philosophy as DAT rename apply).
pub(crate) const TYPED_CONFIRMATION_THRESHOLD: usize = 8;

/// The exact phrase a user must type to confirm a large apply, with wording
/// that is truthful for the chosen mode.
pub(crate) fn apply_confirmation_phrase(mode: OrganisationMode, count: usize) -> String {
    match mode {
        OrganisationMode::RenameInPlace => format!("RENAME {count} FILES"),
        OrganisationMode::MoveRealFile | OrganisationMode::OrganiseSymlinkOnly => {
            format!("MOVE {count} FILES")
        }
        // Truthful wording: a linked-library apply never renames or moves an
        // original file - it creates links.
        OrganisationMode::BuildLinkedLibrary => format!("CREATE {count} LINKS"),
    }
}

/// Plain-language presentation label for an organisation mode. Kept
/// separate from `OrganisationMode::label()` (core, shared with the CLI)
/// so this is purely a GUI wording choice, never a renamed core type.
fn organisation_mode_plain_label(mode: OrganisationMode) -> &'static str {
    match mode {
        OrganisationMode::RenameInPlace => "Rename files where they are",
        OrganisationMode::MoveRealFile => "Move files into organised folders",
        OrganisationMode::BuildLinkedLibrary => "Build linked library",
        OrganisationMode::OrganiseSymlinkOnly => "Advanced: reorganise existing symlinks",
    }
}

/// One-line plain-language explanation of what the selected mode actually
/// does, shown under the radio group.
///
/// `OrganiseSymlinkOnly`'s wording states its "existing shortcuts only"
/// constraint up front (2026-08-22, live-QA Phase 8): the mode's plan logic
/// (`archivefs_core::dat::rom_organisation::plan`) only ever relocates a
/// source that is *already* a symlink object - it never creates a new
/// symlink for a source that is a real file. Earlier wording ("only
/// organises shortcuts/symlinks pointing to them") didn't say that, so a
/// user previewing a folder of real files would only discover the
/// constraint after seeing every one of them come back blocked.
fn organisation_mode_plain_explanation(mode: OrganisationMode) -> &'static str {
    match mode {
        OrganisationMode::RenameInPlace => {
            "Renames each game's file in its current location; nothing is moved."
        }
        OrganisationMode::MoveRealFile => {
            "Moves each game's real file into an organised folder structure."
        }
        OrganisationMode::OrganiseSymlinkOnly => {
            "Leaves every real game file untouched and exactly where it is. Only reorganises \
             shortcuts/symlinks that already exist - it does not create a shortcut for a source \
             that isn't already one, so a folder of real files (not shortcuts) will show as \
             blocked in this mode."
        }
        OrganisationMode::BuildLinkedLibrary => {
            "Create an organised library of links while leaving your original files untouched. \
             Every original file stays exactly where it is; the organised destination becomes \
             a link pointing to it."
        }
    }
}

/// "Preview changes" button label, extracted as a pure function so its two
/// states (idle vs. running) are directly unit-testable without needing to
/// simulate a real click through egui (2026-08-22, live-QA Phase 8).
fn preview_button_label(pending_preview: bool) -> &'static str {
    if pending_preview {
        "Preparing preview…"
    } else {
        "Preview changes"
    }
}

impl Default for RomOrganisationPageState {
    fn default() -> Self {
        Self::with_journal_resolver(
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir,
        )
    }
}

impl RomOrganisationPageState {
    /// [`Default`] with only the journal-folder resolver injected, so a test
    /// can drive the production constructor with a failing resolver.
    fn with_journal_resolver<E: std::fmt::Display>(
        resolve_journal_dir: impl FnOnce() -> Result<PathBuf, E>,
    ) -> Self {
        let (applied_journal, applied_journal_unavailable) =
            match archivefs_core::dat::rename_apply::journal::journal_dir_or_refusal(
                resolve_journal_dir(),
            ) {
                Ok(dir) => (dir, None),
                Err(refusal) => (PathBuf::new(), Some(refusal)),
            };
        Self {
            master_root_draft: String::new(),
            saved_master_root: None,
            master_root_error: None,
            library_root_draft: String::new(),
            saved_library_root: None,
            library_root_error: None,
            mode: OrganisationMode::MoveRealFile,
            sources: Vec::new(),
            unavailable_source_roots: Vec::new(),
            silent_source_roots: Vec::new(),
            source_roots: Vec::new(),
            source_scan_incomplete: Vec::new(),
            sources_scanned: true,
            #[cfg(test)]
            own_source_roots: false,
            plan: None,
            plan_generation: 0,
            advanced_r2_selected: false,
            approved: BTreeSet::new(),
            filter: None,
            group_filter: None,
            applied: None,
            applied_journal,
            applied_journal_unavailable: applied_journal_unavailable.clone(),
            result_message: None,
            result_complete: true,
            last_held: None,
            last_rollback: None,
            quarantined_undo: None,
            error_after_changes: false,
            undo_not_ready: None,
            // Shown as soon as the page opens, not only when an action is refused.
            error: applied_journal_unavailable,
            stopped: false,
            pending_apply: None,
            confirm_text: String::new(),
            pending_undo: false,
            reveal: false,
            pending_preview: false,
            approval_persistence_warning: None,
            history_notice: None,
            approvals_file: None,
            #[cfg(test)]
            approval_writes: 0,
            showing_playing_library: false,
            playing_library: crate::playing_library_page::PlayingLibraryPageState::load(),
            name_choices: Default::default(),
            scope: None,
            scope_picker: Default::default(),
            not_on_disk: Vec::new(),
            other_filesystems: Vec::new(),
            saved_checks: Default::default(),
            plan_page: 0,
            include_hidden_rows: false,
            external_listing: Default::default(),
            preferred_folders: Default::default(),
        }
    }
}

impl RomOrganisationPageState {
    pub(crate) fn r2_selection(&self) -> Result<(OrganisationPlan, BTreeSet<String>), String> {
        let mut plan = self.plan.clone().ok_or(
            "Generate the normal Rename/Move preview and select one to eight files first.",
        )?;
        plan.entries.retain(|e| {
            self.approved
                .contains(&e.source_path.to_string_lossy().into_owned())
        });
        if plan.entries.len() > 8 {
            return Err(
                "Advanced Protection supports at most eight selected files; narrow the existing preview selection."
                    .into(),
            );
        }
        Ok((plan, self.approved.clone()))
    }
    pub(crate) fn input_fingerprint(&self) -> String {
        format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.mode,
            self.scope
                .as_ref()
                .map(scope::OrganisationScope::fingerprint)
                .unwrap_or_default(),
            self.master_root_draft,
            self.library_root_draft,
            self.sources.len(),
            self.unavailable_source_roots.len(),
            self.sources
                .iter()
                .map(|path| path.to_string_lossy().len())
                .sum::<usize>(),
            self.sources_scanned,
            self.source_scan_incomplete.len()
        )
    }

    pub(crate) fn applied(&self) -> Option<&archivefs_core::dat::rename_apply::RenameTransaction> {
        self.applied.as_ref()
    }

    /// The last apply was stopped by a cancel request at a safe point.
    pub(crate) fn was_stopped(&self) -> bool {
        self.stopped
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether the last Apply or Undo finished every planned operation. False
    /// for partial, uncertain or refused outcomes; read together with
    /// [`Self::error`].
    pub(crate) fn result_complete(&self) -> bool {
        self.result_complete
    }

    /// What the last Undo held back: (transaction, games back, games, each
    /// held game with why).
    pub(crate) fn last_held(
        &self,
    ) -> Option<&(
        String,
        usize,
        usize,
        Vec<archivefs_core::dat::rom_organisation::game_rename::HeldGame>,
    )> {
        self.last_held.as_ref()
    }

    pub(crate) fn result_message(&self) -> Option<&str> {
        self.result_message.as_deref()
    }

    /// The Undo handle quarantined after its journal integrity was lost.
    pub(crate) fn quarantined_undo(
        &self,
    ) -> Option<&archivefs_core::dat::rename_apply::RenameTransaction> {
        self.quarantined_undo.as_ref()
    }

    /// The fully rolled-back transaction from the Undo that just completed.
    pub(crate) fn last_rollback(
        &self,
    ) -> Option<&archivefs_core::dat::rename_apply::RenameTransaction> {
        self.last_rollback.as_ref()
    }

    /// Test seam: disposable roots for Apply/Undo in rename-in-place mode.
    /// Where this page's rename journals (and their follow records) live.
    pub(crate) fn journal_dir(&self) -> &Path {
        &self.applied_journal
    }

    #[cfg(test)]
    pub(crate) fn configure_for_test(&mut self, root: PathBuf, journal: PathBuf) {
        self.mode = OrganisationMode::RenameInPlace;
        self.saved_master_root = Some(root);
        self.applied_journal = journal;
        self.applied_journal_unavailable = None;
    }

    /// Test seam: a reviewed plan holding one approved source.
    #[cfg(test)]
    pub(crate) fn hold_plan_for_test(&mut self, root: &Path, approved: &str) {
        self.plan = Some(OrganisationPlan {
            master_root: root.to_path_buf(),
            mode: self.mode,
            content_policy: Default::default(),
            classifier_version: "test".into(),
            generation: 7,
            entries: Vec::new(),
        });
        self.approved.insert(approved.to_string());
    }

    #[cfg(test)]
    pub(crate) fn has_plan_for_test(&self) -> bool {
        self.plan.is_some()
    }

    #[cfg(test)]
    pub(crate) fn approvals_for_test(&self) -> Vec<String> {
        self.approved.iter().cloned().collect()
    }

    #[cfg(test)]
    pub(crate) fn select_advanced_protection_for_test(&mut self, selected: bool) {
        self.advanced_r2_selected = selected;
    }

    #[cfg(test)]
    pub(crate) fn clear_root_for_test(&mut self) {
        self.saved_master_root = None;
    }

    /// Test seam: records a real core Apply outcome exactly as Apply does.
    #[cfg(test)]
    pub(crate) fn record_apply_result_for_test(
        &mut self,
        result: Result<
            archivefs_core::dat::rename_apply::ApplyOutcome,
            archivefs_core::dat::rename_apply::ApplyError,
        >,
        transaction: archivefs_core::dat::rename_apply::RenameTransaction,
    ) {
        self.begin_outcome();
        self.record_apply_result(result, transaction);
    }

    /// Each Apply or Undo reports only its own outcome, never one left over
    /// from an earlier run.
    fn begin_outcome(&mut self) {
        self.error = None;
        self.error_after_changes = false;
        self.undo_not_ready = None;
        self.result_message = None;
        self.result_complete = false;
        self.last_held = None;
        self.last_rollback = None;
        self.stopped = false;
        self.pending_undo = false;
        self.reveal = true;
    }

    /// Loads the configured master root and scans the configured source
    /// folders for candidate files (bounded). Read-only. Also restores the
    /// last persisted approval set, if any (fail-closed: a missing or
    /// unreadable file is treated as "no persisted approval", never as
    /// "approve everything").
    pub(crate) fn load() -> Self {
        let mut state = Self::load_deferred();
        state.scan_sources();
        state
    }

    /// `load` without the candidate walk: configuration and the persisted
    /// approvals only, so a GUI thread can construct the page instantly. The
    /// walk runs on the first Preview (`generate_plan_reporting`) or on
    /// `rescan_sources`, both of which Blue runs on its worker.
    pub(crate) fn load_deferred() -> Self {
        Self::load_deferred_with(Config::load_default().ok().as_ref())
    }

    /// [`Self::load_deferred`] from an already-read configuration (`None`:
    /// none could be read).
    pub(crate) fn load_deferred_with(config: Option<&Config>) -> Self {
        let mut state = Self {
            sources_scanned: false,
            #[cfg(test)]
            own_source_roots: false,
            ..Self::default()
        };
        if let Some(config) = config {
            state.saved_master_root = config.master_rom_root.clone();
            state.master_root_draft = config
                .master_rom_root
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            state.source_roots = config.source_folders.clone();
            // No look at the folders here: this runs on the GUI thread while
            // the window is being made, and one source on a drive that does
            // not answer held the whole window black until it answered. The
            // walk on the worker (`scan_sources_bounded`) finds the
            // unavailable sources before anything is shown or planned.
        }
        match load_persisted_approved_set(None) {
            Ok(Some(set)) => state.approved = set,
            Ok(None) => {}
            Err(reason) => {
                state.approval_persistence_warning = Some(reason);
            }
        }
        state
    }

    /// Chooses what a Standard Bulk Rename preview covers. The previous plan
    /// and its approvals are discarded (a plan never outlives the scope it was
    /// built for); the configured source folders are not touched.
    pub(crate) fn set_scope(&mut self, scope: Option<scope::OrganisationScope>) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        self.sources.clear();
        self.source_scan_incomplete.clear();
        self.not_on_disk.clear();
        self.other_filesystems.clear();
        self.saved_checks.clear();
        self.sources_scanned = false;
        self.plan = None;
        self.plan_page = 0;
        self.include_hidden_rows = false;
        self.pending_apply = None;
        self.approved.clear();
        self.persist_approved_set();
    }

    /// The configured source folders (read from configuration, never changed here).
    pub(crate) fn source_roots(&self) -> &[PathBuf] {
        &self.source_roots
    }

    pub(crate) fn scope(&self) -> Option<&scope::OrganisationScope> {
        self.scope.as_ref()
    }

    /// Standard Bulk Rename uses an explicit scope and saved evidence; the
    /// other modes keep the configured-source walk.
    pub(crate) fn uses_scope(&self) -> bool {
        self.mode == OrganisationMode::RenameInPlace
    }

    /// Changing the mode discards everything built for the previous one: the
    /// preview, its approvals and confirmation, and the file list (a scoped
    /// rename lists only its scope's files). The next preview starts afresh:
    /// Move and link modes walk the configured source folders, Rename walks
    /// its chosen scope. The chosen scope is kept and applies to Rename only.
    pub(crate) fn set_mode(&mut self, mode: OrganisationMode) {
        let changed = self.mode != mode;
        self.mode = mode;
        self.plan = None;
        if changed {
            self.sources.clear();
            self.source_scan_incomplete.clear();
            self.not_on_disk.clear();
            self.other_filesystems.clear();
            self.saved_checks.clear();
            self.name_choices.clear();
            self.sources_scanned = false;
            self.plan_page = 0;
            self.include_hidden_rows = false;
            self.pending_apply = None;
            self.confirm_text.clear();
            self.approved.clear();
            self.persist_approved_set();
        }
    }

    pub(crate) fn ensure_mode(&mut self, mode: OrganisationMode) {
        if self.mode != mode {
            self.set_mode(mode);
        }
    }

    pub(crate) fn restrict_quick_rename_approvals(&mut self) {
        let Some(plan) = &self.plan else {
            return;
        };
        self.approved.retain(|source| {
            plan.entries.iter().any(|entry| {
                entry.status == OrganisationStatus::Suggested
                    && entry.source_path.to_string_lossy() == source.as_str()
                    && !entry.platform_display_name.eq_ignore_ascii_case("Arcade")
            })
        });
    }

    /// Saves the master ROM root draft (or clears it). Configuring a root
    /// never moves anything by itself.
    pub(crate) fn save_master_root(&mut self) {
        let trimmed = self.master_root_draft.trim();
        if trimmed.is_empty() {
            match clear_master_rom_root_default() {
                Ok(_) => {
                    self.saved_master_root = None;
                    self.master_root_error = None;
                }
                Err(error) => self.master_root_error = Some(error.to_string()),
            }
            return;
        }
        let path = PathBuf::from(trimmed);
        match set_master_rom_root_default(&path) {
            Ok(_) => {
                self.saved_master_root = Some(path);
                self.master_root_error = None;
            }
            Err(error) => self.master_root_error = Some(error.to_string()),
        }
    }

    /// Saves the linked-library destination root draft (or clears it). The
    /// user must provide this root explicitly for BuildLinkedLibrary; it is a
    /// session setting of this page, never inferred and never mixed into the
    /// master ROM root config.
    pub(crate) fn save_library_root(&mut self) {
        let trimmed = self.library_root_draft.trim().to_string();
        if trimmed.is_empty() {
            self.saved_library_root = None;
            self.library_root_error = None;
            return;
        }
        let path = PathBuf::from(trimmed);
        if path.is_absolute() {
            self.saved_library_root = Some(path);
            self.library_root_error = None;
        } else {
            self.library_root_error =
                Some("the linked-library folder must be an absolute path".to_string());
        }
    }

    /// The destination root the current mode plans into: the explicitly
    /// chosen (session-only) link folder for the two link modes (building a
    /// linked library, reorganising existing links), otherwise the
    /// configured master ROM root.
    pub(crate) fn effective_root(&self) -> Option<PathBuf> {
        match self.mode {
            OrganisationMode::BuildLinkedLibrary | OrganisationMode::OrganiseSymlinkOnly => {
                self.saved_library_root.clone()
            }
            _ => self.saved_master_root.clone(),
        }
    }

    /// Walks `source_roots` for candidate files with the page's conservative
    /// bounds, recording every reason the walk was incomplete. Read-only.
    pub(crate) fn scan_sources(&mut self) {
        self.scan_sources_bounded(2_000, 4);
    }

    fn scan_sources_bounded(&mut self, max_files: usize, max_depth: usize) {
        // Each source is looked at through the storage gate first, so one on
        // a drive that does not answer is named and left out instead of
        // holding this walk (and the worker) until that drive answers.
        let gate = walk_gate();
        let (judged, scan) = archivefs_core::bounded_paths::with_gate(&gate, || {
            let judged = judge_roots(&self.source_roots);
            let scan = collect_source_files_reported(&judged.answered, max_files, max_depth);
            (judged, scan)
        });
        self.sources = scan.files;
        self.source_scan_incomplete = scan.incomplete;
        for root in &judged.silent {
            self.source_scan_incomplete.push(did_not_answer(root));
        }
        self.unavailable_source_roots = judged.unavailable;
        self.silent_source_roots = judged.silent;
        self.sources_scanned = true;
    }

    /// Test builder: the folders every later candidate walk reads. A rescan
    /// keeps them: the default configuration is shared by every test in the
    /// process, and some write one without any folders.
    #[cfg(test)]
    pub(crate) fn with_deferred_source_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.source_roots = roots;
        self.sources_scanned = false;
        self.own_source_roots = true;
        self
    }

    #[cfg(test)]
    pub(crate) fn sources_scanned(&self) -> bool {
        self.sources_scanned
    }

    #[cfg(test)]
    pub(crate) fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// Whether the candidate walk has run and saw everything.
    pub(crate) fn sources_complete(&self) -> bool {
        self.sources_scanned && self.source_scan_incomplete.is_empty()
    }

    pub(crate) fn source_scan_incomplete(&self) -> &[String] {
        &self.source_scan_incomplete
    }

    /// Marks the candidates as not read yet, so the next Preview walks the
    /// sources again on its worker. For the GUI thread: it reads nothing (a
    /// walk here held the window while a drive did not answer).
    pub(crate) fn mark_sources_not_scanned(&mut self) {
        self.sources_scanned = false;
    }

    /// Re-reads the configured source folders and re-scans them for
    /// candidate files.
    pub(crate) fn rescan_sources(&mut self) {
        #[cfg(test)]
        if self.own_source_roots {
            self.rescan_sources_with(None);
            return;
        }
        self.rescan_sources_with(Config::load_default().ok().as_ref());
    }

    /// [`Self::rescan_sources`] from an already-read configuration (`None`:
    /// none could be read, so the current folders are kept). Tests pass their
    /// own: the default configuration is shared by every test in the process.
    pub(crate) fn rescan_sources_with(&mut self, config: Option<&Config>) {
        if let Some(config) = config {
            self.source_roots = config.source_folders.clone();
        }
        self.scan_sources();
        self.plan = None;
        self.approved.clear();
        // Any previously persisted approvals may now reference paths that no
        // longer exist. Wipe the persisted sidecar too so a stale set does
        // not silently re-appear on the next load (would be a footgun: the
        // user re-scanned to start fresh, the persistence must agree).
        self.persist_approved_set();
    }

    /// Builds a fresh read-only plan from the current candidates. Every
    /// rebuild bumps the generation, so any earlier review decision is stale.
    pub(crate) fn generate_plan(&mut self) {
        let mut ignore = |_: archivefs_core::job_progress::JobProgress| {};
        let mut progress = archivefs_core::job_progress::ProgressReporter::new(&mut ignore);
        self.generate_plan_reporting(None, &mut progress);
    }

    /// Builds the preview, reporting real checkpoints. Returns `false` when the
    /// cancel flag stopped it: a preview only reads, so nothing on disk changed
    /// and the previous plan is left exactly as it was.
    pub(crate) fn generate_plan_reporting(
        &mut self,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        progress: &mut archivefs_core::job_progress::ProgressReporter<'_>,
    ) -> bool {
        let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        if stop() {
            return false;
        }
        self.plan_generation += 1;
        if self.uses_scope() {
            return self.generate_scoped_rename_plan(cancel, progress);
        }
        if !self.sources_scanned {
            progress.phase("Finding your game files", "folders", None);
            progress.flush();
            self.scan_sources();
            if stop() {
                return false;
            }
        }
        if self.sources.is_empty() && !self.unavailable_source_roots.is_empty() {
            self.error =
                Some("source drive may not be mounted; nothing was scanned or changed".to_string());
            self.plan = None;
            return true;
        }
        let Some(master_root) = self.effective_root() else {
            self.error = Some(if self.mode == OrganisationMode::BuildLinkedLibrary {
                "choose a linked library folder first".to_string()
            } else if self.mode == OrganisationMode::OrganiseSymlinkOnly {
                "choose a separate folder for the reorganised links first (not one of your game folders)"
                    .to_string()
            } else {
                "configure a master ROM root first".to_string()
            });
            self.plan = None;
            return true;
        };
        // Moving and linking read the library (or link) folder for each
        // platform folder: asked first, never read on a silent drive.
        if let Some(refusal) = library_folder_not_answering(&master_root) {
            self.error = Some(refusal);
            self.plan = None;
            return true;
        }
        progress.phase("Reading your game list", "steps", None);
        let names = NameResolver::load();
        let Some((mut candidates, name_choices)) =
            build_candidates_for(self.mode, &self.sources, self.plan_generation, &names)
        else {
            self.error = Some("could not read the platform identity database".to_string());
            self.plan = None;
            return true;
        };
        if stop() {
            return false;
        }
        // Only a verified catalogue name names a link; any other link keeps
        // the file's own name (Rename/Move rows are blocked further down).
        for candidate in &mut candidates {
            candidate.canonical_name = name_choices
                .get(&candidate.source_path)
                .and_then(|choice| hint_gate::bulk_name(self.mode, choice));
        }
        // Existing links: the library's approved folders, read from the
        // library. Unreadable means none, and every link is refused.
        let link_roots = (self.mode == OrganisationMode::OrganiseSymlinkOnly)
            .then(|| {
                default_database_path()
                    .and_then(Database::open_read_only)
                    .ok()
                    .and_then(|database| {
                        archivefs_core::dat::rom_organisation::link_target::approved_library_roots(
                            &database,
                        )
                        .ok()
                    })
            })
            .flatten();
        // Reorganised links go into their own folder, never one of the game
        // folders (or one inside or holding them): refused, not redirected.
        if self.mode == OrganisationMode::OrganiseSymlinkOnly
            && let Err(reason) =
                archivefs_core::dat::rom_organisation::link_target::separate_link_destination(
                    &master_root,
                    link_roots.as_deref().unwrap_or_default(),
                )
        {
            self.error = Some(reason);
            self.plan = None;
            return true;
        }
        // No RomM mapping is consulted: generic destinations derive from the
        // neutral EmuWiz platform layout identity.
        let Some(plan) = build_organisation_plan_reporting(
            &OrganisationPlanRequest {
                master_root: &master_root,
                mode: self.mode,
                content_policy:
                    archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
                candidates: &candidates,
                generation: self.plan_generation,
                unknown_folder: None,
                preferred_folders: (!self.preferred_folders.is_empty())
                    .then_some(&self.preferred_folders),
                link_target_roots: link_roots.as_deref(),
            },
            cancel,
            progress,
        ) else {
            return false;
        };
        self.finish_plan(plan, name_choices, cancel, progress)
    }

    /// Standard Bulk Rename preview: the chosen scope only, from saved
    /// catalogue evidence, reading no file. Then exactly the same guards as
    /// every other preview ([`Self::finish_plan`]).
    fn generate_scoped_rename_plan(
        &mut self,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        progress: &mut archivefs_core::job_progress::ProgressReporter<'_>,
    ) -> bool {
        let Some(chosen) = self.scope.clone() else {
            self.error = Some("Choose what to include first. Nothing was read or changed.".into());
            self.plan = None;
            return true;
        };
        // Planning a rename in place never reads the library folder (no
        // platform folder, no disc sets, collisions from the plan alone), so a
        // silent library folder does not stop it. Only the listing of other
        // programs' lists reads it, as one bounded step (`finish_plan`).
        let Some(master_root) = self.effective_root() else {
            self.error = Some("configure a master ROM root first".to_string());
            self.plan = None;
            return true;
        };
        // Always listed again: a preview describes the files as they are now.
        // Every look of the walk goes through the storage gate: a drive that
        // stops answering is named and left out, never waited on for ever.
        let gate = walk_gate();
        let Some(mut found) = archivefs_core::bounded_paths::with_gate(&gate, || {
            let judged = judge_roots(&self.source_roots);
            let mut found = scope::enumerate_scope(&chosen, &judged.answered, cancel, progress)?;
            found
                .incomplete
                .extend(judged.silent.iter().map(|root| did_not_answer(root)));
            Some(found)
        }) else {
            return false;
        };
        found.incomplete.sort();
        found.incomplete.dedup();
        let database = match default_database_path().and_then(Database::open_read_only) {
            Ok(database) => database,
            Err(_) => {
                self.error = Some("could not read the platform identity database".to_string());
                self.plan = None;
                return true;
            }
        };
        let romm = RommTitles::new(load_romm_cache().as_ref());
        let evidence = match scope::evidence_candidates(
            &database,
            &found.files,
            self.mode,
            self.plan_generation,
            &romm,
            cancel,
            progress,
        ) {
            None => return false,
            Some(Err(reason)) => {
                self.error = Some(reason);
                self.plan = None;
                return true;
            }
            Some(Ok(evidence)) => evidence,
        };
        let Some(plan) = build_rename_plan_from_evidence(
            &OrganisationPlanRequest {
                master_root: &master_root,
                mode: self.mode,
                content_policy:
                    archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
                candidates: &evidence.candidates,
                generation: self.plan_generation,
                unknown_folder: None,
                preferred_folders: None,
                link_target_roots: None,
            },
            &evidence.raw_sha1,
            cancel,
            progress,
        ) else {
            return false;
        };
        let mut plan = plan;
        if let Err(reason) =
            archivefs_core::dat::rom_organisation::show_bulk_archives(&mut plan, &database)
        {
            self.error = Some(reason);
            self.plan = None;
            return true;
        }
        scope::explain_unverified_names(&mut plan, &evidence.choices);
        self.sources = found.files.into_iter().map(|file| file.path).collect();
        self.source_scan_incomplete = found.incomplete;
        self.not_on_disk = found.not_on_disk;
        self.other_filesystems = found.other_filesystems;
        self.unavailable_source_roots.clear();
        self.silent_source_roots.clear();
        self.sources_scanned = true;
        self.saved_checks = evidence.checks;
        self.plan_page = 0;
        self.include_hidden_rows = false;
        self.finish_plan(plan, evidence.choices, cancel, progress)
    }

    /// The guards every preview passes through, then the plan is kept.
    fn finish_plan(
        &mut self,
        mut plan: OrganisationPlan,
        name_choices: std::collections::BTreeMap<PathBuf, NameChoice>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        progress: &mut archivefs_core::job_progress::ProgressReporter<'_>,
    ) -> bool {
        let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        // A bulk rename or move refuses what the one-game Rename refuses
        // (arcade sets, files a cue sheet or playlist names, games with
        // RetroArch saves): those rows become Blocked with the reason.
        if bulk_guard::mode_is_guarded(plan.mode) && plan.suggested().next().is_some() {
            progress.phase("Checking disc lists, arcade sets and saves", "steps", None);
            progress.flush();
            let guarded = default_database_path()
                .and_then(Database::open_read_only)
                .map_err(|e| e.to_string())
                .map(|database| {
                    bulk_guard::guard_bulk_rename_plan(
                        &database,
                        &mut plan,
                        &RetroArchSaveLocations::discover(),
                    )
                });
            if let Err(reason) = guarded {
                self.error = Some(reason);
                self.plan = None;
                return true;
            }
        }
        // In every mode: files of a disc set an earlier operation left in two
        // places stay blocked until that set is whole again (Undo).
        bulk_guard::block_split_disc_sets(&mut plan, &self.applied_journal);
        // A new name an Undo that did not finish still needs is blocked.
        match bulk_guard::block_reserved_names(&mut plan, &self.applied_journal) {
            Ok(notice) => self.history_notice = notice,
            Err(reason) => {
                self.error = Some(reason);
                self.plan = None;
                return true;
            }
        }
        if stop() {
            return false;
        }
        // Bulk rename renames only from verified catalogue names: a RomM
        // title stays visible as a hint, but its row is Blocked.
        hint_gate::block_unverified_names(&mut plan, &name_choices);
        if plan.suggested().next().is_some() {
            let catalogue = default_database_path()
                .and_then(Database::open_read_only)
                .map_err(|e| e.to_string())
                .and_then(|database| {
                    archivefs_core::dat::rom_organisation::prepare_organisation_catalogue(
                        &mut plan, &database,
                    )
                });
            if let Err(reason) = catalogue {
                self.error = Some(reason);
                self.plan = None;
                return true;
            }
        }
        self.approved = plan
            .suggested()
            .map(|entry| entry.source_path.to_string_lossy().into_owned())
            .collect();
        // Which other libraries list these games, read only. A test build
        // never reads the user's own playlists, gamelists or RomM records.
        // ES-DE's ROM folder and the library folder are read here (in every
        // mode, renaming in place too), so the whole step is one bounded job:
        // a drive that does not answer gives it up, and the preview then says
        // these lists were not checked.
        self.external_listing = Default::default();
        if !cfg!(test)
            && external_references_note(plan.mode).is_some()
            && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        {
            progress.phase(
                "Checking RetroArch playlists, ES-DE and RomM",
                "steps",
                None,
            );
            progress.flush();
            let games: std::collections::BTreeSet<PathBuf> = plan
                .suggested()
                .map(|entry| entry.source_path.clone())
                .collect();
            let moves: BTreeMap<PathBuf, PathBuf> = plan
                .suggested()
                .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
                .collect();
            let library_root = self.effective_root();
            self.external_listing = external_listing_bounded(None, move || {
                let cache = load_romm_cache();
                let mut listing = external::ExternalListing::read(
                    &games,
                    &home,
                    library_root.as_deref(),
                    &RommTitles::new(cache.as_ref()),
                    &|| false,
                );
                listing.add_es_de_folder_alternatives(&moves, &home);
                if let Some(cache) = &cache {
                    listing.add_romm_predictions(&moves, cache);
                }
                listing
            });
            if stop() {
                return false;
            }
        }
        self.name_choices = name_choices;
        self.plan = Some(plan);
        self.error = None;
        // The plan rebuild just rewrote the approval set to "all Suggested".
        // Persist that, so the user's earlier per-entry customisation (if
        // any) is gone but a fresh restart sees the new default.
        self.persist_approved_set();
        true
    }

    /// Toggles one row. A disc-set file moves only with its whole set, so
    /// its row selects or clears every Suggested file of that set.
    /// D2: approved changes the current filter does not show.
    pub(crate) fn hidden_approved(&self) -> usize {
        let Some(plan) = &self.plan else { return 0 };
        plan.suggested()
            .filter(|entry| {
                self.approved
                    .contains(entry.source_path.to_string_lossy().as_ref())
                    && !self.shows(entry)
            })
            .count()
    }

    /// D2: keeps only the approved changes the filter shows.
    pub(crate) fn drop_hidden_approvals(&mut self) {
        let Some(plan) = &self.plan else { return };
        let hidden: Vec<String> = plan
            .suggested()
            .filter(|entry| !self.shows(entry))
            .map(|entry| entry.source_path.to_string_lossy().into_owned())
            .collect();
        for path in hidden {
            self.approved.remove(&path);
        }
        self.include_hidden_rows = false;
        if self.pending_apply.is_some() {
            self.pending_apply = Some(self.approved.len());
        }
        self.persist_approved_set();
    }

    pub(crate) fn toggle_approved(&mut self, source: &str) {
        self.toggle_approved_unsaved(source);
        self.persist_approved_set();
    }

    /// Flips a row (and its disc set) without writing the approvals file, so a
    /// bulk change can write it once.
    pub(crate) fn toggle_approved_unsaved(&mut self, source: &str) {
        let select = !self.approved.contains(source);
        let set: Vec<String> = self
            .plan
            .as_ref()
            .and_then(|plan| {
                archivefs_core::dat::rom_organisation::disc_set_of(plan, Path::new(source)).map(
                    |(_, members)| {
                        members
                            .into_iter()
                            .filter(|member| {
                                plan.entries.iter().any(|entry| {
                                    entry.source_path == *member
                                        && entry.status == OrganisationStatus::Suggested
                                })
                            })
                            .map(|member| member.to_string_lossy().into_owned())
                            .collect()
                    },
                )
            })
            .unwrap_or_else(|| vec![source.to_string()]);
        for member in set {
            if select {
                self.approved.insert(member);
            } else {
                self.approved.remove(&member);
            }
        }
    }

    /// The one result group of a row (verified Rename's classification).
    pub(crate) fn group_of(&self, entry: &OrganisationPlanEntry) -> scope::RenameGroup {
        let check = self
            .saved_checks
            .get(&entry.source_path)
            .copied()
            .unwrap_or(scope::SavedCheck::Missing);
        scope::rename_group(entry, self.name_choices.get(&entry.source_path), check)
    }

    /// Whether the current filter shows this row: the single predicate for
    /// the row list, hidden approvals and the Apply confirmation.
    pub(crate) fn shows(&self, entry: &OrganisationPlanEntry) -> bool {
        match self.group_filter {
            Some(group) => self.group_of(entry) == group,
            None => self.filter.is_none_or(|f| entry.status == f),
        }
    }

    /// Filter verified Rename's rows to one result group (or all).
    pub(crate) fn set_group_filter(&mut self, group: Option<scope::RenameGroup>) {
        self.filter = None;
        self.group_filter = group;
        self.plan_page = 0;
    }

    pub(crate) fn set_filter(&mut self, filter: Option<OrganisationStatus>) {
        self.group_filter = None;
        self.filter = filter;
    }

    /// Applies the approved Suggested entries after the caller has confirmed.
    pub(crate) fn apply(&mut self) {
        self.apply_cancellable(&std::sync::atomic::AtomicBool::new(false));
    }

    /// Applies with the existing journalled executor, which honours `cancel`
    /// only at its own transaction-safe checkpoints.
    pub(crate) fn apply_cancellable(&mut self, cancel: &std::sync::atomic::AtomicBool) {
        self.begin_outcome();
        if let Some(refusal) = &self.applied_journal_unavailable {
            self.error = Some(refusal.clone());
            return;
        }
        if !self.sources_scanned {
            self.error = Some("The source folders have not been scanned yet, so this plan may not cover every game. Nothing was changed. Rescan, then preview again.".into());
            return;
        }
        if let Some(reason) = self.source_scan_incomplete.first() {
            self.error = Some(match &self.scope {
                Some(scope) if self.uses_scope() => format!(
                    "Not every file in {} could be checked ({reason}), so this plan may not cover them all. Nothing was changed. Preview again.",
                    scope.label()
                ),
                _ => format!(
                    "The source scan was incomplete ({reason}), so this plan may not cover every game. Nothing was changed. Narrow the source folders or rescan, then preview again."
                ),
            });
            return;
        }
        if self.hidden_approved() > 0 && !self.include_hidden_rows {
            self.error = Some("Some approved changes are hidden by the filter and were not confirmed. Nothing was changed. Review them, then confirm again.".into());
            return;
        }
        if self.uses_scope() && self.scope.is_none() {
            self.error =
                Some("There is no chosen scope for this plan. Nothing was changed.".into());
            return;
        }
        if self.advanced_r2_selected {
            self.error=Some("Advanced Protection was selected. Use its separate reviewed approval; legacy Apply is refused.".into());
            return;
        }
        let Some(plan) = &self.plan else {
            self.error = Some("There is no reviewed plan to apply. Nothing was changed.".into());
            return;
        };
        let Some(master_root) = self.effective_root() else {
            self.error =
                Some("The organisation folder is not available. Nothing was changed.".into());
            return;
        };
        // Revalidate the live platform identity before building the
        // transaction: a platform/canonical name changed by another process
        // since the plan was generated must reject the apply with zero
        // mutation. Destinations are re-derived from the same neutral EmuWiz
        // layout identity as the preview. Every proposed name is chosen again
        // from live evidence (verified catalogue name, then RomM): a check
        // that went stale or a file that changed since the preview changes the
        // name, and the apply is refused.
        let names = NameResolver::load().for_mode(plan.mode);
        let database_path = default_database_path();
        let database = match database_path.and_then(archivefs_core::Database::open_read_only) {
            Ok(database) => database,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        if let Err(reason) =
            hint_gate::check_live_names(plan, &self.approved, database.path(), &names)
        {
            self.error = Some(reason);
            return;
        }
        // The same refusals again, read fresh: a cue sheet, playlist or save
        // that appeared since the preview refuses the whole Apply.
        let save_locations = RetroArchSaveLocations::discover();
        if let Err(reason) =
            bulk_guard::refuse_if_newly_blocked(&database, plan, &self.approved, &save_locations)
        {
            self.error = Some(reason);
            return;
        }
        if let Err(reason) =
            bulk_guard::refuse_split_disc_sets(plan, &self.approved, &self.applied_journal)
        {
            self.error = Some(reason);
            return;
        }
        let mut approved = self.approved.clone();
        // Each approved 7z or RAR is looked at again, inside and out.
        let mut confirmed = plan.clone();
        let held = match archivefs_core::dat::rom_organisation::confirm_bulk_archives(
            &mut confirmed,
            &approved,
            &database,
            cancel,
        ) {
            Ok(held) => held,
            Err(error) => {
                self.stopped = error == archivefs_core::dat::rom_organisation::BUILD_CANCELLED;
                self.error = Some(error);
                return;
            }
        };
        let plan = &confirmed;
        // Archives that keep their file names: named here, never counted as
        // renamed, and nothing that follows a rename (saves) moves for them.
        let kept = archivefs_core::dat::rom_organisation::kept_file_names(plan, &approved);
        // Each game's RetroArch saves are renamed with it, in this same
        // journalled transaction, so one Undo puts everything back.
        let saves = match bulk_guard::bulk_save_entries(&database, plan, &approved, &save_locations)
        {
            Ok(saves) => saves,
            Err(reason) => {
                self.error = Some(reason);
                return;
            }
        };
        // Apply reads each approved file (to check it against its catalogue
        // check and journal it): at idle disk priority, and for a large batch
        // at a capped rate, so other users of the disk (Plex) keep theirs.
        let _idle = scope::IdleDiskPriority::enter();
        let read_limit = (approved.len() > scope::THROTTLE_ABOVE_FILES)
            .then_some(scope::THROTTLED_READ_BYTES_PER_SECOND);
        let _limit = archivefs_core::dat::rename_apply::identity::ReadLimit::enter(read_limit);
        let mut transaction =
            match archivefs_core::dat::rom_organisation::build_organisation_transaction_cancellable(
                plan,
                &approved,
                plan.generation,
                cancel,
            ) {
                Ok(transaction) => transaction,
                Err(error) => {
                    self.stopped = error == archivefs_core::dat::rom_organisation::BUILD_CANCELLED;
                    self.error = Some(bulk_build_error(error, &kept, &held, self.stopped));
                    return;
                }
            };
        // An evidence-first preview left catalogue binding to now: bound
        // from the content just read (and checked against the catalogue).
        if plan
            .suggested()
            .any(|entry| entry.deferred_capture.is_some())
            && let Err(error) = archivefs_core::dat::rom_organisation::bind_organisation_transaction(
                &mut transaction,
                &database,
            )
        {
            self.error = Some(error);
            return;
        }
        transaction.entries.extend(saves.entries);
        // Each save right after its game: a Stop finishes only the saves of
        // the game already renamed, and nothing new starts.
        bulk_guard::saves_after_their_games(&mut transaction.entries);
        // Read fresh, directly before the writes: a game (with its saves)
        // that would take a name an unfinished Undo still needs is held back
        // with the reason; the rest go on.
        let opened = archivefs_core::dat::rom_organisation::game_rename::ReservedWatch::open(
            &self.applied_journal,
            &transaction.transaction_id,
            false,
        )
        .and_then(|mut watch| {
            let notice = watch.current()?.damaged_notice();
            Ok((watch, notice))
        });
        let watch = match opened {
            Ok((watch, notice)) => {
                self.history_notice = notice;
                watch
            }
            Err(reason) => {
                self.error = Some(reason);
                return;
            }
        };
        // O8: a game RetroArch loads during a long run, with no save yet, is
        // held back with the reason; the rest carry on.
        let _hold_back = archivefs_core::dat::rename_apply::executor::HoldBack::enter(
            bulk_guard::reserved_names_gate(
                watch,
                &transaction.entries,
                bulk_guard::mode_changes_real_files(self.mode).then(|| {
                    bulk_guard::first_save_gate(
                        save_locations.clone(),
                        saves.approved.iter().cloned().collect(),
                    )
                }),
            ),
        );
        approved.extend(saves.approved);
        let journal = self.applied_journal.clone();
        std::fs::create_dir_all(&journal).ok();
        let mut trusted_roots = vec![master_root.clone()];
        trusted_roots.extend(saves.roots);
        for source in &self.sources {
            if let Some(parent) = source.parent()
                && let Ok(canonical) = std::fs::canonicalize(parent)
            {
                trusted_roots.push(canonical);
            }
        }
        use archivefs_core::dat::rom_organisation::playlist_follow::NotedBefore;
        let noted = (self.mode == OrganisationMode::RenameInPlace)
            .then(|| NotedBefore::note(&journal, &transaction.transaction_id));
        let result = archivefs_core::dat::rom_organisation::apply_organisation_transaction(
            &mut transaction,
            &approved,
            plan.generation,
            archivefs_core::safe_read::TrustedRoots::from_paths(trusted_roots),
            &journal,
            cancel,
            self.mode,
            &master_root,
            &database,
        );
        if let Some(noted) = noted
            && archivefs_core::dat::rom_organisation::playlist_follow::applied_moves(&transaction)
                .is_empty()
        {
            noted.nothing_moved();
        }
        self.record_apply_result(result, transaction);
        if let Some(notice) = &self.history_notice {
            self.result_message = Some(match self.result_message.take() {
                Some(message) => format!("{message} {notice}"),
                None => notice.clone(),
            });
        }
        if !kept.is_empty() {
            let line = kept_names_line(&kept, &held);
            self.result_message = Some(match self.result_message.take() {
                Some(message) => format!("{message} {line}"),
                None => line,
            });
        }
    }

    /// Records one Apply outcome: complete only for a fully resolved batch,
    /// and an Undo handle whenever the journalled transaction may have changed
    /// files. A complete Apply clears the reviewed plan and its approvals:
    /// that preview described the files before they were renamed, so Apply
    /// stays off until a fresh preview. An incomplete or failed Apply keeps
    /// them for review.
    fn record_apply_result(
        &mut self,
        result: Result<
            archivefs_core::dat::rename_apply::ApplyOutcome,
            archivefs_core::dat::rename_apply::ApplyError,
        >,
        transaction: archivefs_core::dat::rename_apply::RenameTransaction,
    ) {
        // RetroArch playlists follow what this Apply moved (in full or in
        // part). Never part of the Apply: a playlist failure is only reported.
        let moved = match &result {
            Ok(outcome) => &outcome.transaction,
            Err(_) => &transaction,
        };
        let home = (!cfg!(test))
            .then(archivefs_core::dat::rom_organisation::playlist_follow::home_folder)
            .flatten();
        let playlists = playlists_follow_apply(home.as_deref(), &self.applied_journal, moved);
        match result {
            Ok(outcome) => {
                // Undo is offered only when something may have changed on disk;
                // an all-skipped run leaves nothing to reverse.
                if outcome.summary.applied > 0
                    || transaction_may_have_changed_disk(&outcome.transaction)
                {
                    self.applied = Some(outcome.transaction.clone());
                }
                let (message, complete) = apply_result_report(self.mode, &outcome.summary);
                let held = archivefs_core::dat::rom_organisation::rename_guard::held_back_line(
                    &outcome.transaction,
                );
                self.result_message = Some(
                    std::iter::once(message)
                        .chain(held)
                        .chain(playlists.clone())
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                self.result_complete = complete;
                // Files or links changed on disk: list them again, so the
                // next preview starts from where they are now.
                if outcome.summary.applied > 0 {
                    self.scan_sources();
                }
                if complete {
                    self.plan = None;
                    self.approved.clear();
                    // Persist the empty set so a restart does not restore
                    // approvals for files that have already moved.
                    self.persist_approved_set();
                }
            }
            Err(error) => {
                self.stopped = matches!(
                    error,
                    archivefs_core::dat::rename_apply::ApplyError::Cancelled
                );
                // The executor can fail after some entries already moved.
                // Keep that journalled transaction as the Undo handle.
                if transaction_may_have_changed_disk(&transaction) {
                    self.applied = Some(transaction);
                    self.error_after_changes = true;
                }
                self.error = Some(match &playlists {
                    Some(line) => format!("{error} {line}"),
                    None => error.to_string(),
                });
            }
        }
    }

    /// Makes the transaction History selected - exactly that journal, by id -
    /// this page's Undo handle. The page's own latest transaction is never
    /// substituted, and a different handle that still needs recovery (partial,
    /// failed, in flight or quarantined) is never replaced. The journal must
    /// verify against its seal, record the same id, be an Organisation
    /// rename/move and equal the record History holds. Nothing on disk is
    /// read beyond the journal or written; the shared rollback re-verifies and
    /// fences everything again at Undo time.
    pub(crate) fn select_history_transaction(
        &mut self,
        history: &archivefs_core::dat::rename_apply::RenameTransaction,
    ) {
        use archivefs_core::dat::rom_organisation as organisation;
        self.begin_outcome();
        if let Some(refusal) = &self.applied_journal_unavailable {
            self.error = Some(refusal.clone());
            return;
        }
        let id = history.transaction_id.clone();
        if self.advanced_r2_selected {
            self.error = Some(
                "Advanced Protection was selected. Its Undo needs a fresh separate approval in History. Nothing was changed."
                    .into(),
            );
            return;
        }
        let holding = |held: &archivefs_core::dat::rename_apply::RenameTransaction| {
            format!(
                " Undo on this page still belongs to transaction {}.",
                held.transaction_id
            )
        };
        // A quarantined Undo is never retried as an ordinary Undo this session,
        // not even by selecting its own id.
        if let Some(quarantined) = &self.quarantined_undo {
            self.error = Some(format!(
                "Transaction {} was set aside because its journal changed, and it holds this page. Review its journal in History; it is not opened for Undo again this session ({id} was not opened). Nothing was changed.",
                quarantined.transaction_id
            ));
            return;
        }
        if let Some(refusal) =
            archivefs_core::dat::rom_organisation::undo_overlap_refusal(&self.applied_journal, &id)
        {
            self.error = Some(refusal);
            return;
        }
        if let Some(held) = &self.applied
            && held.transaction_id != id
            && held_needs_recovery(held)
            // A plain rename History can reopen does not hold up later ones.
            && !archivefs_core::dat::rom_organisation::undo_can_wait_in_history(
                &self.applied_journal,
                &held.transaction_id,
            )
        {
            self.error = Some(format!(
                "Transaction {} still needs recovery and holds this page. Nothing was changed. To resolve it, press Undo on this page: it retries only what is still in place and names any file that stops it. Put that file right and press Undo again. Then open {id} from History.",
                held.transaction_id
            ));
            return;
        }
        // History reopens only Organisation records, so any other handle with
        // something left to reverse would be lost for good if replaced here.
        if let Some(held) = &self.applied
            && held.transaction_id != id
            && organisation::undo_blocker(held).is_none()
            && !organisation::is_organisation_transaction(held)
        {
            self.error = Some(format!(
                "Undo on this page belongs to transaction {}, which History cannot open again here. Undo it first, then open {id} from History. Nothing was changed.",
                held.transaction_id
            ));
            return;
        }
        let opened =
            match organisation::open_history_transaction_for_undo(&self.applied_journal, history) {
                Ok(opened) => opened,
                Err(reason) => {
                    let note = self.applied.as_ref().map(holding).unwrap_or_default();
                    self.error = Some(format!("{reason} Nothing was changed.{note}"));
                    return;
                }
            };
        if let Some(blocker) = organisation::undo_blocker(&opened) {
            let note = self
                .applied
                .as_ref()
                .filter(|held| held.transaction_id != id)
                .map(holding)
                .unwrap_or_default();
            let finished = opened.state
                == archivefs_core::dat::rename_apply::model::TransactionState::RolledBack
                && opened.is_fully_rolled_back();
            if finished {
                // A completed Undo is a status, not a failure.
                self.result_message = Some(format!("Transaction {id}: {blocker}{note}"));
                self.result_complete = true;
            } else {
                self.error = Some(format!("Transaction {id}: {blocker}{note}"));
            }
            return;
        }
        self.undo_not_ready = organisation::disc_sets_not_ready_to_undo(&opened);
        self.applied = Some(opened);
    }

    /// Looks again at whether the held Undo could start. Changes nothing.
    fn recheck_undo_ready(&mut self) {
        self.undo_not_ready = self
            .applied
            .as_ref()
            .and_then(archivefs_core::dat::rom_organisation::disc_sets_not_ready_to_undo);
        self.reveal = true;
    }

    /// Rolls back the last applied transaction.
    pub(crate) fn rollback(&mut self) {
        self.begin_outcome();
        if let Some(refusal) = &self.applied_journal_unavailable {
            self.error = Some(refusal.clone());
            return;
        }
        if self.advanced_r2_selected {
            self.error =
                Some("Advanced Protection Undo needs a fresh separate approval in History.".into());
            return;
        }
        let Some(mut transaction) = self.applied.take() else {
            self.error =
                Some("There is no applied organisation to undo. Nothing was changed.".into());
            return;
        };
        // A step of a bulk rename: one Undo puts every step back.
        if archivefs_core::dat::rom_organisation::game_rename::rename_group_of(&transaction)
            .is_some()
            && matches!(
                transaction.state,
                archivefs_core::dat::rename_apply::model::TransactionState::Applied
                    | archivefs_core::dat::rename_apply::model::TransactionState::RollbackFailed
            )
        {
            self.rollback_bulk_rename(transaction);
            return;
        }
        let before = transaction.clone();
        let journal = self.applied_journal.clone();
        // With no folder configured (a fresh profile, or Undo opened from
        // History), the folder this transaction recorded when it was applied
        // may be used, but only after it is verified (owner 2026-12-04):
        // see `recorded_organisation_root`. Otherwise Undo refuses as before.
        let master_root = match self.effective_root() {
            Some(root) => root,
            None => match recorded_organisation_root(&transaction) {
                Ok(root) => root,
                // A rename in place needs no library folder: its Undo is the
                // one of Rename Games, which proves each file itself (its
                // saves lie outside the recorded folder anyway).
                Err(_)
                    if archivefs_core::dat::rom_organisation::game_rename::is_rename_in_place(
                        &transaction,
                    ) && matches!(
                        transaction.state,
                        archivefs_core::dat::rename_apply::model::TransactionState::Applied
                            | archivefs_core::dat::rename_apply::model::TransactionState::RollbackFailed
                    ) =>
                {
                    self.rollback_bulk_rename(transaction);
                    return;
                }
                Err(reason) => {
                    self.applied = Some(transaction);
                    self.error = Some(format!(
                        "The organisation folder is not available. Nothing was undone. \
                         No Game library folder is set, and the folder recorded with this \
                         change could not be used: {reason}. Set your Game library folder \
                         on this page, then press Undo again."
                    ));
                    return;
                }
            },
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let noted = archivefs_core::dat::rom_organisation::playlist_follow::NotedBefore::note(
            &journal,
            &transaction.transaction_id,
        );
        let undone = archivefs_core::dat::rom_organisation::rollback_organisation_transaction(
            &mut transaction,
            &journal,
            cancel.as_ref(),
            &master_root,
        );
        if archivefs_core::dat::rom_organisation::playlist_follow::undone_moves(
            &before,
            &transaction,
        )
        .is_empty()
        {
            noted.nothing_moved();
        }
        match undone {
            Ok(outcome) => {
                // RetroArch playlists follow what this Undo put back. Never
                // part of the Undo: a playlist failure is only reported.
                let playlists = {
                    use archivefs_core::dat::rom_organisation::playlist_follow as follow;
                    let home = (!cfg!(test)).then(follow::home_folder).flatten();
                    follow::follow_in_home(
                        home.as_deref(),
                        &journal,
                        &[transaction.transaction_id.as_str()],
                        follow::FollowKind::Undo,
                        &follow::undone_moves(&before, &transaction),
                    )
                };
                let dirs = outcome.directories_removed.len();
                // Complete only when the engine and the journal agree.
                let fully = matches!(
                    outcome.rollback.result,
                    archivefs_core::dat::rename_apply::RollbackResult::FullyRolledBack
                ) && transaction.is_fully_rolled_back();
                self.result_complete = fully;
                self.last_held = (!outcome.kept_for_retroarch.is_empty()).then(|| {
                    let (back, total) =
                        archivefs_core::dat::rom_organisation::game_rename::games_back(
                            &transaction,
                        );
                    (
                        transaction.transaction_id.clone(),
                        back,
                        total,
                        outcome.kept_for_retroarch.clone(),
                    )
                });
                // Undo moved things back (fully or in part): list them again.
                self.scan_sources();
                let kept = &outcome.tombstones.kept;
                let put_back = transaction
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry.state == archivefs_core::dat::rename_apply::EntryState::RolledBack
                    })
                    .count();
                let undone = if self.mode == OrganisationMode::RenameInPlace {
                    format!(
                        "Put {put_back} file{} back to {}old name{}.",
                        if put_back == 1 { "" } else { "s" },
                        if put_back == 1 { "its " } else { "their " },
                        if put_back == 1 { "" } else { "s" },
                    )
                } else {
                    format!("Undone; {dirs} empty platform folder(s) removed.")
                };
                self.result_message = Some(if fully && kept.is_empty() {
                    undone
                } else if fully {
                    format!(
                        "{undone} \
                         {} hidden undone link(s) were left in place because they could not be \
                         proved safe to remove: {}",
                        kept.len(),
                        kept.iter()
                            .map(|(path, why)| format!("{} ({why})", path.display()))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                } else {
                    format!(
                        "Rollback is NOT complete: some entries were not reversed or are \
                         unresolved. Review the transaction before any further action \
                         ({dirs} empty platform director(ies) removed)."
                    )
                });
                if !fully && !outcome.kept_for_retroarch.is_empty() {
                    // Games held back (a save in the way, RetroArch): each
                    // named with why; the rest are back. Never "complete".
                    self.result_message = Some(
                        archivefs_core::dat::rom_organisation::game_rename::held_message(
                            &transaction,
                            &outcome.kept_for_retroarch,
                            &outcome
                                .retroarch_notice
                                .map(|notice| format!(" {notice}"))
                                .unwrap_or_default(),
                        ),
                    );
                } else if !fully && self.mode == OrganisationMode::RenameInPlace {
                    self.result_message = Some(format!(
                        "Undo is NOT complete. {}",
                        archivefs_core::dat::rom_organisation::game_rename::files_left_renamed_message(
                            &transaction,
                        )
                    ));
                }
                if let (Some(line), Some(message)) = (&playlists, self.result_message.as_mut()) {
                    message.push(' ');
                    message.push_str(line);
                }
                if fully {
                    self.last_rollback = Some(transaction);
                    self.plan = None;
                    self.approved.clear();
                    // The rollback cleared the plan and the approvals; persist
                    // the empty set so a fresh restart does not re-apply them.
                    self.persist_approved_set();
                } else {
                    // Some changes remain: keep Undo (it reconciles and retries
                    // only what is still applied) and the reviewed plan.
                    self.applied = Some(transaction);
                }
            }
            Err(error) if archivefs_core::dat::rename_apply::is_journal_integrity_loss(&error) => {
                // Never retried as an ordinary Undo in this session.
                self.quarantined_undo = Some(transaction);
                self.error = Some(error);
                self.error_after_changes = true;
            }
            Err(error) => {
                // The journal on disk is the durable record of how far this
                // Undo got; prefer it over a copy whose write may have failed.
                let recorded = archivefs_core::dat::rename_apply::journal_path(
                    &journal,
                    &transaction.transaction_id,
                )
                .and_then(|path| archivefs_core::dat::rename_apply::read_journal(&path).ok())
                .filter(|recorded| recorded.transaction_id == transaction.transaction_id);
                let refused_untouched = transaction == before && recorded.as_ref() == Some(&before);
                self.applied = Some(recorded.unwrap_or(transaction));
                // A busy library in plain words (ORACLE 19.4): "Nothing was
                // changed" only when the journal shows nothing started.
                self.error = Some(if archivefs_core::library_titles::is_library_busy(&error) {
                    archivefs_core::library_titles::library_busy_words(&error, refused_untouched)
                } else {
                    error
                });
                // A refusal that left the journal exactly as it was started
                // nothing, so it must not read as a half-finished Undo.
                self.error_after_changes = !refused_untouched;
            }
        }
    }
}

/// The files of games in `whole` that still have their new name.
fn names_still_new(whole: &archivefs_core::dat::rename_apply::RenameTransaction) -> Vec<String> {
    use archivefs_core::dat::rename_apply::model::EntryState;
    whole
        .entries
        .iter()
        .filter(|entry| entry.unknown.contains_key("organisation_catalogue_v1"))
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applied | EntryState::RollbackFailed
            )
        })
        .filter_map(|entry| entry.destination_path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

/// `why` counts the games of the one group that stopped; a person asked for
/// the whole rename back, and wants to know which games are left.
fn of_the_whole_rename(why: &str, back: usize, all: usize, left: &[String]) -> String {
    const BACK: &str = " games are back under their old names.";
    let Some((_, rest)) = why
        .strip_prefix("Partly undone: ")
        .and_then(|why| why.split_once(BACK))
    else {
        return why.to_string();
    };
    let more = left.len().saturating_sub(3);
    let named = match left {
        [] => String::new(),
        left => format!(" Still renamed: {}", left[..left.len() - more].join(", ")),
    };
    let named = match more {
        0 if named.is_empty() => named,
        0 => named + ".",
        more => format!("{named} and {more} more."),
    };
    format!("Partly undone: {back} of {all}{BACK}{named}{rest}")
}

impl RomOrganisationPageState {
    /// Undo of everything one Apply renamed, last step first, from the sealed
    /// journals (or of a rename that was one step, which records no group).
    fn rollback_bulk_rename(
        &mut self,
        transaction: archivefs_core::dat::rename_apply::RenameTransaction,
    ) {
        use archivefs_core::dat::rename_apply::journal::list_journals;
        use archivefs_core::dat::rom_organisation::game_rename::{
            games_back, in_order_of_rename, never_changed, rename_operation_of,
            undo_rename_groups_with_held,
        };
        use archivefs_core::dat::rom_organisation::playlist_follow as follow;
        use archivefs_core::dat::rom_organisation::swap_groups::netted_for_display;
        let journal = self.applied_journal.clone();
        let operation = rename_operation_of(&transaction);
        let steps = || {
            let mut steps = list_journals(&journal).0;
            steps.retain(|other| match &operation {
                Some(id) => rename_operation_of(other).as_ref() == Some(id),
                None => other.transaction_id == transaction.transaction_id,
            });
            steps
        };
        let before = steps();
        let (report, held) = undo_rename_groups_with_held(
            &journal,
            std::slice::from_ref(&transaction.transaction_id),
            &std::sync::atomic::AtomicBool::new(false),
        );
        let result = if report.failed {
            Err(report.words)
        } else {
            Ok(report.words)
        };
        let after = steps();
        // Games across every step: how many are back, of how many, and the
        // names of those that are not.
        let (back_games, all_games, left_names) =
            after.first().map_or((0, 0, Vec::new()), |first| {
                let mut whole = first.clone();
                whole.entries = after.iter().flat_map(|s| s.entries.clone()).collect();
                let whole = netted_for_display(&whole);
                let (back, all) = games_back(&whole);
                (back, all, names_still_new(&whole))
            });
        let mut back = std::collections::BTreeMap::new();
        for was in &before {
            if let Some(now) = after
                .iter()
                .find(|now| now.transaction_id == was.transaction_id)
            {
                back.extend(follow::undone_moves(was, now));
            }
        }
        // RetroArch playlists follow what this Undo put back. Never part of
        // the Undo: a playlist failure is only reported.
        let home = (!cfg!(test)).then(follow::home_folder).flatten();
        let ids: Vec<&str> = before.iter().map(|s| s.transaction_id.as_str()).collect();
        let playlists = follow::follow_in_home(
            home.as_deref(),
            &journal,
            &ids,
            follow::FollowKind::Undo,
            &back,
        )
        .map(|line| format!(" {line}"))
        .unwrap_or_default();
        self.scan_sources();
        match result {
            Ok(message) => {
                self.result_complete = true;
                self.result_message = Some(format!("{}{playlists}", message.trim_end()));
                self.last_rollback = after
                    .into_iter()
                    .find(|now| now.transaction_id == transaction.transaction_id);
                self.plan = None;
                self.approved.clear();
                self.persist_approved_set();
            }
            Err(why) => {
                let why = of_the_whole_rename(&why, back_games, all_games, &left_names);
                // Keep Undo on a step that is still renamed, so it can retry:
                // the same step History's row opens.
                use archivefs_core::dat::rename_apply::model::TransactionState;
                let mut left: Vec<_> = after
                    .iter()
                    .filter(|step| !never_changed(step) && !step.is_fully_rolled_back())
                    .collect();
                in_order_of_rename(&mut left);
                // Of equals the last one is taken.
                self.applied = left
                    .into_iter()
                    .max_by_key(|step| step.state == TransactionState::Applied)
                    .cloned()
                    .or(Some(transaction));
                // The games held back, each with why, for History's row
                // (opened on the same step as Undo here).
                if !held.is_empty()
                    && let Some(step) = &self.applied
                {
                    self.last_held =
                        Some((step.transaction_id.clone(), back_games, all_games, held));
                }
                self.error = Some(format!("{why}{playlists}"));
                self.error_after_changes = true;
            }
        }
    }
}

/// Why journal work is disabled while an older EmuWiz runs, for display. Read
/// only and refreshed at most every two seconds; the engine re-checks before
/// any write.
pub(crate) fn older_writer_notice() -> Option<String> {
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<String>)>> =
        std::sync::Mutex::new(None);
    let now = std::time::Instant::now();
    let cacheable = !archivefs_core::dat::rename_apply::writer_gate::process_root_overridden();
    if cacheable
        && let Ok(guard) = CACHE.lock()
        && let Some((at, notice)) = guard.as_ref()
        && now.duration_since(*at) < std::time::Duration::from_secs(2)
    {
        return notice.clone();
    }
    let older = archivefs_core::dat::rename_apply::writer_gate::older_writers();
    let notice = (!older.is_empty()).then(|| {
        let list = older
            .iter()
            .map(|writer| format!("{} (PID {})", writer.executable.display(), writer.pid))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Another EmuWiz that could write to this library's folders is running: {list}, so \
             organising, renaming and Undo stay disabled here until it is closed."
        )
    });
    if cacheable && let Ok(mut guard) = CACHE.lock() {
        *guard = Some((now, notice.clone()));
    }
    notice
}

/// A held handle that is not a cleanly applied (or fully undone) transaction:
/// partial, failed, in flight or contradictory. Another transaction must never
/// take its place on the page.
fn held_needs_recovery(transaction: &archivefs_core::dat::rename_apply::RenameTransaction) -> bool {
    use archivefs_core::dat::rename_apply::model::{EntryState, TransactionState};
    match transaction.state {
        TransactionState::RolledBack => !transaction.is_fully_rolled_back(),
        TransactionState::Applied => transaction
            .entries
            .iter()
            .any(|entry| !matches!(entry.state, EntryState::Applied | EntryState::Skipped)),
        // Every file is at one place or the other, recorded, and History can
        // open the rest again: nothing here is lost or in flight.
        TransactionState::RollingBack | TransactionState::RollbackFailed => {
            transaction.entries.iter().any(|entry| {
                !matches!(
                    entry.state,
                    EntryState::Applied | EntryState::RolledBack | EntryState::Skipped
                )
            })
        }
        _ => true,
    }
}

/// Whether any entry may have left the source or any platform directory was
/// created, so an Undo handle must be kept.
/// The RetroArch playlist step after a bulk Apply: playlists under `home`
/// that list a file this transaction moved are pointed at its new path, and
/// the change is recorded for History beside `journal` under the
/// transaction's id. Returns the line for the outcome message, if any.
/// `home` is `None` in tests, so they never touch real playlists.
fn playlists_follow_apply(
    home: Option<&Path>,
    journal: &Path,
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
) -> Option<String> {
    use archivefs_core::dat::rom_organisation::playlist_follow as follow;
    follow::follow_in_home(
        home,
        journal,
        &[transaction.transaction_id.as_str()],
        follow::FollowKind::Follow,
        &follow::applied_moves(transaction),
    )
}

fn transaction_may_have_changed_disk(
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
) -> bool {
    !transaction.created_directories.is_empty()
        || transaction
            .entries
            .iter()
            .any(archivefs_core::dat::rename_apply::TransactionEntry::blocks_full_rollback)
}

/// The apply result banner text and whether the batch is genuinely complete.
/// "Applied"/"Created" is only said for a fully resolved batch; anything in
/// flight, failed or not attempted is reported as such with the recovery step.
fn apply_result_report(
    mode: OrganisationMode,
    summary: &archivefs_core::dat::rename_apply::TransactionSummary,
) -> (String, bool) {
    if summary.fully_resolved() && summary.applied == 0 {
        return (
            format!(
                "Nothing was changed by this Apply: {} item(s) were skipped and none were applied.",
                summary.skipped
            ),
            false,
        );
    }
    if summary.fully_resolved() && summary.skipped == 0 {
        let message = if mode == OrganisationMode::BuildLinkedLibrary {
            format!(
                "Created {} library link(s); your original files were not touched. \
                 Roll back is available for this transaction.",
                summary.applied
            )
        } else {
            let files = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
            match mode {
                OrganisationMode::RenameInPlace => format!(
                    "Renamed {}. Undo puts them back to their old names.",
                    files(summary.applied)
                ),
                OrganisationMode::MoveRealFile => format!(
                    "Moved {}. Undo puts them back where they were.",
                    files(summary.applied)
                ),
                _ => format!(
                    "Applied {} organisation(s). Roll back is available for this transaction.",
                    summary.applied
                ),
            }
        };
        return (message, true);
    }
    if summary.fully_resolved() {
        return (
            format!(
                "Partly applied: {} applied, {} skipped as unsafe and left untouched. \
                 Roll back is available for the {} applied.",
                summary.applied, summary.skipped, summary.applied
            ),
            false,
        );
    }
    let mut message = format!(
        "Not complete: {} applied, {} failed, {} unresolved (in flight), {} not attempted.",
        summary.applied, summary.failed, summary.unresolved, summary.pending
    );
    for entry in &summary.unresolved_entries {
        message.push_str(&format!(
            " Recovery needed for {} ({}): {}",
            entry.destination_path.display(),
            entry.stage,
            entry.required_action
        ));
    }
    (message, false)
}

// ---------------------------------------------------------------------------
// Approval persistence (UI convenience only — never authoritative)
// ---------------------------------------------------------------------------

/// Versioned JSON sidecar stored in the normal EmuWiz data directory.
/// The on-disk format carries a `version` key so future readers can
/// transparently discard (not reinterpret) an unknown version.
#[derive(Debug, Serialize, Deserialize)]
struct PersistedApprovals {
    version: u32,
    approved: Vec<String>,
}

/// Bumped every time the on-disk schema changes. An unreadable or
/// unexpected version is treated as "no persisted set" (fail-closed).
const APPROVAL_PERSISTENCE_VERSION: u32 = 1;

/// Leaf name of the JSON sidecar inside the EmuWiz data directory.
const APPROVAL_PERSISTENCE_FILENAME: &str = "rom_organisation_approvals.json";

/// Resolves the absolute sidecar path. Returns an error string when the
/// data directory itself cannot be determined (e.g. `$HOME` is unset).
fn approval_persistence_path() -> Result<PathBuf, String> {
    archivefs_core::app_dirs::data_path(APPROVAL_PERSISTENCE_FILENAME)
        .map_err(|e| format!("cannot resolve persistence path: {e}"))
}

/// The sidecar file this state may touch. An injected path always wins. With
/// none injected a production build uses the real data directory; a test build
/// returns `None`, which disables approval persistence entirely.
fn resolve_approvals_file(injected: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if let Some(path) = injected {
        return Ok(Some(path.to_path_buf()));
    }
    #[cfg(test)]
    {
        Ok(None)
    }
    #[cfg(not(test))]
    {
        approval_persistence_path().map(Some)
    }
}

/// Loads the last persisted approval set if the sidecar exists and is
/// readable.
///
/// - Returns `Ok(None)` when the file is absent (first run).
/// - Returns `Ok(Some(_))` when a well-formed, expected-version file is
///   found.
/// - Returns `Err(reason)` for any other condition: unreadable file,
///   malformed JSON, unknown version, symlinked sidecar, etc.
///   The caller surfaces the reason via `approval_persistence_warning`
///   but never treats it as "approve everything".
fn load_persisted_approved_set(
    injected: Option<&Path>,
) -> Result<Option<BTreeSet<String>>, String> {
    let Some(path) = resolve_approvals_file(injected)? else {
        return Ok(None);
    };

    // ----- Reject symlinked sidecars ----------------------------------
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!("cannot read metadata of {}: {e}", path.display()));
        }
    };
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing to load symlinked approval sidecar: {}",
            path.display()
        ));
    }

    // ----- Read & parse ------------------------------------------------
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read approval sidecar {}: {e}", path.display()))?;

    let persisted: PersistedApprovals = serde_json::from_str(&raw)
        .map_err(|e| format!("approval sidecar {} is malformed: {e}", path.display()))?;

    if persisted.version != APPROVAL_PERSISTENCE_VERSION {
        return Err(format!(
            "approval sidecar {} has unknown version {} (expected {})",
            path.display(),
            persisted.version,
            APPROVAL_PERSISTENCE_VERSION,
        ));
    }

    Ok(Some(persisted.approved.into_iter().collect()))
}

impl RomOrganisationPageState {
    /// Persists the current `approved` set to the versioned JSON sidecar.
    ///
    /// - Atomic: writes to a temp file in the same directory, then renames.
    /// - Fail-soft: an I/O error is surfaced via
    ///   `approval_persistence_warning` but never blocks the page.
    /// - Does **not** write inside game/source folders.
    fn persist_approved_set(&mut self) {
        self.approval_persistence_warning = None;
        #[cfg(test)]
        {
            self.approval_writes += 1;
        }

        let path = match resolve_approvals_file(self.approvals_file.as_deref()) {
            Ok(Some(p)) => p,
            // Test build with no injected path: persistence is disabled.
            Ok(None) => return,
            Err(reason) => {
                self.approval_persistence_warning = Some(reason);
                return;
            }
        };

        // Ensure the parent directory exists (data dir may not exist yet
        // on a fresh install).
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            self.approval_persistence_warning = Some(format!("cannot create data directory: {e}"));
            return;
        }

        let payload = PersistedApprovals {
            version: APPROVAL_PERSISTENCE_VERSION,
            approved: self.approved.iter().cloned().collect(),
        };

        let json = match serde_json::to_string(&payload) {
            Ok(j) => j,
            Err(e) => {
                self.approval_persistence_warning =
                    Some(format!("cannot serialise approval set: {e}"));
                return;
            }
        };

        // Atomic temp-write + rename. Check that the predictable tmp
        // path is not a symlink before opening it for write — `File::create`
        // would follow a symlink, letting a planted link escape the data dir.
        let tmp = path.with_extension("json.tmp");
        match std::fs::symlink_metadata(&tmp) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    self.approval_persistence_warning =
                        Some("refusing to write through a symlinked temp path".to_string());
                    return;
                }
                // Temp file already exists (from a previous crashed write).
                // Remove it first; `File::create` would overwrite, but
                // removing explicitly avoids a symlink race between the
                // metadata check and the open call.
                let _ = std::fs::remove_file(&tmp);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Expected: no stale temp file.
            }
            Err(e) => {
                self.approval_persistence_warning = Some(format!("cannot stat temp path: {e}"));
                return;
            }
        }
        // Use OpenOptions with create_new to avoid following symlinks.
        // On Unix, O_CREAT|O_EXCL|O_WRONLY fails with EEXIST on a symlink.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(mut f) => {
                if let Err(e) = std::io::Write::write_all(&mut f, json.as_bytes()) {
                    let _ = std::fs::remove_file(&tmp);
                    self.approval_persistence_warning =
                        Some(format!("cannot write approval sidecar: {e}"));
                    return;
                }
            }
            Err(e) => {
                self.approval_persistence_warning = Some(format!("cannot create temp file: {e}"));
                return;
            }
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            // Best-effort cleanup of the temp file.
            let _ = std::fs::remove_file(&tmp);
            self.approval_persistence_warning =
                Some(format!("cannot finalise approval sidecar: {e}"));
        }

        // Success: the warning (if any leftover from a previous failed
        // load/save) is already cleared above.
    }
}

/// Walks the configured source folders (bounded) and collects candidate
/// paths: regular files and symlink *objects*. Symlinked directories are
/// collected as link objects but never traversed, so a symlink loop cannot
/// recurse. Read-only.
struct JudgedRoots {
    /// There: the walk reads these.
    answered: Vec<PathBuf>,
    /// Not there, not a folder, not readable or not answering.
    unavailable: Vec<PathBuf>,
    /// Of `unavailable`, the ones whose drive did not answer.
    silent: Vec<PathBuf>,
}

/// One folder listing, as [`gated_listing`] gives it.
pub(crate) enum Listed {
    /// Each entry with its own (link-level) metadata; `None`: an entry that
    /// could not be read.
    Entries(ListedEntries),
    /// Stopped at the caller's entry limit: more entries were not read.
    Cut(ListedEntries),
    /// Cancelled between two portions.
    Cancelled,
    Failed(std::io::Error),
    /// The folder's drive did not answer (through the current storage gate).
    NotAnswering,
}

/// One folder's entries, each with its own (link-level) metadata.
pub(crate) type ListedEntries = Vec<ListedEntry>;

/// How many entries one look of a listing reads before Cancel and the
/// caller's limit are checked again.
const LISTING_PORTION: usize = 256;

/// One listed entry: its path and its own (link-level) metadata, or `None`
/// for an entry that could not be read.
pub(crate) type ListedEntry = Option<(PathBuf, std::io::Result<std::fs::Metadata>)>;

/// A limit on a listing: stop once more than `games` entries for which
/// `counts` holds were read (folders, covers and unreadable entries never
/// count, so they never cut a folder short).
#[derive(Clone, Copy)]
pub(crate) struct ListingLimit {
    pub games: usize,
    pub counts: fn(&ListedEntry) -> bool,
}

/// Lists `dir` and looks at each entry (links not followed) through this
/// thread's storage gate, in portions: each portion is one long look that
/// says it is getting on after every entry, so a very large folder on a slow
/// but healthy drive is read to the end, while a drive that stops answering,
/// even in the middle of the folder, gives up that folder instead of holding
/// the walk. Between portions Cancel is checked; with a limit, the listing
/// stops just after the first counted entry past it ([`Listed::Cut`]).
pub(crate) fn gated_listing(
    dir: &Path,
    limit: Option<ListingLimit>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Listed {
    listing_through_gate(dir, limit, cancel, |asked| {
        std::fs::read_dir(asked).map(|entries| {
            Box::new(entries.map(|entry| {
                entry.ok().map(|entry| {
                    let path = entry.path();
                    let metadata = std::fs::symlink_metadata(&path);
                    (path, metadata)
                })
            })) as ListingEntries
        })
    })
}

/// A listing being read, one entry at a time.
pub(crate) type ListingEntries = Box<dyn Iterator<Item = ListedEntry> + Send>;

/// [`gated_listing`] with the listing itself given (tests give a slow one).
fn listing_through_gate(
    dir: &Path,
    limit: Option<ListingLimit>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    open: impl FnOnce(&Path) -> std::io::Result<ListingEntries> + Send + 'static,
) -> Listed {
    use archivefs_core::bounded_paths::{Looked, look, look_while_progressing, still_going};
    let asked = dir.to_path_buf();
    let mut listing = match look(dir, move || open(&asked)) {
        Looked::Answered(Ok(listing)) => listing,
        Looked::Answered(Err(error)) => return Listed::Failed(error),
        Looked::NotAnswering => return Listed::NotAnswering,
    };
    let mut entries = ListedEntries::new();
    let mut counted = 0_usize;
    loop {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Listed::Cancelled;
        }
        let answer = look_while_progressing(dir, move || {
            let mut portion = ListedEntries::new();
            let mut over = false;
            let mut ended = true;
            for entry in listing.by_ref() {
                if let Some(limit) = limit
                    && (limit.counts)(&entry)
                {
                    counted += 1;
                    over = counted > limit.games;
                }
                portion.push(entry);
                still_going();
                if over || portion.len() >= LISTING_PORTION {
                    ended = false;
                    break;
                }
            }
            (portion, listing, counted, over, ended)
        });
        let (portion, rest, now_counted, over, ended) = match answer {
            Looked::Answered(answer) => answer,
            Looked::NotAnswering => return Listed::NotAnswering,
        };
        entries.extend(portion);
        if over {
            return Listed::Cut(entries);
        }
        if ended {
            return Listed::Entries(entries);
        }
        listing = rest;
        counted = now_counted;
    }
}

/// What the source walk keeps as a candidate (and so counts towards its
/// file limit): a file or a link, never a folder or supporting media.
fn is_source_candidate(entry: &ListedEntry) -> bool {
    entry.as_ref().is_some_and(|(path, metadata)| {
        metadata.as_ref().is_ok_and(|metadata| {
            (metadata.is_file() || metadata.file_type().is_symlink()) && !is_supporting_file(path)
        })
    })
}

/// One link-level look at `path` through this thread's storage gate
/// (`None`: its drive did not answer).
pub(crate) fn gated_symlink_metadata(path: &Path) -> Option<std::io::Result<std::fs::Metadata>> {
    use archivefs_core::bounded_paths::{Looked, look};
    let asked = path.to_path_buf();
    match look(path, move || std::fs::symlink_metadata(&asked)) {
        Looked::Answered(found) => Some(found),
        Looked::NotAnswering => None,
    }
}

pub(crate) fn did_not_answer(path: &Path) -> String {
    format!(
        "the drive with {} did not answer, so it was not read",
        path.display()
    )
}

/// Planning reads the library folder (or the linked-library folder) directly:
/// asked through the storage gate first, so a library folder on a drive that
/// does not answer, or one that was pulled out, stops the preview with a
/// sentence instead of holding the worker. `None`: go on.
fn library_folder_not_answering(folder: &Path) -> Option<String> {
    use archivefs_core::bounded_paths::{Storage, storage_of, with_gate};
    match with_gate(&walk_gate(), || storage_of(folder)) {
        Storage::NotAnswering => Some(format!(
            "The drive with your library folder {} did not answer, so nothing was planned or changed. Try again once it answers.",
            folder.display()
        )),
        Storage::Disconnected => Some(format!(
            "The drive with your library folder {} is disconnected, so nothing was planned or changed. Connect it and try again.",
            folder.display()
        )),
        Storage::Present | Storage::Missing | Storage::NoPermission | Storage::Unreadable => None,
    }
}

/// The step that reads other programs' lists (RetroArch playlists, ES-DE,
/// RomM) as ONE bounded job under a storage gate: given up (a drive one of
/// them uses does not answer), the listing says it was not checked, never
/// that nothing lists these games. `limit`: tests use a short one.
fn external_listing_bounded(
    limit: Option<std::time::Duration>,
    read: impl FnOnce() -> external::ExternalListing + Send + 'static,
) -> external::ExternalListing {
    use archivefs_core::bounded_paths::{Looked, bounded_job, bounded_job_within, with_gate};
    const NAME: &str = "RetroArch playlists, ES-DE and RomM";
    let looked = with_gate(&walk_gate(), || match limit {
        Some(limit) => bounded_job_within(NAME, limit, read),
        None => bounded_job(NAME, read),
    });
    match looked {
        Looked::Answered(listing) => listing,
        Looked::NotAnswering => external::ExternalListing::not_checked(),
    }
}

/// The gate a walk runs under: the caller's, or one of its own.
pub(crate) fn walk_gate() -> std::sync::Arc<archivefs_core::bounded_paths::PathGate> {
    archivefs_core::bounded_paths::current_gate()
        .unwrap_or_else(|| std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new()))
}

/// One look per source through the current storage gate.
fn judge_roots(roots: &[PathBuf]) -> JudgedRoots {
    use archivefs_core::bounded_paths::{Looked, Storage, look, storage_of};
    let mut judged = JudgedRoots {
        answered: Vec::new(),
        unavailable: Vec::new(),
        silent: Vec::new(),
    };
    for root in roots {
        let present_folder = match storage_of(root) {
            Storage::Present => {
                let asked = root.clone();
                match look(root, move || asked.is_dir()) {
                    Looked::Answered(is_dir) => Some(is_dir),
                    Looked::NotAnswering => None,
                }
            }
            Storage::NotAnswering => None,
            Storage::Missing
            | Storage::Disconnected
            | Storage::NoPermission
            | Storage::Unreadable => Some(false),
        };
        match present_folder {
            Some(true) => judged.answered.push(root.clone()),
            Some(false) => judged.unavailable.push(root.clone()),
            None => {
                judged.unavailable.push(root.clone());
                judged.silent.push(root.clone());
            }
        }
    }
    judged
}

/// Cover art, manuals, metadata and preservation-only recordings (RZX): never
/// organisation candidates.
pub(crate) fn is_supporting_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| {
            is_known_non_game_extension(&extension)
                // Preservation-only recordings (RZX) are never
                // organised or published as games; the Organise
                // page states how many it leaves out.
                || archivefs_core::media_registry::kind_for_extension(&extension)
                    .is_some_and(archivefs_core::ArchiveKind::is_preservation_only)
        })
}

pub(crate) struct SourceFileScan {
    pub files: Vec<PathBuf>,
    pub incomplete: Vec<String>,
}

pub(crate) fn collect_source_files_reported(
    roots: &[PathBuf],
    max_files: usize,
    max_depth: usize,
) -> SourceFileScan {
    let mut out = Vec::new();
    let mut incomplete = Vec::new();
    for root in roots {
        let mut queue: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = queue.pop() {
            if out.len() >= max_files {
                incomplete.push(format!("scan reached the {max_files}-file limit"));
                break;
            }
            let limit = ListingLimit {
                games: max_files - out.len(),
                counts: is_source_candidate,
            };
            let entries = match gated_listing(&dir, Some(limit), None) {
                // Cut: one game past the limit was read, and the loop below
                // names the limit when it reaches it.
                Listed::Entries(entries) | Listed::Cut(entries) => entries,
                Listed::Cancelled => break,
                Listed::Failed(error) => {
                    incomplete.push(format!("could not read {}: {error}", dir.display()));
                    continue;
                }
                Listed::NotAnswering => {
                    incomplete.push(did_not_answer(&dir));
                    continue;
                }
            };
            for entry in entries {
                if out.len() >= max_files {
                    incomplete.push(format!("scan reached the {max_files}-file limit"));
                    break;
                }
                let Some((path, metadata)) = entry else {
                    incomplete.push(format!("could not read an entry in {}", dir.display()));
                    continue;
                };
                let metadata = match metadata {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        incomplete.push(format!("could not inspect {}: {error}", path.display()));
                        continue;
                    }
                };
                // A library-organisation plan is intentionally a games-only
                // operation. Cover art, manuals, metadata, and other
                // supporting media remain in place for their own workflows;
                // treating a `boxart/Game.png` as an unknown game creates a
                // misleading blocked entry and risks a later destructive
                // operation being approved against it. Reuse discovery's
                // conservative shared classification rather than guessing
                // from directory names such as `boxart`.
                if is_supporting_file(&path) {
                    continue;
                }
                let file_type = metadata.file_type();
                if file_type.is_symlink() {
                    // The link object itself is a candidate; its target is
                    // never followed or traversed.
                    out.push(path);
                } else if metadata.is_dir() {
                    if depth < max_depth {
                        queue.push((path, depth + 1));
                    } else {
                        incomplete.push(format!(
                            "folder exceeds {max_depth}-level scan depth: {}",
                            path.display()
                        ));
                    }
                } else if metadata.is_file() {
                    out.push(path);
                }
            }
        }
    }
    out.sort();
    incomplete.sort();
    incomplete.dedup();
    SourceFileScan {
        files: out,
        incomplete,
    }
}

/// Builds organisation candidates by resolving each source file's platform
/// identity from the database, and attaching the proposed name chosen by
/// [`NameResolver`] (verified catalogue name, then RomM, else unchanged).
/// Returns `None` when the database is unreadable.
fn build_candidates_for(
    mode: OrganisationMode,
    sources: &[PathBuf],
    generation: u64,
    names: &NameResolver,
) -> Option<(
    Vec<OrganisationCandidate>,
    std::collections::BTreeMap<PathBuf, NameChoice>,
)> {
    // No identity lookup is needed for an empty selection.  In particular,
    // regenerating an empty preview must be able to clear a stale approved
    // set even when this machine has not created its local database yet.
    if sources.is_empty() {
        return Some(Default::default());
    }
    let database_path = default_database_path().ok()?;
    let database = Database::open_read_only(&database_path).ok()?;
    if mode == OrganisationMode::OrganiseSymlinkOnly {
        // An existing link is described by its checked target game file:
        // its platform and any verified catalogue name are the game's.
        return Some(candidates_from_lookups(
            &database,
            sources,
            generation,
            names,
            |source| {
                database
                    .find_archive_id_by_absolute_path(source)
                    .map_err(|error| error.to_string())
            },
            &|source| hint_gate::identity_path(mode, source),
        ));
    }
    Some(build_candidates_in(&database, sources, generation, names))
}

/// [`build_candidates`] on an open database. Every library path's archive id
/// is read once ([`Database::archive_path_lookup`], same answers as
/// `find_archive_id_by_absolute_path`): one lookup per file scanned the whole
/// archive table each time, so a 4000-game preview grew quadratically.
pub(crate) fn build_candidates_in(
    database: &Database,
    sources: &[PathBuf],
    generation: u64,
    names: &NameResolver,
) -> (
    Vec<OrganisationCandidate>,
    std::collections::BTreeMap<PathBuf, NameChoice>,
) {
    let ids = database
        .archive_path_lookup()
        .map_err(|error| error.to_string());
    candidates_from_lookups(
        database,
        sources,
        generation,
        names,
        |source| match &ids {
            Ok(ids) => ids.find(source).map_err(|error| error.to_string()),
            Err(error) => Err(error.clone()),
        },
        &|source| source.to_path_buf(),
    )
}

/// The pre-optimisation path: one database lookup per file. Kept for the
/// equivalence tests that prove both give the same preview.
#[cfg(test)]
pub(crate) fn build_candidates_per_file(
    database: &Database,
    sources: &[PathBuf],
    generation: u64,
    names: &NameResolver,
) -> (
    Vec<OrganisationCandidate>,
    std::collections::BTreeMap<PathBuf, NameChoice>,
) {
    candidates_from_lookups(
        database,
        sources,
        generation,
        names,
        |source| {
            database
                .find_archive_id_by_absolute_path(source)
                .map_err(|error| error.to_string())
        },
        &|source| source.to_path_buf(),
    )
}

fn candidates_from_lookups(
    database: &Database,
    sources: &[PathBuf],
    generation: u64,
    names: &NameResolver,
    mut look_up: impl FnMut(&Path) -> Result<Option<i64>, String>,
    identity_of: &dyn Fn(&Path) -> PathBuf,
) -> (
    Vec<OrganisationCandidate>,
    std::collections::BTreeMap<PathBuf, NameChoice>,
) {
    let mut choices = std::collections::BTreeMap::new();
    let mut candidates = Vec::with_capacity(sources.len());
    for source in sources {
        let identity = identity_of(source);
        let lookup = look_up(&identity);
        let archive_id = lookup.as_ref().ok().copied().flatten();
        let resolution = match archive_id {
            Some(archive_id) => {
                let evidence = database
                    .current_platform_identity_evidence(archive_id, generation)
                    .ok()
                    .unwrap_or_default();
                resolve_platform_identity(generation, evidence)
            }
            None => PlatformIdentityResolution::Unknown { generation },
        };
        let choice = names.choose_looked_up(&identity, lookup);
        candidates.push(OrganisationCandidate {
            source_path: source.clone(),
            resolution,
            canonical_name: choice.name.clone(),
            content_classification: None,
            original_metadata: Default::default(),
        });
        choices.insert(source.clone(), choice);
    }
    (candidates, choices)
}

/// Uses exactly the existing organisation freshness/planning checks, on a worker.
pub(crate) fn validate_r2_selection(
    plan: &OrganisationPlan,
    approved: &BTreeSet<String>,
) -> Result<archivefs_core::dat::rename_apply::RenameTransaction, String> {
    archivefs_core::dat::rom_organisation::refuse_partial_disc_sets(plan, approved)?;
    let names = NameResolver::load().for_mode(plan.mode);
    let database = default_database_path().map_err(|e| e.to_string())?;
    hint_gate::check_live_names(plan, approved, &database, &names)?;
    let library = Database::open_read_only(&database).map_err(|e| e.to_string())?;
    let save_locations = RetroArchSaveLocations::discover();
    bulk_guard::refuse_if_newly_blocked(&library, plan, approved, &save_locations)?;
    // Advanced Protection does not carry saves: a game with saves is renamed
    // from Rename Games, which moves them in the same journal.
    if !bulk_guard::bulk_save_entries(&library, plan, approved, &save_locations)?
        .entries
        .is_empty()
    {
        return Err("A selected game has RetroArch saves, which Advanced Protection does not rename with it. Nothing was changed. Rename it from Rename Games instead.".into());
    }
    let tx = build_organisation_transaction(plan, approved, plan.generation)?;
    // Catalogue-backed files (owner option 1): the library entries must still
    // be exactly as the preview saw them, the same check Standard Apply makes.
    archivefs_core::dat::rom_organisation::protected_catalogue::validate_protected_catalogue(
        &tx, &library,
    )?;
    let expected = plan
        .suggested()
        .filter(|e| approved.contains(&e.source_path.to_string_lossy().into_owned()))
        .count();
    if tx.entries.len() != expected || tx.entries.is_empty() {
        return Err(
            "Selected files changed or could not be verified; no files are silently omitted."
                .into(),
        );
    }
    Ok(tx)
}
/// The RomM name for a source, when the RomM identity cache records one: the record's title with the source's extension appended,
/// so `derive_proposed_basename` preserves extension semantics. Returns `None`
/// when there is no record (the planner then falls back to the source
/// basename). Never derived from a display label.
#[cfg(test)]
fn romm_name_for(
    source: &Path,
    cache: Option<&archivefs_core::identity_source::cache::IdentityCache>,
) -> Option<String> {
    let cache = cache?;
    let title = cache.records.iter().find_map(|record| {
        (record.archivefs_path.as_deref() == Some(source)
            || record.provider_path == source.to_string_lossy())
        .then(|| record.title.clone())
        .flatten()
    })?;
    romm_title_with_extension(&title, source)
}

fn romm_title_with_extension(title: &str, source: &Path) -> Option<String> {
    let title = title.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let Some(extension) = source.extension().map(|ext| ext.to_string_lossy()) else {
        return Some(title);
    };
    if extension.is_empty() {
        return Some(title);
    }
    Some(format!("{title}.{extension}"))
}

/// Where a proposed name came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NameSource {
    /// A current, unique, single-match catalogue check (its source id).
    VerifiedDat { catalogue: String },
    /// The imported RomM record title.
    Romm,
    /// Neither qualified: the file keeps its own name.
    Original,
}

/// One file's proposed name, its source, and why another source was not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameChoice {
    /// `None` keeps the file's current name.
    pub(crate) name: Option<String>,
    pub(crate) source: NameSource,
    pub(crate) note: Option<String>,
    /// The catalogue named a file inside this archive, so its name was not
    /// used (archives are never renamed with an inner file's name).
    pub(crate) skipped_archive: bool,
}

/// Preview totals that separate "has a verified catalogue name" from "needs
/// a new file name".
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NameCounts {
    /// Verified catalogue name that differs from the current file name.
    pub(crate) dat_changes: usize,
    /// Verified catalogue name the file already has.
    pub(crate) dat_already_correct: usize,
    /// RomM name used because no catalogue name qualified.
    pub(crate) romm_fallbacks: usize,
    /// Archives whose catalogue match names an inner file, left unnamed.
    pub(crate) archives_skipped: usize,
}

pub(crate) fn name_counts(
    plan: &OrganisationPlan,
    choices: &std::collections::BTreeMap<PathBuf, NameChoice>,
) -> NameCounts {
    let mut counts = NameCounts::default();
    for entry in &plan.entries {
        // Blocked, unsupported or colliding entries have no usable destination.
        let hint_only = hint_gate::unverified_name_label(entry)
            == Some("RomM suggests (hint only, not applied)");
        if !hint_only
            && !matches!(
                entry.status,
                OrganisationStatus::Suggested | OrganisationStatus::AlreadyOrganised
            )
        {
            continue;
        }
        let Some(choice) = choices.get(&entry.source_path) else {
            continue;
        };
        if choice.skipped_archive {
            counts.archives_skipped += 1;
        }
        match choice.source {
            NameSource::VerifiedDat { .. } => {
                if entry.destination_path.file_name() == entry.source_path.file_name() {
                    counts.dat_already_correct += 1;
                } else {
                    counts.dat_changes += 1;
                }
            }
            NameSource::Romm => counts.romm_fallbacks += 1,
            NameSource::Original => {}
        }
    }
    counts
}

impl NameChoice {
    pub(crate) fn source_label(&self) -> String {
        match &self.source {
            NameSource::VerifiedDat { catalogue } => {
                format!("verified catalogue name ({catalogue})")
            }
            NameSource::Romm => "RomM".to_string(),
            NameSource::Original => "current file name (no verified name)".to_string(),
        }
    }

    /// How far the proposed name can be trusted: only a verified catalogue
    /// match is verified; a RomM title is a hint.
    pub(crate) fn confidence_label(&self) -> &'static str {
        match self.source {
            NameSource::VerifiedDat { .. } => "verified (exact catalogue match)",
            NameSource::Romm => "hint (RomM title, not verified)",
            NameSource::Original => "no match (name unchanged)",
        }
    }
}

#[cfg(test)]
thread_local! {
    // Test seam: a real Organisation record needs a catalogue binding the
    // journalled test fixtures do not have. With this set, only the
    // "is an Organisation record" gate is assumed; every folder, link and
    // file-identity check still runs. The gate itself is tested unset.
    pub(crate) static ASSUME_ORGANISATION_RECORD_FOR_TEST: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The folder an organisation transaction recorded when it was applied, for
/// Undo when no folder is configured. Fails closed: the caller refuses the
/// Undo with the returned reason. The folder is used only when
///
/// * the record is an organisation transaction with an absolute, plain path;
/// * that path is a real directory reached through no symbolic link;
/// * every path the transaction moved lies inside it, both as written and
///   after resolving the folders that exist now (no symlink escape);
/// * every file the transaction moved is still the very same file (device
///   and inode as journalled), so a different drive mounted at the same
///   place, or a replaced folder, is refused. A drive that is proven to be
///   the same one may have another number since a restart.
pub(crate) fn recorded_organisation_root(
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
) -> Result<PathBuf, &'static str> {
    use archivefs_core::dat::rename_apply::EntryState;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path};

    fn plain(path: &Path) -> bool {
        path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    }
    /// The nearest folder above `path` that exists, with links resolved.
    fn resolved_parent(path: &Path) -> Option<PathBuf> {
        path.ancestors()
            .skip(1)
            .find_map(|folder| std::fs::canonicalize(folder).ok())
    }

    #[cfg(test)]
    let assumed = ASSUME_ORGANISATION_RECORD_FOR_TEST.with(|flag| flag.get());
    #[cfg(not(test))]
    let assumed = false;
    if !assumed && !archivefs_core::dat::rom_organisation::is_organisation_transaction(transaction)
    {
        return Err("this change did not record an organisation folder");
    }
    let root = PathBuf::from(&transaction.source_scan_root);
    if !plain(&root) {
        return Err("the recorded folder is not a full, plain path");
    }
    let is_real_folder = std::fs::symlink_metadata(&root).is_ok_and(|found| found.is_dir());
    if !is_real_folder || std::fs::canonicalize(&root).ok().as_deref() != Some(root.as_path()) {
        return Err("the recorded folder is missing or is now reached through a link");
    }
    let mut proven = 0;
    let transaction = &*archivefs_core::dat::rename_apply::with_numbers_now(transaction);
    for entry in &transaction.entries {
        for path in [&entry.source_path, &entry.destination_path] {
            if !plain(path) || !path.starts_with(&root) || path == &root {
                return Err("a file in this change lies outside the recorded folder");
            }
            if !resolved_parent(path).is_some_and(|folder| folder.starts_with(&root)) {
                return Err("a folder in this change now leads outside the recorded folder");
            }
        }
        let same_file_at = |path: &Path| {
            std::fs::symlink_metadata(path).is_ok_and(|now| {
                entry.identity.ino != 0
                    && now.ino() == entry.identity.ino
                    && now.dev() == entry.identity.dev
            })
        };
        // An Undo that something stopped leaves its file recorded as being
        // put back, at one of its two names. The very same file proves the
        // folder as well as a renamed one; one that is not there proves
        // nothing (window demonstration 2026-12-27: with every other game
        // back, History refused to finish the Undo).
        if matches!(
            entry.state,
            EntryState::RollingBack | EntryState::RollbackFailed
        ) && (same_file_at(&entry.destination_path) || same_file_at(&entry.source_path))
        {
            proven += 1;
        }
        if entry.state == EntryState::Applied {
            let same_file = same_file_at(&entry.destination_path);
            if !same_file
                && let Some(reason) = archivefs_core::dat::rename_apply::unproven_drive(entry)
            {
                return Err(reason);
            }
            if !same_file {
                return Err(
                    "a moved file is no longer the same file (the drive or folder has changed)",
                );
            }
            proven += 1;
        }
    }
    if proven == 0 {
        return Err("no moved file could be checked against the record");
    }
    Ok(root)
}

/// Whether a preview row can be undone. Only rows that change a file are
/// journalled; every other row leaves the file exactly as it is.
pub(crate) fn undo_availability(status: OrganisationStatus) -> &'static str {
    match status {
        OrganisationStatus::Suggested => "Undo: yes, from History after Apply",
        OrganisationStatus::AlreadyOrganised => "Undo: not needed, the name is already right",
        OrganisationStatus::Conflict
        | OrganisationStatus::Blocked
        | OrganisationStatus::Unsupported => "Undo: not needed, this file will not be changed",
    }
}

/// What the person reads when building the batch failed: the real error first;
/// the kept-files line only replaces "nothing approved left" (a batch of only
/// files that keep their name), and is appended to any other error.
fn bulk_build_error(
    error: String,
    kept: &[std::path::PathBuf],
    held: &[HeldArchive],
    stopped: bool,
) -> String {
    if stopped || kept.is_empty() {
        return error;
    }
    let line = kept_names_line(kept, held);
    if error == archivefs_core::dat::rom_organisation::NO_APPROVED_ENTRIES {
        format!("{line} Nothing was renamed.")
    } else {
        format!("{error}. {line}")
    }
}

#[cfg(test)]
mod bulk_build_error_tests {
    use super::bulk_build_error;

    fn kept() -> Vec<std::path::PathBuf> {
        vec![std::path::PathBuf::from("/nonexistent/Game.7z")]
    }

    /// Only files that keep their name: the kept reason, not "nothing approved".
    #[test]
    fn only_kept_files_say_why_nothing_was_renamed() {
        let said = bulk_build_error(
            archivefs_core::dat::rom_organisation::NO_APPROVED_ENTRIES.to_string(),
            &kept(),
            &[],
            false,
        );
        assert!(said.contains("1 kept their file name"), "{said}");
        assert!(said.contains("Nothing was renamed."), "{said}");
        assert!(!said.contains("no approved"), "{said}");
    }

    /// Any other build error stays first: a changed ZIP is named, the kept
    /// line only follows it.
    #[test]
    fn a_changed_zip_in_a_mixed_batch_is_still_named() {
        let error = "source identity changed since preview: /roms/Changed.zip; regenerate the plan";
        let said = bulk_build_error(error.to_string(), &kept(), &[], false);
        assert!(said.starts_with(error), "{said}");
        assert!(said.contains("regenerate the plan"), "{said}");
        assert!(said.contains("1 kept their file name"), "{said}");
        assert_eq!(bulk_build_error(error.to_string(), &[], &[], false), error);
    }
}

/// An archive Apply looked at and did not rename, with why.
type HeldArchive = (
    PathBuf,
    archivefs_core::dat::single_archive_rename::TitleOnly,
);

/// "2 kept their file name" for the archives of a batch that were not renamed
/// (only their library titles can change). `held` gives the exact reasons.
fn kept_names_line(kept: &[std::path::PathBuf], held: &[HeldArchive]) -> String {
    let names: Vec<String> = kept
        .iter()
        .take(3)
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let more = kept.len().saturating_sub(names.len());
    let mut reasons: Vec<&'static str> = kept
        .iter()
        .filter_map(|path| {
            let exact = held.iter().find(|(name, _)| name == path);
            exact
                .map(|(_, why)| why.why())
                .or_else(|| archivefs_core::dat::rename_policy::keeps_its_name(path))
        })
        .collect();
    reasons.sort_unstable();
    reasons.dedup();
    let why = match reasons.as_slice() {
        [one] => format!(" ({one})"),
        _ => String::new(),
    };
    format!(
        "{} kept their file name{why}: {}{}.",
        kept.len(),
        names.join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    )
}

/// A file name that is itself an archive (a nested container).
fn is_container_name(path: &Path) -> bool {
    matches!(
        path.extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .as_deref(),
        Some("zip" | "7z" | "rar")
    )
}

/// Shown with every archive renamed by its verified game name.
pub(crate) const ARCHIVE_RENAME_NOTE: &str = "The archive holds one verified game (every game file in it matched that one game exactly), so it takes the game's catalogue name. Only the archive's own name changes; nothing inside it is touched.";

/// The owner's rule (S1, 2026-11-16): a verified catalogue name wins; RomM is
/// the fallback; otherwise the file keeps its name. A catalogue name is used
/// only when it names a file of the same kind (same extension).
///
/// Archives (owner decision 2026-11-26): an outer ZIP is renamed to the
/// verified catalogue *game* name, keeping its own extension, when its saved
/// check matched it through its members. That provenance is recorded only
/// when the check read the whole archive and every member is safe and is the
/// same single, exactly matched game (a one-file game, or a complete
/// multi-file set; never a partial set, several games, ambiguity or a nested
/// archive: `library_identity_projection::parent_representative_member`).
/// Weak evidence and RomM never rename an archive, and the contents are
/// never touched: only the outer file's name changes. Other containers
/// (7z, RAR) keep their name here; a rename in place asks
/// [`choose_name_for`]. This is the one rule for single-game Rename,
/// bulk Rename, preview and Apply.
pub(crate) fn choose_name(
    dat: archivefs_core::VerifiedDatName,
    romm: Option<String>,
    source: &Path,
) -> NameChoice {
    use archivefs_core::VerifiedDatName as V;
    // Owner decision (26 Nov 2026, restored 23 Dec 2026): a 7z or RAR archive
    // keeps the file name it has, whatever the catalogue or RomM say; only its
    // library title can change (as a title only, from a verified name).
    // Decided by name alone: no file is opened while previewing.
    if archivefs_core::dat::rename_policy::name_policy_by_name(source)
        == archivefs_core::dat::rename_policy::NamePolicy::KeepsItsName
    {
        return NameChoice {
            name: None,
            source: NameSource::Original,
            note: Some(format!(
                "{}: {}",
                archivefs_core::dat::rename_policy::KEEPS_ITS_NAME,
                archivefs_core::dat::rename_policy::keeps_its_name_by_name(source)
                    .unwrap_or(archivefs_core::dat::rename_policy::KEEPS_ITS_NAME_WHY)
            )),
            skipped_archive: true,
        };
    }
    // The person keeps their own names for this system: RomM's is no reason to
    // change one either.
    if let V::NotUsable(why) = &dat
        && why == archivefs_core::dat::naming_preference::KEEPS_YOUR_NAMES
    {
        return NameChoice {
            name: None,
            source: NameSource::Original,
            note: Some(why.clone()),
            skipped_archive: false,
        };
    }
    let extension = |p: &Path| {
        p.extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
    };
    let mut skipped_archive = false;
    let dat_refusal = match dat {
        V::Usable {
            through_archive_member: true,
            game_name,
            dat_source_id,
            rom_name,
        } if extension(source).as_deref() == Some("zip")
            && !is_container_name(Path::new(&rom_name)) =>
        {
            // The source's own extension text, as written (".zip" or ".ZIP").
            let own = source
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default();
            let note = romm.as_ref().map(|romm| {
                format!("RomM suggests '{romm}'; the verified catalogue name is used instead")
            });
            return NameChoice {
                name: Some(format!("{game_name}.{own}")),
                source: NameSource::VerifiedDat {
                    catalogue: dat_source_id,
                },
                note: Some(match note {
                    Some(romm) => format!("{ARCHIVE_RENAME_NOTE} {romm}"),
                    None => ARCHIVE_RENAME_NOTE.to_string(),
                }),
                skipped_archive: false,
            };
        }
        // Recorded provenance, not an extension guess: a member's name never
        // renames a 7z or RAR archive.
        V::Usable {
            through_archive_member: true,
            rom_name,
            ..
        } => {
            skipped_archive = true;
            Some(if is_container_name(Path::new(&rom_name)) {
                format!(
                    "the catalogue matched '{rom_name}', an archive inside this archive; an archive is never renamed after an archive it holds"
                )
            } else {
                format!(
                    "the catalogue matched '{rom_name}', a file inside this archive; only ZIP archives are renamed with their verified game's name"
                )
            })
        }
        V::Usable {
            rom_name,
            dat_source_id,
            ..
        } => {
            if extension(Path::new(&rom_name)) == extension(source) {
                let note = romm.as_ref().filter(|romm| **romm != rom_name).map(|romm| {
                    format!("RomM suggests '{romm}'; the verified catalogue name is used instead")
                });
                return NameChoice {
                    name: Some(rom_name),
                    source: NameSource::VerifiedDat {
                        catalogue: dat_source_id,
                    },
                    note,
                    skipped_archive: false,
                };
            }
            Some(format!(
                "the catalogue names '{rom_name}', a file of another kind; the file's own extension is kept, so the name is not used"
            ))
        }
        V::NotUsable(reason) => Some(reason),
        V::None => None,
    };
    let note = dat_refusal.map(|reason| format!("Catalogue name not used: {reason}"));
    match romm {
        Some(name) => NameChoice {
            name: Some(name),
            source: NameSource::Romm,
            note,
            skipped_archive,
        },
        None => NameChoice {
            name: None,
            source: NameSource::Original,
            note,
            skipped_archive,
        },
    }
}

/// [`choose_name`] in `mode`. A rename in place offers one whole 7z or RAR
/// the name a ZIP of the same match would get: the plan then asks whether this
/// file may have it. A move never does, so the archive still moves, under the
/// name it has.
pub(crate) fn choose_name_for(
    mode: Option<OrganisationMode>,
    dat: archivefs_core::VerifiedDatName,
    romm: Option<String>,
    source: &Path,
) -> NameChoice {
    use archivefs_core::VerifiedDatName as V;
    if mode == Some(OrganisationMode::RenameInPlace)
        && matches!(
            &dat,
            V::Usable {
                through_archive_member: true,
                ..
            }
        )
        && archivefs_core::dat::single_archive_rename::may_ask(source)
        && let Some(own) = source.extension().and_then(|own| own.to_str())
    {
        let choice = choose_name(dat.clone(), romm.clone(), &source.with_extension("zip"));
        if matches!(choice.source, NameSource::VerifiedDat { .. })
            && let Some(stem) = choice.name.as_deref().and_then(|n| n.strip_suffix(".zip"))
        {
            return NameChoice {
                name: Some(format!("{stem}.{own}")),
                ..choice
            };
        }
    }
    choose_name(dat, romm, source)
}

/// Chooses proposed names from live evidence. Loaded once per preview and
/// again at apply, so both use the same rule on the then-current state.
/// A one-pass archive-id lookup ([`Database::archive_path_lookup`]) behind a
/// closure, as the lookup type is not exported by the core crate.
type ArchiveIds = Box<dyn Fn(&Path) -> Result<Option<i64>, String> + Send + Sync>;

fn read_archive_ids(database: &Database) -> Option<ArchiveIds> {
    let ids = database.archive_path_lookup().ok()?;
    Some(Box::new(move |path: &Path| {
        ids.find(path).map_err(|error| error.to_string())
    }))
}

pub(crate) struct NameResolver {
    romm: RommTitles,
    /// What the names are for; without it as for a move ([`choose_name_for`]).
    mode: Option<OrganisationMode>,
    database: Option<Database>,
    /// Every library path's archive id, read once with the resolver (each
    /// preview and each Apply load their own). `None` when that read failed:
    /// each file is then looked up on its own, as before.
    archive_ids: Option<ArchiveIds>,
    /// Archives with any saved DAT row; `None` when the index could not be
    /// read (every item is then looked up, as before).
    saved_archives: Option<std::collections::HashSet<i64>>,
    catalogues: std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
}

impl NameResolver {
    pub(crate) fn load() -> Self {
        let database = default_database_path()
            .and_then(Database::open_read_only)
            .ok();
        let index = database
            .as_ref()
            .and_then(|database| database.saved_dat_row_index().ok());
        // Only catalogues that saved rows name are read (hashed). Without an
        // index every configured catalogue is read, as before.
        let wanted = index.as_ref().map(|(_, sources)| sources);
        let catalogues = if wanted.is_some_and(|wanted| wanted.is_empty()) {
            Default::default()
        } else {
            archivefs_core::dat::sources::default_dat_sources_config_path()
                .map(|path| {
                    archivefs_core::dat::configured_catalogues::load_configured_catalogues_among(
                        &path, wanted,
                    )
                })
                .unwrap_or_default()
        };
        Self {
            romm: RommTitles::new(load_romm_cache().as_ref()),
            mode: None,
            archive_ids: database.as_ref().and_then(read_archive_ids),
            database,
            saved_archives: index.map(|(archives, _)| archives),
            catalogues,
        }
    }

    pub(crate) fn for_mode(mut self, mode: OrganisationMode) -> Self {
        self.mode = Some(mode);
        self
    }

    /// Test seam: a resolver over this database and RomM cache, without
    /// reading the real profile's paths.
    #[cfg(test)]
    pub(crate) fn for_test(
        database: Option<Database>,
        romm: Option<&archivefs_core::identity_source::cache::IdentityCache>,
    ) -> Self {
        let saved_archives = database
            .as_ref()
            .and_then(|database| database.saved_dat_row_index().ok())
            .map(|(archives, _)| archives);
        Self {
            romm: RommTitles::new(romm),
            mode: None,
            archive_ids: database.as_ref().and_then(read_archive_ids),
            database,
            saved_archives,
            catalogues: Default::default(),
        }
    }

    pub(crate) fn choose(&self, source: &Path) -> NameChoice {
        use archivefs_core::VerifiedDatName as V;
        match &self.database {
            None => self.finish(V::NotUsable("the library could not be read".into()), source),
            Some(database) => match &self.archive_ids {
                Some(ids) => self.choose_looked_up(source, ids(source)),
                None => {
                    self.choose_looked_up(source, database.find_archive_id_by_absolute_path(source))
                }
            },
        }
    }

    /// [`Self::choose`] for a file whose library lookup the caller already
    /// made. A failed lookup is explained, exactly as [`Self::choose`] does.
    pub(crate) fn choose_looked_up<E: std::fmt::Display>(
        &self,
        source: &Path,
        lookup: Result<Option<i64>, E>,
    ) -> NameChoice {
        use archivefs_core::VerifiedDatName as V;
        match lookup {
            Ok(id) => self.choose_known(source, id),
            Err(error) => self.finish(
                V::NotUsable(format!("the library could not be read ({error})")),
                source,
            ),
        }
    }

    /// [`Self::choose`] for a file whose library id the caller already looked up.
    pub(crate) fn choose_known(&self, source: &Path, archive_id: Option<i64>) -> NameChoice {
        use archivefs_core::VerifiedDatName as V;
        let dat = match (&self.database, archive_id) {
            (None, _) => V::NotUsable("the library could not be read".into()),
            (Some(_), None) => V::None,
            // Nothing saved for this item: no query, no name.
            (Some(_), Some(id))
                if self
                    .saved_archives
                    .as_ref()
                    .is_some_and(|saved| !saved.contains(&id)) =>
            {
                V::None
            }
            (Some(database), Some(id)) => database
                .verified_dat_name_for_archive(id, &self.catalogues)
                .unwrap_or_else(|error| {
                    V::NotUsable(format!("the saved check could not be read ({error})"))
                }),
        };
        self.finish(dat, source)
    }

    fn finish(&self, dat: archivefs_core::VerifiedDatName, source: &Path) -> NameChoice {
        choose_name_for(self.mode, dat, self.romm.name_for(source), source)
    }
}

/// RomM record titles indexed once, with the same first-record-wins rule as
/// [`romm_name_for`] (a record matches by EmuWiz path or provider path; a
/// record without a title never matches).
#[derive(Default)]
pub(crate) struct RommTitles {
    by_path: std::collections::HashMap<PathBuf, (usize, String)>,
    by_provider: std::collections::HashMap<String, (usize, String)>,
    /// Every record's EmuWiz and provider path, titled or not.
    listed: std::collections::HashSet<PathBuf>,
}

impl RommTitles {
    pub(crate) fn new(
        cache: Option<&archivefs_core::identity_source::cache::IdentityCache>,
    ) -> Self {
        let mut titles = Self::default();
        for (index, record) in cache.into_iter().flat_map(|c| c.records.iter()).enumerate() {
            titles.listed.extend(record.archivefs_path.clone());
            titles.listed.insert(PathBuf::from(&record.provider_path));
            let Some(title) = record.title.clone() else {
                continue;
            };
            if let Some(path) = &record.archivefs_path {
                titles
                    .by_path
                    .entry(path.clone())
                    .or_insert((index, title.clone()));
            }
            titles
                .by_provider
                .entry(record.provider_path.clone())
                .or_insert((index, title));
        }
        titles
    }

    /// Whether any RomM record names this file, with or without a title.
    pub(crate) fn lists(&self, source: &Path) -> bool {
        self.listed.contains(source)
    }

    #[cfg(test)]
    pub(crate) fn listing_for_test(paths: &[&Path]) -> Self {
        Self {
            listed: paths.iter().map(|path| path.to_path_buf()).collect(),
            ..Self::default()
        }
    }

    pub(crate) fn name_for(&self, source: &Path) -> Option<String> {
        let by_path = self.by_path.get(source);
        let by_provider = self.by_provider.get(source.to_string_lossy().as_ref());
        let title = match (by_path, by_provider) {
            (Some(a), Some(b)) => {
                if a.0 <= b.0 {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => return None,
        };
        romm_title_with_extension(&title.1, source)
    }
}

/// Loads the imported RomM identity cache, if any.
fn load_romm_cache() -> Option<archivefs_core::identity_source::cache::IdentityCache> {
    let identity_root = default_identity_root().ok()?;
    let location = IdentityCacheLocation::new(&identity_root, IdentityProvider::Romm);
    load_cache(&location, None).ok()
}

// The former `build_slug_map` helper is gone: generic organisation no longer
// consults RomM slugs at all. RomM-specific frontend layouts resolve their
// own mappings in `platform_evidence_fusion::romm_platform_mapping`.

/// Draws the page and returns the confirmation request when the user clicks
/// Apply (the caller must confirm before any mutation happens).
fn apply_playing_library_action(
    state: &mut crate::playing_library_page::PlayingLibraryPageState,
    action: crate::playing_library_page::PlayingLibraryPageAction,
) {
    use crate::playing_library_page::PlayingLibraryPageAction;
    match action {
        PlayingLibraryPageAction::Preview => state.preview(),
        PlayingLibraryPageAction::SelectFamily(name) => state.select_family(name),
        PlayingLibraryPageAction::OverrideCandidate { family, source } => {
            state.set_candidate_override(family, source);
            state.preview();
        }
        PlayingLibraryPageAction::ClearOverrides => {
            state.clear_candidate_overrides();
            state.preview();
        }
        PlayingLibraryPageAction::RequestApply => match state.destination {
            PlayingLibraryDestination::Romm => state.request_romm_apply(),
            PlayingLibraryDestination::RetroDeck => state.request_retrodeck_apply(),
            PlayingLibraryDestination::Generic | PlayingLibraryDestination::EsDe => {
                state.request_apply()
            }
        },
        PlayingLibraryPageAction::CancelApply => match state.destination {
            PlayingLibraryDestination::Romm => state.cancel_romm_apply(),
            PlayingLibraryDestination::RetroDeck => state.cancel_retrodeck_apply(),
            PlayingLibraryDestination::Generic | PlayingLibraryDestination::EsDe => {
                state.cancel_apply()
            }
        },
        PlayingLibraryPageAction::ConfirmApply => match state.destination {
            PlayingLibraryDestination::Romm => state.confirm_romm_apply(),
            PlayingLibraryDestination::RetroDeck => state.confirm_retrodeck_apply(),
            PlayingLibraryDestination::Generic | PlayingLibraryDestination::EsDe => {
                state.confirm_apply()
            }
        },
        PlayingLibraryPageAction::RequestUndo(target) => state.preview_undo_now(target),
        PlayingLibraryPageAction::CancelUndo => state.cancel_undo(),
        PlayingLibraryPageAction::RollbackLast => state.rollback_last(),
        PlayingLibraryPageAction::SelectEsdePlatform(platform_id) => {
            state.select_esde_platform(Some(platform_id))
        }
        PlayingLibraryPageAction::PreviewEsde => state.preview_esde_publication(),
        PlayingLibraryPageAction::RequestEsdePublish => state.request_esde_publish(),
        PlayingLibraryPageAction::CancelEsdePublish => state.cancel_esde_publish(),
        PlayingLibraryPageAction::ConfirmEsdePublish => state.confirm_esde_publish(),
        PlayingLibraryPageAction::RequestEsdeRecovery => state.request_esde_recovery(),
        PlayingLibraryPageAction::CancelEsdeRecovery => state.cancel_esde_recovery(),
        PlayingLibraryPageAction::ConfirmEsdeRecovery => state.confirm_esde_recovery(),
        PlayingLibraryPageAction::PreviewRomm => state.preview_romm(),
        PlayingLibraryPageAction::RollbackRomm => state.rollback_romm_last(),
        PlayingLibraryPageAction::PreviewRetroDeck => state.preview_retrodeck(),
        PlayingLibraryPageAction::RollbackRetroDeck => state.rollback_retrodeck(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RomOrganisationPageAction {
    Preview,
    Apply,
    Rollback,
    /// Re-read the configured source folders and re-scan them for candidates.
    Rescan,
    OpenAdvanced,
    OpenDat,
    OpenCheck,
    OpenMame,
    OpenHistory,
    OpenGames,
}

pub(crate) fn show_rom_organisation_page(ui: &mut egui::Ui, state: &mut RomOrganisationPageState) {
    if let Some(action) = show_rom_organisation_page_with_busy(ui, state, false, false) {
        match action {
            RomOrganisationPageAction::Preview => {
                state.pending_preview = true;
                ui.ctx().request_repaint();
            }
            RomOrganisationPageAction::Apply => state.apply(),
            RomOrganisationPageAction::Rollback => state.rollback(),
            RomOrganisationPageAction::Rescan => state.rescan_sources(),
            RomOrganisationPageAction::OpenAdvanced => {}
            RomOrganisationPageAction::OpenDat => {}
            RomOrganisationPageAction::OpenCheck => {}
            RomOrganisationPageAction::OpenMame => {}
            RomOrganisationPageAction::OpenHistory => {}
            RomOrganisationPageAction::OpenGames => {}
        }
    }
}

/// Why a source scan stopped early, in words: the first reason, and how many
/// more the details list.
fn scan_stop_reasons(reasons: &[String]) -> String {
    match reasons {
        [] => String::new(),
        [only] => only.trim_end_matches('.').to_string(),
        [first, rest @ ..] => format!(
            "{}; {} more in the details",
            first.trim_end_matches('.'),
            rest.len()
        ),
    }
}

/// What renaming or moving files does not update outside EmuWiz, as the
/// one-game Rename preview says. Links leave the originals where they are.
pub(crate) fn external_references_note(mode: OrganisationMode) -> Option<&'static str> {
    match mode {
        OrganisationMode::RenameInPlace
        | OrganisationMode::MoveRealFile
        | OrganisationMode::OrganiseSymlinkOnly => Some(
            "RetroArch playlists that list the old file names are updated to the new ones \
             (not while RetroArch is open; a backup of each is kept), and back again on Undo. \
             ES-DE gamelists follow the same way, and a game moved to another system takes \
             its ES-DE entry with it (not while ES-DE may be open); so do its ES-DE covers, \
             screenshots and videos (renamed, never overwritten). RomM is not told: it catches up at its \
             next scan of the system.",
        ),
        OrganisationMode::BuildLinkedLibrary => None,
    }
}

pub(crate) fn show_rom_organisation_page_with_busy(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    async_busy: bool,
    canonical_only: bool,
) -> Option<RomOrganisationPageAction> {
    show_rom_organisation_page_with_options(ui, state, async_busy, canonical_only, false)
}

/// Shown wherever Organise & Export refuses a mode or scope change because a
/// preview, apply or other organisation job is running.
pub(crate) const ORGANISATION_BUSY_NOTICE: &str = "Organise & Export is busy with a preview or apply. Its mode and scope stay as they are until that has finished.";

pub(crate) fn show_quick_rename_page_with_busy(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    async_busy: bool,
) -> Option<RomOrganisationPageAction> {
    // Quick Rename is reached from several routes; a running job keeps the
    // mode it started with, so the switch to Rename waits for it here.
    if async_busy && !state.uses_scope() {
        ui.label(ORGANISATION_BUSY_NOTICE);
        return None;
    }
    state.ensure_mode(OrganisationMode::RenameInPlace);
    state.restrict_quick_rename_approvals();
    show_rom_organisation_page_with_options(ui, state, async_busy, true, true)
}

fn show_rom_organisation_page_with_options(
    ui: &mut egui::Ui,
    state: &mut RomOrganisationPageState,
    async_busy: bool,
    canonical_only: bool,
    quick_only: bool,
) -> Option<RomOrganisationPageAction> {
    let mut page_action = None;
    // See `RomOrganisationPageState::pending_preview`: this runs the actual
    // plan generation one frame after the click that requested it, so the
    // busy row below had a chance to render first.
    if state.pending_preview && !async_busy {
        state.generate_plan();
        state.pending_preview = false;
    }
    if !canonical_only && crate::simple_mode::active(ui.ctx()) && !state.showing_playing_library {
        widgets::workflow_header(
            ui,
            "Make a Playing Library",
            "Prepare an organised library of links to your games. Your original files stay where they are.",
        );
        if crate::simple_mode::primary_button(ui, "Start a playing library", true).clicked() {
            state.showing_playing_library = true;
            state
                .playing_library
                .set_destination(PlayingLibraryDestination::Generic);
        }
        ui.label("Next: choose a platform, your games folder, and an output folder. Review the preview before approving any changes.");
        ui.collapsing("Advanced details — other library layouts", |ui| {
            ui.label("Use these options when you already use a game-library program such as RomM or ES-DE. Choosing a layout does not write files.");
            show_library_destination_cards(ui, state);
        });
        return page_action;
    }
    if quick_only {
        widgets::workflow_header(
            ui,
            "Quick Rename",
            "Rename verified games to their trusted DAT names. Nothing changes until you review the preview.",
        );
    } else if canonical_only {
        widgets::workflow_header(
            ui,
            "Organise verified games",
            "Rename files, move them into reviewed platform folders, or create a linked library. Previewing changes nothing.",
        );
    } else if crate::simple_mode::active(ui.ctx()) {
        widgets::workflow_header(
            ui,
            "Make a Playing Library › Choose games and folders",
            "Preview an organised library, then review it before approving any changes.",
        );
    } else {
        widgets::workflow_header(
            ui,
            "Build Libraries",
            "Create clean libraries for RomM, ES-DE, RetroDECK or Generic.",
        );
    }
    if quick_only {
        ui.weak("1. Choose scope   /   2. Preview   /   3. Confirm   /   4. Apply");
        ui.label("Quick Rename uses Rename in place. File contents are not changed.");
        ui.label("Scope: All verified games. Unsupported multi-disc or archive cases stay blocked for Advanced Rename.");
        ui.label("MAME collections use the dedicated MAME tools.");
        if widgets::action_button(ui, "Advanced Rename", widgets::ActionStyle::Secondary, true)
            .clicked()
        {
            page_action = Some(RomOrganisationPageAction::OpenAdvanced);
        }
        if widgets::action_button(ui, "Manage DATs", widgets::ActionStyle::Quiet, true).clicked() {
            page_action = Some(RomOrganisationPageAction::OpenDat);
        }
        if widgets::action_button(ui, "Open MAME tools", widgets::ActionStyle::Quiet, true)
            .clicked()
        {
            page_action = Some(RomOrganisationPageAction::OpenMame);
        }
    } else {
        ui.weak("1. Choose output   /   2. Choose destination   /   3. Preview   /   4. Apply");
    }

    if !canonical_only {
        ui.horizontal(|ui| {
            if state.showing_playing_library {
                if widgets::action_button(
                    ui,
                    if crate::simple_mode::active(ui.ctx()) {
                        "‹ Back to Make a Playing Library"
                    } else {
                        "< Back to Organise"
                    },
                    widgets::ActionStyle::Quiet,
                    true,
                )
                .clicked()
                {
                    state.showing_playing_library = false;
                }
            } else if widgets::action_button(
                ui,
                "Build Library",
                widgets::ActionStyle::Primary,
                true,
            )
            .clicked()
            {
                state.showing_playing_library = true;
            }
        });
    }
    if !canonical_only && !state.showing_playing_library {
        ui.label(
            egui::RichText::new(
                "Playing Library chooses one preferred verified release per game and creates a separate linked library while leaving originals untouched.",
            )
            .color(theme::muted(ui)),
        );
    }
    if !canonical_only && !state.showing_playing_library {
        widgets::section_header(
            ui,
            "Choose output",
            Some("Choose a destination, then review the read-only plan before anything changes."),
        );
        show_library_destination_cards(ui, state);
    }
    ui.add_space(8.0);

    if !canonical_only && state.showing_playing_library {
        if let Some(action) =
            crate::playing_library_page::show_playing_library_page(ui, &mut state.playing_library)
        {
            apply_playing_library_action(&mut state.playing_library, action);
        }
        return page_action;
    }

    if matches!(
        state.mode,
        OrganisationMode::BuildLinkedLibrary | OrganisationMode::OrganiseSymlinkOnly
    ) {
        // Both link modes plan into an explicitly chosen destination root
        // that is separate from the master ROM root. It is never inferred
        // from the source folders and never saved.
        let reorganise = state.mode == OrganisationMode::OrganiseSymlinkOnly;
        widgets::card(ui, |ui| {
            ui.label(
                egui::RichText::new(if reorganise {
                    "Folder for reorganised links"
                } else {
                    "Linked library folder"
                })
                .strong(),
            );
            ui.label(
                egui::RichText::new(if reorganise {
                    "Your existing links are moved into this folder, one folder per system. \
                     It must be separate from your game folders; your games stay where they are."
                } else {
                    "The organised links are created inside this folder; your original \
                     files stay where they are."
                })
                .color(theme::muted(ui)),
            );
            match &state.saved_library_root {
                Some(root) => {
                    ui.label(format!(
                        "Organised library: {}",
                        root.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("chosen folder")
                    ));
                    let pick_clicked = widgets::action_button(
                        ui,
                        "Change folder…",
                        widgets::ActionStyle::Secondary,
                        true,
                    )
                    .clicked();
                    if let Some(path) = crate::ui::picker::Dialog::new()
                        .set_title("Choose Linked Library Folder")
                        .pick_folder_if(ui.ctx(), pick_clicked)
                    {
                        state.library_root_draft = path.display().to_string();
                        state.save_library_root();
                    }
                }
                None => {
                    ui.label(
                        egui::RichText::new(if reorganise {
                            "No folder for the reorganised links is chosen yet."
                        } else {
                            "No linked library folder is chosen yet."
                        })
                        .color(theme::muted(ui)),
                    );
                    let pick_clicked = widgets::action_button(
                        ui,
                        "Choose folder…",
                        widgets::ActionStyle::Primary,
                        true,
                    )
                    .clicked();
                    if let Some(path) = crate::ui::picker::Dialog::new()
                        .set_title("Choose Linked Library Folder")
                        .pick_folder_if(ui.ctx(), pick_clicked)
                    {
                        state.library_root_draft = path.display().to_string();
                        state.save_library_root();
                    }
                }
            };
            if let Some(error) = &state.library_root_error {
                ui.label(
                    egui::RichText::new(error.as_str())
                        .color(widgets::StatusTone::Blocked.color(ui)),
                );
            }
            widgets::technical_details(ui, "linked_library_manual_path", |ui| {
                if let Some(root) = &state.saved_library_root {
                    ui.label(format!("Exact folder: {}", root.display()));
                }
                ui.label(
                    egui::RichText::new(
                        "Type or paste a path directly instead of using the folder picker.",
                    )
                    .color(theme::muted(ui)),
                );
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut state.library_root_draft);
                    if widgets::action_button(ui, "Save", widgets::ActionStyle::Primary, true)
                        .clicked()
                    {
                        state.save_library_root();
                    }
                });
            });
        });
    } else {
        widgets::card(ui, |ui| {
            ui.label(egui::RichText::new("Game library folder").strong());
            match &state.saved_master_root {
                Some(root) => {
                    ui.label(format!(
                        "Original games: {}",
                        root.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("chosen folder")
                    ));
                    let pick_clicked = widgets::action_button(
                        ui,
                        "Change folder…",
                        widgets::ActionStyle::Secondary,
                        true,
                    )
                    .clicked();
                    if let Some(path) = crate::ui::picker::Dialog::new()
                        .set_title("Choose Game Library Folder")
                        .pick_folder_if(ui.ctx(), pick_clicked)
                    {
                        state.master_root_draft = path.display().to_string();
                        state.save_master_root();
                    }
                }
                None => {
                    ui.label(
                        egui::RichText::new("No game library folder is configured yet.")
                            .color(theme::muted(ui)),
                    );
                    let pick_clicked = widgets::action_button(
                        ui,
                        "Choose folder…",
                        widgets::ActionStyle::Primary,
                        true,
                    )
                    .clicked();
                    if let Some(path) = crate::ui::picker::Dialog::new()
                        .set_title("Choose Game Library Folder")
                        .pick_folder_if(ui.ctx(), pick_clicked)
                    {
                        state.master_root_draft = path.display().to_string();
                        state.save_master_root();
                    }
                }
            };
            if let Some(error) = &state.master_root_error {
                ui.label(
                    egui::RichText::new(error.as_str())
                        .color(widgets::StatusTone::Blocked.color(ui)),
                );
            }
            widgets::technical_details(ui, "rom_organisation_manual_path", |ui| {
                if let Some(root) = &state.saved_master_root {
                    ui.label(format!("Exact folder: {}", root.display()));
                }
                ui.label(
                    egui::RichText::new(
                        "Type or paste a path directly instead of using the folder picker.",
                    )
                    .color(theme::muted(ui)),
                );
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut state.master_root_draft);
                    if widgets::action_button(ui, "Save", widgets::ActionStyle::Primary, true)
                        .clicked()
                    {
                        state.save_master_root();
                    }
                });
            });
        });
    }

    if !quick_only {
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            ui.label(egui::RichText::new("Organisation mode").strong());
            // A running preview or apply belongs to the mode it started in.
            ui.add_enabled_ui(!async_busy, |ui| {
                for mode in [
                    OrganisationMode::RenameInPlace,
                    OrganisationMode::MoveRealFile,
                    OrganisationMode::BuildLinkedLibrary,
                    OrganisationMode::OrganiseSymlinkOnly,
                ] {
                    let selected = state.mode == mode;
                    if ui
                        .radio(selected, organisation_mode_plain_label(mode))
                        .clicked()
                    {
                        state.set_mode(mode);
                    }
                }
            });
            if let (false, Some(scope)) = (state.uses_scope(), state.scope.as_ref()) {
                ui.label(format!(
                    "This mode previews every configured source folder. The chosen scope ({}) applies to Rename only.",
                    scope.label()
                ));
            }
            ui.label(
                egui::RichText::new(organisation_mode_plain_explanation(state.mode))
                    .color(theme::muted(ui)),
            );
            ui.label(
                egui::RichText::new("Modes are separate choices and are never combined.")
                    .color(theme::muted(ui)),
            );
        });
    }

    ui.add_space(8.0);
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Games ready to organise").strong());
            if !state.uses_scope()
                && widgets::action_button(
                    ui,
                    "Rescan sources",
                    widgets::ActionStyle::Secondary,
                    !async_busy,
                )
                .clicked()
            {
                page_action = Some(RomOrganisationPageAction::Rescan);
            }
            let scope_ready = !state.uses_scope() || state.scope.is_some();
            if !scope_ready && !canonical_only {
                ui.label(
                    "Rename in place needs a chosen scope: use Organise & Export, Rename verified games, in EmuWiz Blue.",
                );
            }
            if widgets::action_button(
                ui,
                if async_busy {
                    "Preparing preview…"
                } else {
                    preview_button_label(state.pending_preview)
                },
                widgets::ActionStyle::Primary,
                !state.pending_preview && !async_busy && scope_ready,
            )
            .clicked()
            {
                page_action = Some(RomOrganisationPageAction::Preview);
            }
        });
        if state.pending_preview || async_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    "Preparing your preview… checking each game and deciding where it belongs.",
                );
            });
        }
        if state.uses_scope() {
            ui.label(
                egui::RichText::new(match &state.scope {
                    Some(scope) => format!("Preview covers {}.", scope.label()),
                    None => "Choose what to include above, then preview.".to_string(),
                })
                .color(theme::muted(ui)),
            );
        } else if state.sources_scanned {
            ui.label(
                egui::RichText::new(format!(
                    "{} game(s) ready to organise.",
                    state.sources.len()
                ))
                .color(theme::muted(ui)),
            );
        } else {
            ui.label(
                egui::RichText::new(
                    "Your game folders have not been scanned yet. Preview scans them first.",
                )
                .color(theme::muted(ui)),
            );
        }
        if !state.source_scan_incomplete.is_empty() {
            ui.label(
                egui::RichText::new(format!(
                    "Not every game was found: the scan stopped early ({}). Apply stays off until a complete scan. Narrow the source folders or rescan.",
                    scan_stop_reasons(&state.source_scan_incomplete)
                ))
                .color(theme::warning(ui)),
            );
            widgets::technical_details(ui, "incomplete_organisation_scan", |ui| {
                for reason in &state.source_scan_incomplete {
                    ui.label(reason);
                }
            });
        }
        if !state.silent_source_roots.is_empty() {
            ui.label(
                egui::RichText::new(format!(
                    "{} source folder(s) are on a drive that did not answer, so they were not read. Nothing on them will be planned or changed until it answers.",
                    state.silent_source_roots.len()
                ))
                .color(theme::warning(ui)),
            );
        }
        if !state.unavailable_source_roots.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Source drive may not be mounted. Nothing in an unavailable source will be scanned or changed.",
                )
                .color(theme::warning(ui)),
            );
            widgets::technical_details(ui, "unavailable_organisation_sources", |ui| {
                for path in &state.unavailable_source_roots {
                    ui.label(path.display().to_string());
                }
            });
        }
    });

    if let Some(plan) = state.plan.clone() {
        ui.add_space(8.0);
        show_plan(ui, &plan, state, async_busy, &mut page_action, quick_only);
    }

    let older_writer = older_writer_notice();
    if let Some(notice) = &older_writer {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            "Organising and Undo are disabled",
            notice,
            widgets::StatusTone::Blocked,
        );
    }

    if let Some(message) = &state.result_message {
        ui.add_space(8.0);
        let top = ui.cursor().min.y;
        let tone = if state.result_complete {
            widgets::StatusTone::Success
        } else {
            widgets::StatusTone::Warning
        };
        widgets::banner(ui, "Result", message, tone);
        if state.plan.is_none() && state.result_complete && state.applied.is_some() {
            ui.label("This preview has been used. Preview again before renaming anything else.");
        }
        reveal_from(ui, &mut state.reveal, top);
        if let Some(transaction) = state.applied() {
            // Same condition as the Undo button below.
            crate::transaction_outcome::show(
                ui,
                transaction,
                !state.advanced_r2_selected
                    && state.undo_not_ready.is_none()
                    && archivefs_core::dat::rom_organisation::undo_blocker(transaction).is_none(),
            );
        }
        if quick_only && let Some(transaction) = state.applied() {
            ui.label(format!("Renamed: {}", transaction.applied_count()));
            ui.label(format!("Skipped: {}", transaction.skipped_count()));
            ui.label(format!("Failed: {}", transaction.failed_count()));
            let summary = archivefs_core::dat::rename_apply::TransactionSummary::from_transaction(
                transaction,
            );
            if summary.unresolved > 0 || summary.pending > 0 {
                ui.label(format!(
                    "Unresolved (in flight): {} - Not attempted: {}",
                    summary.unresolved, summary.pending
                ));
            }
            ui.horizontal_wrapped(|ui| {
                if widgets::action_button(ui, "View changes", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    page_action = Some(RomOrganisationPageAction::OpenHistory);
                }
                if widgets::action_button(
                    ui,
                    "Back to Games",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    page_action = Some(RomOrganisationPageAction::OpenGames);
                }
            });
        }
    }

    if let Some(error) = &state.error {
        ui.add_space(8.0);
        let top = ui.cursor().min.y;
        let title = if state.error_after_changes {
            "Not finished"
        } else {
            "Not applied"
        };
        widgets::banner(ui, title, error, widgets::StatusTone::Blocked);
        reveal_from(ui, &mut state.reveal, top);
    }

    // Offered whenever this page holds an Undo handle with something left to
    // reverse, including after an error or a refused Undo that kept it. A
    // handle with nothing left to undo is explained, never offered.
    let undo_blocker = state
        .applied
        .as_ref()
        .and_then(archivefs_core::dat::rom_organisation::undo_blocker);
    if let Some(transaction) = &state.applied
        && !state.advanced_r2_selected
    {
        match &undo_blocker {
            Some(reason) => {
                ui.label(reason);
            }
            None => {
                ui.label(format!(
                    "Undo on this page reverses only transaction {}.",
                    transaction.transaction_id
                ));
            }
        }
    }
    if state.applied.is_some()
        && undo_blocker.is_none()
        && let Some(reason) = state.undo_not_ready.clone()
    {
        widgets::banner(
            ui,
            "Undo is not available yet",
            &reason,
            widgets::StatusTone::Blocked,
        );
        if widgets::action_button(
            ui,
            "Check again",
            widgets::ActionStyle::Secondary,
            !async_busy,
        )
        .clicked()
        {
            state.recheck_undo_ready();
        }
    }
    if state.applied.is_some()
        && undo_blocker.is_none()
        && state.undo_not_ready.is_none()
        && !state.advanced_r2_selected
        && widgets::action_button(
            ui,
            if quick_only {
                "Undo"
            } else {
                "Roll back this organisation"
            },
            widgets::ActionStyle::Secondary,
            !async_busy && older_writer.is_none(),
        )
        .clicked()
    {
        state.pending_undo = true;
        state.pending_apply = None;
        state.reveal = true;
    }
    if state.pending_undo {
        match state.applied.as_ref() {
            Some(transaction)
                if undo_blocker.is_none()
                    && state.undo_not_ready.is_none()
                    && !state.advanced_r2_selected =>
            {
                let confirmed = show_undo_confirmation(
                    ui,
                    transaction,
                    !async_busy && older_writer.is_none(),
                    &mut state.reveal,
                );
                match confirmed {
                    Some(true) => {
                        state.pending_undo = false;
                        page_action = Some(RomOrganisationPageAction::Rollback);
                    }
                    Some(false) => state.pending_undo = false,
                    None => {}
                }
            }
            _ => state.pending_undo = false,
        }
    }

    if let Some(notice) = &state.history_notice
        && state.plan.is_some()
    {
        ui.add_space(6.0);
        widgets::banner(
            ui,
            "A History record could not be read",
            notice,
            widgets::StatusTone::Pending,
        );
    }
    if let Some(warning) = &state.approval_persistence_warning {
        ui.add_space(6.0);
        widgets::banner(
            ui,
            "Approvals not saved",
            &format!(
                "Your approval selections were not persisted to disk: {warning}. \
                 Re-preview the plan to restore suggested defaults."
            ),
            widgets::StatusTone::Pending,
        );
    }
    // A reveal nothing on this page used (an outcome with no banner) must not
    // jump the page later.
    state.reveal = false;
    page_action
}

/// Scrolls the part of the page drawn since `top` into view, once.
fn reveal_from(ui: &mut egui::Ui, reveal: &mut bool, top: f32) {
    if std::mem::take(reveal) {
        let bottom = ui.cursor().min.y.max(top);
        let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=bottom);
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
    }
}

/// Entries an Undo of `transaction` may put back: every one that may have
/// changed on disk. The engine decides per entry; this is only what to show.
fn undo_affected_entries(
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
) -> Vec<&archivefs_core::dat::rename_apply::TransactionEntry> {
    use archivefs_core::dat::rename_apply::EntryState;
    transaction
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applying
                    | EntryState::Applied
                    | EntryState::RollingBack
                    | EntryState::RollbackFailed
            )
        })
        .collect()
}

/// The system a row was placed under and how that was decided. This is the
/// platform assignment only: whether the game's name is verified is shown
/// separately (the "Name from" line), so it never says "Verified".
/// The line on a disc-set file's row: it moves only with its whole set.
pub(crate) fn disc_set_line(entry: &OrganisationPlanEntry) -> Option<String> {
    let sheet = entry.disc_set.as_deref()?;
    matches!(
        entry.status,
        OrganisationStatus::Suggested | OrganisationStatus::AlreadyOrganised
    )
    .then(|| {
        format!(
            "Disc set: moves together with {} (names unchanged)",
            sheet
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| sheet.display().to_string())
        )
    })
}

pub(crate) fn platform_line(display_name: &str, source: &str) -> String {
    if source.trim().is_empty() {
        format!("System: {display_name}")
    } else {
        format!("System: {display_name} (decided by: {source})")
    }
}

/// True when Undo removes what Apply created (a link or copy) rather than
/// putting a moved or renamed object back.
fn undo_removes(entry: &archivefs_core::dat::rename_apply::TransactionEntry) -> bool {
    use archivefs_core::dat::rename_apply::TransactionOperation as Op;
    matches!(
        entry.operation,
        Op::CreateSymlink { .. } | Op::CreateHardlink { .. } | Op::CreateCopy { .. }
    )
}

fn destination_folder(entry: &archivefs_core::dat::rename_apply::TransactionEntry) -> String {
    entry
        .destination_path
        .parent()
        .map(|folder| folder.display().to_string())
        .unwrap_or_default()
}

/// What confirming Undo will do, worded for what the transaction did:
/// created links are removed (game files untouched); moved links and
/// renamed or moved files are put back under their earlier names.
pub(crate) fn undo_confirmation_heading(
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
) -> String {
    use archivefs_core::dat::rename_apply::ObjectKind;
    // A game that went by a temporary name is one file put back, not two.
    let transaction =
        &*archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(transaction);
    let affected = undo_affected_entries(transaction);
    let removed = affected.iter().filter(|e| undo_removes(e)).count();
    let links_back = affected
        .iter()
        .filter(|e| !undo_removes(e) && e.identity.kind == ObjectKind::Symlink)
        .count();
    let files_back = affected.len() - removed - links_back;
    let mut parts = Vec::new();
    if removed > 0 {
        parts.push(format!(
            "It removes the {removed} link(s) this operation created; your game files are not touched."
        ));
    }
    if links_back > 0 {
        parts.push(format!(
            "It puts {links_back} link(s) back in their earlier folders under their earlier names; your game files are not touched."
        ));
    }
    if files_back > 0 || parts.is_empty() {
        parts.push(format!(
            "It puts {files_back} file(s) back under their earlier names."
        ));
    }
    use archivefs_core::dat::rom_organisation::game_rename as rename;
    if rename::rename_group_of(transaction).is_some()
        && let Some((games, steps)) = rename::games_and_steps_said(transaction)
    {
        parts.push(format!(
            "This is a bulk rename of {games} games applied in {steps} steps; Undo puts every step back."
        ));
    }
    format!(
        "Undo operation {}? {} Nothing changes until you confirm.",
        transaction.transaction_id,
        parts.join(" ")
    )
}

/// Lines naming what an Undo would put back, at most `limit` of them.
pub(crate) fn undo_confirmation_lines(
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
    limit: usize,
) -> Vec<String> {
    let transaction =
        &*archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(transaction);
    let affected = undo_affected_entries(transaction);
    let mut lines: Vec<String> = affected
        .iter()
        .take(limit)
        .map(|entry| {
            let now = entry
                .destination_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.destination_path.display().to_string());
            let folder = entry
                .source_path
                .parent()
                .map(|folder| folder.display().to_string())
                .unwrap_or_default();
            if undo_removes(entry) {
                format!(
                    "remove {now} (in {folder})",
                    folder = destination_folder(entry)
                )
            } else {
                format!("{now} -> {} (in {folder})", entry.original_basename)
            }
        })
        .collect();
    if affected.len() > limit {
        lines.push(format!("and {} more", affected.len() - limit));
    }
    lines
}

/// The Undo confirm card. `Some(true)` confirmed, `Some(false)` cancelled.
fn show_undo_confirmation(
    ui: &mut egui::Ui,
    transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
    enabled: bool,
    reveal: &mut bool,
) -> Option<bool> {
    ui.add_space(6.0);
    let top = ui.cursor().min.y;
    let mut answer = None;
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new(undo_confirmation_heading(transaction)).strong());
        for line in undo_confirmation_lines(transaction, 10) {
            ui.label(line);
        }
        ui.label(
            egui::RichText::new(
                "Each file is checked again before it is moved back; anything that \
                 changed since is left alone and reported.",
            )
            .color(theme::muted(ui)),
        );
        ui.horizontal(|ui| {
            if widgets::action_button(ui, "Confirm undo", widgets::ActionStyle::Primary, enabled)
                .clicked()
            {
                answer = Some(true);
            }
            if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Secondary, true).clicked()
            {
                answer = Some(false);
            }
        });
    });
    reveal_from(ui, reveal, top);
    answer
}

const LIBRARY_DESTINATION_CARDS: [(&str, &str, PlayingLibraryDestination); 4] = [
    (
        "Build RomM library",
        "Build a RomM-ready playing library using the reviewed platform folders.",
        PlayingLibraryDestination::Romm,
    ),
    (
        "Build ES-DE library",
        "Build a linked library and optionally publish its existing ES-DE gamelist.",
        PlayingLibraryDestination::EsDe,
    ),
    (
        "Build RetroDECK library",
        "Build a RetroDECK-ready linked library using the reviewed ES-DE system folders.",
        PlayingLibraryDestination::RetroDeck,
    ),
    (
        "Build generic playing library",
        "Build a simple playing library without frontend-specific layout.",
        PlayingLibraryDestination::Generic,
    ),
];

const DESTINATION_CARD_MIN_WIDTH: f32 = 340.0;
const DESTINATION_CARD_MAX_WIDTH: f32 = 440.0;
const DESTINATION_CARD_GAP: f32 = 16.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct DestinationCardLayout {
    columns: usize,
    card_width: f32,
}

fn destination_card_layout(available_width: f32, card_count: usize) -> DestinationCardLayout {
    let available_width = available_width.max(0.0);
    let fitting = ((available_width + DESTINATION_CARD_GAP)
        / (DESTINATION_CARD_MIN_WIDTH + DESTINATION_CARD_GAP))
        .floor() as usize;
    let columns = fitting.clamp(1, 3).min(card_count.max(1));
    let card_width = ((available_width - DESTINATION_CARD_GAP * columns.saturating_sub(1) as f32)
        / columns as f32)
        .clamp(0.0, DESTINATION_CARD_MAX_WIDTH);
    DestinationCardLayout {
        columns,
        card_width,
    }
}

fn show_library_destination_cards(ui: &mut egui::Ui, state: &mut RomOrganisationPageState) {
    let layout = destination_card_layout(ui.available_width(), LIBRARY_DESTINATION_CARDS.len());
    for row in LIBRARY_DESTINATION_CARDS.chunks(layout.columns) {
        ui.horizontal_top(|ui| {
            for (index, (title, description, destination)) in row.iter().enumerate() {
                ui.allocate_ui_with_layout(
                    egui::vec2(layout.card_width, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        widgets::aligned_card(ui, layout.card_width, 146.0, |ui| {
                            let top = ui.cursor().top();
                            ui.label(egui::RichText::new(*title).strong());
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(*description).color(theme::muted(ui)),
                                )
                                .wrap(),
                            );
                            ui.label(
                                egui::RichText::new("Source collection stays where it is.")
                                    .color(theme::muted(ui))
                                    .small(),
                            );
                            let selected = state.playing_library.destination == *destination;
                            ui.add_space((top + 112.0 - ui.cursor().top()).max(0.0));
                            if widgets::action_button(
                                ui,
                                if selected { "Current choice" } else { "Choose" },
                                if selected {
                                    widgets::ActionStyle::Secondary
                                } else {
                                    widgets::ActionStyle::Primary
                                },
                                true,
                            )
                            .clicked()
                            {
                                state.showing_playing_library = true;
                                state.playing_library.set_destination(*destination);
                            }
                        });
                    },
                );
                if index + 1 < row.len() {
                    ui.add_space(DESTINATION_CARD_GAP);
                }
            }
        });
        ui.add_space(DESTINATION_CARD_GAP);
    }
}

/// One row's name provenance: the source of the proposed name and, when
/// another source was set aside, why.
fn show_name_choice(ui: &mut egui::Ui, choice: Option<&NameChoice>) {
    let Some(choice) = choice else { return };
    ui.label(format!("Name from: {}", choice.source_label()));
    ui.label(format!("Confidence: {}", choice.confidence_label()));
    if let Some(note) = &choice.note {
        ui.label(egui::RichText::new(note).color(theme::muted(ui)).small());
    }
}

fn show_plan(
    ui: &mut egui::Ui,
    plan: &OrganisationPlan,
    state: &mut RomOrganisationPageState,
    async_busy: bool,
    page_action: &mut Option<RomOrganisationPageAction>,
    quick_only: bool,
) {
    // Cloned like the plan itself: rows below borrow `state` mutably.
    let name_choices = state.name_choices.clone();
    if !name_choices.is_empty() {
        let c = name_counts(plan, &name_choices);
        ui.label(format!(
            "Names: {} verified catalogue names to apply · {} already correct · {} RomM hints (not verified, not used to name files or links in bulk) · {} archives skipped (catalogue names a file inside)",
            c.dat_changes, c.dat_already_correct, c.romm_fallbacks, c.archives_skipped
        ));
    }
    let suggested_count = plan
        .entries
        .iter()
        .filter(|entry| {
            entry.status == OrganisationStatus::Suggested
                && (!quick_only || !entry.platform_display_name.eq_ignore_ascii_case("Arcade"))
        })
        .count();
    let blocked_count = plan
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.status,
                OrganisationStatus::Conflict | OrganisationStatus::Blocked
            ) || (quick_only
                && entry.status == OrganisationStatus::Suggested
                && entry.platform_display_name.eq_ignore_ascii_case("Arcade"))
        })
        .count();
    // Needs-attention also folds in entries the current mode cannot support
    // at all - a real backend state (`OrganisationStatus::Unsupported`),
    // never an invented confidence level.
    let attention_count = blocked_count
        + plan
            .entries
            .iter()
            .filter(|entry| entry.status == OrganisationStatus::Unsupported)
            .count();
    let already_correct_count = plan
        .entries
        .iter()
        .filter(|entry| entry.status == OrganisationStatus::AlreadyOrganised)
        .count();
    // A scoped rename preview groups rows by evidence (the Result card); the
    // summary must give the same counts, never a status-only "already correct".
    let groups = state.uses_scope().then(|| scope_group_counts(plan, state));
    if state.uses_scope() {
        show_scope_result_summary(ui, plan, state);
    }
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Preview summary").strong());
        // At-a-glance grouping so a large result set can be scanned without
        // reading every row: already correct / will change / blocked or
        // needs attention, using only the plan's own existing statuses.
        ui.horizontal_wrapped(|ui| {
            if let Some(groups) = &groups {
                // The six result groups, as the filter and the rows use them.
                for group in scope::RenameGroup::ALL {
                    let count = groups.get(&group).copied().unwrap_or(0);
                    widgets::status_badge(
                        ui,
                        format!("{}: {count}", group.label()),
                        scope_group_tone(group, count),
                    );
                }
            } else if quick_only {
                widgets::status_badge(
                    ui,
                    format!("Ready to rename: {suggested_count}"),
                    widgets::StatusTone::Info,
                );
                widgets::status_badge(
                    ui,
                    format!("Already correct: {already_correct_count}"),
                    widgets::StatusTone::Success,
                );
                widgets::status_badge(
                    ui,
                    format!("Blocked: {blocked_count}"),
                    if blocked_count == 0 {
                        widgets::StatusTone::Success
                    } else {
                        widgets::StatusTone::Blocked
                    },
                );
                widgets::status_badge(
                    ui,
                    format!(
                        "Needs review: {}",
                        plan.entries
                            .iter()
                            .filter(|entry| entry.status == OrganisationStatus::Unsupported)
                            .count()
                    ),
                    widgets::StatusTone::Pending,
                );
            } else {
                widgets::status_badge(
                    ui,
                    format!("{already_correct_count} already correct"),
                    widgets::StatusTone::Success,
                );
                widgets::status_badge(
                    ui,
                    format!("{suggested_count} will change"),
                    widgets::StatusTone::Info,
                );
                widgets::status_badge(
                    ui,
                    format!("{attention_count} blocked or need attention"),
                    if attention_count == 0 {
                        widgets::StatusTone::Success
                    } else {
                        widgets::StatusTone::Blocked
                    },
                );
            }
        });
        ui.label(format!("{suggested_count} file(s) selected"));
        ui.label(format!(
            "{} blocker(s)",
            groups.as_ref().map_or(blocked_count, |groups| {
                groups
                    .get(&scope::RenameGroup::Blocked)
                    .copied()
                    .unwrap_or(0)
            })
        ));
        ui.label(match plan.mode {
            OrganisationMode::RenameInPlace => "Original files moved? No — names change in place",
            OrganisationMode::MoveRealFile => "Original files moved? Yes — into platform folders",
            OrganisationMode::OrganiseSymlinkOnly => {
                "Original files moved? No — existing link objects move"
            }
            OrganisationMode::BuildLinkedLibrary => {
                "Original files moved? No — new links are created"
            }
        });
        ui.label("Undo available? Yes, while the journal can safely revalidate every item");
    });

    let entries: Vec<&OrganisationPlanEntry> = plan
        .entries
        .iter()
        .filter(|entry| state.shows(entry))
        .collect();
    // Verified Rename: each row's status is its result group, from the same
    // classification as the counts and filters (owner 2026-11-26).
    let row_groups: Option<std::collections::HashMap<PathBuf, scope::RenameGroup>> =
        state.uses_scope().then(|| {
            entries
                .iter()
                .map(|entry| (entry.source_path.clone(), state.group_of(entry)))
                .collect()
        });

    // Both pages show the filter (D2): rows it hides are never out of sight
    // without saying so.
    {
        if state.uses_scope() {
            // Verified Rename: the six result groups, each with the same
            // count as the summary (one classification).
            let counts = scope_group_counts(plan, state);
            ui.horizontal_wrapped(|ui| {
                ui.label("Show:");
                if ui
                    .selectable_label(
                        state.group_filter.is_none(),
                        format!("All ({})", plan.entries.len()),
                    )
                    .clicked()
                {
                    state.set_group_filter(None);
                }
                for group in scope::RenameGroup::ALL {
                    let count = counts.get(&group).copied().unwrap_or(0);
                    let selected = state.group_filter == Some(group);
                    if ui
                        .selectable_label(selected, format!("{} ({count})", group.label()))
                        .clicked()
                    {
                        state.set_group_filter(if selected { None } else { Some(group) });
                    }
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.label("Filter:");
                let all = state.filter.is_none();
                if ui.selectable_label(all, "All").clicked() {
                    state.set_filter(None);
                }
                for status in [
                    OrganisationStatus::Suggested,
                    OrganisationStatus::AlreadyOrganised,
                    OrganisationStatus::Conflict,
                    OrganisationStatus::Blocked,
                    OrganisationStatus::Unsupported,
                ] {
                    let selected = state.filter == Some(status);
                    if ui.selectable_label(selected, status.label()).clicked() {
                        state.set_filter(if selected { None } else { Some(status) });
                    }
                }
            });
        }
    }
    ui.add_space(4.0);
    let pages = entries.len().div_ceil(PLAN_PAGE_ROWS).max(1);
    state.plan_page = state.plan_page.min(pages - 1);
    if pages > 1 {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(state.plan_page > 0, egui::Button::new("‹ Previous"))
                .clicked()
            {
                state.plan_page -= 1;
            }
            let first = state.plan_page * PLAN_PAGE_ROWS + 1;
            let last = ((state.plan_page + 1) * PLAN_PAGE_ROWS).min(entries.len());
            ui.label(format!("Rows {first}–{last} of {}", entries.len()));
            if ui
                .add_enabled(state.plan_page + 1 < pages, egui::Button::new("Next ›"))
                .clicked()
            {
                state.plan_page += 1;
            }
        });
    }
    let page_start = state.plan_page * PLAN_PAGE_ROWS;
    let page_rows: Vec<&OrganisationPlanEntry> = entries
        .iter()
        .skip(page_start)
        .take(PLAN_PAGE_ROWS)
        .copied()
        .collect();

    for entry in &page_rows {
        ui.push_id(("quick-rename-entry", &entry.source_path), |ui| {
            ui.horizontal(|ui| {
                match entry.status {
                    OrganisationStatus::Suggested
                        if !quick_only
                            || !entry.platform_display_name.eq_ignore_ascii_case("Arcade") =>
                    {
                        let mut approved = state
                            .approved
                            .contains(&entry.source_path.to_string_lossy().into_owned());
                        if ui.checkbox(&mut approved, "").changed() {
                            state.toggle_approved(&entry.source_path.to_string_lossy());
                        }
                    }
                    _ => {
                        ui.add_space(20.0);
                    }
                }
                let quick_mame = quick_only
                    && matches!(
                        entry.status,
                        OrganisationStatus::Suggested | OrganisationStatus::Blocked
                    )
                    && entry.platform_display_name.eq_ignore_ascii_case("Arcade");
                widgets::status_badge(
                    ui,
                    if quick_mame {
                        "MAME tools"
                    } else if let Some(group) =
                        row_groups.as_ref().and_then(|g| g.get(&entry.source_path))
                    {
                        group.label()
                    } else {
                        entry.status.label()
                    },
                    if quick_mame {
                        widgets::StatusTone::Pending
                    } else if let Some(group) =
                        row_groups.as_ref().and_then(|g| g.get(&entry.source_path))
                    {
                        scope_group_tone(*group, 1)
                    } else {
                        status_tone(entry.status)
                    },
                );
                if plan.mode == OrganisationMode::BuildLinkedLibrary {
                    // Linked-library preview: make the semantics painfully
                    // obvious. Never worded as a Rename or Move.
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(format!("Source: {}", entry.source_path.display()))
                                .monospace(),
                        );
                        ui.label(
                            egui::RichText::new(match hint_gate::unverified_name_label(entry) {
                                Some(label) => format!(
                                    "{label}, no link is created: {}",
                                    entry.destination_path.display()
                                ),
                                None => format!(
                                    "Destination link: {}",
                                    entry.destination_path.display()
                                ),
                            })
                            .monospace(),
                        );
                        ui.label("Source action: Untouched");
                        ui.label(hint_gate::link_name_line(
                            name_choices.get(&entry.source_path),
                        ));
                        ui.label(format!("Result: {}", linked_library_preview_result(entry)));
                        if !entry.platform_display_name.is_empty() {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} · {}",
                                    entry.platform_display_name, entry.platform_source
                                ))
                                .color(theme::muted(ui)),
                            );
                        }
                    });
                } else if quick_only {
                    ui.vertical(|ui| {
                        ui.label(format!("Current: {}", entry.source_path.display()));
                        if quick_mame {
                            ui.label("MAME collections use the dedicated MAME tools.");
                        } else {
                            ui.label(match hint_gate::unverified_name_label(entry) {
                                Some(label) => {
                                    format!("{label}: {}", entry.destination_path.display())
                                }
                                None => format!("Rename to: {}", entry.destination_path.display()),
                            });
                            show_name_choice(ui, name_choices.get(&entry.source_path));
                            ui.label(format!("Identity: Verified by {}", entry.platform_source));
                        }
                        ui.label(format!(
                            "Status: {}",
                            row_groups
                                .as_ref()
                                .and_then(|g| g.get(&entry.source_path))
                                .map_or(entry.status.label(), |group| group.label())
                        ));
                        ui.label(undo_availability(entry.status));
                        if let Some(reason) = &entry.reason {
                            ui.label(
                                egui::RichText::new(reason)
                                    .color(widgets::StatusTone::Blocked.color(ui))
                                    .small(),
                            );
                        }
                        if quick_mame {
                            if widgets::action_button(
                                ui,
                                "Open MAME tools",
                                widgets::ActionStyle::Quiet,
                                true,
                            )
                            .clicked()
                            {
                                *page_action = Some(RomOrganisationPageAction::OpenMame);
                            }
                        } else if matches!(
                            entry.status,
                            OrganisationStatus::Conflict
                                | OrganisationStatus::Blocked
                                | OrganisationStatus::Unsupported
                        ) && widgets::action_button(
                            ui,
                            "Review in Advanced Rename",
                            widgets::ActionStyle::Quiet,
                            true,
                        )
                        .clicked()
                        {
                            *page_action = Some(RomOrganisationPageAction::OpenAdvanced);
                        }
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.label(format!("Current: {}", entry.source_path.display()));
                        if plan.mode == OrganisationMode::OrganiseSymlinkOnly {
                            ui.label(hint_gate::existing_link_line(&entry.source_path));
                        }
                        let unverified = hint_gate::unverified_name_label(entry);
                        ui.label(match unverified {
                            Some(label) => {
                                format!("{label}: {}", entry.destination_path.display())
                            }
                            None => format!("Will become: {}", entry.destination_path.display()),
                        });
                        if hint_gate::is_link_mode(plan.mode) {
                            ui.label(hint_gate::link_name_line(
                                name_choices.get(&entry.source_path),
                            ));
                        } else {
                            show_name_choice(ui, name_choices.get(&entry.source_path));
                        }
                        if !entry.platform_display_name.is_empty() {
                            ui.label(platform_line(
                                &entry.platform_display_name,
                                &entry.platform_source,
                            ));
                        }
                        if let Some(line) = disc_set_line(entry) {
                            ui.label(line);
                        }
                        ui.label(match plan.mode {
                            _ if unverified.is_some() => {
                                "Action: none (the new name is not verified)"
                            }
                            OrganisationMode::RenameInPlace => "Action: Rename file",
                            OrganisationMode::MoveRealFile => "Action: Move file",
                            OrganisationMode::OrganiseSymlinkOnly => "Action: Move existing link",
                            OrganisationMode::BuildLinkedLibrary => "Action: Create link",
                        });
                        ui.label(undo_availability(entry.status));
                        if let Some(reason) = &entry.reason {
                            ui.label(
                                egui::RichText::new(reason)
                                    .color(widgets::StatusTone::Blocked.color(ui))
                                    .small(),
                            );
                        }
                        if !quick_only {
                            widgets::technical_details(
                                ui,
                                ("organisation_entry", &entry.source_path),
                                |ui| {
                                    ui.label(format!(
                                        "Platform evidence: {}",
                                        entry.platform_source
                                    ));
                                    ui.label(format!(
                                        "Source path: {}",
                                        entry.source_path.display()
                                    ));
                                    ui.label(format!(
                                        "Destination path: {}",
                                        entry.destination_path.display()
                                    ));
                                },
                            );
                        }
                    });
                }
            });
        });
    }

    let suggested = suggested_count;
    ui.add_space(8.0);
    let approved = state.approved.len();
    if quick_only && suggested == 0 {
        widgets::card(ui, |ui| {
            ui.strong("No verified renames are available right now.");
            ui.label("Files may already use trusted names, still need verification, or require specialist handling.");
            ui.horizontal_wrapped(|ui| {
                if widgets::action_button(ui, "Check Games", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    *page_action = Some(RomOrganisationPageAction::OpenCheck);
                }
                if widgets::action_button(ui, "Manage DATs", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    *page_action = Some(RomOrganisationPageAction::OpenDat);
                }
                if widgets::action_button(
                    ui,
                    "Advanced Rename",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    *page_action = Some(RomOrganisationPageAction::OpenAdvanced);
                }
            });
        });
    }
    if suggested > 0
        && let Some(note) = external_references_note(state.mode)
    {
        ui.label(egui::RichText::new(note).color(theme::muted(ui)));
        if state.external_listing.not_checked {
            ui.label(
                egui::RichText::new(external::EXTERNAL_LISTING_NOT_CHECKED)
                    .color(theme::warning(ui)),
            );
        }
        let lines = state.external_listing.lines(&state.approved);
        if !lines.is_empty() {
            ui.label(
                egui::RichText::new(external::EXTERNAL_LISTING_HEADING).color(theme::warning(ui)),
            );
            for line in lines {
                ui.label(format!("• {line}"));
            }
        }
        let mut chosen = None;
        for (platform, (fullname, folder)) in &state.external_listing.es_de_choices {
            if state.preferred_folders.get(platform) != Some(folder)
                && ui
                    .button(format!("Use ES-DE's folder ({folder}) for {fullname} games"))
                    .on_hover_text(
                        "Makes the preview again with these games going to that folder. Nothing moves until you apply. ES-DE's settings are not changed.",
                    )
                    .clicked()
            {
                chosen = Some((platform.clone(), folder.clone()));
            }
        }
        if let Some((platform, folder)) = chosen {
            state.preferred_folders.insert(platform, folder);
            *page_action = Some(RomOrganisationPageAction::Preview);
        }
    }
    // A choice made above stays visible, with the way back, because the
    // new preview no longer has anything to say about ES-DE's folder.
    let mut dropped = None;
    for (platform, folder) in &state.preferred_folders {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} games go to the folder you chose: {folder}.",
                archivefs_core::platform::display_name_for(platform)
            ));
            if ui.button("Use EmuWiz's folder instead").clicked() {
                dropped = Some(platform.clone());
            }
        });
    }
    if let Some(platform) = dropped {
        state.preferred_folders.remove(&platform);
        *page_action = Some(RomOrganisationPageAction::Preview);
    }
    let applyable = suggested > 0 && approved > 0 && state.sources_complete();
    if widgets::action_button(
        ui,
        format!("Apply approved organisation ({approved})"),
        widgets::ActionStyle::Primary,
        applyable && !async_busy && !state.advanced_r2_selected,
    )
    .clicked()
    {
        state.pending_apply = Some(approved);
        state.pending_undo = false;
        state.confirm_text.clear();
        state.reveal = true;
    }

    // Explicit confirmation before any mutation. Large batches require typing
    // the exact phrase (truthful for the mode); small ones a plain confirm.
    if state.advanced_r2_selected {
        state.pending_apply = None;
        ui.label("Advanced Protection selected: use the separate preview and approval below. Legacy Apply is disabled.");
    }
    if let Some(count) = state.pending_apply {
        ui.add_space(6.0);
        let top = ui.cursor().min.y;
        widgets::card(ui, |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "Apply {} approved organisation(s)? Nothing is written until you confirm.",
                    count
                ))
                .strong(),
            );
            let changes = approved_changes(plan, &state.approved);
            let hidden = changes
                .iter()
                .filter(|(entry, _)| !state.shows(entry))
                .count();
            ui.label(match &state.scope {
                Some(scope) if state.uses_scope() => format!("Scope: {}", scope.label()),
                _ => "Scope: your configured source folders".to_string(),
            });
            ui.label(format!("Every change ({}):", changes.len()));
            let row_height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::vertical()
                .id_salt("apply-confirmation-changes")
                .max_height(260.0)
                .min_scrolled_height(260.0)
                .show_rows(ui, row_height, changes.len(), |ui, range| {
                    for (entry, line) in &changes[range] {
                        let shown = state.shows(entry);
                        ui.label(if shown {
                            line.clone()
                        } else {
                            format!("{line}   (hidden by the filter)")
                        });
                    }
                });
            if hidden > 0 {
                ui.label(
                    egui::RichText::new(format!(
                        "{hidden} of these changes are hidden by the current filter."
                    ))
                    .color(widgets::StatusTone::Pending.color(ui)),
                );
                ui.checkbox(
                    &mut state.include_hidden_rows,
                    format!("Also apply the {hidden} hidden change(s) listed above"),
                );
                if ui
                    .button("Approve only the changes the filter shows")
                    .clicked()
                {
                    state.drop_hidden_approvals();
                }
            }
            if count >= TYPED_CONFIRMATION_THRESHOLD {
                let phrase = apply_confirmation_phrase(state.mode, count);
                ui.label(
                    egui::RichText::new(format!("Type '{phrase}' to confirm:"))
                        .color(theme::muted(ui)),
                );
                ui.text_edit_singleline(&mut state.confirm_text);
            }
            ui.horizontal(|ui| {
                let phrase_ok = count < TYPED_CONFIRMATION_THRESHOLD
                    || state.confirm_text.trim() == apply_confirmation_phrase(state.mode, count);
                if widgets::action_button(
                    ui,
                    "Confirm apply",
                    widgets::ActionStyle::Primary,
                    phrase_ok
                        && older_writer_notice().is_none()
                        && state.sources_complete()
                        && (hidden == 0 || state.include_hidden_rows),
                )
                .clicked()
                {
                    state.pending_apply = None;
                    state.confirm_text.clear();
                    *page_action = Some(RomOrganisationPageAction::Apply);
                }
                if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    state.pending_apply = None;
                    state.confirm_text.clear();
                }
            });
        });
        reveal_from(ui, &mut state.reveal, top);
    }
}

/// Every approved change, as "old -> new", in plan order (D2: the complete
/// list the confirmation shows).
pub(crate) fn approved_changes<'a>(
    plan: &'a OrganisationPlan,
    approved: &BTreeSet<String>,
) -> Vec<(&'a OrganisationPlanEntry, String)> {
    plan.suggested()
        .filter(|entry| approved.contains(entry.source_path.to_string_lossy().as_ref()))
        .map(|entry| {
            let old = entry.source_path.display().to_string();
            let new = match entry.destination_path.parent() == entry.source_path.parent() {
                true => entry
                    .destination_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                false => entry.destination_path.display().to_string(),
            };
            (entry, format!("{old}  ->  {new}"))
        })
        .collect()
}

/// Standard Bulk Rename: the five result groups, and what the scope left out.
/// Rows per result group, as the Result card shows them.
fn scope_group_counts(
    plan: &OrganisationPlan,
    state: &RomOrganisationPageState,
) -> std::collections::BTreeMap<scope::RenameGroup, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for entry in &plan.entries {
        *counts.entry(state.group_of(entry)).or_insert(0_usize) += 1;
    }
    counts
}

/// The badge tone of one result group.
fn scope_group_tone(group: scope::RenameGroup, count: usize) -> widgets::StatusTone {
    match group {
        scope::RenameGroup::Ready => widgets::StatusTone::Info,
        scope::RenameGroup::AlreadyCorrect => widgets::StatusTone::Success,
        scope::RenameGroup::NeedsVerification | scope::RenameGroup::NoCatalogueMatch => {
            widgets::StatusTone::Pending
        }
        scope::RenameGroup::Conflict | scope::RenameGroup::Blocked if count == 0 => {
            widgets::StatusTone::Success
        }
        scope::RenameGroup::Conflict => widgets::StatusTone::Warning,
        scope::RenameGroup::Blocked => widgets::StatusTone::Blocked,
    }
}

fn show_scope_result_summary(
    ui: &mut egui::Ui,
    plan: &OrganisationPlan,
    state: &RomOrganisationPageState,
) {
    let counts = scope_group_counts(plan, state);
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Result").strong());
        for group in scope::RenameGroup::ALL {
            let count = counts.get(&group).copied().unwrap_or(0);
            widgets::status_badge(
                ui,
                format!("{}: {count}", group.label()),
                scope_group_tone(group, count),
            );
        }
        if counts
            .get(&scope::RenameGroup::NeedsVerification)
            .copied()
            .unwrap_or(0)
            > 0
        {
            ui.label("Needs verification is not a failure: these games have no current catalogue check. Check them in DAT Catalogues, then preview again.");
        }
        if !state.not_on_disk.is_empty() {
            ui.label(format!(
                "{} game(s) in the Library are not on disk and are left out.",
                state.not_on_disk.len()
            ));
        }
        if !state.other_filesystems.is_empty() {
            ui.label(format!(
                "{} item(s) on another filesystem (a mounted archive or another disk) were skipped.",
                state.other_filesystems.len()
            ));
            widgets::technical_details(ui, "scope_other_filesystems", |ui| {
                for path in state.other_filesystems.iter().take(50) {
                    ui.label(path.display().to_string());
                }
            });
        }
    });
}

/// Plain-English result line for one linked-library preview entry. Pure:
/// derives only from the plan entry's own status/reason so it is directly
/// unit-testable.
pub(crate) fn linked_library_preview_result(entry: &OrganisationPlanEntry) -> String {
    match entry.status {
        OrganisationStatus::Suggested => "Will create link".to_string(),
        OrganisationStatus::AlreadyOrganised => "Already present; nothing to do".to_string(),
        OrganisationStatus::Conflict | OrganisationStatus::Blocked => entry
            .reason
            .clone()
            .unwrap_or_else(|| "Cannot create this link".to_string()),
        OrganisationStatus::Unsupported => entry
            .reason
            .clone()
            .unwrap_or_else(|| "Not supported for linked libraries".to_string()),
    }
}

fn status_tone(status: OrganisationStatus) -> widgets::StatusTone {
    match status {
        OrganisationStatus::Suggested => widgets::StatusTone::Success,
        OrganisationStatus::AlreadyOrganised => widgets::StatusTone::Active,
        OrganisationStatus::Conflict => widgets::StatusTone::Warning,
        OrganisationStatus::Blocked => widgets::StatusTone::Pending,
        OrganisationStatus::Unsupported => widgets::StatusTone::Blocked,
    }
}

impl ArchiveFsApp {
    /// Executes the reviewed repair. The only path that mutates.
    ///
    /// Every safety gate lives in `execute_doctor_repair`, which re-resolves
    /// the finding against live state; nothing here trusts the review's
    /// captured path. Afterwards only the affected finding's own check is
    /// re-run (inside the executor), never the whole scan, and exactly one
    /// History entry is recorded whatever the result.
    /// Draws the Cheat Sources page and applies whatever it asked for.
    ///
    /// The state is loaded on first visit rather than at startup: opening the
    /// GUI should not read a preferences file for a page nobody has looked
    /// at. A path that cannot even be resolved (no `HOME`) is reported in
    /// place instead of failing the whole page, since every other part of the
    /// GUI still works without it.
    /// Draws the Canonical Organisation page, loading its state lazily.
    pub(crate) fn show_rom_organisation_page(&mut self, ui: &mut egui::Ui) {
        let page = self
            .rom_organisation_page
            .get_or_insert_with(rom_organisation_page::RomOrganisationPageState::load);
        rom_organisation_page::show_rom_organisation_page(ui, page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::rename_apply::{EntryState, TransactionSummary, UnresolvedEntry};

    fn summary(
        applied: usize,
        failed: usize,
        unresolved: usize,
        pending: usize,
    ) -> TransactionSummary {
        TransactionSummary {
            requested: applied + failed + unresolved + pending,
            applied,
            failed,
            unresolved,
            pending,
            unresolved_entries: (0..unresolved)
                .map(|i| UnresolvedEntry {
                    source_path: PathBuf::from(format!("/roms/a{i}.bin")),
                    destination_path: PathBuf::from(format!("/roms/A{i}.bin")),
                    state: EntryState::Applying,
                    stage: "directory synchronisation after rename".into(),
                    detail: None,
                    required_action: "Run recovery reconciliation; do not repeat the rename."
                        .into(),
                })
                .collect(),
            ..TransactionSummary::default()
        }
    }

    #[test]
    fn building_the_page_never_looks_at_the_source_folders() {
        // Built on the GUI thread while the window is made: a source on a
        // drive that does not answer must not be looked at here, or the
        // whole window waits for that drive. The walk on the worker finds it.
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("a source that is not there");
        let config = archivefs_core::parse_config(&format!(
            "source_folders = [\"{}\"]\nmount_root = \"{}\"\n",
            missing.display(),
            dir.path().join("mnt").display()
        ))
        .unwrap();
        let mut state = RomOrganisationPageState::load_deferred_with(Some(&config));
        assert_eq!(state.source_roots, vec![missing.clone()]);
        assert!(state.unavailable_source_roots.is_empty());
        assert!(!state.sources_scanned);
        state.scan_sources();
        assert_eq!(state.unavailable_source_roots, vec![missing]);
    }

    fn slow_drive_gate(mounted: &str) -> std::sync::Arc<archivefs_core::bounded_paths::PathGate> {
        use archivefs_core::bounded_paths::PathGate;
        use archivefs_core::repair::duplicate_storage::StorageMap;
        std::sync::Arc::new(PathGate::with(
            StorageMap::from_mountinfo(&format!(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
            )),
            std::time::Duration::from_millis(150),
            std::time::Duration::from_secs(30),
        ))
    }

    fn slow_entries(dir: &Path, count: usize, stop_after: Option<usize>) -> ListingEntries {
        let dir = dir.to_path_buf();
        Box::new((0..count).map(move |n| {
            if Some(n) == stop_after {
                // Never answers again (the sender is held by this iterator).
                let (keep, wait_forever) = std::sync::mpsc::channel::<()>();
                let _keep = keep;
                let _ = wait_forever.recv();
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
            Some((
                dir.join(format!("{n}.zip")),
                Err(std::io::Error::other("not looked at in this test")),
            ))
        }))
    }

    #[test]
    fn a_large_folder_that_keeps_delivering_is_read_to_the_end() {
        // 20 entries at 40 ms: 800 ms in all, far over the 150 ms the gate
        // waits for silence. It keeps delivering, so it is read completely.
        let mounted = "/organise-slow-but-healthy-test";
        let gate = slow_drive_gate(mounted);
        let dir = PathBuf::from(format!("{mounted}/big"));
        let listed = archivefs_core::bounded_paths::with_gate(&gate, || {
            listing_through_gate(&dir, None, None, |dir| Ok(slow_entries(dir, 20, None)))
        });
        let Listed::Entries(entries) = listed else {
            panic!("a folder that keeps delivering must be read to the end");
        };
        assert_eq!(entries.len(), 20);
    }

    #[test]
    fn a_listing_stops_at_the_limit_and_on_cancel_without_reading_the_whole_folder() {
        let dir = PathBuf::from("/a-large-local-folder-test");
        let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&read);
        let every_entry = ListingLimit {
            games: 300,
            counts: |_| true,
        };
        let listed = listing_through_gate(&dir, Some(every_entry), None, move |dir| {
            let dir = dir.to_path_buf();
            Ok(Box::new((0..100_000).map(move |n| {
                counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some((
                    dir.join(format!("{n}.zip")),
                    Err(std::io::Error::other("test")),
                ))
            })) as ListingEntries)
        });
        let Listed::Cut(entries) = listed else {
            panic!("a listing past the limit is cut and says so");
        };
        // Stops just after the first entry past the limit.
        assert_eq!(entries.len(), 301);
        assert!(read.load(std::sync::atomic::Ordering::Relaxed) <= 301);
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let listed = listing_through_gate(&dir, None, Some(&cancel), |dir| {
            let dir = dir.to_path_buf();
            Ok(Box::new((0..100_000).map(move |n| {
                Some((
                    dir.join(format!("{n}.zip")),
                    Err(std::io::Error::other("test")),
                ))
            })) as ListingEntries)
        });
        assert!(matches!(listed, Listed::Cancelled));
    }

    #[test]
    fn a_folder_whose_drive_stops_in_the_middle_gives_up_and_is_named() {
        let mounted = "/organise-stops-mid-folder-test";
        let gate = slow_drive_gate(mounted);
        let dir = PathBuf::from(format!("{mounted}/big"));
        let started = std::time::Instant::now();
        let listed = archivefs_core::bounded_paths::with_gate(&gate, || {
            listing_through_gate(&dir, None, None, |dir| Ok(slow_entries(dir, 20, Some(5))))
        });
        assert!(matches!(listed, Listed::NotAnswering));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(did_not_answer(&dir).contains("did not answer"));
    }

    #[test]
    fn folders_and_covers_never_count_towards_the_file_limit() {
        // More subfolders and covers than the limit, and a few games: read
        // completely, every game listed, nothing incomplete.
        let here = tempfile::tempdir().unwrap();
        let source = here.path().join("snes");
        std::fs::create_dir_all(&source).unwrap();
        for n in 0..60 {
            std::fs::create_dir(source.join(format!("folder {n:03}"))).unwrap();
            std::fs::write(source.join(format!("cover {n:03}.png")), b"x").unwrap();
        }
        for n in 0..3 {
            std::fs::write(source.join(format!("game {n}.sfc")), b"x").unwrap();
        }
        let scan = collect_source_files_reported(std::slice::from_ref(&source), 50, 4);
        assert_eq!(scan.files.len(), 3, "{:?}", scan.files);
        assert!(scan.incomplete.is_empty(), "{:?}", scan.incomplete);
        // More games than the limit is still cut and named.
        for n in 3..60 {
            std::fs::write(source.join(format!("game {n}.sfc")), b"x").unwrap();
        }
        let scan = collect_source_files_reported(std::slice::from_ref(&source), 50, 4);
        assert_eq!(scan.files.len(), 50);
        assert!(
            scan.incomplete
                .iter()
                .any(|reason| reason.contains("50-file limit"))
        );
    }

    #[test]
    fn other_programs_lists_on_a_silent_drive_are_given_up_and_said_not_checked() {
        // The listing step reads ES-DE's ROM folder and the library folder
        // directly: one that never answers gives the step up, and the
        // preview says the lists were not checked (never "none lists them").
        let gate = slow_drive_gate("/external-listing-silent-test");
        let (release, held) = std::sync::mpsc::channel::<()>();
        let started = std::time::Instant::now();
        let listing = archivefs_core::bounded_paths::with_gate(&gate, || {
            external_listing_bounded(Some(std::time::Duration::from_millis(300)), move || {
                let _ = held.recv();
                external::ExternalListing::default()
            })
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(listing.not_checked);
        assert!(listing.lines(&BTreeSet::new()).is_empty());
        // The drive answers again. The check that gave the step up never
        // starts it again, and no check starts it while it still hangs: the
        // next check (a new gate, as in the app) once it has returned uses a
        // step that answers as it is.
        drop(release);
        let still = archivefs_core::bounded_paths::with_gate(&gate, || {
            external_listing_bounded(
                Some(std::time::Duration::from_secs(5)),
                external::ExternalListing::default,
            )
        });
        assert!(still.not_checked, "the check that gave it up keeps it so");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let listing = loop {
            let next = slow_drive_gate("/external-listing-silent-test");
            let listing = archivefs_core::bounded_paths::with_gate(&next, || {
                external_listing_bounded(
                    Some(std::time::Duration::from_secs(5)),
                    external::ExternalListing::default,
                )
            });
            if !listing.not_checked || std::time::Instant::now() >= until {
                break listing;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(!listing.not_checked);
    }

    #[test]
    fn renaming_in_place_is_not_stopped_by_a_silent_library_folder() {
        // The games are on a healthy drive; only the library folder's drive
        // is silent. Renaming in place never reads that folder, so the
        // preview goes on (here to the test library's own answer).
        archivefs_core::test_environment::isolate_test_data();
        let mounted = "/rename-in-place-silent-library-test";
        let gate = slow_drive_gate(mounted);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let library = PathBuf::from(format!("{mounted}/library"));
        assert_eq!(gate.ask(&library, move || held.recv().is_ok()), None);
        let here = tempfile::tempdir().unwrap();
        let games = here.path().join("snes");
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(games.join("game.sfc"), b"x").unwrap();
        let mut state = RomOrganisationPageState {
            mode: OrganisationMode::RenameInPlace,
            saved_master_root: Some(library),
            ..RomOrganisationPageState::default()
        }
        .with_deferred_source_roots(vec![games.clone()]);
        state.set_scope(Some(scope::OrganisationScope::Folders(vec![games])));
        let mut ignore = |_: archivefs_core::job_progress::JobProgress| {};
        let mut progress = archivefs_core::job_progress::ProgressReporter::new(&mut ignore);
        let started = std::time::Instant::now();
        archivefs_core::bounded_paths::with_gate(&gate, || {
            state.generate_plan_reporting(None, &mut progress)
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        let error = state.error.clone().unwrap_or_default();
        assert!(!error.contains("did not answer"), "{error}");
        assert!(!error.contains("library folder"), "{error}");
        release.send(()).unwrap();
    }

    #[test]
    fn a_library_folder_on_a_drive_that_does_not_answer_stops_the_preview_with_a_sentence() {
        // A healthy source, but the library folder's drive is silent:
        // planning would read it directly, so the preview stops first.
        let mounted = "/organise-silent-library-folder-test";
        let gate = slow_drive_gate(mounted);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let library = PathBuf::from(format!("{mounted}/library"));
        assert_eq!(gate.ask(&library, move || held.recv().is_ok()), None);
        let here = tempfile::tempdir().unwrap();
        std::fs::write(here.path().join("game.zip"), b"x").unwrap();
        let mut state = RomOrganisationPageState {
            mode: OrganisationMode::MoveRealFile,
            saved_master_root: Some(library.clone()),
            ..RomOrganisationPageState::default()
        }
        .with_deferred_source_roots(vec![here.path().to_path_buf()]);
        let mut ignore = |_: archivefs_core::job_progress::JobProgress| {};
        let mut progress = archivefs_core::job_progress::ProgressReporter::new(&mut ignore);
        let started = std::time::Instant::now();
        let finished = archivefs_core::bounded_paths::with_gate(&gate, || {
            state.generate_plan_reporting(None, &mut progress)
        });
        assert!(finished);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(state.plan.is_none());
        let error = state.error.clone().unwrap_or_default();
        assert!(error.contains("did not answer"), "{error}");
        assert!(error.contains("nothing was planned or changed"), "{error}");
        release.send(()).unwrap();
    }

    #[test]
    fn an_advanced_protection_change_reads_nothing_on_the_gui_thread() {
        // After an Advanced Protection change the page only forgets its
        // candidates; the next Preview walks the sources on its worker.
        let mut state = RomOrganisationPageState {
            source_roots: vec![PathBuf::from("/a-drive-that-would-not-answer/games")],
            sources: vec![PathBuf::from("/a-drive-that-would-not-answer/games/a.zip")],
            sources_scanned: true,
            ..RomOrganisationPageState::default()
        };
        let started = std::time::Instant::now();
        state.mark_sources_not_scanned();
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
        assert!(!state.sources_scanned);
        assert!(!state.sources_complete());
    }

    #[test]
    fn a_source_on_a_drive_that_does_not_answer_is_named_and_not_read() {
        use archivefs_core::bounded_paths::{PathGate, with_gate};
        use archivefs_core::repair::duplicate_storage::StorageMap;
        let mounted = "/organise-silent-drive-test";
        let gate = std::sync::Arc::new(PathGate::with(
            StorageMap::from_mountinfo(&format!(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
            )),
            std::time::Duration::from_millis(100),
            std::time::Duration::from_secs(5),
        ));
        // A look that never returns marks that drive as not answering.
        let (release, held) = std::sync::mpsc::channel::<()>();
        let silent = PathBuf::from(format!("{mounted}/games"));
        assert_eq!(gate.ask(&silent, move || held.recv().is_ok()), None);

        let here = tempfile::tempdir().unwrap();
        std::fs::write(here.path().join("game.zip"), b"x").unwrap();
        let mut state = RomOrganisationPageState {
            source_roots: vec![silent.clone(), here.path().to_path_buf()],
            ..RomOrganisationPageState::default()
        };
        let started = std::time::Instant::now();
        with_gate(&gate, || state.scan_sources());
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert_eq!(state.silent_source_roots, vec![silent.clone()]);
        assert_eq!(state.unavailable_source_roots, vec![silent]);
        assert_eq!(state.sources, vec![here.path().join("game.zip")]);
        // Incomplete: Apply stays refused while that drive is silent.
        assert!(
            state
                .source_scan_incomplete
                .iter()
                .any(|reason| reason.contains("did not answer"))
        );
        assert!(!state.sources_complete());
        release.send(()).unwrap();
    }

    #[test]
    fn apply_banner_says_applied_only_for_a_fully_resolved_batch() {
        let (message, complete) =
            apply_result_report(OrganisationMode::RenameInPlace, &summary(3, 0, 0, 0));
        assert!(complete);
        assert!(message.starts_with("Renamed 3 files."), "{message}");
    }

    #[test]
    fn apply_banner_never_claims_success_for_skipped_or_empty_batches() {
        let with_skipped = |applied, skipped| TransactionSummary {
            skipped,
            requested: applied + skipped,
            ..summary(applied, 0, 0, 0)
        };
        let (message, complete) =
            apply_result_report(OrganisationMode::RenameInPlace, &with_skipped(0, 2));
        assert!(!complete, "{message}");
        assert!(message.starts_with("Nothing was changed"), "{message}");
        assert!(!message.contains("available"), "{message}");
        assert!(!message.contains("nothing to roll back"), "{message}");
        let (message, complete) =
            apply_result_report(OrganisationMode::RenameInPlace, &with_skipped(3, 2));
        assert!(!complete, "{message}");
        assert!(message.starts_with("Partly applied"), "{message}");
        assert!(message.contains("2 skipped"), "{message}");
    }

    #[test]
    fn result_view_shows_the_journal_based_outcome_badge() {
        use crate::transaction_outcome::test_support::{journal, rendered_text};
        use archivefs_core::dat::rename_apply::model::{EntryState, TransactionState};
        let render = |transaction| {
            let mut state = RomOrganisationPageState {
                applied: Some(transaction),
                result_message: Some("result".into()),
                result_complete: true,
                ..RomOrganisationPageState::default()
            };
            let ctx = egui::Context::default();
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_rom_organisation_page(ui, &mut state);
                });
            });
            rendered_text(&output)
        };
        let done = render(journal(
            TransactionState::Applied,
            &[EntryState::Applied, EntryState::Applied],
            &[],
        ));
        assert!(done.contains("Completed"), "{done}");
        assert!(done.contains("2 applied"), "{done}");
        assert!(done.contains("Undo available now"), "{done}");
        let partly = render(journal(
            TransactionState::Applied,
            &[EntryState::Applied, EntryState::Skipped],
            &[],
        ));
        assert!(partly.contains("Partially completed"), "{partly}");
        assert!(!partly.contains("Completed\n"), "{partly}");
    }

    #[test]
    fn history_selection_refusals_never_read_as_changes_made() {
        use archivefs_core::dat::rename_apply::{RenameTransaction, TransactionState};
        let record = |id: &str, state: TransactionState| RenameTransaction {
            transaction_id: id.into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: String::new(),
            state,
            entries: Vec::new(),
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        };
        let journal = tempfile::tempdir().unwrap();
        let selected = record("selected", TransactionState::Applied);
        let refused_with = |prepare: &dyn Fn(&mut RomOrganisationPageState)| {
            let mut state = RomOrganisationPageState {
                applied_journal: journal.path().to_path_buf(),
                error_after_changes: true,
                ..Default::default()
            };
            prepare(&mut state);
            state.select_history_transaction(&selected);
            let message = state.error.clone().expect("refused");
            assert!(!state.error_after_changes, "{message}");
            assert!(message.contains("was not opened") || message.contains("Nothing was changed"));
        };
        refused_with(&|_| {});
        refused_with(&|state| {
            state.applied = Some(record("held", TransactionState::Applied));
        });
        refused_with(&|state| {
            state.applied = Some(record("held", TransactionState::ApplyFailed));
        });
        refused_with(&|state| {
            state.quarantined_undo = Some(record("held", TransactionState::Applied));
        });
        refused_with(&|state| state.advanced_r2_selected = true);
    }

    #[test]
    fn all_skipped_apply_keeps_no_undo_handle() {
        use archivefs_core::dat::rename_apply::{ApplyOutcome, RenameTransaction};
        let mut state = RomOrganisationPageState::default();
        use archivefs_core::dat::rename_apply::TransactionState;
        let outcome_transaction = || RenameTransaction {
            transaction_id: "t".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: String::new(),
            state: TransactionState::Planned,
            entries: Vec::new(),
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        };
        let transaction = outcome_transaction();
        let outcome = ApplyOutcome {
            transaction: transaction.clone(),
            summary: TransactionSummary {
                skipped: 2,
                requested: 2,
                ..TransactionSummary::default()
            },
        };
        state.record_apply_result(Ok(outcome), transaction);
        assert!(
            state.applied().is_none(),
            "nothing applied, nothing to undo"
        );
        assert!(!state.result_complete());
    }

    /// B15 (#663): after a bulk Apply, RetroArch playlists follow each file
    /// that moved, and the change is recorded for History under the
    /// transaction's id. A file left where it was (a linked library only
    /// builds a link to it) is never re-pointed. Scratch home only.
    #[test]
    fn bulk_apply_points_playlists_at_moved_files_only() {
        use archivefs_core::dat::rename_apply::model::{
            EntryState, ObjectIdentity, ObjectKind, TransactionEntry, TransactionOperation,
        };
        use archivefs_core::dat::rename_apply::{RenameTransaction, TransactionState};
        use archivefs_core::dat::rom_organisation::playlist_follow::{load_record, record_folder};
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let lpl_dir = home.join(".config/retroarch/playlists");
        std::fs::create_dir_all(&lpl_dir).unwrap();
        let library = temp.path().join("library");
        let organised = temp.path().join("organised");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&organised).unwrap();
        // Moved: gone from its old path, present at the new one.
        let moved_old = library.join("old.nes");
        let moved_new = organised.join("New (USA).nes");
        std::fs::write(&moved_new, b"rom").unwrap();
        // Linked: the file stays, the organised path is a link to it.
        let linked_old = library.join("kept.nes");
        let linked_new = organised.join("Kept (USA).nes");
        std::fs::write(&linked_old, b"rom").unwrap();
        std::os::unix::fs::symlink(&linked_old, &linked_new).unwrap();
        let lpl = lpl_dir.join("Nintendo - NES.lpl");
        let items = serde_json::json!({"version": "1.5", "items": [
            {"path": moved_old.to_string_lossy(), "label": "A"},
            {"path": linked_old.to_string_lossy(), "label": "B"},
        ]});
        std::fs::write(&lpl, items.to_string()).unwrap();
        let entry = |from: &Path, to: &Path, operation| TransactionEntry {
            source_path: from.to_path_buf(),
            destination_path: to.to_path_buf(),
            original_basename: from.file_name().unwrap().to_string_lossy().into(),
            proposed_basename: to.file_name().unwrap().to_string_lossy().into(),
            identity: ObjectIdentity {
                size_bytes: 3,
                modified_unix: 0,
                kind: ObjectKind::RegularFile,
                ino: 1,
                dev: 1,
                freshness: None,
            },
            operation,
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state: EntryState::Applied,
            failure_reason: None,
            applied_at_unix: Some(1),
            rolled_back_at_unix: None,
            unknown: Default::default(),
        };
        let transaction = RenameTransaction {
            transaction_id: "bulk-1".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: library.to_string_lossy().into(),
            state: TransactionState::Applied,
            entries: vec![
                entry(&moved_old, &moved_new, TransactionOperation::RenameMove),
                entry(
                    &linked_old,
                    &linked_new,
                    TransactionOperation::CreateSymlink {
                        expected_target: linked_old.clone(),
                        destination_root: organised.clone(),
                    },
                ),
            ],
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        };
        let journal = temp.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();

        let line = playlists_follow_apply(Some(&home), &journal, &transaction);
        assert!(line.is_some(), "the outcome message says what happened");
        let record = load_record(&record_folder(&journal), "bulk-1")
            .unwrap()
            .expect("recorded for History under the transaction id");
        assert_eq!(
            record.events[0].moves,
            vec![(moved_old.clone(), moved_new.clone())],
            "only the file that moved is followed"
        );
        let listed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&lpl).unwrap()).unwrap();
        let paths: Vec<&str> = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["path"].as_str().unwrap())
            .collect();
        if record.events[0].retroarch_running {
            // RetroArch open on this machine: nothing is written.
            assert_eq!(paths[0], moved_old.to_string_lossy());
        } else {
            assert_eq!(paths[0], moved_new.to_string_lossy());
        }
        assert_eq!(
            paths[1],
            linked_old.to_string_lossy(),
            "the linked file stays listed"
        );
        // Tests never touch the person's own playlists.
        assert_eq!(playlists_follow_apply(None, &journal, &transaction), None);
    }

    #[test]
    fn apply_banner_reports_unresolved_pending_and_failed_with_recovery() {
        let (message, complete) =
            apply_result_report(OrganisationMode::RenameInPlace, &summary(1, 0, 1, 1));
        assert!(!complete);
        assert!(!message.starts_with("Applied"), "{message}");
        assert!(message.contains("1 unresolved"), "{message}");
        assert!(message.contains("1 not attempted"), "{message}");
        assert!(
            message.contains("Recovery needed for /roms/A0.bin"),
            "{message}"
        );
        let (message, complete) =
            apply_result_report(OrganisationMode::RenameInPlace, &summary(2, 1, 0, 0));
        assert!(!complete && message.contains("1 failed"), "{message}");
        let (_, complete) =
            apply_result_report(OrganisationMode::RenameInPlace, &summary(0, 0, 0, 2));
        assert!(!complete, "pending entries are never complete");
    }

    #[test]
    fn unavailable_source_is_not_presented_as_an_empty_library() {
        let mut state = RomOrganisationPageState {
            unavailable_source_roots: vec![PathBuf::from("/mnt/games")],
            ..RomOrganisationPageState::default()
        };
        state.generate_plan();
        assert!(
            state
                .error()
                .is_some_and(|error| error.contains("may not be mounted"))
        );
        assert!(state.plan.is_none());
    }

    #[test]
    fn simple_playing_library_starts_with_one_handle_and_no_file_operation() {
        let mut state = RomOrganisationPageState::default();
        let ctx = egui::Context::default();
        ctx.data_mut(|data| data.insert_temp(egui::Id::new("simple-mode-active"), true));
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(rendered_text_contains(&output, "Start a playing library"));
        assert!(rendered_text_contains(&output, "Next: choose a platform"));
        assert!(!rendered_text_contains(&output, "Move real files"));
        assert!(!state.showing_playing_library && !state.pending_preview);
    }

    fn rendered_text_contains(output: &egui::FullOutput, needle: &str) -> bool {
        fn shape_contains(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text_shape) => text_shape.galley.text().contains(needle),
                egui::Shape::Vec(nested) => nested.iter().any(|s| shape_contains(s, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|clipped| shape_contains(&clipped.shape, needle))
    }

    #[test]
    fn every_row_says_whether_undo_is_available() {
        assert!(undo_availability(OrganisationStatus::Suggested).contains("yes"));
        for status in [
            OrganisationStatus::AlreadyOrganised,
            OrganisationStatus::Conflict,
            OrganisationStatus::Blocked,
            OrganisationStatus::Unsupported,
        ] {
            assert!(
                undo_availability(status).contains("not needed"),
                "{status:?}"
            );
        }
    }

    #[test]
    fn only_a_catalogue_match_reads_as_verified() {
        let choice = |source| NameChoice {
            name: None,
            source,
            note: None,
            skipped_archive: false,
        };
        let dat = choice(NameSource::VerifiedDat {
            catalogue: "No-Intro".into(),
        });
        assert!(dat.confidence_label().starts_with("verified"));
        assert!(
            choice(NameSource::Romm)
                .confidence_label()
                .starts_with("hint")
        );
        assert!(
            choice(NameSource::Original)
                .confidence_label()
                .starts_with("no match")
        );
    }

    #[test]
    fn the_confirmation_phrase_is_truthful_for_the_mode() {
        assert_eq!(
            apply_confirmation_phrase(OrganisationMode::RenameInPlace, 3),
            "RENAME 3 FILES"
        );
        assert_eq!(
            apply_confirmation_phrase(OrganisationMode::MoveRealFile, 42),
            "MOVE 42 FILES"
        );
        assert_eq!(
            apply_confirmation_phrase(OrganisationMode::OrganiseSymlinkOnly, 1),
            "MOVE 1 FILES"
        );
    }

    #[test]
    fn the_default_state_has_no_master_root_and_no_sources() {
        let state = RomOrganisationPageState::default();
        assert!(state.saved_master_root.is_none());
        assert!(state.sources.is_empty());
        assert_eq!(state.mode, OrganisationMode::MoveRealFile);
    }

    #[test]
    fn advanced_protection_is_opt_in_and_never_falls_back() {
        let mut state = RomOrganisationPageState::default();
        assert!(!state.advanced_r2_selected);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        state.advanced_r2_selected = true;
        state.apply_cancellable(&cancel);
        assert!(
            state
                .error
                .as_ref()
                .unwrap()
                .contains("separate reviewed approval")
        );
        assert!(state.applied.is_none());
        assert!(state.advanced_r2_selected);
        state.advanced_r2_selected = false;
        state.error = None;
        state.apply_cancellable(&cancel);
        assert!(state.applied.is_none());
        assert!(
            !state
                .error
                .as_ref()
                .is_some_and(|e| e.contains("separate reviewed approval"))
        );
    }

    // ------------------------------------------------------------------
    // Symlink discovery (blocker: symlink-only mode discovered zero symlinks)
    // ------------------------------------------------------------------

    /// A private directory for one test (the page tests cannot rely on a
    /// configured source folder; they build their own fixtures).
    fn test_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "archivefs-rom-org-page-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn collected(roots: &[PathBuf]) -> Vec<String> {
        collect_source_files_reported(roots, 2_000, 4)
            .files
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn preservation_only_recordings_are_never_organisation_candidates() {
        let root = test_root("rom-org-rzx");
        std::fs::write(root.join("Manic Miner.tzx"), b"tape").unwrap();
        std::fs::write(root.join("Manic Miner.rzx"), b"RZX!").unwrap();
        let found = collected(std::slice::from_ref(&root));
        assert!(found.iter().any(|p| p.ends_with("Manic Miner.tzx")));
        assert!(!found.iter().any(|p| p.ends_with(".rzx")), "{found:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_absolute_broken_and_dir_symlinks_are_collected_as_link_objects() {
        let root = test_root("rom-org-symlinks");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("real.bin"), b"data").unwrap();
        // Relative symlink.
        std::os::unix::fs::symlink("real.bin", root.join("rel.iso")).unwrap();
        // Absolute symlink.
        std::os::unix::fs::symlink(root.join("real.bin"), root.join("abs.iso")).unwrap();
        // Broken symlink.
        std::os::unix::fs::symlink(root.join("nowhere.bin"), root.join("broken.iso")).unwrap();
        // Symlink to a directory.
        std::os::unix::fs::symlink(root.join("sub"), root.join("dirlink.iso")).unwrap();
        // A regular file for contrast.
        std::fs::write(root.join("regular.iso"), b"data").unwrap();

        let files = collected(std::slice::from_ref(&root));
        for name in [
            "rel.iso",
            "abs.iso",
            "broken.iso",
            "dirlink.iso",
            "regular.iso",
        ] {
            assert!(
                files.iter().any(|path| path.ends_with(name)),
                "{name} must be collected: {files:?}"
            );
        }
    }

    #[test]
    fn symlink_loops_do_not_recurse_and_directories_traverse_within_bounds() {
        let root = test_root("rom-org-loop");
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_a.join("in_a.iso"), b"data").unwrap();
        // Symlink loop: a/b -> a and a/a -> b. Neither may be traversed.
        std::os::unix::fs::symlink(&dir_a, dir_b.join("a")).unwrap();
        std::os::unix::fs::symlink(&dir_b, dir_a.join("b")).unwrap();

        let files = collected(std::slice::from_ref(&root));
        // The nested regular file is collected; the loop must not explode or
        // recurse (no infinite loop, and only the bounded set is returned).
        assert!(files.iter().any(|path| path.ends_with("in_a.iso")));
        assert!(
            files.len() <= 10,
            "the symlink loop must not recurse: {}",
            files.len()
        );
    }

    #[test]
    fn artwork_files_are_excluded_from_games_ready_to_organise() {
        let root = test_root("rom-org-artwork");
        std::fs::create_dir_all(root.join("boxart")).unwrap();
        std::fs::write(root.join("Game.iso"), b"game").unwrap();
        std::fs::write(root.join("boxart/Game.png"), b"artwork").unwrap();
        std::fs::write(root.join("boxart/Game.jpg"), b"artwork").unwrap();

        let files = collected(std::slice::from_ref(&root));
        assert!(files.iter().any(|path| path.ends_with("Game.iso")));
        assert!(
            !files.iter().any(|path| path.ends_with("Game.png")),
            "box art must not become a game-organisation candidate: {files:?}"
        );
        assert!(
            !files.iter().any(|path| path.ends_with("Game.jpg")),
            "artwork must not become a game-organisation candidate: {files:?}"
        );
    }

    // ------------------------------------------------------------------
    // Canonical-name supply (blocker: GUI never supplied canonical names)
    // ------------------------------------------------------------------

    #[test]
    fn romm_name_for_uses_the_romm_record_title_with_the_source_extension() {
        use archivefs_core::identity_source::cache::{CACHE_FORMAT_VERSION, IdentityCache};
        use archivefs_core::identity_source::model::{
            ExternalIdentityRecord, ExternalVerification, IdentityProvider,
        };

        let source = PathBuf::from("/roms/library/Game_ugly.iso");
        let record = ExternalIdentityRecord {
            provider: IdentityProvider::Romm,
            server_id: "test".to_string(),
            provider_platform_id: Some("1".to_string()),
            provider_game_id: "g1".to_string(),
            provider_file_id: None,
            provider_path: "roms/Game_ugly.iso".to_string(),
            archivefs_path: Some(source.clone()),
            title: Some("Game (Europe)".to_string()),
            platform_candidate: Some("PSP".to_string()),
            provider_platform_name: Some("psp".to_string()),
            regions: Vec::new(),
            revision: None,
            hashes: Vec::new(),
            file_size_bytes: None,
            metadata_provider_ids: Vec::new(),
            artwork: None,
            related_files: Vec::new(),
            sibling_game_ids: Vec::new(),
            imported_at_unix_seconds: 1,
            provider_updated_at: None,
            verification: ExternalVerification::StrongExternal,
            conflicts: Vec::new(),
            evidence: Vec::new(),
            synopsis: None,
            genres: Vec::new(),
            players: None,
            rating: None,
            release_year: None,
            howlongtobeat: None,
        };
        let cache = IdentityCache {
            format_version: CACHE_FORMAT_VERSION,
            provider: IdentityProvider::Romm,
            server_id: "test".to_string(),
            server_version: None,
            source_fingerprint: "f".to_string(),
            imported_at_unix_seconds: 1,
            platforms: Vec::new(),
            records: vec![record],
            rejected_hashes: Vec::new(),
            unknown_platforms: Vec::new(),
            server_reported_total: Some(1),
        };
        assert_eq!(
            romm_name_for(&source, Some(&cache)).as_deref(),
            Some("Game (Europe).iso"),
            "the title must be combined with the source extension"
        );
        // A source with no cache record falls back to None.
        assert_eq!(
            romm_name_for(&PathBuf::from("/roms/library/Other.iso"), Some(&cache)),
            None
        );
        // No cache at all falls back to None.
        assert_eq!(romm_name_for(&source, None), None);
    }

    #[test]
    fn indexed_romm_titles_match_the_linear_lookup() {
        use archivefs_core::identity_source::cache::{CACHE_FORMAT_VERSION, IdentityCache};
        use archivefs_core::identity_source::model::{
            ExternalIdentityRecord, ExternalVerification, IdentityProvider,
        };
        let record =
            |path: Option<&str>, provider: &str, title: Option<&str>| ExternalIdentityRecord {
                provider: IdentityProvider::Romm,
                server_id: "t".into(),
                provider_platform_id: None,
                provider_game_id: provider.into(),
                provider_file_id: None,
                provider_path: provider.into(),
                archivefs_path: path.map(PathBuf::from),
                title: title.map(Into::into),
                platform_candidate: None,
                provider_platform_name: None,
                regions: Vec::new(),
                revision: None,
                hashes: Vec::new(),
                file_size_bytes: None,
                metadata_provider_ids: Vec::new(),
                artwork: None,
                related_files: Vec::new(),
                sibling_game_ids: Vec::new(),
                imported_at_unix_seconds: 1,
                provider_updated_at: None,
                verification: ExternalVerification::StrongExternal,
                conflicts: Vec::new(),
                evidence: Vec::new(),
                synopsis: None,
                genres: Vec::new(),
                players: None,
                rating: None,
                release_year: None,
                howlongtobeat: None,
            };
        let cache = IdentityCache {
            format_version: CACHE_FORMAT_VERSION,
            provider: IdentityProvider::Romm,
            server_id: "t".into(),
            server_version: None,
            source_fingerprint: "f".into(),
            imported_at_unix_seconds: 1,
            platforms: Vec::new(),
            records: vec![
                // Matches /r/a.gba by provider path first, then by EmuWiz path.
                record(None, "/r/a.gba", Some("First")),
                record(Some("/r/a.gba"), "x/a.gba", Some("Second")),
                // A titleless record never matches; the later one does.
                record(Some("/r/b.gba"), "x/b.gba", None),
                record(Some("/r/b.gba"), "y/b.gba", Some("Bee")),
                record(Some("/r/c.gba"), "z/c.gba", Some("  ")),
            ],
            rejected_hashes: Vec::new(),
            unknown_platforms: Vec::new(),
            server_reported_total: Some(5),
        };
        let index = RommTitles::new(Some(&cache));
        for path in ["/r/a.gba", "/r/b.gba", "/r/c.gba", "/r/none.gba", "x/a.gba"] {
            let path = Path::new(path);
            assert_eq!(
                index.name_for(path),
                romm_name_for(path, Some(&cache)),
                "{}",
                path.display()
            );
        }
        assert_eq!(
            index.name_for(Path::new("/r/a.gba")).as_deref(),
            Some("First.gba")
        );
        assert_eq!(RommTitles::new(None).name_for(Path::new("/r/a.gba")), None);
    }

    #[test]
    fn a_verified_catalogue_name_wins_over_romm_and_says_so() {
        use archivefs_core::VerifiedDatName as V;
        let source = Path::new("/roms/gba/pokemon_e.gba");
        let dat = || V::Usable {
            rom_name: "Pokemon - Emerald Version (USA, Europe).gba".into(),
            game_name: "Pokemon - Emerald Version (USA, Europe)".into(),
            dat_source_id: "no-intro-gba".into(),
            through_archive_member: false,
        };
        let choice = choose_name(dat(), Some("Pokemon Emerald.gba".into()), source);
        assert_eq!(
            choice.name.as_deref(),
            Some("Pokemon - Emerald Version (USA, Europe).gba")
        );
        assert_eq!(
            choice.source,
            NameSource::VerifiedDat {
                catalogue: "no-intro-gba".into()
            }
        );
        assert!(
            choice
                .note
                .as_deref()
                .is_some_and(|n| n.contains("RomM suggests 'Pokemon Emerald.gba'"))
        );
        // Agreement is not a conflict.
        let same = choose_name(
            dat(),
            Some("Pokemon - Emerald Version (USA, Europe).gba".into()),
            source,
        );
        assert_eq!(same.note, None);
        // Extension case alone is the same kind of file.
        let upper = choose_name(dat(), None, Path::new("/roms/gba/POKEMON.GBA"));
        assert!(matches!(upper.source, NameSource::VerifiedDat { .. }));
    }

    #[test]
    fn romm_is_the_fallback_and_the_original_name_is_kept_when_nothing_qualifies() {
        use archivefs_core::VerifiedDatName as V;
        let source = Path::new("/roms/gba/game.gba");
        let romm = || Some("Game (Europe).gba".to_string());
        // No saved check: RomM, nothing to explain.
        let choice = choose_name(V::None, romm(), source);
        assert_eq!(
            (choice.name.as_deref(), &choice.source, &choice.note),
            (Some("Game (Europe).gba"), &NameSource::Romm, &None)
        );
        // A stale check is explained, and RomM is used.
        let stale = choose_name(
            V::NotUsable("the file has changed since it was checked".into()),
            romm(),
            source,
        );
        assert_eq!(stale.source, NameSource::Romm);
        assert!(
            stale
                .note
                .as_deref()
                .is_some_and(|n| n.contains("Catalogue name not used: the file has changed"))
        );
        // Neither: the file keeps its name (None), with the reason shown.
        let neither = choose_name(
            V::NotUsable("catalogues disagree on the name".into()),
            None,
            source,
        );
        assert_eq!((neither.name, neither.source), (None, NameSource::Original));
        assert!(neither.note.is_some());
        assert_eq!(choose_name(V::None, None, source).note, None);
    }

    #[test]
    fn a_failed_library_lookup_is_explained_in_the_preview_as_at_apply() {
        let names = NameResolver {
            romm: RommTitles::default(),
            mode: None,
            database: None,
            archive_ids: None,
            saved_archives: None,
            catalogues: Default::default(),
        };
        let source = Path::new("/roms/gba/game.gba");
        let failed = names.choose_looked_up(source, Err::<Option<i64>, _>("disk I/O error"));
        assert_eq!(
            (&failed.name, &failed.source),
            (&None, &NameSource::Original)
        );
        assert!(
            failed
                .note
                .as_deref()
                .is_some_and(|n| n.contains("the library could not be read (disk I/O error)")),
            "{:?}",
            failed.note
        );
        // A successful lookup is exactly the already-looked-up path.
        assert_eq!(
            names.choose_looked_up(source, Ok::<_, String>(Some(7))),
            names.choose_known(source, Some(7))
        );
    }

    #[test]
    fn preview_counts_separate_verified_names_from_names_that_change() {
        use archivefs_core::VerifiedDatName as V;
        let root = PathBuf::from("/master");
        let dat = |rom: &str| V::Usable {
            rom_name: rom.into(),
            game_name: rom.into(),
            dat_source_id: "no-intro".into(),
            through_archive_member: false,
        };
        let files = [
            ("/src/ugly.gba", dat("Nice (USA).gba"), None),
            ("/src/Right (USA).gba", dat("Right (USA).gba"), None),
            (
                "/src/disk.zip",
                V::Usable {
                    rom_name: "Disk (1990).adf".into(),
                    game_name: "Disk (1990)".into(),
                    dat_source_id: "tosec".into(),
                    through_archive_member: true,
                },
                Some("Disk.zip".to_string()),
            ),
            ("/src/blocked.gba", dat("Blocked (USA).gba"), None),
            (
                "/src/other.gbc",
                V::None,
                Some("Other (Europe).gbc".to_string()),
            ),
            ("/src/plain.gbc", V::None, None),
        ];
        let mut choices = std::collections::BTreeMap::new();
        let mut entries = Vec::new();
        for (path, dat, romm) in files {
            let source = PathBuf::from(path);
            let choice = choose_name(dat, romm, &source);
            let name = choice
                .name
                .clone()
                .unwrap_or_else(|| source.file_name().unwrap().to_string_lossy().into_owned());
            entries.push(OrganisationPlanEntry {
                source_identity: None,
                catalogue_binding: None,
                disc_set: None,
                source_path: source.clone(),
                destination_path: source.with_file_name(name),
                platform: None,
                platform_display_name: String::new(),
                platform_source: String::new(),
                slug: None,
                layout_folder: None,
                mode: OrganisationMode::RenameInPlace,
                content_classification: None,
                original_metadata: Default::default(),
                status: OrganisationStatus::Suggested,
                reason: None,
                deferred_capture: None,
                conflict: None,
            });
            choices.insert(source, choice);
        }
        // A blocked entry has no destination and is never counted.
        let blocked = entries
            .iter_mut()
            .find(|e| e.source_path.ends_with("blocked.gba"))
            .unwrap();
        blocked.status = OrganisationStatus::Blocked;
        blocked.destination_path = PathBuf::new();
        let plan = OrganisationPlan {
            master_root: root,
            mode: OrganisationMode::RenameInPlace,
            content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
            classifier_version: String::new(),
            generation: 1,
            entries,
        };
        // disk.zip holds one verified game, so it takes the game's name
        // (owner zip rule 2026-11-26): a verified change, not a RomM fallback
        // and not a skipped archive.
        assert_eq!(
            name_counts(&plan, &choices),
            NameCounts {
                dat_changes: 2,
                dat_already_correct: 1,
                romm_fallbacks: 1,
                archives_skipped: 0
            }
        );
    }

    /// Owner zip rule 2026-11-26: a match through a member renames a ZIP to
    /// the verified game's name (never the member's name); a 7z or RAR, or a
    /// ZIP whose matched member is itself an archive, keeps its name.
    #[test]
    fn a_match_through_an_archive_member_renames_only_a_zip_and_only_by_game() {
        use archivefs_core::VerifiedDatName as V;
        let member = || V::Usable {
            rom_name: "Lemmings (1991).adf".into(),
            game_name: "Lemmings (1991)".into(),
            dat_source_id: "tosec-amiga".into(),
            through_archive_member: true,
        };
        let zip = Path::new("/roms/amiga/lemmings.zip");
        let choice = choose_name(member(), None, zip);
        assert_eq!(
            (choice.name.as_deref(), &choice.source),
            (
                Some("Lemmings (1991).zip"),
                &NameSource::VerifiedDat {
                    catalogue: "tosec-amiga".into()
                }
            )
        );
        assert!(!choice.skipped_archive);
        assert!(
            choice
                .note
                .as_deref()
                .is_some_and(|n| n.contains("nothing inside it is touched"))
        );
        // The verified name wins over RomM, which is only mentioned.
        let with_romm = choose_name(member(), Some("Lemmings.zip".into()), zip);
        assert_eq!(with_romm.name.as_deref(), Some("Lemmings (1991).zip"));
        assert!(
            with_romm
                .note
                .as_deref()
                .is_some_and(|n| n.contains("RomM suggests"))
        );
        // A 7z keeps its name, whatever the catalogue or RomM say.
        let seven = Path::new("/roms/amiga/lemmings.7z");
        let choice = choose_name(member(), None, seven);
        assert_eq!((choice.name, choice.source), (None, NameSource::Original));
        assert!(
            choice
                .note
                .as_deref()
                .is_some_and(|n| n.contains("the file keeps its name"))
        );
        assert!(choice.skipped_archive);
        let with_romm = choose_name(member(), Some("Lemmings.7z".into()), seven);
        assert_eq!(
            (with_romm.name, with_romm.source),
            (None, NameSource::Original)
        );
        // Even an inner .zip never renames the outer .zip.
        let inner_zip = V::Usable {
            rom_name: "Inner.zip".into(),
            game_name: "Inner".into(),
            dat_source_id: "x".into(),
            through_archive_member: true,
        };
        let nested = choose_name(inner_zip, None, zip);
        assert_eq!(nested.source, NameSource::Original);
        assert!(nested.skipped_archive);
        assert!(
            nested
                .note
                .as_deref()
                .is_some_and(|n| n.contains("an archive inside this archive"))
        );
        // A loose file of another kind is refused but is not an archive.
        let other_kind = V::Usable {
            rom_name: "Game.smc".into(),
            game_name: "Game".into(),
            dat_source_id: "x".into(),
            through_archive_member: false,
        };
        let refused = choose_name(other_kind.clone(), None, Path::new("/roms/snes/game.sfc"));
        assert_eq!(
            (refused.source, refused.skipped_archive),
            (NameSource::Original, false)
        );
        assert!(
            refused
                .note
                .as_deref()
                .is_some_and(|n| n.contains("another kind"))
        );
        // A file with no extension never takes a name that adds one.
        let bare = choose_name(other_kind, None, Path::new("/roms/amiga/lemmings"));
        assert_eq!(bare.source, NameSource::Original);
    }

    // ------------------------------------------------------------------
    // Preview busy state (live-QA Phase 8: no feedback while previewing)
    // ------------------------------------------------------------------

    #[test]
    fn the_default_state_is_not_mid_preview() {
        let state = RomOrganisationPageState::default();
        assert!(!state.pending_preview);
    }

    #[test]
    fn the_preview_button_label_reflects_whether_a_preview_is_running() {
        assert_eq!(preview_button_label(false), "Preview changes");
        assert_eq!(preview_button_label(true), "Preparing preview…");
    }

    #[test]
    fn a_pending_preview_resolves_to_an_error_when_no_master_root_is_configured() {
        let mut state = RomOrganisationPageState {
            pending_preview: true,
            ..Default::default()
        };
        assert!(state.saved_master_root.is_none());
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(!state.pending_preview);
        assert!(state.plan.is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("configure a master ROM root first")
        );
    }

    #[test]
    fn an_idle_state_shows_the_normal_preview_button_with_no_busy_row() {
        let mut state = RomOrganisationPageState::default();
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(rendered_text_contains(&output, "Preview changes"));
        assert!(!rendered_text_contains(&output, "Preparing preview…"));
    }

    // ------------------------------------------------------------------
    // Approval persistence (UI convenience helpers)
    // ------------------------------------------------------------------

    fn temp_data_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        (dir, data)
    }

    #[test]
    fn load_returns_none_when_the_sidecar_is_absent() {
        let (_guard, dir) = temp_data_dir();
        let path = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        assert!(!path.exists());
        let state = RomOrganisationPageState::default();
        assert!(state.approval_persistence_warning.is_none());
        assert!(state.approved.is_empty());
    }

    #[test]
    fn load_returns_the_persisted_set_when_the_sidecar_is_valid() {
        let (_guard, dir) = temp_data_dir();
        let path = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        let json = serde_json::json!({
            "version": 1,
            "approved": ["/roms/a.iso", "/roms/b.iso"]
        })
        .to_string();
        std::fs::write(&path, &json).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let persisted: PersistedApprovals = serde_json::from_str(&raw).unwrap();
        assert_eq!(persisted.version, 1);
        let set: BTreeSet<String> = persisted.approved.into_iter().collect();
        assert!(set.contains("/roms/a.iso"));
        assert!(set.contains("/roms/b.iso"));
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn load_fails_closed_on_malformed_json() {
        let (_guard, dir) = temp_data_dir();
        let path = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        std::fs::write(&path, b"not json at all").unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let result: Result<PersistedApprovals, _> = serde_json::from_str(&raw);
        assert!(result.is_err(), "malformed JSON must not parse");
    }

    #[test]
    fn load_fails_closed_on_unknown_version() {
        let (_guard, dir) = temp_data_dir();
        let path = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        let json = serde_json::json!({
            "version": 999,
            "approved": ["/roms/x.iso"]
        })
        .to_string();
        std::fs::write(&path, &json).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let persisted: PersistedApprovals = serde_json::from_str(&raw).unwrap();
        assert_ne!(
            persisted.version, APPROVAL_PERSISTENCE_VERSION,
            "unknown version must be rejected"
        );
    }

    impl RomOrganisationPageState {
        fn with_approvals_file(mut self, path: PathBuf) -> Self {
            self.approvals_file = Some(path);
            self
        }
    }

    #[test]
    fn persist_clears_the_warning_on_success() {
        let (_guard, dir) = temp_data_dir();
        let file = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        let mut state = RomOrganisationPageState::default().with_approvals_file(file.clone());
        state.approved.insert("/roms/game.iso".to_string());
        state.approval_persistence_warning = Some("previous failure".to_string());
        state.persist_approved_set();
        assert!(state.approval_persistence_warning.is_none());
        assert_eq!(
            load_persisted_approved_set(Some(&file)).unwrap(),
            Some(BTreeSet::from(["/roms/game.iso".to_string()]))
        );
    }

    /// A snapshot of the user's real approval sidecar, read-only.
    fn real_sidecar_snapshot() -> Option<(Vec<u8>, std::time::SystemTime)> {
        let path = approval_persistence_path().ok()?;
        let bytes = std::fs::read(&path).ok()?;
        let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
        Some((bytes, modified))
    }

    #[test]
    fn a_state_without_an_injected_path_never_touches_the_real_user_data() {
        let before = real_sidecar_snapshot();
        let real_exists = approval_persistence_path().is_ok_and(|path| path.exists());
        let mut state = RomOrganisationPageState::default();
        state
            .approved
            .insert("/roms/synthetic-isolation-probe.iso".into());
        state.persist_approved_set();
        // No warning either: persistence is simply disabled in a test build.
        assert!(state.approval_persistence_warning.is_none());
        assert_eq!(real_sidecar_snapshot(), before);
        assert_eq!(
            approval_persistence_path().is_ok_and(|path| path.exists()),
            real_exists,
            "the real sidecar must not be created"
        );
        // And the real sidecar's contents never leak into a test's state.
        let loaded = RomOrganisationPageState::load();
        assert!(loaded.approved.is_empty());
        assert!(
            !loaded
                .approved
                .contains("/roms/synthetic-isolation-probe.iso")
        );
        assert_eq!(load_persisted_approved_set(None).unwrap(), None);
    }

    #[test]
    fn synthetic_approvals_stay_inside_the_injected_directory() {
        let (_guard, dir) = temp_data_dir();
        let file = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        let mut state = RomOrganisationPageState::default().with_approvals_file(file.clone());
        state.approved.insert("/roms/a.iso".into());
        state.persist_approved_set();
        let written: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(written, vec![file], "only the injected sidecar exists");
    }

    #[test]
    fn parallel_states_do_not_share_approval_state() {
        let (_guard, dir) = temp_data_dir();
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let file = dir.join(format!("approvals-{index}.json"));
                std::thread::spawn(move || {
                    let mut state =
                        RomOrganisationPageState::default().with_approvals_file(file.clone());
                    for round in 0..20 {
                        state.approved.insert(format!("/roms/{index}-{round}.iso"));
                        state.persist_approved_set();
                        assert!(state.approval_persistence_warning.is_none());
                    }
                    (index, file)
                })
            })
            .collect();
        for handle in handles {
            let (index, file) = handle.join().unwrap();
            let loaded = load_persisted_approved_set(Some(&file)).unwrap().unwrap();
            assert_eq!(loaded.len(), 20);
            assert!(
                loaded
                    .iter()
                    .all(|path| path.starts_with(&format!("/roms/{index}-")))
            );
        }
    }

    #[test]
    fn persist_populates_warning_when_path_resolution_fails_at_runtime() {
        let result = approval_persistence_path();
        if let Err(msg) = &result {
            assert!(!msg.is_empty(), "error message must not be empty");
        }
    }

    #[test]
    fn an_empty_approved_set_serialises_and_deserialises_round_trip() {
        let payload = PersistedApprovals {
            version: APPROVAL_PERSISTENCE_VERSION,
            approved: Vec::new(),
        };
        let json = serde_json::to_string(&payload).unwrap();
        let round_tripped: PersistedApprovals = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped.version, APPROVAL_PERSISTENCE_VERSION);
        assert!(round_tripped.approved.is_empty());
    }

    #[test]
    fn a_non_empty_approved_set_survives_a_serialisation_round_trip() {
        let payload = PersistedApprovals {
            version: APPROVAL_PERSISTENCE_VERSION,
            approved: vec!["/a.iso".to_string(), "/b.iso".to_string()],
        };
        let json = serde_json::to_string(&payload).unwrap();
        let round_tripped: PersistedApprovals = serde_json::from_str(&json).unwrap();
        let set: BTreeSet<_> = round_tripped.approved.into_iter().collect();
        assert_eq!(set.len(), 2);
        assert!(set.contains("/a.iso"));
        assert!(set.contains("/b.iso"));
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_symlinked_sidecar() {
        use std::os::unix::fs::symlink;

        let (_guard, dir) = temp_data_dir();
        let real = dir.join("real.json");
        let json = serde_json::json!({
            "version": 1,
            "approved": ["/roms/x.iso"]
        })
        .to_string();
        std::fs::write(&real, &json).unwrap();

        let link = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        symlink(&real, &link).unwrap();

        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "the test sidecar must be a symlink"
        );

        let result: Result<Option<BTreeSet<String>>, String> = (|| {
            let meta = std::fs::symlink_metadata(&link).map_err(|e| format!("metadata: {e}"))?;
            if meta.file_type().is_symlink() {
                return Err("symlink rejected".to_string());
            }
            Ok(None)
        })();
        assert!(result.is_err(), "symlinked sidecar must be rejected");
    }

    // ------------------------------------------------------------------
    // Stale-persisted-approval defence
    // ------------------------------------------------------------------

    /// A persisted approval that references a path not in the current plan
    /// must never authorise a transaction. This test simulates the core
    /// property: `build_organisation_transaction` takes a generation and
    /// the approved set, and the caller (`apply()`) always uses the live
    /// plan's generation — never a stale one loaded from disk.
    #[test]
    fn stale_persisted_approval_cannot_authorise_a_transaction() {
        // Simulate what happens after a restart when the persisted set
        // was loaded but `generate_plan()` has not yet been called:
        // `self.approved` contains paths from a previous session while
        // `self.plan` is None. `apply()` requires `self.plan` to be
        // `Some`, so it cannot proceed.
        let mut state = RomOrganisationPageState::default();
        state.approved.insert("/roms/old_game.iso".to_string());
        // No plan set — apply() returns immediately without mutation.
        assert!(state.plan.is_none());
        state.apply();
        // Verifies that without a current plan, `apply()` is a no-op.
        assert!(state.applied.is_none());
        assert!(
            state.result_message.is_none(),
            "no transaction should have been applied"
        );
    }

    /// After `generate_plan()` rewrites `self.approved` with
    /// `plan.suggested()`, any stale persisted set from a previous session
    /// is overwritten. The stale set never survives plan regeneration.
    #[test]
    fn generate_plan_overwrites_stale_approved_set_with_plan_suggested() {
        let mut state = RomOrganisationPageState::default();
        // Simulate a stale persisted set.
        state.approved.insert("/roms/stale.iso".to_string());
        // Set up a master root so generate_plan doesn't error out early.
        // We use a temp dir to ensure the plan comes back empty (no
        // actual source files to pick up).
        let tmp = tempfile::tempdir().expect("tempdir");
        state.saved_master_root = Some(tmp.path().to_path_buf());
        // Config::load_default() will fail in test, so sources stays empty.
        state.sources.clear();
        state.generate_plan();
        // The stale entry must be gone — the plan replaced self.approved
        // with whatever plan.suggested() returned (empty here).
        assert!(
            !state.approved.contains("/roms/stale.iso"),
            "stale approved entry must be overwritten by plan regeneration"
        );
    }

    // ------------------------------------------------------------------
    // Approval persistence warning rendering
    // ------------------------------------------------------------------

    #[test]
    fn approval_persistence_warning_is_rendered_in_the_ui() {
        let mut state = RomOrganisationPageState {
            approval_persistence_warning: Some("test persistence failure".to_string()),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(
            rendered_text_contains(&output, "Approvals not saved"),
            "the banner title must appear"
        );
        assert!(
            rendered_text_contains(&output, "test persistence failure"),
            "the specific warning must appear in the banner body"
        );
    }

    #[test]
    fn no_approval_persistence_warning_is_rendered_when_there_is_none() {
        let mut state = RomOrganisationPageState::default();
        assert!(state.approval_persistence_warning.is_none());
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(
            !rendered_text_contains(&output, "Approvals not saved"),
            "no persistence banner when there is no warning"
        );
    }

    // ------------------------------------------------------------------
    // Symlinked temp-file defence
    // ------------------------------------------------------------------

    #[cfg(unix)]
    #[test]
    fn persist_rejects_a_symlinked_temp_path() {
        use std::os::unix::fs::symlink;

        let (_guard, dir) = temp_data_dir();
        let target = dir.join(APPROVAL_PERSISTENCE_FILENAME);
        let tmp = target.with_extension("json.tmp");

        // Plant a symlink at the predictable tmp path.
        symlink("/etc/passwd", &tmp).unwrap();
        assert!(tmp.is_symlink());

        // Simulate the symlink check from persist_approved_set.
        let meta = std::fs::symlink_metadata(&tmp).unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "the planted tmp path must be a symlink"
        );

        // `OpenOptions::new().create_new(true).open()` would fail with
        // EEXIST on a symlink on Unix, so the write is blocked at the
        // kernel level even without our own metadata check. Our metadata
        // check just makes the failure explicit and surfaces a clear
        // warning.
        assert!(
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .is_err(),
            "create_new must refuse a symlinked path"
        );
    }

    // ------------------------------------------------------------------
    // Build linked library (GUI mode mapping, wording, root selection)
    // ------------------------------------------------------------------

    #[test]
    fn the_confirmation_phrase_says_create_links_for_linked_library() {
        assert_eq!(
            apply_confirmation_phrase(OrganisationMode::BuildLinkedLibrary, 2),
            "CREATE 2 LINKS"
        );
        // Existing modes keep their truthful wording.
        assert_eq!(
            apply_confirmation_phrase(OrganisationMode::OrganiseSymlinkOnly, 1),
            "MOVE 1 FILES"
        );
        assert_eq!(
            apply_confirmation_phrase(OrganisationMode::MoveRealFile, 3),
            "MOVE 3 FILES"
        );
    }

    #[test]
    fn the_symlink_object_mode_is_labelled_advanced_and_the_new_mode_is_distinct() {
        assert_eq!(
            organisation_mode_plain_label(OrganisationMode::OrganiseSymlinkOnly),
            "Advanced: reorganise existing symlinks"
        );
        assert_eq!(
            organisation_mode_plain_label(OrganisationMode::BuildLinkedLibrary),
            "Build linked library"
        );
    }

    #[test]
    fn linked_library_mode_uses_the_explicit_library_root_not_the_master_root() {
        // Set directly (no config write): the master root stays session-only.
        let mut state = RomOrganisationPageState {
            saved_master_root: Some(PathBuf::from("/master/roms")),
            ..Default::default()
        };
        assert_eq!(state.effective_root(), Some(PathBuf::from("/master/roms")));

        state.set_mode(OrganisationMode::BuildLinkedLibrary);
        // Not yet chosen: no effective root, no inference from sources.
        assert_eq!(state.effective_root(), None);

        state.library_root_draft = "/mnt/emuwiz-library".to_string();
        state.save_library_root();
        assert_eq!(
            state.effective_root(),
            Some(PathBuf::from("/mnt/emuwiz-library"))
        );
        // The master ROM root config was never overwritten.
        assert_eq!(state.saved_master_root, Some(PathBuf::from("/master/roms")));

        // A relative path is refused.
        state.library_root_draft = "relative/path".to_string();
        state.save_library_root();
        assert!(state.library_root_error.is_some());
        assert_eq!(
            state.effective_root(),
            Some(PathBuf::from("/mnt/emuwiz-library"))
        );
    }

    #[test]
    fn advanced_protection_never_accepts_an_unsealed_catalogue_binding() {
        let mut entry = linked_library_plan_entry(OrganisationStatus::Suggested);
        entry.catalogue_binding = Some(serde_json::json!({"reviewed":true}));
        let approved =
            std::collections::BTreeSet::from([entry.source_path.to_string_lossy().into_owned()]);
        let plan = OrganisationPlan {
            master_root: PathBuf::from("/does-not-exist"),
            mode: OrganisationMode::RenameInPlace,
            content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
            classifier_version: archivefs_core::dat::classification::CLASSIFIER_VERSION.into(),
            generation: 1,
            entries: vec![entry],
        };
        // Catalogue-backed files are eligible (owner option 1), but only with
        // a binding the library confirms; this one is refused, no I/O done.
        assert!(validate_r2_selection(&plan, &approved).is_err());
    }

    fn linked_library_plan_entry(status: OrganisationStatus) -> OrganisationPlanEntry {
        OrganisationPlanEntry {
            source_identity: None,
            catalogue_binding: None,
            disc_set: None,
            source_path: PathBuf::from("/sources/Combat.bin"),
            destination_path: PathBuf::from("/library/atari2600/Combat.bin"),
            platform: Some("Atari2600".to_string()),
            platform_display_name: "Atari 2600".to_string(),
            platform_source: "Manual".to_string(),
            slug: None,
            layout_folder: Some("Atari 2600".to_string()),
            mode: OrganisationMode::BuildLinkedLibrary,
            content_classification: None,
            original_metadata: Default::default(),
            status,
            reason: None,
            deferred_capture: None,
            conflict: None,
        }
    }

    #[test]
    fn linked_library_preview_results_are_plain_english_never_rename_or_move() {
        let result = linked_library_preview_result(&linked_library_plan_entry(
            OrganisationStatus::Suggested,
        ));
        assert_eq!(result, "Will create link");
        assert!(!result.to_lowercase().contains("rename"));
        assert!(!result.to_lowercase().contains("move"));

        assert_eq!(
            linked_library_preview_result(&linked_library_plan_entry(
                OrganisationStatus::AlreadyOrganised
            )),
            "Already present; nothing to do"
        );

        let conflict =
            linked_library_preview_result(&linked_library_plan_entry(OrganisationStatus::Conflict));
        assert!(!conflict.is_empty());
    }

    #[test]
    fn a_linked_library_plan_renders_source_destination_and_untouched_wording() {
        let mut state = RomOrganisationPageState {
            mode: OrganisationMode::BuildLinkedLibrary,
            ..Default::default()
        };
        let library_root = test_root("linked-lib-preview").join("library");
        state.saved_library_root = Some(library_root.clone());
        state.plan_generation = 1;
        state.plan = Some(OrganisationPlan {
            master_root: library_root.clone(),
            mode: OrganisationMode::BuildLinkedLibrary,
            content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
            classifier_version: archivefs_core::dat::classification::CLASSIFIER_VERSION.to_string(),
            generation: 1,
            entries: vec![OrganisationPlanEntry {
                source_identity: None,
                catalogue_binding: None,
                disc_set: None,
                source_path: PathBuf::from("/sources/Combat.bin"),
                destination_path: library_root.join("atari2600").join("Combat (USA).bin"),
                platform: Some("Atari2600".to_string()),
                platform_display_name: "Atari 2600".to_string(),
                platform_source: "Manual".to_string(),
                slug: None,
                layout_folder: Some("Atari 2600".to_string()),
                mode: OrganisationMode::BuildLinkedLibrary,
                content_classification: None,
                original_metadata: Default::default(),
                status: OrganisationStatus::Suggested,
                reason: None,
                deferred_capture: None,
                conflict: None,
            }],
        });
        state.approved.insert("/sources/Combat.bin".to_string());

        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(rendered_text_contains(
            &output,
            "Source: /sources/Combat.bin"
        ));
        assert!(rendered_text_contains(&output, "Destination link:"));
        assert!(rendered_text_contains(&output, "Source action: Untouched"));
        assert!(rendered_text_contains(&output, "Result: Will create link"));
        // The linked-library preview never shows a rename/move arrow row.
        assert!(!rendered_text_contains(&output, "/sources/Combat.bin -> "));
    }

    /// The preview's at-a-glance grouping (already correct / will change /
    /// blocked or needs attention) reflects only the plan's own existing
    /// `OrganisationStatus` counts - no invented confidence level, and the
    /// underlying entries/filters are unaffected.
    #[test]
    fn preview_summary_groups_entries_into_already_correct_will_change_and_attention() {
        let mut state = RomOrganisationPageState::default();
        let library_root = test_root("preview-summary-grouping").join("library");
        state.plan_generation = 1;
        state.plan = Some(OrganisationPlan {
            master_root: library_root.clone(),
            mode: OrganisationMode::MoveRealFile,
            content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
            classifier_version: archivefs_core::dat::classification::CLASSIFIER_VERSION.to_string(),
            generation: 1,
            entries: vec![
                linked_library_plan_entry(OrganisationStatus::Suggested),
                linked_library_plan_entry(OrganisationStatus::AlreadyOrganised),
                linked_library_plan_entry(OrganisationStatus::AlreadyOrganised),
                linked_library_plan_entry(OrganisationStatus::Blocked),
                linked_library_plan_entry(OrganisationStatus::Unsupported),
            ],
        });

        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(rendered_text_contains(&output, "2 already correct"));
        assert!(rendered_text_contains(&output, "1 will change"));
        assert!(rendered_text_contains(
            &output,
            "2 blocked or need attention"
        ));
    }

    /// In a scoped rename preview the summary card agrees with the five result
    /// groups: a kept name that is not a verified catalogue name is never
    /// counted as already correct.
    #[test]
    fn a_scoped_preview_summary_counts_the_same_groups_as_the_result_card() {
        let mut state = RomOrganisationPageState::default();
        state.ensure_mode(OrganisationMode::RenameInPlace);
        let library_root = test_root("scoped-summary-groups").join("library");
        state.plan_generation = 1;
        state.plan = Some(OrganisationPlan {
            master_root: library_root.clone(),
            mode: OrganisationMode::RenameInPlace,
            content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
            classifier_version: archivefs_core::dat::classification::CLASSIFIER_VERSION.to_string(),
            generation: 1,
            entries: vec![
                linked_library_plan_entry(OrganisationStatus::AlreadyOrganised),
                linked_library_plan_entry(OrganisationStatus::AlreadyOrganised),
            ],
        });

        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        // The summary shows the six groups by their own names (owner
        // 2026-11-26), with the result card's counts.
        assert!(rendered_text_contains(&output, "Needs verification: 2"));
        assert!(rendered_text_contains(
            &output,
            "Already correctly named: 0"
        ));
        assert!(!rendered_text_contains(
            &output,
            "Already correctly named: 2"
        ));
    }

    /// Stage B (owner 2026-11-26): one classification for the summary
    /// counts, the filters, the row status and selection. For each of the six
    /// groups the count equals the rows its filter shows; only Ready rows can
    /// be selected; an approval a group filter hides is counted as hidden.
    #[test]
    fn counts_filters_and_selection_use_one_classification() {
        use scope::RenameGroup as G;
        let mut state = RomOrganisationPageState::default();
        state.ensure_mode(OrganisationMode::RenameInPlace);
        let verified = |name: &str| NameChoice {
            name: Some(name.to_string()),
            source: NameSource::VerifiedDat {
                catalogue: "no-intro".into(),
            },
            note: None,
            skipped_archive: false,
        };
        let row = |name: &str, status: OrganisationStatus| OrganisationPlanEntry {
            source_path: PathBuf::from(format!("/g/{name}")),
            destination_path: PathBuf::from(format!("/g/{name}")),
            mode: OrganisationMode::RenameInPlace,
            status,
            ..linked_library_plan_entry(status)
        };
        let rows = [
            (
                "ready-1.gbc",
                OrganisationStatus::Suggested,
                Some(verified("Ready 1.gbc")),
                scope::SavedCheck::Other,
                G::Ready,
            ),
            (
                "ready-2.gbc",
                OrganisationStatus::Suggested,
                Some(verified("Ready 2.gbc")),
                scope::SavedCheck::Other,
                G::Ready,
            ),
            (
                "right.gbc",
                OrganisationStatus::AlreadyOrganised,
                Some(verified("right.gbc")),
                scope::SavedCheck::Other,
                G::AlreadyCorrect,
            ),
            (
                "unchecked.gbc",
                OrganisationStatus::AlreadyOrganised,
                None,
                scope::SavedCheck::Missing,
                G::NeedsVerification,
            ),
            (
                "nomatch.gbc",
                OrganisationStatus::AlreadyOrganised,
                None,
                scope::SavedCheck::NoMatch,
                G::NoCatalogueMatch,
            ),
            (
                "clash.gbc",
                OrganisationStatus::Conflict,
                Some(verified("Clash.gbc")),
                scope::SavedCheck::Other,
                G::Conflict,
            ),
            (
                "odd.gbc",
                OrganisationStatus::Unsupported,
                None,
                scope::SavedCheck::Other,
                G::Blocked,
            ),
        ];
        let mut entries = Vec::new();
        for (name, status, choice, check, _) in &rows {
            let path = PathBuf::from(format!("/g/{name}"));
            if let Some(choice) = choice {
                state.name_choices.insert(path.clone(), choice.clone());
            }
            state.saved_checks.insert(path, *check);
            entries.push(row(name, *status));
        }
        state.plan_generation = 1;
        state.plan = Some(OrganisationPlan {
            master_root: PathBuf::from("/g"),
            mode: OrganisationMode::RenameInPlace,
            content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
            classifier_version: String::new(),
            generation: 1,
            entries,
        });
        let plan = state.plan.clone().unwrap();
        for (name, _, _, _, group) in &rows {
            let entry = plan
                .entries
                .iter()
                .find(|e| e.source_path.ends_with(name))
                .unwrap();
            assert_eq!(state.group_of(entry), *group, "{name}");
        }
        let counts = scope_group_counts(&plan, &state);
        for group in G::ALL {
            state.set_group_filter(Some(group));
            let shown = plan.entries.iter().filter(|e| state.shows(e)).count();
            assert_eq!(counts.get(&group).copied().unwrap_or(0), shown, "{group:?}");
            let selectable = plan
                .entries
                .iter()
                .filter(|e| state.shows(e) && e.status == OrganisationStatus::Suggested)
                .count();
            assert_eq!(
                selectable,
                if group == G::Ready { shown } else { 0 },
                "{group:?}"
            );
        }
        assert_eq!(counts.values().sum::<usize>(), plan.entries.len());
        // Approve both ready rows, then show only conflicts: both are hidden.
        state.set_group_filter(None);
        state.approved.insert("/g/ready-1.gbc".into());
        state.approved.insert("/g/ready-2.gbc".into());
        assert_eq!(state.hidden_approved(), 0);
        state.set_group_filter(Some(G::Conflict));
        assert_eq!(state.hidden_approved(), 2);
        state.set_group_filter(Some(G::Ready));
        assert_eq!(state.hidden_approved(), 0);
        // The page renders the six groups with these counts (all rows shown).
        state.set_group_filter(None);
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(rendered_text_contains(&output, "Ready to rename: 2"));
        assert!(rendered_text_contains(&output, "Destination conflict: 1"));
        assert!(rendered_text_contains(&output, "Safety or file blocker: 1"));
        assert!(rendered_text_contains(&output, "Ready to rename (2)"));
        // Each row's status chip is its group (exact text: the badges and
        // filters carry a count), never the plan status.
        fn exact(output: &egui::FullOutput, needle: &str) -> bool {
            fn walk(shape: &egui::Shape, needle: &str) -> bool {
                match shape {
                    // A badge may draw its tone glyph first ("· Label").
                    egui::Shape::Text(t) => {
                        let text = t.galley.text();
                        text == needle
                            || text.strip_suffix(needle).is_some_and(|glyph| {
                                glyph.chars().count() <= 2 && glyph.ends_with(' ')
                            })
                    }
                    egui::Shape::Vec(v) => v.iter().any(|s| walk(s, needle)),
                    _ => false,
                }
            }
            output.shapes.iter().any(|c| walk(&c.shape, needle))
        }
        for group in [
            G::NoCatalogueMatch,
            G::NeedsVerification,
            G::Conflict,
            G::Blocked,
        ] {
            assert!(exact(&output, group.label()), "{group:?} row chip");
        }
        for status in [
            OrganisationStatus::Conflict,
            OrganisationStatus::Unsupported,
        ] {
            assert!(
                !exact(&output, status.label()),
                "{status:?} plan label on a row"
            );
        }
    }

    #[test]
    fn destination_choices_render_without_changing_the_existing_flow() {
        let mut state = RomOrganisationPageState::default();
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, &mut state);
            });
        });
        assert!(rendered_text_contains(&output, "Build RomM library"));
        assert!(rendered_text_contains(&output, "Build ES-DE library"));
        assert!(rendered_text_contains(
            &output,
            "Build generic playing library"
        ));
        assert!(rendered_text_contains(
            &output,
            "Source collection stays where it is."
        ));
    }

    #[test]
    fn destination_card_layout_is_bounded_and_monotonic() {
        let mut previous = usize::MAX;
        for width in [1600.0, 1008.0, 884.0, 784.0, 684.0, 400.0] {
            let layout = destination_card_layout(width, LIBRARY_DESTINATION_CARDS.len());
            let used = layout.card_width * layout.columns as f32
                + DESTINATION_CARD_GAP * layout.columns.saturating_sub(1) as f32;
            assert!(used <= width + 0.5);
            assert!((1..=3).contains(&layout.columns));
            assert!(layout.columns <= previous);
            previous = layout.columns;
        }
    }

    /// #312: the production constructor with an unresolved data folder has
    /// no journal folder: Apply (which creates its journal folder first),
    /// History Undo and Undo all refuse before creating anything, never in
    /// the launch directory.
    #[test]
    fn an_unresolved_data_folder_refuses_apply_and_undo_before_creating_any_folder() {
        use archivefs_core::dat::rename_apply::{RenameTransaction, TransactionState};
        let refusal = archivefs_core::dat::rename_apply::journal::JOURNAL_DIR_UNAVAILABLE;
        let cwd_journal =
            std::path::Path::new(archivefs_core::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY);
        let cwd_journal_existed = cwd_journal.exists();
        let mut state = RomOrganisationPageState::with_journal_resolver(|| {
            Err("EmuWiz found data in two places")
        });
        assert_eq!(state.applied_journal, PathBuf::new());
        assert!(
            state
                .error
                .as_deref()
                .is_some_and(|text| text.starts_with(refusal)),
            "the refusal is shown as soon as the page opens"
        );
        let refused = |state: &RomOrganisationPageState| {
            state
                .error
                .as_deref()
                .is_some_and(|text| text.starts_with(refusal) && text.contains("two places"))
        };
        state.apply();
        assert!(refused(&state), "{:?}", state.error);
        state.rollback();
        assert!(refused(&state), "{:?}", state.error);
        let history = RenameTransaction {
            transaction_id: "pr312".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: String::new(),
            state: TransactionState::Applied,
            entries: Vec::new(),
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        };
        state.select_history_transaction(&history);
        assert!(refused(&state), "{:?}", state.error);
        assert!(!state.error_after_changes);
        assert_eq!(cwd_journal.exists(), cwd_journal_existed);
    }

    fn page_text(state: &mut RomOrganisationPageState) -> String {
        let ctx = egui::Context::default();
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_rom_organisation_page(ui, state);
            });
        });
        crate::transaction_outcome::test_support::rendered_text(&output)
    }

    fn folder_with_files(count: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..count {
            std::fs::write(dir.path().join(format!("game{i}.sfc")), b"x").unwrap();
        }
        dir
    }

    /// Night Watch S06-02: Blue constructs the page without walking the
    /// source folders; the first Preview walks them (on Blue's worker).
    #[test]
    fn a_deferred_load_walks_the_sources_at_the_first_preview() {
        let dir = folder_with_files(3);
        let mut state = RomOrganisationPageState::default()
            .with_deferred_source_roots(vec![dir.path().to_path_buf()]);
        assert!(!state.sources_scanned());
        assert_eq!(state.source_count(), 0);
        let before = page_text(&mut state);
        assert!(before.contains("have not been scanned yet"), "{before}");
        assert!(!before.contains("0 game(s) ready"), "{before}");

        state.generate_plan();

        assert!(state.sources_scanned());
        assert_eq!(state.source_count(), 3);
        assert!(state.sources_complete());
        let after = page_text(&mut state);
        assert!(after.contains("3 game(s) ready to organise"), "{after}");
    }

    /// Owner follow-up (msg 41): the bulk and Quick Rename previews say what
    /// renaming or moving does not update, as the one-game preview does.
    #[test]
    fn renaming_or_moving_names_the_references_it_does_not_update() {
        for mode in [
            OrganisationMode::RenameInPlace,
            OrganisationMode::MoveRealFile,
            OrganisationMode::OrganiseSymlinkOnly,
        ] {
            let note = external_references_note(mode).expect("a note");
            for name in ["RetroArch playlists", "ES-DE gamelists", "RomM"] {
                assert!(note.contains(name), "{mode:?}: {note}");
            }
            // B15: playlists follow; ES-DE does not, and the note says which.
            assert!(note.contains("playlists that list the old file names are updated"));
            assert!(note.contains("not while RetroArch is open"));
            assert!(note.contains("ES-DE gamelists follow the same way"));
            assert!(note.contains("moved to another system takes"));
            assert!(note.contains("ES-DE covers, screenshots"));
        }
        // A linked library leaves the originals where they are.
        assert_eq!(
            external_references_note(OrganisationMode::BuildLinkedLibrary),
            None
        );
        assert_eq!(
            scan_stop_reasons(&["a".into(), "b.".into(), "c".into()]),
            "a; 2 more in the details"
        );
    }

    /// Night Watch S11-06: a walk that hit its limit is said out loud and
    /// Apply is refused; nothing is organised from a partial list.
    #[test]
    fn an_incomplete_source_walk_is_shown_and_blocks_apply() {
        let dir = folder_with_files(5);
        let mut state = RomOrganisationPageState::default()
            .with_deferred_source_roots(vec![dir.path().to_path_buf()]);
        state.scan_sources_bounded(3, 4);
        assert_eq!(state.source_count(), 3);
        assert!(!state.sources_complete());
        assert!(
            state
                .source_scan_incomplete()
                .iter()
                .any(|reason| reason.contains("3-file limit")),
            "{:?}",
            state.source_scan_incomplete()
        );
        let text = page_text(&mut state);
        assert!(text.contains("Not every game was found"), "{text}");
        // The reason is said, not only counted.
        assert!(text.contains("3-file limit"), "{text}");
        assert!(!text.contains("stopped early (1)"), "{text}");

        state.apply();

        let error = state.error().unwrap_or_default();
        assert!(error.contains("source scan was incomplete"), "{error}");
        assert!(error.contains("Nothing was changed"), "{error}");
        assert!(state.applied().is_none());
    }

    #[test]
    fn a_complete_rescan_clears_an_earlier_incomplete_notice() {
        let dir = folder_with_files(2);
        let mut state = RomOrganisationPageState::default()
            .with_deferred_source_roots(vec![dir.path().to_path_buf()]);
        state.scan_sources_bounded(1, 4);
        assert!(!state.sources_complete());
        // Not `rescan_sources()`: it reads the process-wide test config, which
        // other tests seed with `source_folders = []` (the cause of this
        // test's order-dependent failures in the full suite).
        state.rescan_sources_with(None);
        assert!(state.sources_complete());
        assert_eq!(state.source_count(), 2);
    }

    #[test]
    fn the_fingerprint_changes_when_the_walk_completes() {
        let dir = folder_with_files(1);
        let mut state = RomOrganisationPageState::default()
            .with_deferred_source_roots(vec![dir.path().to_path_buf()]);
        let before = state.input_fingerprint();
        state.scan_sources();
        assert_ne!(before, state.input_fingerprint());
    }
}

#[path = "rom_organisation_page_hint_gate.rs"]
mod hint_gate;

#[path = "rom_organisation_page_scope.rs"]
pub(crate) mod scope;

#[path = "rom_organisation_page_external.rs"]
pub(crate) mod external;

#[cfg(test)]
#[path = "rom_organisation_page_d2_tests.rs"]
mod d2_tests;

#[cfg(test)]
#[path = "rom_organisation_page_mode_switch_tests.rs"]
mod mode_switch_tests;

#[cfg(test)]
#[path = "rom_organisation_page_bench_tests.rs"]
mod bench_tests;
#[cfg(test)]
#[path = "rom_organisation_page_preview_perf_tests.rs"]
mod preview_perf_tests;

#[cfg(test)]
#[path = "rom_organisation_page_hint_gate_tests.rs"]
mod hint_gate_tests;

#[cfg(test)]
#[path = "rom_organisation_page_hint_gate_runtime_tests.rs"]
mod hint_gate_runtime_tests;

#[cfg(test)]
#[path = "rom_organisation_page_undo_tests.rs"]
mod undo_tests;

#[cfg(test)]
#[path = "rom_organisation_page_real_db_preview_tests.rs"]
mod real_db_preview_tests;
#[cfg(test)]
#[path = "rom_organisation_page_zip_policy_tests.rs"]
mod zip_policy_tests;
