//! The presentation's I/O boundary. Only this worker opens catalogue/config files.
use super::{
    library::{Detail, DuplicateReport, Filter, Game, Library, SharedLibrary},
    problems::ProblemSummary,
    routes::Route,
};
use crate::playing_library_page::PlayingLibraryPageState;
use archivefs_core::identity_source::romm::manual::ManualOpener;
use archivefs_core::{Database, default_database_path};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::Instant,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Preferences {
    pub route: Route,
    pub filter: Filter,
    pub playing_library: crate::playing_library_page::preferences::SavedPreferences,
    #[serde(default)]
    pub welcome_dismissed: bool,
    /// Play with cheats sessions whose "tracking could not be verified"
    /// notice was dismissed on the Saves page. Only the notice is hidden;
    /// the session's receipt is kept and nothing about its saves changes.
    /// Not written while empty, so a first start saves exactly
    /// `FIRST_START_GUI_PREFERENCES_JSON`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub cheat_tracking_dismissed: std::collections::BTreeSet<String>,
    #[serde(default = "default_beginner_hints_enabled")]
    pub beginner_hints_enabled: bool,
    /// Amiga display choices for Amiberry floppy games; read again by the
    /// launch itself (`archivefs_core::launch::amiga_display`). The default
    /// is not written, so a first-start save is unchanged.
    #[serde(
        default,
        skip_serializing_if = "archivefs_core::launch::AmigaDisplaySettings::is_default"
    )]
    pub amiga_display: archivefs_core::launch::AmigaDisplaySettings,
    /// Automatic background identification against the installed
    /// catalogues (Check Games). On unless the person switched it off.
    /// The default is not written, so a first-start save is unchanged.
    #[serde(
        default = "default_auto_identify",
        skip_serializing_if = "is_default_auto_identify"
    )]
    pub auto_identify: bool,
    /// The person's standing opt-in to identify games on network storage
    /// and on archive mounts backed by other mounts in the same background
    /// pass. Off unless switched on; the default is not written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_identify_remote: bool,
    /// The person asked for the whole library to be identified and that has
    /// not ended: it goes on at the next start. Written only meanwhile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub identify_whole_library: bool,
    /// That check leaves network storage out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub identify_whole_library_local_only: bool,
    /// The person's standing setting to read games in local archive
    /// collections (archive mounts proven to serve archives on local
    /// storage) in background identification and in checks of many games.
    /// On unless switched off; the default is not written.
    #[serde(
        default = "default_auto_identify",
        skip_serializing_if = "is_default_auto_identify"
    )]
    pub auto_identify_local_archives: bool,
    /// Games that finish arriving in a game folder while EmuWiz is open are
    /// listed. Off unless switched on; the default is not written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub list_new_games: bool,
    #[serde(default)]
    pub document_roots: Vec<PathBuf>,
    #[serde(default)]
    pub document_associations: BTreeMap<PathBuf, i64>,
    #[serde(default)]
    pub document_reading: BTreeMap<PathBuf, crate::gui_v2::documents::DocumentReadingState>,
    /// Whether the EmuWiz Blue shell is in use. Still written so an older
    /// build reading this file opens the same view, but no longer read:
    /// before Blue became the standard view it was an opt-in preview, so a
    /// stored `false` records "never opted in", not a choice of Classic.
    #[serde(default)]
    pub simple_shell: bool,
    /// The person explicitly chose the Classic view (kept during the move to
    /// EmuWiz Blue). Absent or false means EmuWiz Blue, the standard view.
    #[serde(default)]
    pub classic_view: bool,
    /// Interface scale used with the Simple v1 shell; 1.0 when absent.
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    /// Sidebar entries pinned to the top, by stable id. Not written while empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nav_pinned: Vec<String>,
    /// Sidebar groups the person collapsed. Not written while empty.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub nav_collapsed: std::collections::BTreeSet<String>,
    /// How Favourites and collections are listed. The default is not
    /// written, so a first-start save is unchanged.
    #[serde(
        default,
        skip_serializing_if = "super::collections::CollectionSort::is_default"
    )]
    pub collection_sort: super::collections::CollectionSort,
    /// Browse & Play's All Games / One per Game choice. The default is not
    /// written, so a first-start save is unchanged.
    #[serde(
        default,
        skip_serializing_if = "super::one_per_game::ViewPreferences::is_default"
    )]
    pub one_per_game: super::one_per_game::ViewPreferences,
}

fn default_ui_scale() -> f32 {
    1.0
}

fn default_beginner_hints_enabled() -> bool {
    true
}

fn default_auto_identify() -> bool {
    true
}

fn is_default_auto_identify(enabled: &bool) -> bool {
    *enabled
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            route: Route::default(),
            filter: Filter::default(),
            playing_library: Default::default(),
            welcome_dismissed: false,
            cheat_tracking_dismissed: Default::default(),
            beginner_hints_enabled: true,
            amiga_display: Default::default(),
            auto_identify: true,
            auto_identify_remote: false,
            identify_whole_library: false,
            identify_whole_library_local_only: false,
            auto_identify_local_archives: true,
            list_new_games: false,
            document_roots: Vec::new(),
            document_associations: BTreeMap::new(),
            document_reading: BTreeMap::new(),
            simple_shell: true,
            classic_view: false,
            ui_scale: 1.0,
            nav_pinned: Vec::new(),
            nav_collapsed: Default::default(),
            collection_sort: Default::default(),
            one_per_game: Default::default(),
        }
    }
}

/// How a command changes what the Save Centre lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveChange {
    /// Nothing listed changes.
    None,
    /// Saves change while it runs: no check starts, a running one is
    /// dropped, and the list is checked again (disabled meanwhile).
    WhileRunning,
    /// The list changes once it has finished: a running check is dropped
    /// then and the list checked again, buttons kept.
    OnceFinished,
    /// As `OnceFinished`, and it writes the remembered choices whole from
    /// what the page holds: no check that read them before is taken over
    /// while it runs (review C N1).
    WritesChoices,
}

pub(super) enum Command {
    ReconcileLibrary {
        library: SharedLibrary,
        hashes: Arc<super::library_reconciliation::Hashes>,
        source: super::library_reconciliation::ReconcileSource,
        cancel: Arc<std::sync::atomic::AtomicBool>,
    },
    ReconcileHash {
        roots: Vec<PathBuf>,
        requests: Vec<PathBuf>,
        cancel: Arc<std::sync::atomic::AtomicBool>,
    },
    /// Hash ONE selected support file and compare it with installed DATs.
    ReconcileSupportCheck {
        roots: Vec<PathBuf>,
        path: PathBuf,
        listed: archivefs_core::catalogue_reconciliation::FileIdentity,
        catalogues: super::library_reconciliation::SupportCatalogues,
        cache: archivefs_core::catalogue_reconciliation::catalogue_index_cache::SharedCatalogueIndexCache,
        cancel: Arc<std::sync::atomic::AtomicBool>,
    },
    Load {
        scan: bool,
        /// The scan job's Activity cancel flag: the scan stops between
        /// sources (and between arcade sets), keeping what is finished.
        cancel: Arc<AtomicBool>,
        /// Carry on a stopped scan from here (Resume) instead of scanning
        /// every source. Only used with `scan`.
        resume: Option<archivefs_core::ScanStoppedAt>,
    },
    EnvironmentCheck,
    /// The Setup page's facts about the library database: its schema number,
    /// read without a full check. On the queue, so it is never read beside a
    /// load, upgrade or restore the queue runs; repair and recovery have
    /// workers of their own and are not ordered with it.
    DatabaseFacts,
    LoadRommLibrary,
    NativeRomm(Box<super::native_workflows::native_romm::Work>),
    RommOperation {
        operation: Box<crate::romm_source::RommOperation>,
    },
    Filter {
        library: SharedLibrary,
        filter: Filter,
        generation: u64,
    },
    /// The games a background check saved results for, judged again in this
    /// library; the rest of it stays as it was read.
    RenewGames {
        library: SharedLibrary,
        games: Vec<i64>,
    },
    /// The game whose "not read to the end" mark went, shown without it.
    RenewMark {
        library: SharedLibrary,
        cleared: archivefs_core::ClearedMark,
    },
    BuildProblemSummary {
        library: SharedLibrary,
        duplicates: Option<DuplicateReport>,
    },
    Detail {
        game: Box<Game>,
        generation: u64,
    },
    Verify {
        platform: String,
        games: Vec<Game>,
        cancel: Arc<AtomicBool>,
    },
    ScanDuplicates {
        games: Vec<Game>,
        scope: super::duplicates_known::Scope,
        cancel: Arc<AtomicBool>,
    },
    /// Read-only: what the saved DAT audits say about one game.
    LoadIdentityKnowledge {
        archive_id: i64,
    },
    /// The explicit, confirmed system choice for one game.
    AssignSystem {
        archive_id: i64,
        archive_path: PathBuf,
        platform: String,
    },
    /// Read, confirm or undo systems confirmed for whole folders.
    FolderSystems {
        action: super::confirmed_folders_page::FolderAction,
    },
    /// Once after an update, quietly: games with no system take the one their
    /// folder's name gives, with one Undo (Detect Systems).
    LookAtFolderNames,
    /// Read, add or rescan the game folders (Manage Folders).
    LibraryFolders {
        action: super::library_folders_page::FolderAction,
    },
    /// The person's choice of title for a file whose exact bytes match
    /// several entries, and its Undo.
    ChooseTitle {
        archive_id: i64,
        source_id: String,
        title: String,
    },
    UndoTitleChoice {
        archive_id: i64,
        source_id: String,
    },
    /// Several suggested titles at once, or their Undo.
    TitleChoices {
        choices: Vec<super::identify_games_page::TitleToSave>,
        undo: bool,
    },
    /// Remove the person's own system choice for one game.
    ClearSystem {
        archive_id: i64,
        archive_path: PathBuf,
    },
    PrepareDuplicateRepair {
        group: Box<archivefs_core::repair::ExactDuplicateGroup>,
        library: Arc<Library>,
        matched: Arc<Vec<PathBuf>>,
    },
    ApplyDuplicateRepair {
        preview: Box<DuplicateRepairPreview>,
        library: Arc<Library>,
        cancel: Arc<AtomicBool>,
    },
    /// Several ready groups the person approved in one list.
    ApplyDuplicateGroups {
        groups: Vec<archivefs_core::repair::ExactDuplicateGroup>,
        library: Arc<Library>,
        matched: Arc<Vec<PathBuf>>,
        cancel: Arc<AtomicBool>,
    },
    UndoDuplicateRepair {
        generation: u64,
        record: Box<DuplicateRepairRecord>,
        /// Only the files lying here; all of them when `None`.
        only: Option<std::collections::BTreeSet<PathBuf>>,
        cancel: Arc<AtomicBool>,
    },
    /// Deletes files in quarantine, after the person's own confirmation.
    RemoveQuarantined {
        wanted: Vec<(DuplicateRepairRecord, std::collections::BTreeSet<PathBuf>)>,
        cancel: Arc<AtomicBool>,
    },
    /// What copies an older EmuWiz moved aside still have. Changes nothing.
    EarlierQuarantined(Vec<archivefs_core::dat::rename_apply::model::RenameTransaction>),
    /// Passes that on to the copies that stayed, or takes it back.
    PassOnQuarantined {
        work: super::quarantine_earlier::Work,
        cancel: Arc<AtomicBool>,
    },
    LoadRepairHistory,
    LooseChecksums {
        files: Vec<PathBuf>,
        cancel: Arc<AtomicBool>,
    },
    ZipLooseScan {
        files: Vec<archivefs_core::repair::archive_loose_scan::ArchiveLooseCandidate>,
        cancel: Arc<AtomicBool>,
    },
    EquivalentScan {
        kind: super::equivalent_duplicates::EquivalentKind,
        cancel: Arc<AtomicBool>,
    },
    EquivalentApply {
        group: Box<super::equivalent_duplicates::EquivalentGroup>,
    },
    StorageReview {
        library: SharedLibrary,
    },
    Recompress {
        request: Box<super::storage_recompress::Request>,
        cancel: Arc<AtomicBool>,
    },
    RecompressUndo {
        journal_dir: PathBuf,
        transaction_id: String,
    },
    MediaSetReview {
        library: SharedLibrary,
        key: usize,
    },
    DiscLookup {
        library: SharedLibrary,
        game: i64,
    },
    /// Save "these files are discs 1..N of one game", as the player said.
    ConfirmDiscOrder {
        discs: Vec<PathBuf>,
        records: Vec<archivefs_core::media_set::MediaRecord>,
    },
    /// Remove the player's confirmation naming these discs.
    RemoveDiscOrder {
        discs: Vec<PathBuf>,
    },
    MissingPreview,
    /// The person's word that the games of these sudden losses are gone, then
    /// a fresh preview.
    MissingGone {
        losses: Vec<archivefs_core::catalogue_health::SuddenLoss>,
        /// Folder links whose storage the person replaced.
        storage: Vec<std::path::PathBuf>,
    },
    MissingApply {
        token: String,
    },
    MissingUndo {
        receipt: PathBuf,
    },
    /// Read-only: forget-missing receipts on disk that can still be undone.
    MissingReceipts,
    OpenFolder(PathBuf),
    /// Create the starter configuration the person confirmed, at `expected`.
    CreateStarterConfig {
        expected: PathBuf,
    },
    /// Create the configured mount root the person confirmed, `expected`.
    CreateMountRoot {
        expected: PathBuf,
    },
    /// The read-only Doctor report, as the text "Copy summary" copies.
    DoctorSummary,
    OpenDocument {
        path: PathBuf,
        expected: archivefs_core::manual_document::ManualDocumentId,
    },
    Save(super::preferences_saves::PreferencesSave),
    Restore,
    PlayingLibraryPreview {
        state: Box<PlayingLibraryPageState>,
        generation: u64,
        /// The Activity cancel flag: a preview only reads, so it may stop
        /// between files (Night Watch S11-04).
        cancel: Arc<AtomicBool>,
    },
    PlayingLibraryApply {
        state: Box<PlayingLibraryPageState>,
        generation: u64,
    },
    PlayingLibrarySpecial {
        state: Box<PlayingLibraryPageState>,
        generation: u64,
        kind: super::PlayingLibraryJobKind,
        cancel: Arc<std::sync::atomic::AtomicBool>,
    },
    CanonicalOrganisation {
        state: Box<crate::rom_organisation_page::RomOrganisationPageState>,
        generation: u64,
        kind: super::CanonicalOrganisationJobKind,
        cancel: Arc<AtomicBool>,
    },
    PersistentStateInventory {
        /// Roots a caller already has. The save locations on this computer
        /// are found by the worker, never on the page's thread.
        roots: Vec<archivefs_core::persistent_state_inventory::PersistentStateRoot>,
        /// The library's verified cartridge keys (EmuWiz's Snes9x folders
        /// are named by them).
        snes9x_keys: Vec<String>,
        /// When the page asked: the log says how long the check waited in
        /// the queue before it started.
        queued_at: std::time::Instant,
        /// Which loaded library `games` came from (its number on the Saves
        /// page): archive member names read for it are kept and reused until
        /// another library is loaded.
        library_stamp: u64,
        /// Which save change the page had seen when it asked (see
        /// `SavesStatesState::change_epoch`): a result from before a restore,
        /// Undo or copy is never taken as the state after it.
        change_epoch: u64,
        /// Set when a newer check or a save change makes this one pointless:
        /// it stops at its next step.
        cancel: Arc<AtomicBool>,
        /// The library's games, for states matched by file name.
        games: Vec<archivefs_core::save_library::state_names::Candidate>,
        /// Each game's title, for saves whose name reads like a game's.
        titles: Vec<(i64, String)>,
        generation: u64,
    },
    SaveSnapshotHistory {
        root: std::path::PathBuf,
        targets: Vec<super::save_snapshots::SnapshotTarget>,
        /// What the catalogue records about this game, for its backups taken
        /// before cheats (no game file is read).
        game_content: Option<archivefs_core::save_library::pre_cheat::CataloguedGame>,
        generation: u64,
    },
    /// What an Undo of a rename or move would do with saves made since
    /// (read-only, for its preview). Off the queue: it reads RetroArch's
    /// settings, the process list and the library.
    UndoCheck {
        id: String,
        number: u64,
        entry: Box<super::history_view::HistoryEntry>,
    },
    /// The drive check of battery saves listed only by their file name. Runs
    /// on its own thread: a drive that never answers holds up nothing else.
    UntiedSaveCheck {
        saves: Vec<(
            archivefs_core::persistent_state_inventory::StateEmulator,
            std::path::PathBuf,
        )>,
        key: (i64, u64),
    },
    CreateSaveSnapshot {
        root: std::path::PathBuf,
        target: super::save_snapshots::SnapshotTarget,
        /// On a drive EmuWiz cannot watch: runs off the shared queue, so a
        /// stalled read never holds up other work.
        off_queue: bool,
    },
    CardRestore(Box<super::card_restore::Job>),
    SaveTracking(super::save_tracking::Job),
    SingleFileRestore(Box<super::single_file_restore::Job>),
    XboxSaves(Box<super::xbox_saves::Job>),
    /// Copy a save from a drive EmuWiz cannot watch to a folder on this
    /// computer. Runs on its own thread: a stalled network read never holds
    /// up the other commands.
    SaveLocalCopy {
        original: std::path::PathBuf,
        folder: std::path::PathBuf,
        /// Where EmuWiz remembers its working copies.
        records: Option<std::path::PathBuf>,
    },
    /// Test only: holds the worker until `gate` is released, so queue order
    /// can be observed deterministically.
    #[cfg(test)]
    Block(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>),
    /// The same, among the page reads.
    #[cfg(test)]
    PageBlock(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>),
}

impl Command {
    /// The command's name, for the worker's timing line in the log.
    pub(super) fn label(&self) -> &'static str {
        match self {
            Command::ReconcileLibrary { .. } => "ReconcileLibrary",
            Command::ReconcileHash { .. } => "ReconcileHash",
            Command::ReconcileSupportCheck { .. } => "ReconcileSupportCheck",
            Command::Load { .. } => "Load",
            Command::EnvironmentCheck => "EnvironmentCheck",
            Command::DatabaseFacts => "DatabaseFacts",
            Command::LoadRommLibrary => "LoadRommLibrary",
            Command::NativeRomm(..) => "NativeRomm",
            Command::RommOperation { .. } => "RommOperation",
            Command::Filter { .. } => "Filter",
            Command::RenewGames { .. } => "RenewGames",
            Command::RenewMark { .. } => "RenewMark",
            Command::BuildProblemSummary { .. } => "BuildProblemSummary",
            Command::Detail { .. } => "Detail",
            Command::Verify { .. } => "Verify",
            Command::ScanDuplicates { .. } => "ScanDuplicates",
            Command::LoadIdentityKnowledge { .. } => "LoadIdentityKnowledge",
            Command::ChooseTitle { .. } => "ChooseTitle",
            Command::UndoTitleChoice { .. } => "UndoTitleChoice",
            Command::AssignSystem { .. } => "AssignSystem",
            Command::FolderSystems { .. } => "FolderSystems",
            Command::LookAtFolderNames => "LookAtFolderNames",
            Command::LibraryFolders { .. } => "LibraryFolders",
            Command::ClearSystem { .. } => "ClearSystem",
            Command::TitleChoices { .. } => "TitleChoices",
            Command::PrepareDuplicateRepair { .. } => "PrepareDuplicateRepair",
            Command::ApplyDuplicateRepair { .. } => "ApplyDuplicateRepair",
            Command::ApplyDuplicateGroups { .. } => "ApplyDuplicateGroups",
            Command::UndoDuplicateRepair { .. } => "UndoDuplicateRepair",
            Command::RemoveQuarantined { .. } => "RemoveQuarantined",
            Command::EarlierQuarantined(_) => "EarlierQuarantined",
            Command::PassOnQuarantined { .. } => "PassOnQuarantined",
            Command::LoadRepairHistory => "LoadRepairHistory",
            Command::LooseChecksums { .. } => "LooseChecksums",
            Command::ZipLooseScan { .. } => "ZipLooseScan",
            Command::EquivalentScan { .. } => "EquivalentScan",
            Command::EquivalentApply { .. } => "EquivalentApply",
            Command::StorageReview { .. } => "StorageReview",
            Command::Recompress { .. } => "Recompress",
            Command::RecompressUndo { .. } => "RecompressUndo",
            Command::MediaSetReview { .. } => "MediaSetReview",
            Command::DiscLookup { .. } => "DiscLookup",
            Command::ConfirmDiscOrder { .. } => "ConfirmDiscOrder",
            Command::RemoveDiscOrder { .. } => "RemoveDiscOrder",
            Command::MissingPreview => "MissingPreview",
            Command::MissingGone { .. } => "MissingGone",
            Command::MissingApply { .. } => "MissingApply",
            Command::MissingUndo { .. } => "MissingUndo",
            Command::MissingReceipts => "MissingReceipts",
            Command::OpenFolder(..) => "OpenFolder",
            Command::CreateStarterConfig { .. } => "CreateStarterConfig",
            Command::CreateMountRoot { .. } => "CreateMountRoot",
            Command::DoctorSummary => "DoctorSummary",
            Command::OpenDocument { .. } => "OpenDocument",
            Command::Save(..) => "Save",
            Command::Restore => "Restore",
            Command::PlayingLibraryPreview { .. } => "PlayingLibraryPreview",
            Command::PlayingLibraryApply { .. } => "PlayingLibraryApply",
            Command::PlayingLibrarySpecial { .. } => "PlayingLibrarySpecial",
            Command::CanonicalOrganisation { .. } => "CanonicalOrganisation",
            Command::PersistentStateInventory { .. } => "PersistentStateInventory",
            Command::SaveSnapshotHistory { .. } => "SaveSnapshotHistory",
            Command::CreateSaveSnapshot { .. } => "CreateSaveSnapshot",
            Command::CardRestore(..) => "CardRestore",
            Command::SaveTracking(..) => "SaveTracking",
            Command::SingleFileRestore(..) => "SingleFileRestore",
            Command::XboxSaves(..) => "XboxSaves",
            Command::SaveLocalCopy { .. } => "SaveLocalCopy",
            Command::UntiedSaveCheck { .. } => "UntiedSaveCheck",
            Command::UndoCheck { .. } => "UndoCheck",
            #[cfg(test)]
            Command::Block(..) => "Block",
            #[cfg(test)]
            Command::PageBlock(..) => "PageBlock",
        }
    }

    /// How this command changes what the Save Centre lists (review C B2,
    /// B3). Every card, Xbox, single-file and save-tracking job is named
    /// (a new one must be placed here); the remaining commands do not touch
    /// saves, memory cards or the remembered choices (`_ => None`, L3).
    pub(super) fn save_change(&self) -> SaveChange {
        use super::card_restore::Job as Card;
        use super::card_restore::panel::PanelJob as Panel;
        use super::single_file_restore::Job as Single;
        use super::xbox_saves::Job as Xbox;
        match self {
            Command::CardRestore(job) => match &**job {
                // Writes to a memory card.
                Card::Apply { .. } | Card::Undo { .. } => SaveChange::WhileRunning,
                Card::Panel(panel) => match panel {
                    // Finishes or undoes an interrupted restore on a card.
                    Panel::Recover { .. } | Panel::Undo { .. } => SaveChange::WhileRunning,
                    // Records, reviews and the backup store only.
                    Panel::Records { .. }
                    | Panel::Review { .. }
                    | Panel::MarkReviewed { .. }
                    | Panel::Storage { .. }
                    | Panel::Retire { .. } => SaveChange::None,
                },
                // Reads cards, or writes a backup of one.
                Card::History { .. }
                | Card::Create { .. }
                | Card::Inspect { .. }
                | Card::Prepare { .. } => SaveChange::None,
            },
            Command::XboxSaves(job) => match &**job {
                // Writes into the console's drive.
                Xbox::Restore { .. } | Xbox::Undo(..) => SaveChange::WhileRunning,
                // Reads the drive, or writes or removes a backup of it.
                Xbox::Read
                | Xbox::Export { .. }
                | Xbox::Backup { .. }
                | Xbox::Preview { .. }
                | Xbox::Delete { .. }
                | Xbox::MeasureGame { .. }
                | Xbox::BackupGame { .. }
                | Xbox::ListGameBackups { .. } => SaveChange::None,
            },
            Command::SingleFileRestore(job) => {
                // A step checked against the game shown counts as the step
                // it carries.
                let mut job = &**job;
                while let Single::Checked { job: inner, .. } = job {
                    job = inner;
                }
                match job {
                    Single::Apply { .. }
                    | Single::Undo { .. }
                    | Single::UndoKeepingNewer { .. }
                    | Single::Checked { .. } => SaveChange::WhileRunning,
                    Single::Prepare { .. } => SaveChange::None,
                }
            }
            // A new copy, or a remembered choice: listed once finished. A
            // copy from a drive that hangs never holds up the checks (R3).
            Command::SaveLocalCopy { .. } => SaveChange::OnceFinished,
            // Each writes the save-tracking or choices files whole from what
            // the page holds.
            Command::SaveTracking(job) => match job {
                super::save_tracking::Job::Confirm { .. }
                | super::save_tracking::Job::Withdraw { .. }
                | super::save_tracking::Job::RememberStateChoices(..) => SaveChange::WritesChoices,
            },
            _ => SaveChange::None,
        }
    }

    /// Only read, for the page being looked at: see [`super::page_reads`].
    pub(super) fn is_page_read(&self) -> bool {
        use super::{confirmed_folders_page as systems, library_folders_page as folders};
        match self {
            Command::Detail { .. }
            | Command::DiscLookup { .. }
            | Command::LoadIdentityKnowledge { .. }
            | Command::BuildProblemSummary { .. } => true,
            Command::FolderSystems { action } => matches!(
                action,
                systems::FolderAction::Load
                    | systems::FolderAction::Review(..)
                    | systems::FolderAction::Effect(..)
            ),
            Command::LibraryFolders { action } => matches!(action, folders::FolderAction::Load),
            #[cfg(test)]
            Command::PageBlock(..) => true,
            _ => false,
        }
    }

    /// The same page read once more, for those that open the database.
    pub(super) fn read_again(&self) -> Option<Self> {
        match self {
            Command::Detail { game, generation } => Some(Command::Detail {
                game: game.clone(),
                generation: *generation,
            }),
            Command::LoadIdentityKnowledge { archive_id } => Some(Command::LoadIdentityKnowledge {
                archive_id: *archive_id,
            }),
            Command::FolderSystems { action } if self.is_page_read() => {
                Some(Command::FolderSystems {
                    action: action.clone(),
                })
            }
            Command::LibraryFolders { action } if self.is_page_read() => {
                Some(Command::LibraryFolders {
                    action: action.clone(),
                })
            }
            _ => None,
        }
    }

    /// Commands that run on their own thread beside the queue: each only
    /// reads for a long time and needs nothing the queued commands change.
    pub(super) fn runs_beside_queue(&self) -> bool {
        matches!(
            self,
            Command::ZipLooseScan { .. }
                | Command::LooseChecksums { .. }
                | Command::SaveLocalCopy { .. }
                | Command::UntiedSaveCheck { .. }
                // History's Undo check reads files and RetroArch's settings.
                | Command::UndoCheck { .. }
                | Command::CreateSaveSnapshot {
                    off_queue: true,
                    ..
                }
        ) || matches!(
            self,
            // It only reads (settings, emulators, catalogues) and needs
            // nothing the queue changes; in front of the library load
            // it held every first opening of the game list for seconds.
            Command::EnvironmentCheck
                // The Save Centre check only reads save folders, the
                // person's remembered choices and (read-only) member names;
                // its one write is its own last-check file, written whole.
                // Behind a library load it waited 29 s (2026-12-23).
                | Command::PersistentStateInventory { .. }
        ) || matches!(
            self,
            Command::CardRestore(job)
                if matches!(**job, super::card_restore::Job::Create { off_queue: true, .. })
        ) || matches!(
            self,
            // One Xbox game's backup reads the whole drive twice.
            Command::XboxSaves(job)
                if matches!(
                    **job,
                    super::xbox_saves::Job::MeasureGame { .. }
                        | super::xbox_saves::Job::BackupGame { .. }
                )
        )
    }

    /// Undo and recovery commands jump the queue: they run before any other
    /// command still waiting, though never alongside one (Night Watch S11-04).
    /// They are all small, and a person asking to put something back should
    /// not wait behind a long preview queued earlier.
    pub(super) fn is_recovery(&self) -> bool {
        matches!(
            self,
            Command::UndoDuplicateRepair { .. }
                | Command::MissingUndo { .. }
                | Command::CanonicalOrganisation {
                    kind: super::CanonicalOrganisationJobKind::Rollback,
                    ..
                }
                | Command::PlayingLibrarySpecial {
                    kind: super::PlayingLibraryJobKind::Rollback
                        | super::PlayingLibraryJobKind::RollbackRomm
                        | super::PlayingLibraryJobKind::RollbackRetroDeck
                        | super::PlayingLibraryJobKind::RecoverEsde,
                    ..
                }
        )
    }
}

pub(super) enum Payload {
    IdentityKnowledge {
        archive_id: i64,
        knowledge: Option<super::identity_review::DatKnowledge>,
    },
    SystemCleared {
        archive_id: i64,
    },
    SystemAssigned {
        archive_id: i64,
    },
    TitleChosen {
        archive_id: i64,
    },
    TitleChoiceUndone {
        archive_id: i64,
    },
    TitlesSaved(super::identify_games_page::TitlesSaved),
    FolderSystems(super::confirmed_folders_page::FolderSystems),
    /// What the quiet look at folder names did, if anything.
    FolderNamesLooked {
        note: Option<String>,
        /// PlayStation packages put back under the system of their folder.
        packages: usize,
        /// The library on screen does not hold what the look changed.
        read_again: bool,
    },
    LibraryFolders(super::library_folders_page::LibraryFolders),
    Library(SharedLibrary),
    Environment(crate::gui_v2::environment::EnvironmentSnapshot),
    DatabaseFacts(crate::gui_v2::environment::DatabaseFacts),
    /// A confirmed setup action finished; the plain sentence to show.
    SetupCreated(String),
    DoctorSummary(String),
    RommLibrary(crate::gui_v2::romm_library::RommBrowserSnapshot),
    RommOperation {
        operation: crate::romm_source::RommOperation,
        outcome: Box<crate::romm_source::RommOperationOutcome>,
        snapshot: Option<crate::gui_v2::romm_library::RommBrowserSnapshot>,
    },
    Filter {
        indices: Vec<usize>,
        generation: u64,
    },
    /// The library with those games renewed; `None` when it has to be read
    /// as a whole.
    GamesRenewed(Option<SharedLibrary>),
    ProblemSummary(Arc<ProblemSummary>),
    Detail {
        detail: Detail,
        generation: u64,
    },
    Verification(VerificationResult),
    Duplicates(DuplicateReport),
    /// The ticked groups of a list made from saved checksums, compared now.
    DuplicatesCompared(DuplicateReport),
    DuplicatePreview(Box<DuplicateRepairPreview>),
    DuplicateApplied(Box<DuplicateRepairRecord>),
    DuplicateGroupsApplied(Box<super::duplicates_bulk::Outcome>),
    DuplicateUndone(Box<super::duplicate_undo::DuplicateUndoResult>),
    QuarantinedRemoved(Box<super::quarantine_page::Removed>),
    EarlierQuarantined(Result<Vec<archivefs_core::repair::quarantine_handover::Earlier>, String>),
    QuarantinedPassedOn(
        Box<(
            super::quarantine_earlier::Work,
            Result<archivefs_core::repair::quarantine_handover::Passed, String>,
        )>,
    ),
    RepairHistory {
        duplicates: Vec<DuplicateRepairRecord>,
        playing_libraries: Vec<archivefs_core::dat::rename_apply::model::RenameTransaction>,
        organisations: Vec<archivefs_core::dat::rename_apply::model::RenameTransaction>,
        mame_reconstructions: Vec<archivefs_core::dat::rename_apply::model::RenameTransaction>,
        evidence: Vec<archivefs_core::dat::rename_apply::seal::JournalEvidence>,
        /// Renames EmuWiz ended in the middle of, read with History.
        interrupted_renames: Vec<super::organise::InterruptedRename>,
        /// What a deletion cut off in the middle came to, in words.
        cut_off: Option<String>,
    },
    /// The rename history could not be read at all (its folder unknown).
    RepairHistoryFailed(String),
    LooseChecksums(archivefs_core::repair::loose_checksums::ChecksumReport),
    ZipLooseScan(Box<archivefs_core::repair::archive_loose_scan::ArchiveLooseScanReport>),
    EquivalentScan(Box<super::equivalent_duplicates::EquivalentScan>),
    EquivalentApplied(Box<DuplicateRepairRecord>),
    StorageReview(Box<super::storage_review::StorageReview>),
    Recompressed(Box<super::storage_recompress::Done>),
    RecompressUndone(String),
    /// `None`: the check was stopped, so there is no new answer.
    Reconciliation(Option<Arc<super::library_reconciliation::View>>),
    ReconciliationHashes(super::library_reconciliation::HashRun),
    ReconciliationSupportCheck(Box<super::library_reconciliation::SupportCheckRun>),
    MediaSetReview(Box<super::media_sets::MediaSetReview>),
    DiscLookup(Option<Box<super::game_detail_facts::DiscLookup>>),
    /// A player's disc order was saved or removed; what to say.
    DiscOrderChanged(String),
    MissingPreview(Box<archivefs_core::catalogue_health::ForgetMissingPlan>),
    MissingApplied(Box<archivefs_core::catalogue_health::ForgetMissingResult>),
    MissingUndone(usize),
    MissingReceipts(Vec<archivefs_core::catalogue_health::ForgetMissingReceiptSummary>),
    Preferences(Preferences),
    Done,
    PlayingLibraryPreview {
        state: Box<PlayingLibraryPageState>,
        generation: u64,
    },
    PlayingLibraryApply {
        state: Box<PlayingLibraryPageState>,
        generation: u64,
    },
    PlayingLibrarySpecial {
        state: Box<PlayingLibraryPageState>,
        generation: u64,
        kind: super::PlayingLibraryJobKind,
    },
    CanonicalOrganisation {
        state: Box<crate::rom_organisation_page::RomOrganisationPageState>,
        generation: u64,
        kind: super::CanonicalOrganisationJobKind,
    },
    PersistentStateInventory {
        inventory: archivefs_core::persistent_state_inventory::PersistentStateInventory,
        cheat_failures: Vec<archivefs_core::sram_provenance::CheatTrackingFailure>,
        adoption_offers: Vec<archivefs_core::sram_provenance::AdoptionOffer>,
        adopted: Vec<archivefs_core::sram_provenance::AdoptedSave>,
        /// The person's remembered game choices for states, as read by the
        /// worker, and each listed state's file-name match.
        state_names: archivefs_core::save_library::state_names::Associations,
        name_matches: super::saves_states::NameMatches,
        suggestions: super::saves_states::NameSuggestions,
        content_hints: super::save_content_hints::ContentHints,
        /// When each listed save last changed (seconds since the epoch), read
        /// by the worker: the Save Centre shows dates, and the page thread
        /// never touches a file.
        modified: super::save_centre_rows::Modified,
        /// Save folders left out because their storage did not answer: the
        /// saves listed there before are kept, marked as not checked.
        silent: Vec<std::path::PathBuf>,
        /// Emulators (by name) whose settings could not be read in time: the
        /// saves listed for them before are kept the same way.
        silent_emulators: Vec<String>,
        /// Each disconnected save folder with its drive: the page offers to
        /// forget the drive (records only).
        disconnected: Vec<(std::path::PathBuf, std::path::PathBuf)>,
        /// The console of each RetroArch memory card, read from its header by
        /// the worker, so its row can show the right card.
        card_looks: super::save_centre_rows::CardLooks,
        change_epoch: u64,
        generation: u64,
    },
    /// A save check stopped early: a newer one, or a save change, made it
    /// pointless. Nothing is shown from it.
    SaveCheckSuperseded,
    SaveTracking(Result<String, String>),
    SaveSnapshotHistory {
        report: super::save_snapshots::SnapshotReport,
        generation: u64,
    },
    SaveSnapshotCreated {
        result: Result<String, String>,
    },
    CardRestore(Box<super::card_restore::Outcome>),
    SingleFileRestore(Box<super::single_file_restore::Outcome>),
    XboxSaves(Box<super::xbox_saves::Outcome>),
    SaveLocalCopy {
        original: std::path::PathBuf,
        result: Result<
            archivefs_core::save_storage_guard::LocalCopy,
            archivefs_core::save_storage_guard::CopyStopped,
        >,
    },
    UndoCheck {
        id: String,
        number: u64,
        preview: Box<super::history_view::UndoPreview>,
        outlook: Option<
            Result<archivefs_core::dat::rom_organisation::game_rename::UndoSaveOutlook, String>,
        >,
    },
    UntiedSaveCheck {
        checked: std::collections::BTreeMap<
            std::path::PathBuf,
            Option<archivefs_core::save_storage_guard::UnwatchableSave>,
        >,
        key: (i64, u64),
    },
}

#[derive(Clone, Debug)]
pub(super) struct DuplicateRepairPreview {
    pub group: archivefs_core::repair::ExactDuplicateGroup,
    pub proposals: Vec<archivefs_core::repair::RepairProposal>,
    pub trusted_root: PathBuf,
    pub journal_dir: PathBuf,
    /// Every file the check matched; see `DuplicateReport::matched`.
    pub matched: Arc<Vec<PathBuf>>,
}

#[derive(Clone, Debug)]
pub(super) struct DuplicateRepairRecord {
    pub transaction: archivefs_core::dat::rename_apply::model::RenameTransaction,
    pub trusted_root: PathBuf,
    pub journal_dir: PathBuf,
}

#[allow(clippy::large_enum_variant)]
pub(super) enum Event {
    Started(u64),
    Progress {
        id: u64,
        progress: super::activity::JobProgress,
    },
    Finished {
        id: u64,
        outcome: Result<Payload, String>,
    },
    /// Before a load's first part: the cards remembered from the last
    /// complete list, for the Library shelf only (see `start_page`).
    StartPage {
        id: u64,
        page: Box<super::start_page::StartPage>,
    },
    /// A library load's first part: every game, its catalogue results still
    /// to come. The same load then finishes with the whole library.
    FirstRows {
        id: u64,
        library: SharedLibrary,
    },
    /// The rest of that load failed: the same rows, no longer waiting and
    /// verified by nothing. The load then finishes with its error.
    RestFailed {
        id: u64,
        library: SharedLibrary,
    },
}

#[derive(Clone, Debug, Default)]
pub(super) struct VerificationResult {
    pub platform: String,
    pub matched: usize,
    pub attention: usize,
    pub unknown: usize,
    pub missing: usize,
    pub total: usize,
    pub statuses: HashMap<i64, String>,
}

/// The two waiting lines for the one worker: recovery commands first, then
/// everything else in the order it was asked for. One token per queued
/// command travels over `wake`, so the worker never spins and exits when the
/// `Backend` is dropped.
#[derive(Default)]
struct Queues {
    recovery: std::collections::VecDeque<(u64, Command)>,
    ordinary: std::collections::VecDeque<(u64, Command)>,
}

impl Queues {
    fn push(&mut self, id: u64, command: Command) {
        if command.is_recovery() {
            self.recovery.push_back((id, command));
        } else {
            self.ordinary.push_back((id, command));
        }
    }
    fn pop(&mut self) -> Option<(u64, Command)> {
        self.recovery
            .pop_front()
            .or_else(|| self.ordinary.pop_front())
    }
    fn waiting(&self) -> usize {
        self.recovery.len() + self.ordinary.len()
    }
}

/// The game list's own lane. Sorting and searching the list works only on
/// the library snapshot each request carries (no database, no files), so it
/// needs nothing the queue's other commands change. Waiting behind them is
/// what kept a large library's first list on "Updating results…" for
/// seconds after the library itself had loaded. Only the newest request
/// waits: a newer one replaces an older one that has not started.
#[derive(Default)]
struct ListLaneSlot {
    waiting: Option<(u64, Command)>,
    closed: bool,
}

type ListLane = Arc<(std::sync::Mutex<ListLaneSlot>, std::sync::Condvar)>;

impl ListLaneSlot {
    /// Puts `request` in line and returns the one it replaced, if any.
    fn replace(&mut self, request: (u64, Command)) -> Option<(u64, Command)> {
        self.waiting.replace(request)
    }
}

/// Runs the game list's requests one at a time until the backend closes.
fn run_list_lane(lane: ListLane, answers: Sender<Event>, context: eframe::egui::Context) {
    loop {
        let (id, command) = {
            let (slot, ready) = &*lane;
            let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if slot.closed {
                    return;
                }
                if let Some(request) = slot.waiting.take() {
                    break request;
                }
                slot = ready
                    .wait(slot)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        if answers.send(Event::Started(id)).is_err() {
            return;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute(id, command, &answers)
        }))
        .unwrap_or_else(|_| Err("The background operation stopped unexpectedly.".into()));
        if answers.send(Event::Finished { id, outcome }).is_err() {
            return;
        }
        context.request_repaint();
    }
}

/// The answer for a list request a newer one replaced before it started:
/// every request is answered once, and its generation is older than the
/// window's, so its (empty) list is never shown.
fn replaced_list_answer(id: u64, command: Command) -> Option<Event> {
    match command {
        Command::Filter { generation, .. } => Some(Event::Finished {
            id,
            outcome: Ok(Payload::Filter {
                indices: Vec::new(),
                generation,
            }),
        }),
        _ => None,
    }
}

/// The id the game list's requests are sent with: never an activity's (they
/// count up from 1), so the list's own failure can be told from others'.
pub(super) const LIST_REQUEST_ID: u64 = u64::MAX - 1;

pub(super) struct Backend {
    queues: Arc<std::sync::Mutex<Queues>>,
    list_lane: ListLane,
    /// Answers for replaced list requests, from the window's side.
    list_answers: Option<Sender<Event>>,
    #[cfg_attr(not(test), allow(dead_code))]
    list_worker: Option<std::thread::JoinHandle<()>>,
    page_reads: super::page_reads::PageReads,
    /// `None` when it could not be started: the queue then reads the pages.
    page_reader: Option<std::thread::JoinHandle<()>>,
    wake: Sender<()>,
    /// Test seam: a raw request channel standing in for the worker, so a
    /// test can read the exact command the App sent. Never set in production.
    raw: Option<Sender<(u64, Command)>>,
    pub rx: Receiver<Event>,
    /// The worker thread, owned so a test fixture can stop and join it (see
    /// `Drop` below) instead of leaking work into the next test. Production
    /// never joins: closing the window must not wait for a running job.
    #[cfg_attr(not(test), allow(dead_code))]
    worker: Option<std::thread::JoinHandle<()>>,
}

/// [`spawn_worker`] for a configured (for example named) `thread::Builder`:
/// `builder.spawn_worker_thread(f)` is exactly `builder.spawn(f)` in shipped
/// builds; test builds also hand the worker the test's data scope.
pub(crate) trait SpawnWorkerThread {
    fn spawn_worker_thread<F, T>(self, work: F) -> std::io::Result<std::thread::JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static;
}

impl SpawnWorkerThread for std::thread::Builder {
    fn spawn_worker_thread<F, T>(self, work: F) -> std::io::Result<std::thread::JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        #[cfg(test)]
        let data_scope = archivefs_core::test_environment::current_test_data_scope();
        self.spawn(move || {
            #[cfg(test)]
            archivefs_core::test_environment::enter_test_data_scope(data_scope);
            crate::launch_readiness_page::allow_file_reads_on_this_thread();
            work()
        })
    }
}

/// Starts a GUI v2 background worker thread. In the application this is
/// exactly `std::thread::spawn`. In tests the worker also inherits the calling
/// test's own data directory (`archivefs_core::test_environment::
/// isolate_test_data`), so work a test starts reads and writes that test's
/// library database - never one another test left in the shared test home.
pub(crate) fn spawn_worker<F, T>(work: F) -> std::thread::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    #[cfg(test)]
    let data_scope = archivefs_core::test_environment::current_test_data_scope();
    std::thread::spawn(move || {
        #[cfg(test)]
        archivefs_core::test_environment::enter_test_data_scope(data_scope);
        crate::launch_readiness_page::allow_file_reads_on_this_thread();
        work()
    })
}

/// Names the calling worker (at most 15 bytes are kept), so that a system
/// monitor shows which background work is busy.
pub(crate) fn name_this_worker(name: &std::ffi::CStr) {
    #[cfg(target_os = "linux")]
    // SAFETY: `name` ends in NUL and outlives the call, which copies it.
    unsafe {
        libc::prctl(libc::PR_SET_NAME, name.as_ptr());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = name;
}

/// The app is closing: no installed-games retry starts or continues.
#[cfg(not(test))]
impl Drop for Backend {
    fn drop(&mut self) {
        super::installed_retry::RETRIER.close();
        self.close_list_lane();
        self.page_reads.close();
    }
}

/// Test teardown: a dropped fixture stops its worker deterministically.
/// Queued commands that never started are discarded, the wake channel is
/// closed so the worker's loop ends, and the drop waits for the one command
/// already running (if any) to finish, so no work outlives its test.
#[cfg(test)]
impl Drop for Backend {
    fn drop(&mut self) {
        self.close_list_lane();
        self.page_reads.close();
        for lane in [self.list_worker.take(), self.page_reader.take()] {
            if let Some(lane) = lane
                && !std::thread::panicking()
            {
                let _ = lane.join();
            }
        }
        let Some(worker) = self.worker.take() else {
            return;
        };
        if std::thread::panicking() {
            // The test already failed. A command it left running (for
            // example one blocked on a gate the test never released) may
            // never finish, so joining could hang the whole binary instead of
            // reporting the failure: detach, as the shipped app does.
            return;
        }
        {
            let mut queues = self
                .queues
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queues.recovery.clear();
            queues.ordinary.clear();
        }
        self.wake = mpsc::channel().0;
        // A panic inside a command was already turned into an answer; a panic
        // here would only repeat it while the test is unwinding.
        let _ = worker.join();
    }
}

/// Runs `work` and contains a panic in it (a third-party decoder's, say) at
/// the worker's edge.
pub(super) fn contained(work: impl FnOnce() -> Result<Payload, String>) -> Result<Payload, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err("The background operation stopped unexpectedly.".into()))
}

impl Backend {
    pub fn start(context: eframe::egui::Context) -> Self {
        *WINDOW.lock().unwrap_or_else(|held| held.into_inner()) = Some(context.clone());
        let (wake, tokens) = mpsc::channel::<()>();
        let (answers, rx) = mpsc::channel();
        let queues = Arc::new(std::sync::Mutex::new(Queues::default()));
        let list_lane = ListLane::default();
        let list_worker = {
            let (lane, sent, repaint) = (Arc::clone(&list_lane), answers.clone(), context.clone());
            std::thread::Builder::new()
                .name("game-list".into())
                .spawn_worker_thread(move || run_list_lane(lane, sent, repaint))
                .ok()
        };
        let page_reads = super::page_reads::PageReads::default();
        let page_reader = {
            let (lane, sent, repaint) = (page_reads.clone(), answers.clone(), context.clone());
            std::thread::Builder::new()
                .name("page-reads".into())
                .spawn_worker_thread(move || lane.run(sent, repaint))
                .ok()
        };
        let list_answers = list_worker.is_some().then(|| answers.clone());
        let worker_queues = Arc::clone(&queues);
        // A retried installed-games refresh that ends wakes the window.
        let wake_window = context.clone();
        super::installed_retry::RETRIER.on_end(Box::new(move || wake_window.request_repaint()));
        let worker = spawn_worker(move || {
            while tokens.recv().is_ok() {
                // One token was sent per queued command, so there is always
                // something to take; recovery work is taken first.
                let Some((id, command)) = worker_queues
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .pop()
                else {
                    continue;
                };
                if answers.send(Event::Started(id)).is_err() {
                    break;
                }
                context.request_repaint();
                // What the worker does and for how long: a page waiting for
                // its answer waits for everything queued before it.
                let label = command.label();
                let began = std::time::Instant::now();
                let behind = worker_queues
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .waiting();
                // It can read for a long time and needs nothing the other commands
                // change, so browsing and searching do not wait behind it.
                if command.runs_beside_queue() {
                    let (sent, repaint) = (answers.clone(), context.clone());
                    let started = std::thread::Builder::new().spawn_worker_thread(move || {
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                execute(id, command, &sent)
                            }))
                            .unwrap_or_else(|_| {
                                Err("The background operation stopped unexpectedly.".into())
                            });
                        let _ = sent.send(Event::Finished { id, outcome });
                        repaint.request_repaint();
                    });
                    if let Err(error) = started {
                        let outcome = Err(format!("The check could not start: {error}"));
                        let _ = answers.send(Event::Finished { id, outcome });
                        context.request_repaint();
                    }
                    continue;
                }
                // Contain third-party decoder/backend panics at the worker boundary.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute(id, command, &answers)
                }))
                .unwrap_or_else(|_| Err("The background operation stopped unexpectedly.".into()));
                log::debug!(
                    "Background worker: {label} took {} ms ({behind} more waiting)",
                    began.elapsed().as_millis()
                );
                if answers.send(Event::Finished { id, outcome }).is_err() {
                    break;
                }
                context.request_repaint();
            }
        });
        Self {
            queues,
            list_lane,
            list_answers,
            list_worker,
            page_reads,
            page_reader,
            wake,
            raw: None,
            rx,
            worker: Some(worker),
        }
    }
    /// A backend whose "worker" is the test: every command goes straight to
    /// `requests`, and the test answers on the paired `Event` sender.
    #[cfg(test)]
    pub fn with_channels(requests: Sender<(u64, Command)>, rx: Receiver<Event>) -> Self {
        let (wake, _) = mpsc::channel();
        Self {
            queues: Arc::new(std::sync::Mutex::new(Queues::default())),
            list_lane: ListLane::default(),
            list_answers: None,
            list_worker: None,
            page_reads: Default::default(),
            page_reader: None,
            wake,
            raw: Some(requests),
            rx,
            worker: None,
        }
    }
    /// A backend whose worker is gone: every command is refused before it can
    /// run. Tests use it so nothing reaches the real catalogue or sources.
    #[cfg(test)]
    pub fn disconnected() -> Self {
        let (wake, _) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        Self {
            queues: Arc::new(std::sync::Mutex::new(Queues::default())),
            list_lane: ListLane::default(),
            list_answers: None,
            list_worker: None,
            page_reads: Default::default(),
            page_reader: None,
            wake,
            raw: None,
            rx,
            worker: None,
        }
    }
    /// Ends the game list's lane: a request still waiting is dropped and the
    /// one running finishes on its own; nothing waits for it.
    fn close_list_lane(&self) {
        let (slot, ready) = &*self.list_lane;
        let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.closed = true;
        slot.waiting = None;
        ready.notify_all();
    }

    pub fn send(&self, id: u64, command: Command) -> Result<(), String> {
        const GONE: &str = "The background worker is unavailable. Close and reopen GUI v2; your games have not been changed.";
        if let Some(raw) = &self.raw {
            return raw.send((id, command)).map_err(|_| GONE.into());
        }
        if matches!(command, Command::Filter { .. })
            && let Some(answers) = &self.list_answers
        {
            let (slot, ready) = &*self.list_lane;
            let replaced = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .replace((id, command));
            ready.notify_one();
            if let Some((old, command)) = replaced
                && let Some(answer) = replaced_list_answer(old, command)
            {
                let _ = answers.send(answer);
            }
            return Ok(());
        }
        if self.page_reader.is_some() && command.is_page_read() {
            self.page_reads.add(id, command);
            return Ok(());
        }
        self.queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(id, command);
        if self.wake.send(()).is_err() {
            // Nobody will ever take it; do not leave it waiting forever.
            let mut queues = self
                .queues
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queues.recovery.retain(|(queued, _)| *queued != id);
            queues.ordinary.retain(|(queued, _)| *queued != id);
            return Err(GONE.into());
        }
        Ok(())
    }
}

/// Once per run, at the first library load: removes the unfinished safety
/// copies an earlier EmuWiz left when it was closed during one (only its own
/// temporary name, nothing in use; see
/// `archivefs_core::remove_unfinished_library_backups`). On its own thread, so
/// neither the load nor closing waits for it.
fn clear_unfinished_safety_copies(path: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let started = std::time::SystemTime::now();
    ONCE.call_once(|| {
        let path = path.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("unfinished-copies".into())
            .spawn_worker_thread(move || {
                archivefs_core::remove_unfinished_library_backups(&path, started);
            });
    });
}

/// The window of the last started backend: woken when a load sends a part
/// before it finishes, so a page without animation shows it at once.
static WINDOW: std::sync::Mutex<Option<eframe::egui::Context>> = std::sync::Mutex::new(None);

pub(super) fn wake_window() {
    if let Some(window) = WINDOW
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .as_ref()
    {
        window.request_repaint();
    }
}

pub(super) fn execute(
    id: u64,
    command: Command,
    answers: &Sender<Event>,
) -> Result<Payload, String> {
    match command {
        Command::NativeRomm(work) => {
            super::native_workflows::native_romm::run(*work);
            Ok(Payload::Done)
        }
        Command::LooseChecksums { files, cancel } => {
            let mut send = |progress| {
                let _ = answers.send(Event::Progress { id, progress });
            };
            let mut reporter = archivefs_core::job_progress::ProgressReporter::new(&mut send);
            let record = archivefs_core::repair::loose_checksums::ChecksumRecord::default_place()?;
            Ok(Payload::LooseChecksums(
                archivefs_core::repair::loose_checksums::calculate_missing(
                    &files,
                    &record,
                    &cancel,
                    &mut reporter,
                )?,
            ))
        }
        Command::ZipLooseScan { mut files, cancel } => {
            let mut send = |progress| {
                let _ = answers.send(Event::Progress { id, progress });
            };
            let mut reporter = archivefs_core::job_progress::ProgressReporter::new(&mut send);
            Ok(Payload::ZipLooseScan(Box::new(
                super::zip_loose_duplicates::scan(
                    &mut files,
                    // Without the record the check only knows fewer checksums.
                    archivefs_core::repair::loose_checksums::ChecksumRecord::default_place()
                        .ok()
                        .as_ref(),
                    &cancel,
                    &mut reporter,
                )?,
            )))
        }
        Command::EquivalentScan { kind, cancel } => Ok(Payload::EquivalentScan(Box::new(
            super::equivalent_duplicates::scan(kind, &cancel)?,
        ))),
        Command::EquivalentApply { group } => Ok(Payload::EquivalentApplied(Box::new(
            super::equivalent_duplicates::apply(&group)?,
        ))),
        Command::MediaSetReview { library, key } => Ok(Payload::MediaSetReview(Box::new(
            super::media_sets::analyse(&library, key),
        ))),
        Command::DiscLookup { library, game } => Ok(Payload::DiscLookup(
            super::game_detail_facts::look_up(&library, game).map(Box::new),
        )),
        Command::ConfirmDiscOrder { discs, records } => {
            let database = default_database_path().map_err(|error| error.to_string())?;
            Ok(Payload::DiscOrderChanged(
                super::media_sets::confirm_disc_order(&database, &discs, &records)?,
            ))
        }
        Command::RemoveDiscOrder { discs } => {
            let database = default_database_path().map_err(|error| error.to_string())?;
            Ok(Payload::DiscOrderChanged(
                super::media_sets::remove_disc_order(&database, &discs)?,
            ))
        }
        Command::ReconcileLibrary {
            library,
            hashes,
            source,
            cancel,
        } => super::library_reconciliation::run_reconcile(&library, &hashes, &source, &cancel),
        Command::ReconcileHash {
            roots,
            requests,
            cancel,
        } => {
            let mut send = |progress| {
                let _ = answers.send(Event::Progress { id, progress });
            };
            Ok(Payload::ReconciliationHashes(
                super::library_reconciliation::run_hashing(&roots, &requests, &cancel, &mut send),
            ))
        }
        Command::ReconcileSupportCheck {
            roots,
            path,
            listed,
            catalogues,
            cache,
            cancel,
        } => Ok(Payload::ReconciliationSupportCheck(Box::new(
            super::library_reconciliation::run_support_check(
                &roots,
                &path,
                &listed,
                &catalogues,
                &cache,
                &cancel,
            ),
        ))),
        Command::StorageReview { library } => Ok(Payload::StorageReview(Box::new(
            super::storage_review::analyse(&library),
        ))),
        Command::Recompress { request, cancel } => {
            let mut send = |progress| {
                let _ = answers.send(Event::Progress { id, progress });
            };
            super::storage_recompress::run(&request, &cancel, &mut send)
                .map(|done| Payload::Recompressed(Box::new(done)))
        }
        Command::RecompressUndo {
            journal_dir,
            transaction_id,
        } => {
            super::storage_recompress::undo(&journal_dir, &transaction_id, &AtomicBool::new(false))
                .map(Payload::RecompressUndone)
        }
        Command::MissingPreview => Ok(Payload::MissingPreview(Box::new(
            super::missing_review::preview()?,
        ))),
        Command::MissingGone { losses, storage } => Ok(Payload::MissingPreview(Box::new(
            super::missing_review::confirm_gone(&losses, &storage)?,
        ))),
        Command::MissingApply { token } => Ok(Payload::MissingApplied(Box::new(
            super::missing_review::apply(&token)?,
        ))),
        Command::MissingUndo { receipt } => Ok(Payload::MissingUndone(
            super::missing_review::undo(&receipt)?,
        )),
        Command::MissingReceipts => Ok(Payload::MissingReceipts(
            super::missing_review::undoable_receipts(),
        )),
        Command::EnvironmentCheck => Ok(Payload::Environment(crate::gui_v2::environment::gather())),
        Command::DatabaseFacts => Ok(Payload::DatabaseFacts(
            crate::gui_v2::environment::DatabaseFacts::read(),
        )),
        Command::LoadRommLibrary => Ok(Payload::RommLibrary(
            crate::gui_v2::romm_library::load_snapshot()?,
        )),
        Command::RommOperation { operation } => {
            let operation = *operation;
            let outcome = crate::romm_source::worker::run_romm_operation(
                &operation,
                &Ok(Vec::new()),
                None,
                0,
                &Arc::new(AtomicBool::new(false)),
                &|event| match event {
                    crate::romm_source::RommProgressEvent::Import(progress) => {
                        let _ = answers.send(Event::Progress {
                            id,
                            progress: super::activity::JobProgress::new(
                                "Reading RomM games",
                                "games",
                            )
                            .with_total(progress.reported_total.unwrap_or(0))
                            .at(progress.records_fetched as u64),
                        });
                    }
                    crate::romm_source::RommProgressEvent::Note(note) => {
                        let _ = answers.send(Event::Progress {
                            id,
                            progress: super::activity::JobProgress::new("RomM update", "steps")
                                .with_message(note),
                        });
                    }
                    _ => {}
                },
            )
            .map_err(|error| error.to_string())?;
            let snapshot = matches!(
                operation,
                crate::romm_source::RommOperation::Refresh
                    | crate::romm_source::RommOperation::RefreshNames
                    | crate::romm_source::RommOperation::FullImport
            )
            .then(crate::gui_v2::romm_library::load_snapshot)
            .transpose()?;
            Ok(Payload::RommOperation {
                operation,
                outcome: Box::new(outcome),
                snapshot,
            })
        }
        Command::Load {
            scan,
            cancel,
            resume,
        } => {
            let mut scan_note = None;
            let mut scan_stopped_at = None;
            let mut scan_stopped = None;
            let mut folder_links_not_followed = Vec::new();
            let scan_warning = if scan {
                let mut send = |progress| {
                    let _ = answers.send(Event::Progress { id, progress });
                };
                let mut control = archivefs_core::ScanControl::new(&cancel, &mut send);
                let summary = match &resume {
                    Some(from) => archivefs_core::resume_scan_controlled(from, &mut control),
                    None => {
                        archivefs_core::scan_all_enabled_sources_controlled(&mut control).map(Some)
                    }
                }
                .map_err(|error| error.to_string())?;
                scan_stopped_at = control.stopped_at.take();
                // A scan stopped early: what it had already saved, in its own numbers.
                scan_stopped = scan_stopped_at.as_ref().map(|_| {
                    super::scan_stopped::StoppedScan::of(
                        summary.as_ref().map(|summary| &summary.counts),
                    )
                });
                let note = summary.as_ref().and_then(scan_mount_note);
                scan_note = note;
                // Proven moves among what this scan changed are combined by
                // themselves; only after a scan that finished with every
                // folder read and that both found new games and marked some
                // missing.
                if scan_stopped_at.is_none()
                    && let Some(done) = summary.as_ref()
                    && done.folder_errors.is_empty()
                    && done.counts.archives_added > 0
                    && done.counts.archives_missing > 0
                    && let Some(said) = reconcile_after_scan(done.scan_run_id, &cancel)
                {
                    scan_note = Some(match scan_note {
                        Some(note) => format!("{note}\n{said}"),
                        None => said,
                    });
                }
                if scan_stopped_at.is_none()
                    && summary
                        .as_ref()
                        .is_some_and(|done| done.scummvm.games_found > 0)
                    && let Some(said) = join_scummvm_parts(&cancel)
                {
                    scan_note = Some(match scan_note {
                        Some(note) => format!("{note}\n{said}"),
                        None => said,
                    });
                }
                if let Some(done) = summary.as_ref() {
                    folder_links_not_followed = done.folder_links_not_followed.clone();
                }
                summary.as_ref().and_then(scan_warning_text)
            } else {
                None
            };
            let path = default_database_path().map_err(|error| error.to_string())?;
            let before = Instant::now();
            clear_unfinished_safety_copies(&path);
            let safety_copies = before.elapsed();
            let sources = archivefs_core::load_source_folder_configs_default()
                .map(|sources| sources.iter().filter(|source| source.enabled).count())
                .unwrap_or_default();
            log::debug!(
                "gui_v2 library: before the first rows: safety copies {} ms, sources {} ms",
                safety_copies.as_millis(),
                (before.elapsed() - safety_copies).as_millis(),
            );
            // The cards remembered from the last complete list, when it was
            // written for the library exactly as it is now.
            super::installed_look::file_cd32_installs(&path);
            super::installed_look::file_xbox_360_discs(&path);
            let looked = Instant::now();
            let stamp = Database::open_read_only(&path)
                .ok()
                .and_then(|database| super::start_page::stamp(&path, &database));
            // Otherwise the first cards of the title view, read straight
            // from the database. Either way the whole list follows.
            let remembered = stamp
                .is_some()
                .then(|| super::start_page::for_start(&path))
                .flatten();
            let kind = if remembered.is_some() {
                "remembered"
            } else {
                "live"
            };
            if let Some(page) = remembered.or_else(|| super::start_page::live(&path)) {
                log::debug!(
                    "gui_v2 library: {kind} start page, {} cards (total {:?}), {} ms",
                    page.indices.len(),
                    page.total,
                    looked.elapsed().as_millis()
                );
                let _ = answers.send(Event::StartPage {
                    id,
                    page: Box::new(page),
                });
            } else {
                log::debug!(
                    "gui_v2 library: no start page for this library ({} ms)",
                    looked.elapsed().as_millis()
                );
            }
            // The games first: the window can show them while their saved
            // catalogue results are read.
            let (mut first, rest) = library_first_rows(&path)?;
            first.start_stamp = stamp.clone();
            // What RPCS3 has installed now: looked at after the rows are on
            // screen (off this thread, a few seconds at most). A look that
            // changed what is listed has the rows read again, so the complete
            // library includes it.
            // (No database means nothing to look for: the look needs one.)
            let installed_look = || {
                let looked = Instant::now();
                let changed = super::installed_look::sync_installed_games(&path);
                log::debug!(
                    "gui_v2 library: installed look {} ms (changed: {changed})",
                    looked.elapsed().as_millis()
                );
                changed
            };
            let mut verdicts = crate::dat_catalogue_picker::startup_verdicts_generation();
            let mut library = match rest {
                None => first,
                Some(rest) => {
                    let shown = Arc::new(first);
                    let _ = answers.send(Event::FirstRows {
                        id,
                        library: shown.clone(),
                    });
                    wake_window();
                    // The rows on screen stay; the complete read uses the
                    // newly listed installed games.
                    // Systems from folder names too, unless the library waits
                    // for its upgrade: nothing is written to it then.
                    let named =
                        shown.upgrade.is_none() && super::folder_names_look::before_read(&path);
                    let (shown, rest) = if installed_look() || named {
                        // Taken before the rows are read: the library as the
                        // looks left it.
                        let stamp = Database::open_read_only(&path)
                            .ok()
                            .and_then(|database| super::start_page::stamp(&path, &database));
                        match library_first_rows(&path)? {
                            (mut again, Some(rest)) => {
                                again.start_stamp = stamp;
                                (Arc::new(again), rest)
                            }
                            (_, None) => {
                                return Err("The library database is no longer there.".into());
                            }
                        }
                    } else {
                        (shown, rest)
                    };
                    // The start-up catalogue check gets a short wait only; its
                    // later verdicts read the library again.
                    crate::dat_catalogue_picker::wait_for_startup_catalogue_check();
                    // Read before the evidence is: a verdict saved after this
                    // reads the library again.
                    verdicts = crate::dat_catalogue_picker::startup_verdicts_generation();
                    let catalogues = archivefs_core::dat::sources::default_dat_sources_config_path(
                    )
                    .map(|path| {
                        archivefs_core::dat::configured_catalogues::load_configured_catalogues(
                            &path,
                        )
                    })
                    .unwrap_or_default();
                    // The window holds the first part: this read goes on with
                    // its own copy, in the same order.
                    let mut library = Arc::unwrap_or_clone(shown);
                    if let Err(error) = library_add_the_rest(&mut library, rest, &path, &catalogues)
                    {
                        // The rows shown stay; they stop waiting, unverified.
                        library.checks_failed();
                        let _ = answers.send(Event::RestFailed {
                            id,
                            library: Arc::new(library),
                        });
                        wake_window();
                        return Err(error);
                    }
                    library
                }
            };
            library.catalogue_verdicts = verdicts;
            library.sources = sources;
            library.scan_warning = scan_warning;
            library.folder_links_not_followed = folder_links_not_followed;
            library.scan_note = scan_note;
            library.scan_stopped_at = scan_stopped_at;
            library.scan_stopped = scan_stopped;
            Ok(Payload::Library(Arc::new(library)))
        }
        Command::Filter {
            library,
            filter,
            generation,
        } => Ok(Payload::Filter {
            indices: library.filter(&filter),
            generation,
        }),
        // Always answered: a renewal that stops has the whole library read.
        Command::RenewGames { library, games } => contained(|| {
            Ok(Payload::GamesRenewed(
                super::library_renewal::renewed_now(&library, &games).map(Arc::new),
            ))
        })
        .or(Ok(Payload::GamesRenewed(None))),
        Command::RenewMark { library, cleared } => contained(|| {
            Ok(Payload::GamesRenewed(
                super::marked_zips::renewed_now(&library, &cleared).map(Arc::new),
            ))
        })
        .or(Ok(Payload::GamesRenewed(None))),
        Command::BuildProblemSummary {
            library,
            duplicates,
        } => Ok(Payload::ProblemSummary(Arc::new(
            ProblemSummary::from_library(&library, duplicates.as_ref()),
        ))),
        Command::Detail { game, generation } => Ok(Payload::Detail {
            detail: load_detail(&game)?,
            generation,
        }),
        Command::Verify {
            platform,
            games,
            cancel,
        } => {
            let total = games.len() as u64;
            let mut result = VerificationResult {
                platform,
                total: games.len(),
                ..Default::default()
            };
            let mut send = |progress| {
                let _ = answers.send(Event::Progress { id, progress });
            };
            let mut reporter = archivefs_core::job_progress::ProgressReporter::new(&mut send);
            reporter.phase("Checking games", "games", Some(total));
            for (index, game) in games.into_iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let is_present = game.archive.absolute_path.is_file()
                    || (matches!(
                        archivefs_core::ArchiveKind::from_storage(&game.archive.archive_kind),
                        Some(
                            archivefs_core::ArchiveKind::ArcadeSetDirectory
                                | archivefs_core::ArchiveKind::ScummVmDirectory
                                | archivefs_core::ArchiveKind::GameDirectory
                        )
                    ) && game.archive.absolute_path.is_dir());
                let status = if !is_present {
                    result.missing += 1;
                    "Missing"
                } else if game.attention {
                    result.attention += 1;
                    "Needs attention"
                } else if game.identified {
                    result.matched += 1;
                    "Verified"
                } else {
                    result.unknown += 1;
                    "Unknown"
                };
                result.statuses.insert(game.archive.id, status.into());
                reporter.tick(index as u64 + 1);
            }
            Ok(Payload::Verification(result))
        }
        Command::LoadIdentityKnowledge { archive_id } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            Ok(Payload::IdentityKnowledge {
                archive_id,
                knowledge: super::identity_review_page::knowledge_at(&path, archive_id)?,
            })
        }
        Command::AssignSystem {
            archive_id,
            archive_path,
            platform,
        } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            super::identity_review_page::assign_system_at(&path, &archive_path, &platform)?;
            Ok(Payload::SystemAssigned { archive_id })
        }
        Command::ChooseTitle {
            archive_id,
            source_id,
            title,
        } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            super::identity_review_page::choose_title_at(&path, archive_id, &source_id, &title)?;
            Ok(Payload::TitleChosen { archive_id })
        }
        Command::UndoTitleChoice {
            archive_id,
            source_id,
        } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            super::identity_review_page::undo_title_at(&path, archive_id, &source_id)?;
            Ok(Payload::TitleChoiceUndone { archive_id })
        }
        Command::TitleChoices { choices, undo } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            Ok(Payload::TitlesSaved(
                super::identify_games_page::save_titles_at(&path, choices, undo),
            ))
        }
        Command::FolderSystems { action } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            super::confirmed_folders_page::run(&path, &action).map(Payload::FolderSystems)
        }
        Command::LookAtFolderNames => {
            // Never an error: the look is done quietly, and the window must
            // learn that it ended either way.
            let path = default_database_path().ok();
            let (note, packages, read_again) = path.map_or((None, 0, false), |path| {
                let (looked, read_again) = super::folder_names_look::for_window(&path);
                (looked.note, looked.packages, read_again)
            });
            Ok(Payload::FolderNamesLooked {
                note,
                packages,
                read_again,
            })
        }
        Command::LibraryFolders { action } => {
            super::library_folders_page::run(&action).map(Payload::LibraryFolders)
        }
        Command::ClearSystem {
            archive_id,
            archive_path,
        } => {
            let path = default_database_path().map_err(|error| error.to_string())?;
            super::identity_review_page::clear_system_at(&path, &archive_path)?;
            Ok(Payload::SystemCleared { archive_id })
        }
        Command::ScanDuplicates {
            games,
            scope,
            cancel,
        } if !matches!(scope, super::duplicates_known::Scope::WholeLibrary) => {
            super::duplicates_known::look(id, games, scope, &cancel, answers)
        }
        Command::ScanDuplicates { games, cancel, .. } => {
            let candidates: Vec<_> = games
                .iter()
                .map(|game| game.archive.absolute_path.clone())
                .collect();
            let config =
                archivefs_core::Config::load_default().map_err(|error| error.to_string())?;
            let trusted =
                archivefs_core::safe_read::TrustedRoots::from_paths(config.source_folders.clone());
            let mut gate = super::duplicates_known::PlayGate::now();
            let mut send = |progress| {
                gate.pass(progress, &cancel, |progress| {
                    let _ = answers.send(Event::Progress { id, progress });
                });
            };
            let mut reporter = archivefs_core::job_progress::ProgressReporter::new(&mut send);
            // Configured game folders say what may be read, never which copy is
            // better: no folder here is a preferred "trusted root".
            let mut kept = default_database_path()
                .and_then(|path| archivefs_core::ComparedFiles::load(&path))
                .map_err(|error| log::debug!("the comparison is not kept: {error}"))
                .ok();
            let mut nothing = ();
            let memory: &mut dyn archivefs_core::repair::ChecksumMemory = match &mut kept {
                Some(kept) => kept,
                None => &mut nothing,
            };
            let report = archivefs_core::repair::scan_exact_duplicates_remembering(
                &candidates,
                &trusted,
                memory,
                Some(&cancel),
                &mut reporter,
            )
            .map_err(|_| super::activity::CANCELLED.to_string())?;
            Ok(Payload::Duplicates(super::duplicates_page::build_report(
                report,
                &games,
                &super::duplicates_page::published_game_files(),
            )))
        }
        Command::PrepareDuplicateRepair {
            group,
            library,
            matched,
        } => {
            let config =
                archivefs_core::Config::load_default().map_err(|error| error.to_string())?;
            let trusted =
                archivefs_core::safe_read::TrustedRoots::from_paths(config.source_folders.clone());
            let retained = group
                .recommendation
                .retained_path()
                .ok_or_else(|| "This duplicate group has no safe retained copy.".to_string())?;
            let trusted_root = trusted_root_for(retained, &config.source_folders)?;
            let proposals = prove_duplicate_group_now(
                &group,
                &trusted_root,
                &library,
                &matched,
                &trusted,
                None,
                &super::duplicates_page::published_game_files,
            )?;
            let journal_dir =
                archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                    .map_err(|error| error.to_string())?;
            Ok(Payload::DuplicatePreview(Box::new(
                DuplicateRepairPreview {
                    group: *group,
                    proposals,
                    trusted_root,
                    matched,
                    journal_dir,
                },
            )))
        }
        Command::ApplyDuplicateRepair {
            preview,
            library,
            cancel,
        } => {
            if cancel.load(Ordering::Relaxed) {
                return Err("The repair was cancelled before it changed anything.".into());
            }
            let trusted = archivefs_core::safe_read::TrustedRoots::from_paths(
                archivefs_core::Config::load_default()
                    .map_err(|error| error.to_string())?
                    .source_folders,
            );
            let record = apply_duplicate_group(
                id,
                &preview,
                &library,
                trusted,
                &cancel,
                &super::duplicates_page::published_game_files,
                answers,
            )?;
            Ok(Payload::DuplicateApplied(Box::new(record)))
        }
        Command::ApplyDuplicateGroups {
            groups,
            library,
            matched,
            cancel,
        } => {
            let sources = archivefs_core::Config::load_default()
                .map_err(|error| error.to_string())?
                .source_folders;
            let journal_dir =
                archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                    .map_err(|error| error.to_string())?;
            super::duplicates_bulk::apply(
                id,
                groups,
                &super::duplicates_bulk::Ground {
                    library: &library,
                    matched: &matched,
                    sources: &sources,
                    run: &super::duplicates_bulk::new_run(),
                    journal_dir: &journal_dir,
                    published: &super::duplicates_page::published_game_files,
                },
                &cancel,
                answers,
            )
            .map(|outcome| Payload::DuplicateGroupsApplied(Box::new(outcome)))
        }
        #[cfg(test)]
        Command::Block(gate) | Command::PageBlock(gate) => {
            let (open, signal) = &*gate;
            let mut open = open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            while !*open {
                open = signal
                    .wait(open)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            Ok(Payload::Done)
        }
        Command::UndoDuplicateRepair {
            record,
            only,
            cancel,
            generation,
        } => {
            use super::duplicate_undo::{
                keep_saved_checks, settle_handover, still_aside, undo_only,
            };
            let before = still_aside(&record.transaction);
            let result = undo_only(*record, only, &cancel, generation);
            keep_saved_checks(&before, &result.record.transaction, &cancel);
            settle_handover(&result.record.journal_dir, &result.record.transaction);
            Ok(Payload::DuplicateUndone(Box::new(result)))
        }
        Command::RemoveQuarantined { wanted, cancel } => {
            let sources = archivefs_core::Config::load_default()
                .map_err(|error| error.to_string())?
                .source_folders;
            Ok(Payload::QuarantinedRemoved(Box::new(
                super::quarantine_page::remove(id, wanted, &sources, &cancel, answers),
            )))
        }
        Command::EarlierQuarantined(receipts) => Ok(Payload::EarlierQuarantined(
            super::quarantine_earlier::read(&receipts),
        )),
        Command::PassOnQuarantined { work, cancel } => {
            let sources = archivefs_core::Config::load_default()
                .map_err(|error| error.to_string())?
                .source_folders;
            let done = super::quarantine_earlier::run(id, &work, &sources, &cancel, answers);
            Ok(Payload::QuarantinedPassedOn(Box::new((work, done))))
        }
        Command::LoadRepairHistory => {
            // Always answers: History must learn the read ended, also when
            // it could not be done, never keep saying it is checking.
            match archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir() {
                Ok(journal_dir) => {
                    let legacy_dirs =
                        archivefs_core::dat::rename_apply::seal::recognised_legacy_dirs();
                    let mut read = load_repair_history(&journal_dir, &legacy_dirs);
                    // At the first look only: nothing is being deleted yet.
                    static SETTLED: std::sync::Once = std::sync::Once::new();
                    if let Payload::RepairHistory {
                        duplicates,
                        cut_off,
                        ..
                    } = &mut read
                    {
                        SETTLED.call_once(|| {
                            *cut_off = super::quarantine_page::settle_cut_off_deletions(duplicates);
                        });
                    }
                    Ok(read)
                }
                Err(error) => Ok(Payload::RepairHistoryFailed(error.to_string())),
            }
        }
        Command::CreateStarterConfig { expected } => {
            create_starter_config_at(&expected)?;
            Ok(Payload::SetupCreated(format!(
                "Created a starter configuration at {}. Next: add a game folder.",
                expected.display()
            )))
        }
        Command::CreateMountRoot { expected } => {
            create_mount_root_at(&expected)?;
            Ok(Payload::SetupCreated(format!(
                "Created the mount folder {}.",
                expected.display()
            )))
        }
        Command::DoctorSummary => {
            let report = archivefs_core::run_doctor_read_only_default();
            Ok(Payload::DoctorSummary(
                crate::doctor_page::doctor_report_text(&report),
            ))
        }
        Command::OpenFolder(path) => {
            let folder = path.parent().ok_or("This game has no containing folder.")?;
            if !folder.is_absolute() || !folder.is_dir() {
                return Err("The game folder is no longer available.".into());
            }
            crate::open_folder_in_file_manager(folder).map_err(|error| error.to_string())?;
            Ok(Payload::Done)
        }
        Command::OpenDocument { path, expected } => {
            super::documents::validate_external_document(&path, &expected)?;
            archivefs_core::identity_source::romm::manual::DesktopManualOpener
                .open(&path)
                .map_err(|error| error.to_string())?;
            Ok(Payload::Done)
        }
        Command::Save(save) => {
            save.write()?;
            Ok(Payload::Done)
        }
        Command::Restore => {
            let path = preferences_path()?;
            let preferences = match fs::read(&path) {
                Ok(bytes) if bytes.len() <= 32 * 1024 => {
                    serde_json::from_slice(&bytes).map_err(|error| error.to_string())?
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Preferences::default()
                }
                _ => {
                    return Err(
                        "The saved GUI v2 location could not be read. Home remains available."
                            .into(),
                    );
                }
            };
            Ok(Payload::Preferences(preferences))
        }
        Command::PlayingLibraryPreview {
            mut state,
            generation,
            cancel,
        } => {
            // A cancelled preview only read files: drop it and keep the
            // person's previous plan exactly as it was.
            if !state.preview_cancellable(&cancel) {
                return Err(super::activity::CANCELLED.to_string());
            }
            Ok(Payload::PlayingLibraryPreview { state, generation })
        }
        Command::PlayingLibraryApply {
            mut state,
            generation,
        } => {
            // Its journal writes pause for a closed writer gate as Rename
            // Games' do (no Cancel here: a few seconds only).
            archivefs_core::dat::rename_apply::gate_pause::during(Default::default(), || {
                state.confirm_apply()
            });
            Ok(Payload::PlayingLibraryApply { state, generation })
        }
        Command::PlayingLibrarySpecial {
            mut state,
            generation,
            kind,
            cancel,
        } => {
            let pause = archivefs_core::dat::rename_apply::gate_pause::GatePause {
                cancel: cancel.clone(),
                ..Default::default()
            };
            let _paused = archivefs_core::dat::rename_apply::gate_pause::install(pause);
            match kind {
                super::PlayingLibraryJobKind::PrepareUndoPreview => state
                    .prepare_undo_preview(crate::playing_library_page::game_file_reader(), &cancel),
                super::PlayingLibraryJobKind::PreviewRomm => state.preview_romm(),
                super::PlayingLibraryJobKind::ApplyRomm => state.confirm_romm_apply(),
                super::PlayingLibraryJobKind::PreviewRetroDeck => state.preview_retrodeck(),
                super::PlayingLibraryJobKind::ApplyRetroDeck => state.confirm_retrodeck_apply(),
                super::PlayingLibraryJobKind::PreviewEsde => state.preview_esde_publication(),
                super::PlayingLibraryJobKind::PublishEsde => state.confirm_esde_publish(),
                super::PlayingLibraryJobKind::RecoverEsde => state.confirm_esde_recovery(),
                super::PlayingLibraryJobKind::Rollback => state.rollback_last(),
                super::PlayingLibraryJobKind::RollbackRomm => state.rollback_romm_last(),
                super::PlayingLibraryJobKind::RollbackRetroDeck => state.rollback_retrodeck(),
                super::PlayingLibraryJobKind::Preview | super::PlayingLibraryJobKind::Apply => {
                    unreachable!("generic Playing Library jobs use dedicated commands")
                }
            }
            Ok(Payload::PlayingLibrarySpecial {
                state,
                generation,
                kind,
            })
        }
        Command::CanonicalOrganisation {
            mut state,
            generation,
            kind,
            cancel,
        } => {
            let mut send = |progress| {
                let _ = answers.send(Event::Progress { id, progress });
            };
            let mut reporter = archivefs_core::job_progress::ProgressReporter::new(&mut send);
            match kind {
                super::CanonicalOrganisationJobKind::Preview => {
                    // A cancelled preview only read files: drop it and keep the
                    // person's previous plan exactly as it was.
                    if !state.generate_plan_reporting(Some(&cancel), &mut reporter) {
                        return Err(super::activity::CANCELLED.to_string());
                    }
                }
                super::CanonicalOrganisationJobKind::Apply => {
                    reporter.phase("Applying the approved changes", "changes", None);
                    reporter.flush();
                    let pause = archivefs_core::dat::rename_apply::gate_pause::GatePause {
                        cancel: cancel.clone(),
                        ..Default::default()
                    };
                    archivefs_core::dat::rename_apply::gate_pause::during(pause, || {
                        state.apply_cancellable(&cancel)
                    });
                }
                super::CanonicalOrganisationJobKind::Rollback => {
                    reporter.phase("Undoing the organisation", "changes", None);
                    reporter.flush();
                    // A writer gate closed by another EmuWiz program during
                    // the Undo pauses its journal writes, as in Rename Games;
                    // the job line says so.
                    let told = answers.clone();
                    let pause = archivefs_core::dat::rename_apply::gate_pause::GatePause {
                        cancel: cancel.clone(),
                        on_wait: Some(std::sync::Arc::new(move |refusal: Option<&str>| {
                            let mut progress = archivefs_core::job_progress::JobProgress::new(
                                "Undoing the organisation",
                                "changes",
                            );
                            progress.message = refusal.map(
                                archivefs_core::dat::rename_apply::gate_pause::paused_sentence,
                            );
                            let _ = told.send(Event::Progress { id, progress });
                        })),
                        ..archivefs_core::dat::rename_apply::gate_pause::GatePause::told()
                    };
                    archivefs_core::dat::rename_apply::gate_pause::during(pause, || {
                        state.rollback()
                    });
                }
                super::CanonicalOrganisationJobKind::Rescan => {
                    reporter.phase("Finding your game files", "folders", None);
                    reporter.flush();
                    state.rescan_sources();
                }
            }
            Ok(Payload::CanonicalOrganisation {
                state,
                generation,
                kind,
            })
        }
        Command::PersistentStateInventory {
            mut roots,
            snes9x_keys,
            queued_at,
            library_stamp,
            change_epoch,
            cancel,
            games,
            titles,
            generation,
        } => {
            #[allow(unused_mut)]
            let mut games = games;
            // A newer check or a save change made this one pointless.
            macro_rules! stop_if_superseded {
                () => {
                    if cancel.load(Ordering::Relaxed) {
                        log::info!("save centre: an older check stopped early");
                        return Ok(Payload::SaveCheckSuperseded);
                    }
                };
            }
            log::info!(
                "save centre: check waited {} ms in the queue",
                queued_at.elapsed().as_millis()
            );
            // Every look of the check goes through this one gate (owner
            // 2026-12-24: a drive that does not answer holds up nothing; real
            // window: a look outside the gate held the check 144 s). Reading
            // only: restore, backup, delete and adopt look again themselves.
            let check_gate = std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new());
            let gate: &archivefs_core::bounded_paths::PathGate = &check_gate;
            // Which mount each save folder was on when it last answered: a
            // folder gone with its whole drive (pulled out) is disconnected,
            // its saves kept. EmuWiz's own small file, beside the kept list.
            #[cfg(not(test))]
            let mounts_file = super::saves_states::folder_mounts::default_path();
            #[cfg(test)]
            let mounts_file: Option<std::path::PathBuf> = None;
            if let Some(path) = &mounts_file {
                gate.remember_mounts(super::saves_states::folder_mounts::read(path));
            }
            archivefs_core::bounded_paths::with_gate(&check_gate, || {
                // Where the Save Centre's wait goes, stage by stage (owner's
                // real library: ~3 min before any save showed, 2026-12-23).
                let started = std::time::Instant::now();
                let mut stage_at = started;
                let mut stage = |name: &str, count: usize| {
                    let now = std::time::Instant::now();
                    log::info!(
                        "save centre: {name} took {} ms ({count})",
                        now.duration_since(stage_at).as_millis()
                    );
                    stage_at = now;
                };
                // One gate for the whole check: a folder whose storage does not
                // answer holds up nothing, from the first look on (real window
                // 2026-12-24: its real path held the check 103 s).
                roots.extend(super::saves_states::configured_roots(gate));
                stage("emulator save folders", roots.len());
                let keys = snes9x_keys.len();
                roots.extend(super::saves_states::emuwiz_snes9x_roots(snes9x_keys));
                stage("EmuWiz Snes9x folders", keys);
                // A folder on storage that hangs is named and left out; the rest
                // are read (shared stuck-reader management, one gate per check).
                let (answering, mut silent) = super::saves_states::roots_that_answer(
                    roots,
                    gate,
                    super::saves_states::first_look,
                );
                roots = answering;
                stage("save folders answering", silent.folders.len());
                stop_if_superseded!();
                let (card_roots, cards_unread) = super::saves_states::memory_card_roots(&roots);
                roots.extend(card_roots);
                stage("memory cards found", roots.len());
                stop_if_superseded!();
                let state_names = archivefs_core::save_library::state_names::default_path()
                    .map(|path| {
                        archivefs_core::save_library::state_names::Associations::load(&path)
                    })
                    .unwrap_or_default();
                #[allow(unused_mut)]
                let mut inventory =
                    archivefs_core::sram_provenance::inventory_with_sram_origins(&roots);
                inventory.keep_cards_as_cards();
                inventory.warnings.extend(cards_unread);
                // Folders given up while being read: named and kept like the rest.
                silent.add_noted(check_gate.not_answering(), gate);
                silent.add_emulators(check_gate.jobs_not_answering());
                // Drives forgotten meanwhile stay forgotten until they are back.
                if let Some(path) = &mounts_file
                    && let Err(error) = super::saves_states::folder_mounts::keep_checked(
                        path,
                        gate.remembered_mounts(),
                        |drive| gate.has_mount(drive),
                    )
                {
                    log::debug!("save centre: folder mounts not kept: {error}");
                }
                // A folder reached through a link: its saves were recorded
                // under where it really is, so they are kept by that too.
                let real: Vec<_> = silent
                    .folders
                    .iter()
                    .map(|folder| check_gate.real_spelling(folder))
                    .filter(|real| !silent.folders.contains(real))
                    .collect();
                silent.folders.extend(real);
                let real: Vec<_> = silent
                    .disconnected
                    .iter()
                    .map(|(folder, drive)| (check_gate.real_spelling(folder), drive.clone()))
                    .filter(|real| !silent.disconnected.contains(real))
                    .collect();
                silent.disconnected.extend(real);
                inventory.warnings.extend(silent.warnings.iter().cloned());
                stage("saves read", inventory.records.len());
                stop_if_superseded!();
                // States EmuWiz saw written while it ran a game are tied to it.
                #[cfg(not(test))]
                if let Ok(records) =
                    archivefs_core::save_library::state_origin::default_record_root()
                {
                    archivefs_core::save_library::state_origin::attach_recorded_games(
                        &records,
                        &mut inventory,
                    );
                }
                stage("recorded games attached", inventory.records.len());
                stop_if_superseded!();
                // Built once for this check: each save is then a lookup, not a
                // walk over every game in the library. Only when a save can be
                // matched by name: with none, neither is needed (~0.3 s + ~2 s).
                let index = if inventory
                    .records
                    .iter()
                    .any(super::saves_states::matched_by_name)
                {
                    // Names of games inside archives, from what the library already
                    // saved (no archive is opened here); a failure just means fewer
                    // name matches, never a wrong one.
                    #[cfg(not(test))]
                    if let Some(keys) = member_keys_for(library_stamp, &games) {
                        super::saves_states::fill_member_names(&mut games, &keys);
                    }
                    #[cfg(test)]
                    let _ = library_stamp;
                    stage("member names", games.len());
                    archivefs_core::save_library::state_names::CandidateIndex::new(games.clone())
                } else {
                    archivefs_core::save_library::state_names::CandidateIndex::default()
                };
                let name_matches =
                    super::saves_states::name_matches(&inventory.records, &state_names, &index);
                stage("file-name matches", name_matches.len());
                stop_if_superseded!();
                let suggestions =
                    super::saves_states::name_suggestions(&inventory.records, &games, &titles);
                stage("name suggestions", games.len());
                let content_hints = super::save_content_hints::content_hints(&inventory.records);
                stage("content hints", content_hints.len());
                let modified = super::save_centre_rows::modified_times(&inventory.records);
                stage("modified times", inventory.records.len());
                // Newest first: the save the person played last is at the top.
                super::save_centre_rows::newest_first(&mut inventory.records, &modified);
                // The console of each RetroArch card, from its header (kept by
                // file, length and time, so unchanged cards are not opened again).
                // Stops between cards when a newer check or a save change has
                // made this one pointless.
                let card_looks = super::save_centre_rows::card_looks(&inventory.records, &|| {
                    cancel.load(Ordering::Relaxed)
                });
                stage("card kinds", card_looks.len());
                stop_if_superseded!();
                log::info!(
                    "save centre: whole check took {} ms",
                    started.elapsed().as_millis()
                );
                Ok(Payload::PersistentStateInventory {
                    state_names,
                    name_matches,
                    suggestions,
                    content_hints,
                    modified,
                    card_looks,
                    change_epoch,
                    inventory,
                    silent: silent.folders,
                    silent_emulators: silent.emulators,
                    disconnected: silent.disconnected,
                    cheat_failures: archivefs_core::sram_provenance::cheat_tracking_failures(),
                    adoption_offers: archivefs_core::sram_provenance::adoption_offers(),
                    adopted: archivefs_core::sram_provenance::adopted_saves(),
                    generation,
                })
            })
        }
        Command::SaveTracking(job) => Ok(Payload::SaveTracking(super::save_tracking::run(job))),
        Command::SaveSnapshotHistory {
            root,
            targets,
            game_content,
            generation,
        } => {
            // Reading only, through one gate: a save on a drive that does
            // not answer is named and holds up nothing (owner 2026-12-24).
            let gate = std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new());
            let report = archivefs_core::bounded_paths::with_gate(&gate, || {
                super::save_snapshots::history_report(
                    &root,
                    &targets,
                    game_content.as_ref(),
                    &archivefs_core::save_snapshots::history::default_closure_observer(),
                )
            });
            Ok(Payload::SaveSnapshotHistory { report, generation })
        }
        Command::XboxSaves(job) => Ok(Payload::XboxSaves(Box::new(super::xbox_saves::run(*job)))),
        Command::SaveLocalCopy {
            original,
            folder,
            records,
        } => {
            use archivefs_core::save_storage_guard as guard;
            let result = guard::copy_save_to_this_computer(&original, &folder);
            // Remembered so the page lists it beside the original and Restore
            // and the Save Editor can work on it. The copy itself is complete
            // either way; an unremembered copy is only not listed.
            if let (Ok(copy), Some(records)) = (&result, &records) {
                let _ = guard::record_working_copy(records, &original, copy);
            }
            Ok(Payload::SaveLocalCopy { result, original })
        }
        Command::UndoCheck { id, number, entry } => Ok(Payload::UndoCheck {
            id,
            number,
            preview: Box::new(super::history_view::check_undo_safety(&entry)),
            outlook: (entry.source == super::history_view::Source::CanonicalOrganisation).then(
                || {
                    // Shown as the renames the swap amounts to; Undo itself
                    // runs the journal as written.
                    archivefs_core::dat::rom_organisation::game_rename::undo_save_outlook(
                        &archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(
                            &entry.transaction,
                        ),
                    )
                },
            ),
        }),
        Command::UntiedSaveCheck { saves, key } => Ok(Payload::UntiedSaveCheck {
            checked: archivefs_core::bounded_paths::with_gate(
                &std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new()),
                || {
                    super::save_snapshots::untied_storage(
                        &saves,
                        &archivefs_core::save_snapshots::history::default_closure_observer(),
                    )
                },
            ),
            key,
        }),
        Command::SingleFileRestore(job) => Ok(Payload::SingleFileRestore(Box::new(
            super::single_file_restore::run(*job),
        ))),
        Command::CardRestore(job) => Ok(Payload::CardRestore(Box::new(super::card_restore::run(
            *job,
        )))),
        Command::CreateSaveSnapshot { root, target, .. } => Ok(Payload::SaveSnapshotCreated {
            result: super::save_snapshots::create(
                &root,
                &target,
                &archivefs_core::save_snapshots::history::default_closure_observer(),
            ),
        }),
    }
}

/// Archive member names, kept for the library they were read for.
#[derive(Default)]
struct KeptMemberNames {
    library: Option<u64>,
    keys: std::sync::Arc<std::collections::HashMap<i64, archivefs_core::StoredMemberKey>>,
}

impl KeptMemberNames {
    /// The names for library number `library`: those kept when it is the
    /// same library, otherwise `read` again. A failed read is not kept.
    fn for_library(
        &mut self,
        library: u64,
        read: impl FnOnce() -> Option<std::collections::HashMap<i64, archivefs_core::StoredMemberKey>>,
    ) -> Option<std::sync::Arc<std::collections::HashMap<i64, archivefs_core::StoredMemberKey>>>
    {
        if self.library == Some(library) {
            return Some(self.keys.clone());
        }
        let keys = std::sync::Arc::new(read()?);
        self.library = Some(library);
        self.keys = keys.clone();
        Some(keys)
    }
}

#[cfg(test)]
mod kept_member_names_tests {
    use super::KeptMemberNames;
    use std::collections::HashMap;

    /// ORACLE/review 2026-12-23: a rename keeps every game id, and a new
    /// library could even reuse the old one's address; only its number says
    /// it is another library. Names are read again for a new number, kept for
    /// the same one, and a failed read is not kept.
    #[test]
    fn member_names_are_read_again_for_a_new_library_with_the_same_games() {
        let mut kept = KeptMemberNames::default();
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Some(HashMap::new())
        };
        assert!(kept.for_library(1, read).is_some());
        assert!(kept.for_library(1, read).is_some());
        assert_eq!(reads.get(), 1, "the same library is not read twice");
        assert!(kept.for_library(2, read).is_some());
        assert_eq!(
            reads.get(),
            2,
            "a renamed library (same ids, new number) is read again"
        );
        assert!(kept.for_library(3, || None).is_none());
        assert!(kept.for_library(3, read).is_some());
        assert_eq!(reads.get(), 3, "a failed read is tried again");
    }
}

/// The archive member names the library saved for `games`, read once per
/// loaded library and kept: reading them for 146,952 games took 1.4-2 s of
/// every Save Centre check (2026-12-23).
#[cfg(not(test))]
fn member_keys_for(
    library: u64,
    games: &[archivefs_core::save_library::state_names::Candidate],
) -> Option<std::sync::Arc<std::collections::HashMap<i64, archivefs_core::StoredMemberKey>>> {
    static KEPT: std::sync::Mutex<Option<KeptMemberNames>> = std::sync::Mutex::new(None);
    let mut kept = KEPT.lock().ok()?;
    kept.get_or_insert_with(KeptMemberNames::default)
        .for_library(library, || {
            let path = default_database_path().ok()?;
            let database = Database::open_read_only(&path).ok()?;
            let ids: Vec<i64> = games.iter().map(|game| game.id).collect();
            database.stored_member_keys_for_archives(&ids).ok()
        })
}

/// The Activity/notice text for a scan that saved but left folders, or
/// archive mounts inside them, partly or wholly unread. Names the first real
/// reason: "reconnect the drive" is wrong when the drive is present.
/// Set when an automatic reconciliation failed: no further one this session.
static RECONCILE_STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// After a scan that found ScummVM games: files of theirs that an earlier
/// scan listed on their own become part of the game's entry. What to tell the
/// person, if anything was done.
fn join_scummvm_parts(cancel: &std::sync::atomic::AtomicBool) -> Option<String> {
    use archivefs_core::library_cleanup::{folders, scummvm_parts};
    let done = (|| -> Result<Option<folders::FolderCleanup>, String> {
        let places = folders::Places::live()?;
        let path = default_database_path().map_err(|error| error.to_string())?;
        let mut db =
            archivefs_core::Database::open_existing(path).map_err(|error| error.to_string())?;
        let gate = archivefs_core::bounded_paths::PathGate::new();
        scummvm_parts::join_after_scan(&mut db, &gate, &places, cancel)
            .map_err(|error| error.to_string())
    })();
    match done {
        Ok(done) => done.filter(|done| done.combined > 0).map(|done| {
            let files = match done.combined {
                1 => "1 file that was listed on its own is now part of its ScummVM game".into(),
                many => format!(
                    "{many} files that were listed on their own are now part of their ScummVM games"
                ),
            };
            format!("{files}. Undo is in History, under Library clean-ups.")
        }),
        Err(why) => {
            // The entries stay as they are; the next scan tries again.
            log::warn!("gui_v2 library: files of ScummVM games were not joined: {why}");
            None
        }
    }
}

/// After a finished scan: combines the proven moves among what it changed
/// (`archivefs_core::library_cleanup::folders::reconcile_proven_moves_after_scan`).
/// What to tell the person, if anything was done or it failed.
fn reconcile_after_scan(
    scan_run_id: i64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<String> {
    use archivefs_core::library_cleanup::folders;
    use std::sync::atomic::Ordering;
    if RECONCILE_STOPPED.load(Ordering::Relaxed) {
        return None;
    }
    let result = (|| -> Result<Option<folders::FolderCleanup>, String> {
        let places = folders::Places::live()?;
        let mut db = archivefs_core::Database::open_existing(
            default_database_path().map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        folders::reconcile_proven_moves_after_scan(
            &mut db,
            &archivefs_core::bounded_paths::PathGate::new(),
            &places,
            scan_run_id,
            cancel,
        )
        .map_err(|error| error.to_string())
    })();
    match result {
        Ok(None) => None,
        Ok(Some(done)) if done.stopped.is_none() => Some(format!(
            "{} moved by EmuWiz or with the same checksum {} combined with {} new place. \
             Undo is in History, under Library clean-ups.",
            if done.combined == 1 {
                "1 game".to_string()
            } else {
                format!("{} games", done.combined)
            },
            if done.combined == 1 { "was" } else { "were" },
            if done.combined == 1 { "its" } else { "their" },
        )),
        Ok(Some(done)) => {
            RECONCILE_STOPPED.store(true, Ordering::Relaxed);
            Some(format!(
                "Combining moved games stopped: {}. What was done can be undone in History; \
                 EmuWiz will not try again until it is restarted.",
                done.stopped.unwrap_or_default()
            ))
        }
        Err(why) => {
            RECONCILE_STOPPED.store(true, Ordering::Relaxed);
            log::warn!("gui_v2 library: combining proven moves after the scan failed: {why}");
            Some(format!(
                "Moved games could not be combined after the scan ({why}). Anything done can be \
                 undone in History; EmuWiz will not try again until it is restarted."
            ))
        }
    }
}

pub(super) fn scan_warning_text(summary: &archivefs_core::ScanPersistSummary) -> Option<String> {
    let mut parts = Vec::new();
    let folder_errors = &summary.folder_errors;
    if let Some((path, reason)) = folder_errors.first() {
        parts.push(format!(
            "{} game folder{} not fully scanned. Everything else was saved; entries EmuWiz could not check were kept, not marked missing. {}: {}{}",
            folder_errors.len(),
            if folder_errors.len() == 1 { " was" } else { "s were" },
            path.display(),
            reason,
            more_text(folder_errors.len()),
        ));
    }
    let changed = &summary.changed_during_scan;
    if let Some(first) = changed.first() {
        parts.push(format!(
            "{} game{} changed while the scan ran (renamed, moved, or still being downloaded or copied) and {} left as {} {}; everything else was saved and nothing was marked missing in {} folder. Scan again to include {}. {}{}",
            changed.len(),
            if changed.len() == 1 { "" } else { "s" },
            if changed.len() == 1 { "was" } else { "were" },
            if changed.len() == 1 { "it" } else { "they" },
            if changed.len() == 1 { "was" } else { "were" },
            if changed.len() == 1 { "its" } else { "their" },
            if changed.len() == 1 { "it" } else { "them" },
            first.display(),
            more_text(changed.len()),
        ));
    }
    let attention: Vec<_> = summary
        .nested_mounts
        .iter()
        .filter(|mount| {
            use archivefs_core::NestedMountState::*;
            matches!(mount.state, Incomplete | Unavailable | Unsupported | Failed)
        })
        .collect();
    if let Some(first) = attention.first() {
        parts.push(format!(
            "{} mounted folder{} inside your game folders {} not fully read; {} games were kept, not marked missing. {}: {}{}",
            attention.len(),
            if attention.len() == 1 { "" } else { "s" },
            if attention.len() == 1 { "was" } else { "were" },
            if attention.len() == 1 { "its" } else { "their" },
            first.path.display(),
            first.detail.as_deref().unwrap_or("not read"),
            more_text(attention.len()),
        ));
    }
    let away = &summary.system_folder_links_away;
    if let Some((link, target)) = away.first() {
        parts.push(format!(
            "{} system folder{} {} to a place that is not there now (is that drive connected?), so {} games {} kept as they were and nothing was marked missing. Connect it and scan again. {} leads to {}{}",
            away.len(),
            if away.len() == 1 { "" } else { "s" },
            if away.len() == 1 { "leads" } else { "lead" },
            if away.len() == 1 { "its" } else { "their" },
            if away.len() == 1 { "was" } else { "were" },
            link.display(),
            target.display(),
            more_text(away.len()),
        ));
    }
    let links = &summary.folder_links_not_followed;
    if let Some((link, target)) = links.first() {
        parts.push(format!(
            "{} folder{} inside your game folders {} a link to a folder somewhere else, and {} games {} not scanned. Add {} as a game folder on the Library Folders page to include {}. {} leads to {}{}",
            links.len(),
            if links.len() == 1 { "" } else { "s" },
            if links.len() == 1 { "is" } else { "are" },
            if links.len() == 1 { "its" } else { "their" },
            if links.len() == 1 { "was" } else { "were" },
            if links.len() == 1 { "that folder" } else { "those folders" },
            if links.len() == 1 { "them" } else { "their games" },
            link.display(),
            target.display(),
            more_text(links.len()),
        ));
    }
    if let Some(note) = &summary.arcade_check_note {
        parts.push(note.clone());
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Informational line for archive mounts that were read: how many games
/// they hold, and whether missing games there wait for the next scan.
pub(super) fn scan_mount_note(summary: &archivefs_core::ScanPersistSummary) -> Option<String> {
    let indexed: Vec<_> = summary
        .nested_mounts
        .iter()
        .filter(|mount| mount.state.indexed())
        .collect();
    if indexed.is_empty() {
        return None;
    }
    let games: usize = indexed.iter().map(|mount| mount.archives).sum();
    let waiting = indexed
        .iter()
        .filter(|mount| !mount.state.reconciled())
        .count();
    Some(format!(
        "Read {} mounted archive folder{} ({games} games).{}",
        indexed.len(),
        if indexed.len() == 1 { "" } else { "s" },
        match waiting {
            0 => String::new(),
            n => format!(
                " {n} {} new or changed, so missing games there are checked from the next scan.",
                if n == 1 { "is" } else { "are" }
            ),
        }
    ))
}

fn more_text(count: usize) -> String {
    match count {
        0 | 1 => String::new(),
        n => format!(" ({} more in the scan details)", n - 1),
    }
}

/// Proves a duplicate group from disk as it is now, whatever an earlier check
/// said: the approved SHA-256 of every copy, where each copy is stored, the
/// kept copy, disc sets and links beside a copy, and published libraries.
pub(super) fn prove_duplicate_group_now(
    group: &archivefs_core::repair::ExactDuplicateGroup,
    trusted_root: &Path,
    library: &Library,
    matched: &[PathBuf],
    trusted: &archivefs_core::safe_read::TrustedRoots,
    cancel: Option<&AtomicBool>,
    published: &dyn Fn() -> super::duplicates_page::Published,
) -> Result<Vec<archivefs_core::repair::RepairProposal>, String> {
    if let Some(why) = super::duplicates_page::library_refusal(group, library) {
        return Err(why);
    }
    let paths: Vec<PathBuf> = library
        .games
        .iter()
        .map(|game| game.archive.absolute_path.clone())
        .collect();
    let proposals = archivefs_core::repair::build_exact_duplicate_group_proposals_in(
        group,
        trusted_root,
        &paths,
        matched,
        &mut archivefs_core::repair::DuplicateHashCache::new(),
        trusted,
        cancel,
    )?;
    if let Some(why) = super::duplicates_page::saves_refusal(group) {
        return Err(why);
    }
    let members = group.members.iter().map(|one| one.path.clone()).collect();
    let lists = super::duplicates_page::front_end_lists(&members);
    if let Some(why) = super::duplicates_page::list_refusal(group, &lists) {
        return Err(why);
    }
    // Last: a library published while the files were read counts too.
    let published = published().map_err(|why| {
        format!("EmuWiz cannot tell which files your published libraries use: {why}")
    })?;
    if let Some(path) = group
        .redundant_paths
        .iter()
        .find(|path| published.contains(*path))
    {
        return Err(format!(
            "'{}' is now used by a published library, so it is not moved",
            path.display()
        ));
    }
    Ok(proposals)
}

/// Moves the redundant copies of one previewed group, after proving the whole
/// preview again and refusing it when any file is not the one previewed.
pub(super) fn apply_duplicate_group(
    id: u64,
    preview: &DuplicateRepairPreview,
    library: &Library,
    trusted: archivefs_core::safe_read::TrustedRoots,
    cancel: &AtomicBool,
    published: &dyn Fn() -> super::duplicates_page::Published,
    answers: &Sender<Event>,
) -> Result<DuplicateRepairRecord, String> {
    let retained = preview
        .group
        .recommendation
        .retained_path()
        .ok_or_else(|| "The approved duplicate group no longer has a retained copy.".to_string())?;
    std::fs::create_dir_all(&preview.journal_dir)
        .map_err(|error| format!("Could not prepare repair history: {error}"))?;
    let current = prove_duplicate_group_now(
        &preview.group,
        &preview.trusted_root,
        library,
        &preview.matched,
        &trusted,
        Some(cancel),
        published,
    )
    .map_err(|error| format!("The preview is no longer safe: {error}"))?;
    if current.len() != preview.proposals.len()
        || current.iter().zip(&preview.proposals).any(|(now, then)| {
            now.source_path != then.source_path
                || now.action != then.action
                || now.survivor_path != then.survivor_path
                || now.expected_source_identity != then.expected_source_identity
        })
    {
        return Err("The preview no longer describes these files. Preview again.".into());
    }
    move_proven_group(
        id,
        &current,
        retained,
        &preview.trusted_root,
        &preview.journal_dir,
        trusted,
        cancel,
        cancel,
        answers,
    )
    .map_err(|error| match error {
        NotMoved::Refused(error) => format!("The preview is no longer safe: {error}"),
        NotMoved::Uncertain(error) => error,
    })
}

/// Why a proven group was not moved.
pub(super) enum NotMoved {
    /// Before anything was touched.
    Refused(String),
    /// While moving: the receipt says what happened.
    Uncertain(String),
}

/// Moves what [`prove_duplicate_group_now`] has just proven, as one receipt.
#[allow(clippy::too_many_arguments)]
pub(super) fn move_proven_group(
    id: u64,
    current: &[archivefs_core::repair::RepairProposal],
    retained: &Path,
    trusted_root: &Path,
    journal_dir: &Path,
    trusted: archivefs_core::safe_read::TrustedRoots,
    cancel_reading: &AtomicBool,
    cancel_moving: &AtomicBool,
    answers: &Sender<Event>,
) -> Result<DuplicateRepairRecord, NotMoved> {
    let mut cache = archivefs_core::repair::DuplicateHashCache::new();
    let mut transaction = archivefs_core::repair::build_quarantine_transaction(
        current,
        retained,
        trusted_root,
        0,
        &mut cache,
        &trusted,
        Some(cancel_reading),
    )
    .map_err(|error| NotMoved::Refused(error.to_string()))?;
    let _ = answers.send(Event::Progress {
        id,
        progress: super::activity::JobProgress::new("Validating the approved files", "files")
            .with_total(transaction.entries.len() as u64),
    });
    super::duplicate_undo::note_handover(journal_dir, &transaction);
    let outcome = archivefs_core::repair::apply_quarantine_transaction(
        &mut transaction,
        retained,
        trusted_root,
        0,
        trusted,
        journal_dir,
        cancel_moving,
        &mut cache,
    );
    super::duplicate_undo::settle_handover(journal_dir, &transaction);
    let outcome = outcome.map_err(|error| NotMoved::Uncertain(error.to_string()))?;
    let _ = answers.send(Event::Progress {
        id,
        progress: super::activity::JobProgress::new("Writing the repair receipt", "files")
            .with_total(outcome.transaction.entries.len() as u64)
            .at(outcome.transaction.applied_count() as u64),
    });
    Ok(DuplicateRepairRecord {
        transaction: outcome.transaction,
        trusted_root: trusted_root.to_path_buf(),
        journal_dir: journal_dir.to_path_buf(),
    })
}

/// Moves the proven copies of several groups under one receipt; each is proven
/// again against the copy its own group keeps.
#[allow(clippy::too_many_arguments)]
pub(super) fn move_proven_batch(
    id: u64,
    run: &str,
    proposals: &[archivefs_core::repair::RepairProposal],
    trusted_root: &Path,
    journal_dir: &Path,
    trusted: archivefs_core::safe_read::TrustedRoots,
    cancel_reading: &AtomicBool,
    answers: &Sender<Event>,
) -> Result<DuplicateRepairRecord, NotMoved> {
    let mut cache = archivefs_core::repair::DuplicateHashCache::new();
    let mut transaction = archivefs_core::repair::build_quarantine_batch(
        proposals,
        trusted_root,
        0,
        &mut cache,
        &trusted,
        Some(cancel_reading),
    )
    .map_err(NotMoved::Refused)?;
    archivefs_core::repair::mark_quarantine_run(&mut transaction, run);
    let files = transaction.entries.len() as u64;
    let mut moving = |done: usize| {
        let _ = answers.send(Event::Progress {
            id,
            progress: super::activity::JobProgress::new("Moving copies to quarantine", "files")
                .with_total(files)
                .at(done as u64),
        });
    };
    super::duplicate_undo::note_handover(journal_dir, &transaction);
    let outcome = archivefs_core::repair::apply_quarantine_batch(
        &mut transaction,
        trusted_root,
        0,
        trusted,
        journal_dir,
        &AtomicBool::new(false),
        &mut cache,
        &mut moving,
    );
    super::duplicate_undo::settle_handover(journal_dir, &transaction);
    let outcome = outcome.map_err(|error| NotMoved::Uncertain(error.to_string()))?;
    Ok(DuplicateRepairRecord {
        transaction: outcome.transaction,
        trusted_root: trusted_root.to_path_buf(),
        journal_dir: journal_dir.to_path_buf(),
    })
}

pub(super) fn trusted_root_for(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
        .ok_or_else(|| "The duplicate is outside every configured trusted game folder.".into())
}

pub(super) fn load_library(path: &Path) -> Result<Library, String> {
    let sources = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| archivefs_core::dat::configured_catalogues::load_configured_catalogues(&path))
        .unwrap_or_default();
    load_library_with_catalogues(path, &sources)
}

pub(super) fn load_library_with_catalogues(
    path: &Path,
    sources: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
) -> Result<Library, String> {
    let (mut library, rest) = library_first_rows(path)?;
    if let Some(rest) = rest {
        library_add_the_rest(&mut library, rest, path, sources)?;
    }
    Ok(library)
}

/// How long each part of a library read took, for the debug log.
struct PartTimes {
    at: Instant,
    parts: Vec<(&'static str, u128)>,
}

impl PartTimes {
    fn new() -> Self {
        log::debug!("gui_v2 library: first rows: started");
        Self {
            at: Instant::now(),
            parts: Vec::new(),
        }
    }

    /// Ends the part named `name`, started at the last mark. Logged as it
    /// ends, so the last line of a load that never finishes names the place
    /// after it.
    fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        let ms = (now - self.at).as_millis();
        log::debug!("gui_v2 library: first rows: {name} done, {ms} ms");
        self.parts.push((name, ms));
        self.at = now;
    }

    /// Says which part starts now (the parts are in a fixed order).
    fn begin(&self, name: &'static str) {
        log::debug!("gui_v2 library: first rows: {name} starts");
    }

    fn text(&self) -> String {
        (self.parts.iter())
            .map(|(name, ms)| format!("{name} {ms} ms"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What the second part of a library read needs from the first.
pub(super) struct LibraryRest {
    database: Database,
    gate: archivefs_core::bounded_paths::PathGate,
    start: Instant,
    /// The renames the first rows were split by (recorded, unchecked).
    recorded: archivefs_core::catalogue_supersession::RecordedRenames,
    /// The sources the first rows counted as current.
    configured: std::collections::HashSet<i64>,
}

/// The first part of a library read: every game row, ready to select,
/// scroll, search and open, with its catalogue results still to come
/// ([`Library::checks_pending`]). `None` for the rest when there is no
/// library file (nothing more to read).
pub(super) fn library_first_rows(path: &Path) -> Result<(Library, Option<LibraryRest>), String> {
    let start = Instant::now();
    let mut parts = PartTimes::new();
    if !path.exists() {
        return Ok((Library::default(), None));
    }
    // A library from the version before is read as it is; the app asks
    // before upgrading it.
    parts.begin("upgrade check and open");
    let upgrade =
        archivefs_core::pending_index_only_upgrade(path).map(|from| (path.to_path_buf(), from));
    let database = Database::open_read_only(path).map_err(|error| error.to_string())?;
    parts.mark("upgrade check and open");
    // Before any row is counted: an update is no game of its own.
    archivefs_core::dat::rom_organisation::switch_contents::use_kept_switch_contents(path);
    // The Library asks for installed games explicitly; every file tool reads
    // through loaders that never return them.
    parts.begin("rows");
    let archives = database
        .load_library_archives()
        .map_err(|error| error.to_string())?;
    let installed: std::collections::HashMap<i64, archivefs_core::InstalledGameRow> = database
        .installed_game_rows()
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|row| (row.archive_id, row))
        .collect();
    parts.mark("rows");
    // EmuWiz's own applied renames are evidence that an old row has moved. They
    // sit beside the database; nothing is written.
    // What the journals record, no drive looked at: only which rows to show
    // as an older location until the second part has the checked answer.
    parts.begin("renames");
    let recorded = path
        .parent()
        .map(|dir| {
            archivefs_core::catalogue_supersession::applied_renames_recorded(
                &dir.join(archivefs_core::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
            )
        })
        .unwrap_or_default();
    let renames = recorded.for_display();
    parts.mark("renames");
    // A source that is no longer configured is an old library location.
    parts.begin("sources and set audits");
    let configured: std::collections::HashSet<i64> = database
        .list_source_folders()
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|source| source.id)
        // An installer's game folder is a current location too, although it
        // is never one of the configured folders.
        .chain(
            database
                .installed_game_source_ids()
                .map_err(|error| error.to_string())?,
        )
        .collect();
    let matched: std::collections::HashSet<i64> = [
        archivefs_core::dat::set::SetState::Complete,
        archivefs_core::dat::set::SetState::Incomplete,
    ]
    .iter()
    .filter_map(|state| database.set_audit_results_by_state(state).ok())
    .flatten()
    .filter(|result| !result.stale)
    .filter_map(|result| result.archive_id)
    .collect();
    parts.mark("sources and set audits");
    // An old-location row is retired only when its path is confirmed absent;
    // any other error (permission, I/O) keeps it listed.
    // Storage that does not answer is given up, never waited for.
    parts.begin("rows built and sorted (old-location looks)");
    // Answers from an earlier read are used again for a folder that has not
    // changed (see `old_location_looks`).
    let gate = archivefs_core::bounded_paths::PathGate::new();
    let looks = super::old_location_looks::OldLocationLooks::new(&gate);
    let mut library =
        Library::with_history_retiring(archives, renames, Some(&configured), |path| {
            looks.is_absent(path)
        });
    drop(looks);
    // Unknown is never treated as missing: every mark then counts as unconfirmed.
    parts.mark("rows built and sorted");
    // Storage is looked at in the second part: a drive or mount that is slow
    // to answer never holds back the rows. Until then every row says
    // "Checking storage…" and nothing about its file is decided.
    library.mark_storage_pending();
    parts.begin("reference inventory");
    for game in &mut library.games {
        game.installed_unchecked = installed
            .get(&game.archive.id)
            .is_some_and(|row| row.last_check == archivefs_core::InstalledCheck::CouldNotBeChecked);
    }
    library.installed = installed;
    library.identity_context = super::library::IdentityContext {
        inventory: crate::dat_catalogue_picker::reference_inventory(),
        matched,
    };
    parts.mark("reference inventory");
    library.upgrade = upgrade;
    library.mark_checks_pending();
    library.verification = super::library::VerificationCounts::of(&library.games);
    parts.mark("counts");
    library.load_ms = start.elapsed().as_millis();
    log::debug!(
        "gui_v2 library: first rows, {} games, {} ms",
        library.games.len(),
        library.load_ms
    );
    log::debug!("gui_v2 library: first rows parts: {}", parts.text());
    Ok((
        library,
        Some(LibraryRest {
            database,
            gate,
            start,
            recorded,
            configured,
        }),
    ))
}

/// The rows of `library` that belong to a folder removed from the settings and
/// whose storage gave no answer. When that cannot be told, none is.
fn unanswered_records(
    library: &Library,
    database: &Database,
    path: &Path,
) -> std::collections::HashSet<i64> {
    use archivefs_core::record_standing::{RecordStanding, library_record_standings};
    // The same records in the same order as every other page asks about, so
    // the kept answer serves them all. Installed games are never among them.
    let mut archives: Vec<archivefs_core::PersistedArchive> = (library.games.iter())
        .chain(&library.historical)
        .chain(&library.retired)
        .filter(|game| !game.is_installed_game())
        .map(|game| game.archive.clone())
        .collect();
    archives.sort_unstable_by_key(|archive| archive.id);
    match library_record_standings(database, path, &archives) {
        Ok(standings) => standings
            .iter()
            .filter(|(_, standing)| {
                matches!(
                    standing,
                    RecordStanding::Unavailable {
                        removed_folder: true
                    }
                )
            })
            .map(|(id, _)| *id)
            .collect(),
        Err(error) => {
            log::warn!("gui_v2 library: where its records stand was not read: {error}");
            Default::default()
        }
    }
}

/// The rest of a library read, onto the first part: multi-disc sets and
/// every saved catalogue result, judged as before. Games keep their order.
pub(super) fn library_add_the_rest(
    library: &mut Library,
    rest: LibraryRest,
    path: &Path,
    sources: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
) -> Result<(), String> {
    let LibraryRest {
        database,
        mut gate,
        start,
        recorded,
        configured,
    } = rest;
    // A disk that is only busy (or asleep) is waited for: the rows are on
    // screen and say "Checking storage…" and "checking" meanwhile. One slow
    // look otherwise had the whole library said to be not answering, and
    // every saved match on it unproven. One time limit for all of it.
    // (Old-location rows split below through the gate as it was are held
    // back at most, and judged again by the next load.)
    use archivefs_core::bounded_paths::{LOCAL_PATIENCE, PathGate};
    // The checked renames (each folder looked at once, bounded). A journal
    // held back (its folder is redirected) no longer hides its rows: the
    // split is made again from the checked answer. A drive that did not
    // answer in time changes nothing.
    let checked = path
        .parent()
        .map(|dir| {
            archivefs_core::catalogue_supersession::applied_renames_shown(
                &dir.join(archivefs_core::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
            )
        })
        .unwrap_or_default();
    // The one rule every page counts by. Records of a removed folder whose
    // storage gives no answer are not listed as games there, nor here.
    let unanswered = unanswered_records(library, &database, path);
    if checked != recorded || unanswered != library.retired_unanswered {
        log::info!(
            "gui_v2 library: {} recorded renames, {} after checking, {} records of removed \
             folders without an answer; the list is split again",
            recorded.for_display().len(),
            checked.for_display().len(),
            unanswered.len()
        );
        let looks = super::old_location_looks::OldLocationLooks::new(&gate);
        library.split_again(
            checked.for_display(),
            Some(&configured),
            &unanswered,
            |path| looks.is_absent(path),
        );
    }
    // First, and whatever follows: a later failure still knows its storage.
    let looked = Instant::now();
    let until = Instant::now() + LOCAL_PATIENCE;
    let findings = gate.asked_again(until, PathGate::new, |gate| {
        archivefs_core::catalogue_health::storage_findings_or_unconfirmed(&database, gate)
    });
    library.set_storage(&findings);
    log::debug!(
        "gui_v2 library: storage looked at after the first rows, {} ms",
        looked.elapsed().as_millis()
    );
    read_disc_sets(library, &database, path, sources, &gate);
    let dat_evidence = gate
        .asked_again(until, PathGate::new, |gate| {
            database.current_library_dat_evidence_within(sources, gate)
        })
        .map_err(|error| error.to_string())?;
    // Descriptions and pictures only: a table that cannot be read leaves
    // them out and never holds back verification.
    let enrichments = match database.load_screenscraper_enrichments() {
        Ok(enrichments) => enrichments,
        Err(error) => {
            log::warn!("gui_v2 library: ScreenScraper details were not read: {error}");
            library.details_unavailable = true;
            Vec::new()
        }
    };
    let verified = show_dat_evidence(library, dat_evidence);
    library.edition_sources = Some(std::sync::Arc::new(super::one_per_game::Sources {
        database: path.to_path_buf(),
        catalogues: sources.clone(),
        verified,
    }));
    // Titles only, and the last thing added: the rest never waits for them.
    let known = known_titles(&database, sources, &gate, None);
    show_known_titles(library, known);
    super::automatic_titles::judge(
        library,
        archivefs_core::automatic_titles::TitleFacts::beside(path),
    );
    for enrichment in enrichments {
        if let Some(index) = library.by_id.get(&enrichment.archive_id).copied() {
            library.games[index].screenscraper = Some(enrichment);
        }
    }
    library.checks_done();
    library.verification = super::library::VerificationCounts::of(&library.games);
    library.load_ms = start.elapsed().as_millis();
    log::debug!(
        "gui_v2 library: {} games, {} ms",
        library.games.len(),
        library.load_ms
    );
    Ok(())
}

/// The multi-disc sets the library shows, from every row it holds.
pub(super) fn read_disc_sets(
    library: &mut Library,
    database: &Database,
    path: &Path,
    sources: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    gate: &archivefs_core::bounded_paths::PathGate,
) {
    // Every row the first part read (shown, older location, retired).
    let archives: Vec<archivefs_core::PersistedArchive> = library
        .games
        .iter()
        .chain(&library.historical)
        .chain(&library.retired)
        .map(|game| game.archive.clone())
        .collect();
    // Saved sets are shown only while they still count. Reading them is
    // never a reason for the library not to load.
    let (mut saved_media_sets, saved_disc_files) =
        crate::multidisc_launch_view::saved_sets_and_disc_files_within(
            database, &archives, sources, gate,
        )
        .unwrap_or_else(|error| {
            log::debug!("gui_v2 library: saved multi-disc sets not read: {error}");
            Default::default()
        });
    // The player's own confirmed orders follow; a verified set always wins.
    let (confirmed, confirmed_orders_problem) = crate::multidisc_launch_view::player_confirmed_sets(
        path,
        &archives,
        &saved_media_sets,
        gate,
    );
    drop(archives);
    saved_media_sets.extend(confirmed);
    library.disc_lines = std::sync::Arc::new(crate::multidisc_launch_view::disc_lines_of(
        &saved_media_sets,
    ));
    library.saved_media_sets = std::sync::Arc::new(saved_media_sets);
    library.saved_disc_files = std::sync::Arc::new(saved_disc_files);
    library.confirmed_orders_problem = confirmed_orders_problem;
}

/// Every title known without a read, from every source there is, in the order
/// they count: the one place a further source is added. A whole read asks for
/// all games; a renewal names the `games` it judged again and did not find
/// verified: a title by a saved checksum is then looked for only when one of
/// them can have it. What files say about themselves is given for every game:
/// it can have been read since, for games no check was about.
pub(super) fn known_titles(
    database: &Database,
    sources: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    gate: &archivefs_core::bounded_paths::PathGate,
    games: Option<&[&Game]>,
) -> std::collections::HashMap<i64, archivefs_core::dat::title_without_read::TitleWithoutRead> {
    use archivefs_core::dat::title_without_read::{TitleWithoutRead, titles_without_read_here};
    let mut known = std::collections::HashMap::new();
    // By a saved checksum: PlayStation packages only, and finding them reads
    // every "not in this list" result.
    let packages = games.is_none_or(|games| {
        games.iter().any(|game| {
            archivefs_core::dat::catalogue_recognition::is_package(&game.archive.absolute_path)
        })
    });
    if packages {
        match titles_without_read_here(database, sources, gate) {
            Ok(titles) => known = titles,
            Err(error) => log::warn!("gui_v2 library: known titles were not read: {error}"),
        }
    }
    if let Some(games) = games {
        let asked: std::collections::HashSet<i64> =
            games.iter().map(|game| game.archive.id).collect();
        known.retain(|id, _| asked.contains(id));
    }
    // What the files say about themselves, where no list names them: saved
    // earlier, no game file is read here.
    match database.all_inside_titles() {
        Ok(titles) => {
            for saved in titles {
                known
                    .entry(saved.archive_id)
                    .or_insert_with(|| TitleWithoutRead::from_inside(&saved.inside));
            }
        }
        Err(error) => log::warn!("gui_v2 library: titles inside files were not read: {error}"),
    }
    known
}

/// The titles known without a read, onto the games no check has verified. A
/// title a game already has by a saved checksum counts before what its file
/// says; any other is replaced by the newer one.
pub(super) fn show_known_titles(
    library: &mut Library,
    known: std::collections::HashMap<
        i64,
        archivefs_core::dat::title_without_read::TitleWithoutRead,
    >,
) {
    for (archive_id, known) in known {
        if let Some(index) = library.by_id.get(&archive_id).copied()
            && library.games[index].dat_exact.is_none()
        {
            library.games[index].know_title_without_read(known);
        }
    }
}

/// What the saved catalogue results say, onto the games they are about: the
/// whole library, or the few games a check has just saved. Gives back the
/// entries each verified game matched.
pub(super) fn show_dat_evidence(
    library: &mut Library,
    dat_evidence: archivefs_core::CurrentLibraryDatEvidence,
) -> std::collections::HashMap<i64, Vec<archivefs_core::editions::VerifiedEntry>> {
    // Current source and content evidence is shared with Game Details.
    for (archive_id, ecosystem) in dat_evidence.exact {
        if let Some(index) = library.by_id.get(&archive_id).copied() {
            library.games[index].mark_dat_exact(ecosystem);
            library.games[index].made_for = dat_evidence.made_for.get(&archive_id).copied();
            library.games[index].dat_exact_hashes =
                dat_evidence.exact_hashes.get(&archive_id).cloned();
            let entries = dat_evidence.exact_entries.get(&archive_id);
            library.games[index].verified_content =
                Some(Box::new(super::library::VerifiedContent {
                    names: entries
                        .into_iter()
                        .flatten()
                        .map(|entry| entry.game_name.clone())
                        .collect(),
                    sha1: dat_evidence.content_sha1.get(&archive_id).cloned(),
                    sha256: dat_evidence.content_sha256.get(&archive_id).cloned(),
                }));
        }
    }
    for (archive_id, system) in dat_evidence.verified_systems {
        if let Some(index) = library.by_id.get(&archive_id).copied() {
            library.games[index].verified_system = Some(system);
        }
    }
    for (archive_id, found) in dat_evidence.weak_storage {
        if let Some(index) = library.by_id.get(&archive_id).copied() {
            library.games[index].weak_storage = Some(found);
        }
    }
    // After the exact matches and the recorded ones are both in: copies go by either.
    library.group_identical_copies();
    for (archive_id, hashes) in dat_evidence.current_hashes {
        if let Some(index) = library.by_id.get(&archive_id).copied() {
            library.games[index].saved_hashes = Some(hashes);
        }
    }
    // Other saved DAT evidence, shown as such; never a verification.
    for (archive_id, state) in dat_evidence.states {
        if let Some(index) = library.by_id.get(&archive_id).copied() {
            library.games[index].dat_state = Some(state);
        }
    }
    dat_evidence.exact_entries
}

/// A picture taken from a game's own file, made small. Bounded: a file that
/// claims a huge picture is not decoded.
fn small_picture(bytes: &[u8]) -> Option<eframe::egui::ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(256, 256).into_rgba8();
    Some(eframe::egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    ))
}

fn load_detail(game: &Game) -> Result<Detail, String> {
    // A mount that does not answer is given up after a few seconds (the file
    // then counts as changed: no saved region), never holding the lane.
    let (path, platform) = (game.archive.absolute_path.clone(), game.platform.clone());
    let (metadata, other_systems) = archivefs_core::bounded_paths::PathGate::new()
        .ask(&game.archive.absolute_path, move || {
            let metadata = fs::metadata(&path).ok()?;
            let others = archivefs_core::ipf_info::other_systems(&path, &platform);
            Some((metadata, others))
        })
        .flatten()
        .unzip();
    let other_systems = other_systems.flatten();
    let unchanged = metadata.as_ref().is_some_and(|metadata| {
        Some(metadata.len()) == game.archive.size_bytes
            && metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|duration| i64::try_from(duration.as_secs()).ok())
                == game.archive.modified_time_unix_seconds
    });
    let database =
        Database::open_read_only(&default_database_path().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    let checks = database
        .library_dat_identities_for_item(game.archive.id)
        .map_err(|error| error.to_string())?;
    let compatibility = archivefs_core::launch::platform_map::LAUNCH_COMPATIBILITY
        .iter()
        .find(|entry| entry.platform_id == game.platform);
    let mut installed: Vec<_> =
        archivefs_core::diagnostics::profiles::discover_linux_emulator_installations()
            .into_iter()
            .filter(|evidence| evidence.executable.is_some())
            .filter(|evidence| {
                compatibility.is_some_and(|entry| {
                    entry
                        .standalone_adapters
                        .iter()
                        .any(|adapter| adapter.eq_ignore_ascii_case(&evidence.emulator))
                }) || evidence.emulator.eq_ignore_ascii_case("RetroArch")
            })
            .map(|evidence| evidence.emulator)
            .collect();
    installed.sort();
    installed.dedup();
    // Only for the same file the audit saw; a changed file gets no saved region.
    let dat_region = checks.iter().filter(|_| unchanged).find_map(|check| {
        matches!(
            check.verification_state,
            archivefs_core::dat::library_identity_summary::DatVerificationState::VerifiedSingleMatch { .. }
        )
        .then_some(())?;
        (check.audited_hashes.size_bytes == game.archive.size_bytes).then_some(())?;
        let region = check.canonical.region.clone()?;
        Some((region, check.source.source_name.clone()))
    });
    let (mut package, mut missing_files) = (None, Vec::new());
    if let Some(metadata) = metadata.as_ref().filter(|_| game.platform == "PS4") {
        use archivefs_core::ps4_package::{missing_game_files, read_facts};
        let path = &game.archive.absolute_path;
        if metadata.is_dir() {
            missing_files = missing_game_files(path).unwrap_or_default();
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
        {
            package = read_facts(path).ok();
        }
    }
    let package_picture = package
        .as_mut()
        .and_then(|facts| small_picture(&facts.artwork.take()?));
    let disk_format = (metadata.is_some() && game.platform.starts_with("Amiga"))
        .then(|| archivefs_core::amiga_disk_format::in_zip(&game.archive.absolute_path))
        .flatten();
    // Looks for the emulators on disk, so it is done here and not while drawing.
    let format_about = disk_format.as_ref().and_then(|found| {
        use archivefs_core::format_info::{by_id, explain, installed_here};
        Some(explain(&by_id(found.info_id())?, &installed_here()))
    });
    Ok(Detail {
        game: game.archive.id,
        file_present: metadata.is_some(),
        unchanged,
        saved_checks: checks.len(),
        installed,
        dat_region,
        package,
        package_picture,
        missing_files,
        other_systems,
        disk_format,
        format_about,
        technical: format!(
            "Saved health: {}\nSaved checks: {}\n{}",
            game.archive.last_known_health,
            checks.len(),
            game.archive.absolute_path.display()
        ),
    })
}

/// Creates the starter configuration only where the person confirmed it.
/// If the configuration path changed since then, nothing is written.
pub(super) fn create_starter_config_at(expected: &Path) -> Result<(), String> {
    let current = archivefs_core::default_config_path().map_err(|error| error.to_string())?;
    if current != expected {
        return Err(format!(
            "The configuration location changed to {} since you confirmed. Nothing was created; check again and confirm the new location.",
            current.display()
        ));
    }
    // `create_starter_config` never replaces an existing file.
    archivefs_core::create_starter_config(&current).map_err(|error| error.to_string())
}

/// Creates the mount root only when the configuration still names the folder
/// the person confirmed. Core refuses an existing folder or a missing parent.
pub(super) fn create_mount_root_at(expected: &Path) -> Result<(), String> {
    let config = archivefs_core::default_config_path().map_err(|error| error.to_string())?;
    let diagnostics = archivefs_core::run_setup_diagnostics_read_only(&config);
    if diagnostics.mount_root.as_deref() != Some(expected) || !diagnostics.can_create_mount_root {
        return Err(
            "The configured mount folder changed or can no longer be created since you confirmed. Nothing was created; check again."
                .into(),
        );
    }
    archivefs_core::create_configured_mount_root_default()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

pub(super) fn preferences_path() -> Result<PathBuf, String> {
    archivefs_core::app_dirs::config_path(archivefs_core::app_dirs::GUI_PREFERENCES_FILE)
        .map_err(|error| error.to_string())
}

pub(super) fn save_preferences(path: &Path, preferences: &Preferences) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_file()) {
        return Err("GUI v2 settings are not a regular file; no settings were replaced.".into());
    }
    let bytes = serde_json::to_vec(preferences).map_err(|error| error.to_string())?;
    replace_settings_file(path, &bytes)
}

/// Replaces one settings file completely or not at all; never through a link.
pub(super) fn replace_settings_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("No settings directory.")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_file()) {
        return Err("The settings file is not a regular file; it was not replaced.".into());
    }
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    temporary
        .write_all(bytes)
        .map_err(|error| error.to_string())?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temporary.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod duplicate_undo_tests;

/// History from the sealed folder and every legacy folder. Read only: records
/// are found, classified and shown; nothing is rewritten, sealed, moved or
/// created to display them. Only trusted sealed records can offer Undo.
pub(super) fn load_repair_history(journal_dir: &Path, legacy_dirs: &[PathBuf]) -> Payload {
    // For showing History: each folder looked at once, bounded; a folder
    // that does not answer holds back only the journals naming it. Every
    // Undo checks its own journal again, directly, before it changes a file.
    let read = archivefs_core::dat::rename_apply::journal::display_read::DisplayRead::begin();
    let looked = Instant::now();
    let found = archivefs_core::dat::rename_apply::seal::history_evidence(journal_dir, legacy_dirs);
    log::debug!(
        "gui_v2 history: rename history read, {} folders looked at, {} ms",
        read.folders_looked_at(),
        looked.elapsed().as_millis()
    );
    drop(read);
    let mut duplicates = Vec::new();
    let mut playing_libraries = Vec::new();
    let mut organisations = Vec::new();
    let mut mame_reconstructions = Vec::new();
    let mut evidence = Vec::new();
    for item in found {
        let trusted = item.status.trusted()
            && item
                .transaction
                .as_ref()
                .is_some_and(|transaction| transaction.transaction_id == item.file_id);
        let Some(transaction) = item.transaction.clone().filter(|_| trusted) else {
            evidence.push(item);
            continue;
        };
        match super::history_view::source_of(&transaction) {
            super::history_view::Source::DuplicateQuarantine => {
                duplicates.push(DuplicateRepairRecord {
                    trusted_root: PathBuf::from(&transaction.source_scan_root),
                    transaction,
                    journal_dir: journal_dir.to_path_buf(),
                })
            }
            super::history_view::Source::MameReconstruction => {
                mame_reconstructions.push(transaction)
            }
            super::history_view::Source::PlayingLibrary => playing_libraries.push(transaction),
            _ => organisations.push(transaction),
        }
    }
    // From the journals just read (bounded), never a second read: a drive
    // that does not answer must not hold History back.
    let interrupted_renames = super::organise::interrupted_renames(journal_dir, &organisations);
    Payload::RepairHistory {
        duplicates,
        playing_libraries,
        organisations,
        mame_reconstructions,
        evidence,
        interrupted_renames,
        cut_off: None,
    }
}
