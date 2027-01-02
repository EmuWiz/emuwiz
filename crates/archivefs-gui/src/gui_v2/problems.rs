//! Native GUI-v2 problem projection.
//!
//! This module is deliberately a presentation adapter. It does not scan the
//! filesystem, infer identities, or invent repair actions. Findings come from
//! the saved library state and the existing exact-duplicate proof.

use super::library::{DuplicateReport, Game, Library, UNKNOWN_PLATFORM};
use super::routes::{Route, Section};
use archivefs_core::catalogue_health::{FolderFinding, FolderState};
use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
use archivefs_core::identity_attention::{
    ChoiceReason, IdentityAttention, IdentityFacts, InformationalReason, classify_identity,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Ord, PartialOrd)]
pub(super) enum Severity {
    NeedsAttention,
    Warning,
    Informational,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Ord, PartialOrd, Hash)]
pub(super) enum ProblemState {
    Current,
    NeedsEvidence,
    Informational,
}

impl ProblemState {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Current => "Current",
            Self::NeedsEvidence => "Needs evidence",
            Self::Informational => "Informational",
        }
    }

    pub(super) fn is_actionable(self) -> bool {
        !matches!(self, Self::Informational)
    }
}

/// Every kind of finding GUI-v2 can show. Adding a kind forces the three
/// exhaustive matches below (`is_actionable`, `ALL` through the coverage test,
/// and the constructors) to say whether the person gets a next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum ProblemKind {
    /// The file is gone and its folder is still there.
    FileMissing,
    /// The file is gone and so is its folder (a drive that is not connected).
    FileFolderUnavailable,
    /// The file is there but its saved health says it is not usable.
    FileUnhealthy,
    /// A MAME set (judged as a whole set) with a file problem.
    FileMame,
    IdentityConflict,
    IdentityAmbiguous,
    IdentityMame,
    /// Games with no system assigned.
    NoSystem,
    /// A reference database exists for the system but is not installed.
    DatSetupRequired,
    /// A reference database is installed and these games are not matched yet.
    DatMatchAvailable,
    NoReferenceSource,
    MatchedByReference,
    SpecialRelease,
    DuplicateGroup,
}

impl ProblemKind {
    pub(super) const ALL: [ProblemKind; 14] = [
        Self::FileMissing,
        Self::FileFolderUnavailable,
        Self::FileUnhealthy,
        Self::FileMame,
        Self::IdentityConflict,
        Self::IdentityAmbiguous,
        Self::IdentityMame,
        Self::NoSystem,
        Self::DatSetupRequired,
        Self::DatMatchAvailable,
        Self::NoReferenceSource,
        Self::MatchedByReference,
        Self::SpecialRelease,
        Self::DuplicateGroup,
    ];

    /// Informational kinds need nothing from the person and get no button.
    pub(super) fn is_actionable(self) -> bool {
        match self {
            Self::FileMissing
            | Self::FileFolderUnavailable
            | Self::FileUnhealthy
            | Self::FileMame
            | Self::IdentityConflict
            | Self::IdentityAmbiguous
            | Self::IdentityMame
            | Self::NoSystem
            | Self::DatSetupRequired
            | Self::DatMatchAvailable
            | Self::DuplicateGroup => true,
            Self::NoReferenceSource | Self::MatchedByReference | Self::SpecialRelease => false,
        }
    }
}

/// What the destination should open on, carried with the navigation so the
/// person does not have to find the thing again. It only ever selects
/// something that already exists; opening it never starts work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProblemContext {
    None,
    /// Games list on one system (the library's own label for it).
    GamesSystem(String),
    /// Check Games on one platform.
    CheckPlatform(String),
    /// Duplicates page showing one exact-duplicate group (by SHA-256).
    DuplicateGroup(String),
    /// Problems page positioned on the Missing games review.
    MissingReview,
}

/// One next step for a finding: what the button says, where it goes, and what
/// it opens on. Navigation only; nothing here changes a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProblemAction {
    pub(super) label: String,
    pub(super) route: Route,
    pub(super) context: ProblemContext,
}

impl ProblemAction {
    fn new(label: impl Into<String>, route: Route) -> Self {
        Self {
            label: label.into(),
            route,
            context: ProblemContext::None,
        }
    }

    fn with(mut self, context: ProblemContext) -> Self {
        self.context = context;
        self
    }

    fn show_game(game_id: i64) -> Self {
        Self::new("Show game", Route::Game(game_id))
    }

    fn review_mame() -> Self {
        Self::new("Review in MAME", Route::MameWorkflow)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ProblemFilter {
    #[default]
    Actionable,
    All,
}

impl ProblemFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Actionable => "Actionable now",
            Self::All => "All current findings",
        }
    }

    pub(super) fn accepts(self, problem: &Problem) -> bool {
        match self {
            Self::Actionable => problem.state.is_actionable(),
            Self::All => true,
        }
    }
}

/// True only when the game's own identity evidence carries a verified exact
/// MAME machine name (from a checksum-pinned MAME DAT). The platform label,
/// file name, or folder never counts.
pub(super) fn proves_mame(game: &Game) -> bool {
    game.archive.identity_report.as_ref().is_some_and(|report| {
        report.evidence.iter().any(|evidence| {
            evidence.kind == IdentityKind::MameMachineName
                && evidence.status == IdentityStatus::Verified
                && evidence.value.is_some()
        })
    })
}

const MAME_ACTION: &str = "Review this set in the MAME workflow. MAME sets are judged as complete sets, so individual files are not renamed or repaired from this page.";

impl Severity {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "Needs attention",
            Self::Warning => "Warnings",
            Self::Informational => "Informational",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Ord, PartialOrd, Hash)]
pub(super) enum Category {
    Files,
    Duplicates,
    Identity,
    Verification,
}

impl Category {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Files => "Broken or missing files",
            Self::Duplicates => "Duplicate games",
            Self::Identity => "Metadata and identity",
            Self::Verification => "Verification results",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub(super) id: String,
    pub(super) game_id: Option<i64>,
    pub(super) title: String,
    pub(super) category: Category,
    pub(super) severity: Severity,
    pub(super) state: ProblemState,
    pub(super) kind: ProblemKind,
    /// The one obvious next step. `None` only for informational findings.
    pub(super) primary: Option<ProblemAction>,
    pub(super) secondary: Option<ProblemAction>,
    pub(super) affected: String,
    pub(super) location: String,
    pub(super) why: String,
    pub(super) action: String,
    pub(super) safety: String,
    pub(super) undo: String,
    pub(super) technical: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ProblemSummary {
    pub(super) problems: Vec<Problem>,
    pub(super) category_indices: BTreeMap<Category, Vec<usize>>,
    /// How many problems each [`Severity`] has, counted once when built: Home
    /// shows them in every frame, and must not read the whole list for it.
    severity_counts: [usize; 3],
    /// Made while catalogue results were still being read: identity
    /// problems are not counted yet, so no figure is final.
    pub(super) checks_pending: bool,
}

impl ProblemSummary {
    pub(super) fn from_library(library: &Library, duplicates: Option<&DuplicateReport>) -> Self {
        let mut problems = Vec::new();
        let mut groups: BTreeMap<IdentityGroupKey, IdentityGroup> = BTreeMap::new();
        for game in &library.games {
            // Nothing can be said about a game while its storage is away, so
            // it is not a missing game: its folder is one finding below.
            if game.storage_away() {
                continue;
            }
            if game.archive.last_verified_missing_at.is_some()
                || !path_is_present(game)
                || matches!(
                    game.archive.last_known_health.as_str(),
                    "missing" | "corrupt" | "damaged" | "error"
                )
                // As the scan saves them (ArchiveHealth's own names): an
                // archive found damaged or with parts missing.
                || matches!(
                    game.archive.last_known_health.as_str(),
                    "Corrupt" | "MissingParts"
                )
            {
                problems.push(file_problem(game));
            } else if game.dat_exact.is_some() {
                // An exact authoritative DAT match is verified automatically.
            } else if game.checks_pending || library.results_failed() {
                // Its catalogue results are still being read: not a problem
                // until they say so (the summary is made again when they are in).
            } else {
                let facts = IdentityFacts {
                    platform: (game.platform != UNKNOWN_PLATFORM).then_some(game.platform.as_str()),
                    relative_path: &game.archive.relative_path,
                    report: game.archive.identity_report.as_ref(),
                    matched_by_reference_data: library
                        .identity_context
                        .matched
                        .contains(&game.archive.id),
                };
                match classify_identity(&facts, library.identity_context.inventory.as_ref()) {
                    IdentityAttention::Identified => {}
                    IdentityAttention::NeedsChoice(
                        reason @ (ChoiceReason::Conflict | ChoiceReason::Ambiguous),
                    ) => problems.push(identity_choice_problem(game, reason)),
                    other => {
                        let key = IdentityGroupKey::of(other, &game.platform);
                        let group = groups.entry(key).or_default();
                        group.count += 1;
                        if group.samples.len() < 5 {
                            group.samples.push(game.title.clone());
                        }
                    }
                }
            }
        }
        problems.extend(
            library
                .storage_findings
                .iter()
                .filter(|(finding, _)| finding.state.is_away())
                .map(|(finding, games)| storage_away_problem(finding, *games)),
        );
        problems.extend(
            groups
                .into_iter()
                .map(|(key, group)| identity_group_problem(&key, &group)),
        );
        if let Some(report) = duplicates {
            for group in &report.groups {
                problems.push(Problem {
                    id: format!("duplicate-{}-{}", group.exact_index, group.sha256),
                    game_id: None,
                    title: format!("{} identical copies were found", group.members.len()),
                    category: Category::Duplicates,
                    severity: Severity::Warning,
                    state: if report.from_previous_check {
                        ProblemState::NeedsEvidence
                    } else {
                        ProblemState::Current
                    },
                    kind: ProblemKind::DuplicateGroup,
                    primary: Some(
                        ProblemAction::new("Review duplicates", Route::Section(Section::Duplicates))
                            .with(ProblemContext::DuplicateGroup(group.sha256.clone())),
                    ),
                    secondary: None,
                    affected: group.members.iter().map(|member| member.title.as_str()).collect::<Vec<_>>().join(", "),
                    location: if report.from_previous_check {
                        "Duplicate candidates from the previous check"
                    } else {
                        "Current duplicate candidates"
                    }
                    .into(),
                    why: "Keeping multiple byte-for-byte copies makes it harder to know which file to use and wastes space.".into(),
                    action: "Review the duplicate group. EmuWiz will not remove anything from this page.".into(),
                    safety: "Read-only until an existing duplicate-quarantine plan is explicitly reviewed and approved.".into(),
                    undo: "Quarantine undo is available only where the existing repair transaction proves it is safe.".into(),
                    technical: format!("SHA-256 {} · {} bytes · {} files examined", group.sha256, group.size_bytes, report.files_examined),
                });
            }
        }
        problems.sort_by(|a, b| {
            (a.severity, &a.category, &a.title, &a.id).cmp(&(
                b.severity,
                &b.category,
                &b.title,
                &b.id,
            ))
        });
        let mut summary = Self::from_problems(problems);
        summary.checks_pending = library.checks_pending();
        summary
    }

    /// Indexes and counts `problems`, which are shown in the order given.
    pub(super) fn from_problems(problems: Vec<Problem>) -> Self {
        let mut category_indices = BTreeMap::new();
        let mut severity_counts = [0; 3];
        for (index, problem) in problems.iter().enumerate() {
            severity_counts[problem.severity as usize] += 1;
            category_indices
                .entry(problem.category)
                .or_insert_with(Vec::new)
                .push(index);
        }
        Self {
            problems,
            category_indices,
            severity_counts,
            checks_pending: false,
        }
    }

    pub(super) fn count(&self, severity: Severity) -> usize {
        self.severity_counts[severity as usize]
    }

    /// The one "needs attention" number: Home and Problems & Repair both show it.
    pub(super) fn attention_count(&self) -> usize {
        self.count(Severity::NeedsAttention)
    }

    pub(super) fn actionable_count(&self) -> usize {
        self.problems
            .iter()
            .filter(|problem| problem.state.is_actionable())
            .count()
    }
}

/// The one finding for a folder whose storage is away.
fn storage_away_problem(finding: &FolderFinding, games: usize) -> Problem {
    let folder = finding.folder.display();
    let games_words = if games == 1 {
        "1 game is".to_owned()
    } else {
        format!("{games} games are")
    };
    Problem {
        id: format!("storage-away-{folder}"),
        game_id: None,
        title: format!("{games_words} on storage that is not available"),
        category: Category::Files,
        severity: Severity::Warning,
        state: ProblemState::NeedsEvidence,
        kind: ProblemKind::FileFolderUnavailable,
        primary: Some(ProblemAction::new(
            "Review game folders",
            Route::Section(Section::Sources),
        )),
        secondary: None,
        affected: folder.to_string(),
        location: format!("Game folder: {folder}"),
        why: if finding.state == FolderState::NotResponding {
            "This storage did not answer in time, so EmuWiz cannot say whether any game on it is missing."
        } else {
            "The drive or mount EmuWiz recorded for this folder is not there now, so it cannot say whether any game on it is missing."
        }
        .into(),
        action: "Connect or mount the drive, then refresh the library.".into(),
        safety: "Read-only. Library entries, artwork and saves are kept while storage is away.".into(),
        undo: "No file change was made, so there is nothing to undo.".into(),
        technical: format!("Game folder {folder} · {:?}", finding.state),
    }
}

/// Whether the recorded object exists. An arcade set is a folder, not a file.
fn path_is_present(game: &Game) -> bool {
    // Storage that is away or not answering is not asked again.
    if game.storage_away() {
        return false;
    }
    // Storage that may stop answering is not asked game by game, and never
    // from here: only a file on this computer's own disks is looked at.
    if !crate::storage_gate::in_place(&game.archive.absolute_path) {
        return !game.storage.is_some_and(FolderState::cannot_be_reached);
    }
    let directory = archivefs_core::archive_kind_is_directory_item(&game.archive.archive_kind);
    match std::fs::metadata(&game.archive.absolute_path) {
        Ok(metadata) => {
            if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            }
        }
        // Not found (its folder answered without it, or the folder or drive
        // is away) is decided below, from the folder. A read error (a
        // failing disk, a timeout, refused access) proves nothing: the game
        // is offered a fresh check, never listed as missing.
        Err(error) => !matches!(
            archivefs_core::storage_state::error_kind(&game.archive.absolute_path, &error),
            archivefs_core::storage_state::ErrorKind::Missing
                | archivefs_core::storage_state::ErrorKind::CollectionAway
                | archivefs_core::storage_state::ErrorKind::Offline
        ),
    }
}

fn file_problem(game: &Game) -> Problem {
    let present = path_is_present(game);
    let mame = proves_mame(game);
    // A missing file whose folder is also gone usually means a drive that is not
    // connected; a missing file in a folder that is there is a file that moved.
    // A folder that is there but empty, or gone, is an away collection (an
    // unmounted one leaves an empty mount point), never a file that moved.
    let collection_away = !present
        && crate::storage_gate::in_place(&game.archive.absolute_path)
        && std::fs::metadata(&game.archive.absolute_path)
            .err()
            .is_some_and(|error| {
                matches!(
                    archivefs_core::storage_state::error_kind(&game.archive.absolute_path, &error),
                    archivefs_core::storage_state::ErrorKind::CollectionAway
                        | archivefs_core::storage_state::ErrorKind::Offline
                )
            });
    let folder_reachable = !game.storage_away()
        && !collection_away
        && game
            .archive
            .absolute_path
            .parent()
            .is_some_and(std::path::Path::is_dir);
    let kind = if mame {
        ProblemKind::FileMame
    } else if present {
        ProblemKind::FileUnhealthy
    } else if game.storage == Some(FolderState::Uncertain) {
        ProblemKind::FileFolderUnavailable
    } else if folder_reachable
        || matches!(
            game.storage,
            Some(FolderState::FolderGone | FolderState::FolderEmpty)
        )
    {
        ProblemKind::FileMissing
    } else {
        ProblemKind::FileFolderUnavailable
    };
    let id = game.archive.id;
    let title = match kind {
        ProblemKind::FileUnhealthy => format!("{}: check this file again", game.title),
        ProblemKind::FileFolderUnavailable => {
            format!("{}: its storage could not be reached", game.title)
        }
        ProblemKind::FileMissing => format!("{}: file not found", game.title),
        _ => format!("{}: review this MAME set", game.title),
    };
    let (primary, action) = match kind {
        ProblemKind::FileMame => (ProblemAction::review_mame(), MAME_ACTION.to_string()),
        ProblemKind::FileUnhealthy => (
            ProblemAction::new(
                "Check this game",
                Route::Task {
                    section: Section::Check,
                    game: id,
                },
            )
            .with(ProblemContext::CheckPlatform(game.platform.clone())),
            "Check this game again to see whether the file can be read.".to_string(),
        ),
        ProblemKind::FileFolderUnavailable => (
            ProblemAction::new("Review game folders", Route::Section(Section::Sources)),
            "EmuWiz cannot tell whether this game's storage is disconnected or the file is gone. Make sure the drive is connected, then review your game folders.".to_string(),
        ),
        _ => (
            ProblemAction::new("Review missing games", Route::Section(Section::Problems))
                .with(ProblemContext::MissingReview),
            "Review the missing games. EmuWiz can forget entries you confirm are gone, and you can undo that.".to_string(),
        ),
    };
    Problem {
        id: format!("missing-{id}"),
        game_id: Some(id),
        title,
        category: Category::Files,
        severity: Severity::NeedsAttention,
        state: ProblemState::NeedsEvidence,
        kind,
        primary: Some(primary),
        secondary: Some(ProblemAction::show_game(id)),
        affected: format!("{} · {}", game.system_name(), game.title),
        location: if present {
            format!("Current path: {}", game.archive.absolute_path.display())
        } else {
            format!("Last recorded path: {}", game.archive.absolute_path.display())
        },
        why: format!(
            "{} This is what EmuWiz last saw. The contents of the game were not checked again.",
            if present {
                "The file is there, but an earlier check could not read it properly or did not find it."
            } else if game.storage == Some(FolderState::FolderEmpty) {
                "The drive is connected, but the game folder is empty."
            } else if game.storage == Some(FolderState::FolderGone) {
                "The drive is connected, but the game folder is not there."
            } else if game.storage == Some(FolderState::Uncertain) {
                "EmuWiz cannot tell whether the drive is disconnected or the file is gone, so it does not call the file missing."
            } else if folder_reachable {
                "The folder is there, but the file was not found in it."
            } else {
                "EmuWiz could not reach the folder. The drive may be disconnected or busy, so the file is not called missing."
            }
        ),
        action,
        safety: "Read-only. Browsing and verification do not rename, move, delete, or repair the source file.".into(),
        undo: "No file change was made, so there is nothing to undo.".into(),
        technical: format!(
            "Catalogue id {} · source folder {} · recorded path {} · saved health {} · last seen {} · missing recorded {}",
            game.archive.id,
            game.archive.source_folder_id,
            game.archive.absolute_path.display(),
            game.archive.last_known_health,
            game.archive.last_seen_at,
            game.archive.last_verified_missing_at.as_deref().unwrap_or("never")
        ),
    }
}

/// A game whose evidence conflicts or is ambiguous: a person has to choose.
fn identity_choice_problem(game: &Game, reason: ChoiceReason) -> Problem {
    let (title, why, action, kind, label) = match reason {
        ChoiceReason::Conflict => (
            format!("{} has conflicting identification evidence", game.title),
            "Two trusted sources disagree about which game this is, so EmuWiz will not pick one for you.",
            "Review the evidence in the game details and decide which one is right.",
            ProblemKind::IdentityConflict,
            "Review evidence",
        ),
        _ => (
            format!("{} has more than one possible match", game.title),
            "EmuWiz found several possible matches and will not guess between them.",
            "Choose the correct match in the game details.",
            ProblemKind::IdentityAmbiguous,
            "Review matches",
        ),
    };
    let id = game.archive.id;
    let mame = proves_mame(game);
    Problem {
        id: format!("identity-{id}"),
        game_id: Some(id),
        title,
        category: Category::Identity,
        severity: Severity::NeedsAttention,
        state: ProblemState::NeedsEvidence,
        kind: if mame {
            ProblemKind::IdentityMame
        } else {
            kind
        },
        primary: Some(if mame {
            ProblemAction::review_mame()
        } else {
            ProblemAction::new(label, Route::ReviewIdentity(id))
        }),
        secondary: (!mame && game.platform != UNKNOWN_PLATFORM).then(|| {
            ProblemAction::new(
                format!("Check {} games", game.system_name()),
                Route::Section(Section::Check),
            )
            .with(ProblemContext::CheckPlatform(game.platform.clone()))
        }),
        affected: format!("{} · {}", game.system_name(), game.title),
        location: format!("Current path: {}", game.archive.absolute_path.display()),
        why: why.into(),
        action: if mame {
            MAME_ACTION.into()
        } else {
            action.into()
        },
        safety: "Read-only. EmuWiz will not turn a filename hint into a verified identity.".into(),
        undo: "No file change was made, so there is nothing to undo.".into(),
        technical: format!(
            "Catalogue id {} · identity evidence {reason:?}",
            game.archive.id
        ),
    }
}

/// Games that share one unconfirmed-identity situation are one finding, not one
/// finding per game.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IdentityGroupKey {
    kind: u8,
    reason: String,
    platform: String,
}

#[derive(Default)]
struct IdentityGroup {
    count: usize,
    samples: Vec<String>,
}

impl IdentityGroupKey {
    fn of(attention: IdentityAttention, platform: &str) -> Self {
        let (kind, reason, platform) = match attention {
            IdentityAttention::SetupRequired(ecosystem) => {
                (1, ecosystem.label().to_string(), platform)
            }
            IdentityAttention::ActionAvailable => (2, String::new(), platform),
            IdentityAttention::NeedsChoice(_) => (0, String::new(), ""),
            IdentityAttention::Informational(InformationalReason::NoReferenceSource) => {
                (3, String::new(), platform)
            }
            IdentityAttention::Informational(InformationalReason::MatchedByReferenceData) => {
                (4, String::new(), "")
            }
            IdentityAttention::Informational(InformationalReason::SpecialRelease) => {
                (5, String::new(), "")
            }
            IdentityAttention::Identified => (9, String::new(), ""),
        };
        Self {
            kind,
            reason,
            platform: platform.to_string(),
        }
    }
}

fn identity_group_problem(key: &IdentityGroupKey, group: &IdentityGroup) -> Problem {
    let n = group.count;
    let games = if n == 1 { "game" } else { "games" };
    let have = if n == 1 { "has" } else { "have" };
    let platform = key.platform.clone();
    let system = archivefs_core::platform::display_name_for(&key.platform);
    let (title, why, action, kind, severity, state, primary) = match key.kind {
        0 => (
            format!("{n} {games} {have} no system assigned"),
            "EmuWiz cannot launch or identify a game until it knows which system it belongs to.".to_string(),
            "Show these games. Detect Systems asks which system a folder is for, usually once for the whole folder.".to_string(),
            ProblemKind::NoSystem,
            Severity::Warning,
            ProblemState::NeedsEvidence,
            Some(
                ProblemAction::new("Show games without a system", Route::Section(Section::Games))
                    .with(ProblemContext::GamesSystem(UNKNOWN_PLATFORM.to_string())),
            ),
        ),
        1 => (
            format!("{system}: identification data is not set up yet"),
            format!("EmuWiz knows an identification database for this system ({}) but none is installed. {n} {games} can still be played; identification is optional.", key.reason),
            "Set up identification data for this system.".to_string(),
            ProblemKind::DatSetupRequired,
            Severity::Warning,
            ProblemState::NeedsEvidence,
            Some(ProblemAction::new("Set up identification data", Route::Section(Section::Dat))),
        ),
        2 => (
            format!("{system}: {n} {games} {have} not been matched to identification data yet"),
            "These games can still be played. Matching them gives EmuWiz stronger proof of exactly which release each one is.".to_string(),
            "Open Check Games for this system to match its games.".to_string(),
            ProblemKind::DatMatchAvailable,
            Severity::Warning,
            ProblemState::NeedsEvidence,
            Some(
                ProblemAction::new("Review matches", Route::Section(Section::Check))
                    .with(ProblemContext::CheckPlatform(platform)),
            ),
        ),
        3 => (
            format!("{system}: no identification database is available"),
            format!("EmuWiz does not know a reference database for this system, so there is nothing to match {n} {games} against. This is not a problem."),
            "No action is needed.".to_string(),
            ProblemKind::NoReferenceSource,
            Severity::Informational,
            ProblemState::Informational,
            None,
        ),
        4 => (
            format!("{n} arcade {games} matched the reference data"),
            "These sets were checked against the MAME reference data. Nothing is wrong.".to_string(),
            "No action is needed.".to_string(),
            ProblemKind::MatchedByReference,
            Severity::Informational,
            ProblemState::Informational,
            None,
        ),
        _ => (
            format!("{n} special {} (homebrew, prototypes, hacks, translations)", if n == 1 { "release" } else { "releases" }),
            "Normal identification databases do not describe these releases, so they stay unmatched. They can still be played.".to_string(),
            "No action is needed.".to_string(),
            ProblemKind::SpecialRelease,
            Severity::Informational,
            ProblemState::Informational,
            None,
        ),
    };
    Problem {
        id: format!("identity-group-{}-{}-{}", key.kind, key.reason, key.platform),
        game_id: None,
        title,
        category: Category::Identity,
        severity,
        state,
        kind,
        primary,
        secondary: None,
        affected: if key.platform.is_empty() { "Several systems".into() } else { key.platform.clone() },
        location: format!("{n} {games} in your library"),
        why,
        action,
        safety: "Read-only. EmuWiz will not turn a filename hint into a verified identity, and nothing is renamed or moved.".into(),
        undo: "No file change was made, so there is nothing to undo.".into(),
        technical: format!("{n} games · examples: {}", group.samples.join(", ")),
    }
}

#[cfg(test)]
pub(in crate::gui_v2) mod tests {
    use super::*;
    use archivefs_core::PersistedArchive;
    use archivefs_core::identity_attention::ReferenceInventory;

    fn game(id: i64, title: &str, identified: bool, missing: bool) -> Game {
        let mut archive = PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: format!("{title}.zip").into(),
            absolute_path: "/path/that/does/not/exist.zip".into(),
            archive_kind: "zip".into(),
            display_name: title.into(),
            normalized_name: title.into(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("Arcade".into()),
            platform_source: Some("test".into()),
            last_known_health: "pending".into(),
            last_seen_at: "now".into(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        if !missing {
            archive.absolute_path = std::env::current_exe().unwrap();
        }
        Game {
            archive,
            title: title.into(),
            platform: "Arcade".into(),
            identified,
            inspection_incomplete: false,
            dat_exact: None,
            verified_system: None,
            dat_exact_hashes: None,
            copies: 0,
            verified_content: None,
            made_for: None,
            title_without_read: None,
            title_doubt: None,
            saved_hashes: None,
            dat_state: None,
            counted: None,
            dat_proof_invalidated: false,
            weak_storage: None,
            attention: missing,
            storage: None,
            screenscraper: None,
            checks_pending: false,
            storage_pending: false,
            installed_unchecked: false,
            search: title.to_lowercase(),
        }
    }

    /// Only storage known to be away takes its games out of the missing ones.
    #[test]
    fn only_storage_known_to_be_away_is_one_finding_for_all_its_games() {
        let of = |state: Option<FolderState>| {
            let mut library = Library::new(Vec::new());
            library.games = (1..=3)
                .map(|id| {
                    let mut game = game(id, "Game", true, true);
                    game.archive.absolute_path = format!("/nowhere/games/{id}.zip").into();
                    game
                })
                .collect();
            let findings = state.map(|state| FolderFinding {
                folder: "/nowhere/games".into(),
                state,
            });
            library.set_storage(findings.as_slice());
            let summary = ProblemSummary::from_library(&library, None);
            (library, summary)
        };
        for state in [FolderState::Away, FolderState::NotResponding] {
            let (library, summary) = of(Some(state));
            assert_eq!(summary.attention_count(), 0, "{state:?}");
            assert_eq!(summary.problems.len(), 1);
            assert!(
                summary.problems[0]
                    .title
                    .starts_with("3 games are on storage")
            );
            assert_eq!(library.storage_findings[0].1, 3);
            assert_eq!(library.games.len(), 3, "nothing leaves the library");
        }
        for (state, kind) in [
            (FolderState::FolderEmpty, ProblemKind::FileMissing),
            (FolderState::FolderGone, ProblemKind::FileMissing),
            (FolderState::Uncertain, ProblemKind::FileFolderUnavailable),
        ] {
            let (library, summary) = of(Some(state));
            assert_eq!(summary.attention_count(), 3, "{state:?}");
            assert!(summary.problems.iter().all(|problem| problem.kind == kind));
            assert_eq!(library.storage_findings[0].1, 3);
        }
        // No finding about the folder: each absent file is still reported.
        assert_eq!(of(None).1.attention_count(), 3);
    }

    #[test]
    fn saved_health_is_never_presented_as_a_current_verification() {
        let mut saved = game(42, "Restored", false, false);
        saved.archive.last_verified_missing_at = Some("2026-10-20".into());
        saved.archive.last_seen_at = "2026-10-19".into();
        let finding = file_problem(&saved);
        assert_eq!(finding.state, ProblemState::NeedsEvidence);
        assert!(finding.why.contains("what EmuWiz last saw"));
        assert!(finding.why.contains("not checked again"));
        assert!(finding.technical.contains("2026-10-20"));
        assert!(finding.technical.contains("2026-10-19"));
        assert!(finding.why.contains("The file is there"));
        assert!(!finding.title.contains("not found"), "{}", finding.title);
    }

    #[test]
    fn projection_uses_plain_english_and_severity_counts() {
        let library = Library::new(Vec::new());
        let mut library = library;
        library.games = vec![
            game(1, "Pac-Man", false, false),
            game(2, "Missing", true, true),
        ];
        let summary = ProblemSummary::from_library(&library, None);
        assert_eq!(summary.count(Severity::NeedsAttention), 1);
        assert_eq!(summary.count(Severity::Warning), 1);
        assert!(
            summary
                .problems
                .iter()
                .any(|p| p.title.contains("has not been matched"))
        );
        assert!(summary.problems.iter().all(|p| !p.title.contains("::")));
    }

    #[test]
    fn duplicate_projection_is_review_only_and_deterministic() {
        let library = Library::new(Vec::new());
        let report = DuplicateReport {
            files_examined: 2,
            storage: Default::default(),
            from_previous_check: false,
            matched: Default::default(),
            origin: Default::default(),
            exact_groups: Vec::new(),
            groups: vec![super::super::library::DuplicateGroup {
                exact_index: 0,
                kind: "Exact duplicates".into(),
                sha256: "abc".into(),
                size_bytes: 4,
                members: vec![
                    super::super::library::DuplicateMember {
                        path: "/a".into(),
                        title: "A".into(),
                        platform: "Arcade".into(),
                        size_bytes: 4,
                        evidence: "hash".into(),
                    },
                    super::super::library::DuplicateMember {
                        path: "/b".into(),
                        title: "B".into(),
                        platform: "Arcade".into(),
                        size_bytes: 4,
                        evidence: "hash".into(),
                    },
                ],
            }],
        };
        let first = ProblemSummary::from_library(&library, Some(&report));
        let second = ProblemSummary::from_library(&library, Some(&report));
        assert_eq!(first, second);
        assert_eq!(first.problems[0].category, Category::Duplicates);
        assert!(first.problems[0].action.contains("Review"));
        assert_eq!(first.problems[0].state, ProblemState::Current);
        let action = first.problems[0].primary.as_ref().unwrap();
        assert_eq!(action.label, "Review duplicates");
        assert_eq!(action.route, Route::Section(Section::Duplicates));
        assert_eq!(action.context, ProblemContext::DuplicateGroup("abc".into()));
    }

    #[test]
    fn identity_findings_require_evidence_before_rename() {
        let mut library = Library::new(Vec::new());
        library.games = vec![game(3, "Unknown", false, false)];
        let summary = ProblemSummary::from_library(&library, None);
        let problem = &summary.problems[0];
        assert_eq!(problem.state, ProblemState::NeedsEvidence);
        let action = problem.primary.as_ref().unwrap();
        assert_eq!(action.route, Route::Section(Section::Check));
        assert_eq!(
            action.context,
            ProblemContext::CheckPlatform("Arcade".into())
        );
        assert!(!problem.action.to_lowercase().contains("rename"));
        assert!(problem.safety.contains("filename hint"));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_called_missing() {
        // On this computer's own disk: a folder that answers with other files.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("other.zip"), b"x").unwrap();
        if !crate::storage_gate::in_place(dir.path()) {
            eprintln!("NOT RUN: the temporary folder is not on a local disk here");
            return;
        }
        let at = |path: std::path::PathBuf| {
            let mut found = game(7, "Game", true, true);
            found.archive.absolute_path = path;
            // A read failed last time, so the game is listed either way.
            found.archive.last_known_health = "error".into();
            let mut library = Library::new(Vec::new());
            library.games = vec![found];
            let problem = ProblemSummary::from_library(&library, None)
                .problems
                .remove(0);
            // Only a file proven gone is called "not found".
            assert_eq!(
                problem.title.contains("file not found"),
                problem.kind == ProblemKind::FileMissing,
                "{}",
                problem.title
            );
            problem.kind
        };
        // Not there, in a folder that answered: missing.
        assert_eq!(at(dir.path().join("gone.zip")), ProblemKind::FileMissing);
        // In an empty folder (the mount point of a collection that is not
        // mounted): its storage is away, not a file that moved.
        let empty = dir.path().join("empty-mount-point");
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(
            at(empty.join("gone.zip")),
            ProblemKind::FileFolderUnavailable
        );
        // An error that proves nothing (here a name too long to look up):
        // offered a fresh check, never "missing".
        let unreadable = dir.path().join(format!("{}.zip", "n".repeat(300)));
        assert_eq!(at(unreadable), ProblemKind::FileUnhealthy);

        // An archive the scan found damaged is listed, under the name the
        // scan saves it with, and is not called missing.
        let damaged = dir.path().join("other.zip");
        let mut found = game(8, "Damaged", true, false);
        found.archive.absolute_path = damaged;
        found.archive.last_known_health = archivefs_core::ArchiveHealth::Corrupt.to_string();
        let mut library = Library::new(Vec::new());
        library.games = vec![found];
        let problems = ProblemSummary::from_library(&library, None).problems;
        assert_eq!(problems.len(), 1, "a damaged archive is listed");
        assert_eq!(problems[0].kind, ProblemKind::FileUnhealthy);
    }

    #[test]
    fn missing_file_uses_last_recorded_path_instead_of_claiming_current_path() {
        let mut library = Library::new(Vec::new());
        library.games = vec![game(4, "Missing", true, true)];
        let summary = ProblemSummary::from_library(&library, None);
        assert!(
            summary.problems[0]
                .location
                .starts_with("Last recorded path:")
        );
        assert!(
            !summary.problems[0]
                .affected
                .contains("/path/that/does/not/exist.zip")
        );
    }

    #[test]
    fn problem_filter_defaults_to_actionable_and_can_show_all_findings() {
        assert_eq!(ProblemFilter::default(), ProblemFilter::Actionable);
        assert!(ProblemFilter::Actionable.accepts(&Problem {
            id: "id".into(),
            title: "Needs review".into(),
            category: Category::Identity,
            severity: Severity::Warning,
            state: ProblemState::NeedsEvidence,
            kind: ProblemKind::DatMatchAvailable,
            primary: Some(ProblemAction::new(
                "Review matches",
                Route::Section(Section::Check)
            )),
            secondary: None,
            game_id: None,
            affected: "Arcade · Game".into(),
            location: "Current path: /game.zip".into(),
            why: "evidence".into(),
            action: "Review".into(),
            safety: "read-only".into(),
            undo: "none".into(),
            technical: "id".into(),
        }));
    }

    fn mame_game(id: i64, title: &str, missing: bool, verified: bool) -> Game {
        use archivefs_core::game_identity::*;
        let mut game = game(id, title, verified, missing);
        game.archive.identity_report = Some(GameIdentityReport {
            archive_path: game.archive.absolute_path.clone(),
            platform: IdentityPlatform::Arcade,
            format: IdentityImageFormat::LooseCartridgeRom,
            evidence: vec![IdentityEvidence {
                kind: IdentityKind::MameMachineName,
                status: if verified {
                    IdentityStatus::Verified
                } else {
                    IdentityStatus::Candidate
                },
                value: Some("pacman".into()),
                confidence: IdentityConfidence::ExactBytes,
                provenance: IdentityProvenance {
                    archive_path: game.archive.absolute_path.clone(),
                    member_path: None,
                    member_index: None,
                    method: "fixture".into(),
                },
                diagnostic: "fixture".into(),
            }],
            warnings: vec![],
            bytes_read: 1,
            archive_members_inspected: 0,
            metadata_paths_inspected: 0,
            nested_container_depth: 0,
            complete: true,
        });
        game
    }

    fn summary_for(games: Vec<Game>) -> ProblemSummary {
        let mut library = Library::new(Vec::new());
        library.games = games;
        ProblemSummary::from_library(&library, None)
    }

    #[test]
    fn proven_mame_problem_opens_the_existing_mame_workflow() {
        let summary = summary_for(vec![mame_game(10, "pacman", true, true)]);
        let problem = &summary.problems[0];
        let action = problem.primary.as_ref().unwrap();
        assert_eq!(problem.kind, ProblemKind::FileMame);
        assert_eq!(action.label, "Review in MAME");
        assert_eq!(action.route, Route::MameWorkflow);
        // the game is retained for the separate Game Details link only;
        // MameWorkflow carries no set/game payload, so none is invented
        assert_eq!(problem.game_id, Some(10));
    }

    #[test]
    fn mame_problem_offers_no_generic_rename_or_repair() {
        let summary = summary_for(vec![mame_game(10, "pacman", true, true)]);
        let action = summary.problems[0].action.to_lowercase();
        assert!(action.contains("mame workflow"));
        assert!(action.contains("not renamed or repaired"));
        let action = summary.problems[0].primary.as_ref().unwrap();
        assert_eq!(action.route, Route::MameWorkflow);
        assert_ne!(action.label, "Review missing games");
    }

    #[test]
    fn non_mame_and_unproven_problems_keep_existing_destinations() {
        // Arcade platform label alone, a candidate-only MAME name, and no
        // report at all are all not proof.
        let summary = summary_for(vec![
            game(1, "Plain arcade missing", true, true),
            mame_game(2, "candidate", true, false),
            game(3, "Plain unknown", false, false),
        ]);
        for problem in &summary.problems {
            assert!(
                problem
                    .primary
                    .as_ref()
                    .is_none_or(|a| a.route != Route::MameWorkflow),
                "{}",
                problem.id
            );
        }
        let by_id = |id: &str| summary.problems.iter().find(|p| p.id == id).unwrap();
        // The test files do not exist and neither does their folder.
        for id in ["missing-1", "missing-2"] {
            let action = by_id(id).primary.as_ref().unwrap();
            assert_eq!(action.label, "Review game folders");
            assert_eq!(action.route, Route::Section(Section::Sources));
        }
        let matching = by_id("identity-group-2--Arcade").primary.as_ref().unwrap();
        assert_eq!(matching.route, Route::Section(Section::Check));
    }

    #[test]
    fn filter_and_search_do_not_change_mame_classification() {
        let summary = summary_for(vec![mame_game(10, "pacman", true, true)]);
        let before = summary.problems[0].primary.clone();
        for filter in [ProblemFilter::Actionable, ProblemFilter::All] {
            let _ = filter.accepts(&summary.problems[0]);
        }
        let query = "pacman";
        let _visible = summary.problems[0].title.to_lowercase().contains(query);
        assert_eq!(summary.problems[0].primary, before);
        assert_eq!(before.unwrap().route, Route::MameWorkflow);
    }

    #[test]
    fn proves_mame_needs_verified_machine_name_only() {
        assert!(proves_mame(&mame_game(1, "a", false, true)));
        assert!(!proves_mame(&mame_game(2, "b", false, false)));
        assert!(!proves_mame(&game(3, "c", true, false)));
    }

    fn identity_summary(
        games: Vec<Game>,
        inventory: Option<ReferenceInventory>,
        matched: &[i64],
    ) -> ProblemSummary {
        let mut library = Library::new(Vec::new());
        library.games = games;
        library.identity_context = super::super::library::IdentityContext {
            inventory,
            matched: matched.iter().copied().collect(),
        };
        ProblemSummary::from_library(&library, None)
    }

    fn platform_game(id: i64, title: &str, platform: &str) -> Game {
        let mut game = game(id, title, false, false);
        game.platform = platform.into();
        game
    }

    #[test]
    fn ambiguous_evidence_is_a_per_game_choice_and_fails_closed() {
        let mut game = mame_game(5, "twin", false, false);
        game.archive.identity_report.as_mut().unwrap().evidence[0].status =
            archivefs_core::game_identity::IdentityStatus::Ambiguous;
        // even a reference-data match must not hide an ambiguous game
        let summary = identity_summary(vec![game], None, &[5]);
        assert_eq!(summary.problems.len(), 1);
        let problem = &summary.problems[0];
        assert_eq!(problem.severity, Severity::NeedsAttention);
        assert!(problem.title.contains("more than one possible match"));
        assert!(!problem.technical.contains("Identified"));
    }

    #[test]
    fn informational_identity_rows_do_not_count_as_attention() {
        let summary = identity_summary(
            vec![
                platform_game(1, "Mystery", "Thomson MO"),
                platform_game(2, "Cool Demo (Homebrew)", "NES"),
                platform_game(3, "pacman", "Arcade"),
            ],
            None,
            &[3],
        );
        assert_eq!(summary.problems.len(), 3);
        assert_eq!(summary.actionable_count(), 0);
        assert_eq!(summary.count(Severity::NeedsAttention), 0);
        assert_eq!(summary.count(Severity::Informational), 3);
    }

    /// MSX (reviewed in 0.10.2) behaves like any other system with a
    /// reference catalogue: many unmatched games are ONE grouped action, not
    /// one attention item per game.
    #[test]
    fn a_reviewed_older_computer_groups_its_unmatched_games_into_one_action() {
        let games: Vec<_> = (1..=40)
            .map(|id| platform_game(id, &format!("Game {id}"), "MSX"))
            .collect();
        let summary = identity_summary(games, None, &[]);
        assert_eq!(summary.problems.len(), 1);
    }

    #[test]
    fn unmatched_games_are_one_actionable_group_per_system() {
        let summary = identity_summary(
            vec![
                platform_game(1, "A", "NES"),
                platform_game(2, "B", "NES"),
                platform_game(3, "C", "SNES"),
            ],
            None,
            &[],
        );
        assert_eq!(summary.problems.len(), 2);
        assert!(summary.problems.iter().all(|p| {
            p.state.is_actionable()
                && p.severity == Severity::Warning
                && p.kind == ProblemKind::DatMatchAvailable
                && p.primary
                    .as_ref()
                    .is_some_and(|a| a.route == Route::Section(Section::Check))
        }));
        assert!(summary.problems.iter().any(|p| {
            p.title
                .starts_with("Nintendo Entertainment System: 2 games")
        }));
    }

    #[test]
    fn games_without_a_system_ask_for_a_system_choice() {
        let summary = identity_summary(
            vec![platform_game(
                1,
                "Who knows",
                super::super::library::UNKNOWN_PLATFORM,
            )],
            None,
            &[],
        );
        let action = summary.problems[0].primary.as_ref().unwrap();
        assert_eq!(summary.problems[0].kind, ProblemKind::NoSystem);
        assert_eq!(action.route, Route::Section(Section::Games));
        assert_eq!(
            action.context,
            ProblemContext::GamesSystem(super::super::library::UNKNOWN_PLATFORM.into())
        );
        assert!(summary.problems[0].title.contains("no system assigned"));
    }

    #[test]
    fn missing_identification_data_is_setup_only_when_proven_absent() {
        let (platform, _) = ("NES", ());
        let nothing = ReferenceInventory {
            platforms: Default::default(),
            ecosystems: Vec::new(),
            has_unattributed: false,
            ..ReferenceInventory::default()
        };
        let proven = identity_summary(vec![platform_game(1, "A", platform)], Some(nothing), &[]);
        assert!(proven.problems[0].title.contains("not set up yet"));
        // an unattributed catalogue might cover it: only an ordinary action
        let unclear = ReferenceInventory {
            platforms: Default::default(),
            ecosystems: Vec::new(),
            has_unattributed: true,
            ..ReferenceInventory::default()
        };
        let unproven = identity_summary(vec![platform_game(1, "A", platform)], Some(unclear), &[]);
        assert!(
            unproven.problems[0].title.contains("have not been matched")
                || unproven.problems[0].title.contains("has not been matched")
        );
    }

    #[test]
    fn nothing_is_promoted_to_verified_by_projection() {
        let games = vec![
            platform_game(1, "A", "NES"),
            platform_game(2, "pacman", "Arcade"),
        ];
        let mut library = Library::new(Vec::new());
        library.games = games;
        library.identity_context.matched.insert(2);
        let _ = ProblemSummary::from_library(&library, None);
        assert!(library.games.iter().all(|g| !g.identified));
    }

    #[test]
    fn home_and_problems_share_one_attention_number() {
        let mut library = Library::new(Vec::new());
        library.games = vec![
            game(1, "Missing", true, true),
            platform_game(2, "A", "NES"),
            platform_game(3, "Cool (Homebrew)", "NES"),
        ];
        let summary = ProblemSummary::from_library(&library, None);
        let listed = summary
            .problems
            .iter()
            .filter(|p| p.severity == Severity::NeedsAttention)
            .count();
        assert_eq!(summary.attention_count(), listed);
        assert_eq!(listed, 1);
    }

    #[test]
    fn the_stored_counts_match_a_mixed_list() {
        let summary = ProblemSummary::from_problems(
            ProblemKind::ALL
                .into_iter()
                .chain([ProblemKind::FileMissing])
                .map(sample_problem)
                .collect(),
        );
        for severity in [
            Severity::NeedsAttention,
            Severity::Warning,
            Severity::Informational,
        ] {
            let listed = summary
                .problems
                .iter()
                .filter(|problem| problem.severity == severity)
                .count();
            assert!(listed > 0, "the list holds {severity:?}");
            assert_eq!(summary.count(severity), listed, "{severity:?}");
        }
        for (category, indices) in &summary.category_indices {
            assert!(
                indices
                    .iter()
                    .all(|&index| summary.problems[index].category == *category)
            );
        }
        let indexed: usize = summary.category_indices.values().map(Vec::len).sum();
        assert_eq!(indexed, summary.problems.len());
    }

    // ---- action coverage -------------------------------------------------

    /// One real finding of the given kind, built by the same constructors the
    /// summary uses.
    pub(in crate::gui_v2) fn sample_problem(kind: ProblemKind) -> Problem {
        let dir = tempfile::tempdir().unwrap();
        let group = |key_kind: u8, platform: &str| {
            identity_group_problem(
                &IdentityGroupKey {
                    kind: key_kind,
                    reason: "No-Intro".into(),
                    platform: platform.into(),
                },
                &IdentityGroup {
                    count: 3,
                    samples: vec!["A".into()],
                },
            )
        };
        let mut missing_in_reachable_folder = game(1, "Gone", true, true);
        missing_in_reachable_folder.archive.absolute_path = dir.path().join("gone.zip");
        // A reachable folder holds something: an empty one is a collection
        // that is not mounted, never a file that went missing.
        std::fs::write(dir.path().join("still-here.zip"), b"x").unwrap();
        let mut unhealthy = game(2, "Broken", true, false);
        unhealthy.archive.last_known_health = "corrupt".into();
        let plain = game(3, "Plain", true, false);
        match kind {
            ProblemKind::FileMissing => file_problem(&missing_in_reachable_folder),
            ProblemKind::FileFolderUnavailable => file_problem(&game(4, "Away", true, true)),
            ProblemKind::FileUnhealthy => file_problem(&unhealthy),
            ProblemKind::FileMame => file_problem(&mame_game(5, "mame", true, true)),
            ProblemKind::IdentityConflict => {
                identity_choice_problem(&plain, ChoiceReason::Conflict)
            }
            ProblemKind::IdentityAmbiguous => {
                identity_choice_problem(&plain, ChoiceReason::Ambiguous)
            }
            ProblemKind::IdentityMame => {
                identity_choice_problem(&mame_game(6, "mame", false, true), ChoiceReason::Conflict)
            }
            ProblemKind::NoSystem => group(0, UNKNOWN_PLATFORM),
            ProblemKind::DatSetupRequired => group(1, "NES"),
            ProblemKind::DatMatchAvailable => group(2, "NES"),
            ProblemKind::NoReferenceSource => group(3, "Obscure"),
            ProblemKind::MatchedByReference => group(4, ""),
            ProblemKind::SpecialRelease => group(5, ""),
            ProblemKind::DuplicateGroup => {
                let report = DuplicateReport {
                    files_examined: 2,
                    storage: Default::default(),
                    from_previous_check: false,
                    matched: Default::default(),
                    origin: Default::default(),
                    exact_groups: Vec::new(),
                    groups: vec![super::super::library::DuplicateGroup {
                        exact_index: 0,
                        kind: "Exact duplicates".into(),
                        sha256: "abc".into(),
                        size_bytes: 4,
                        members: Vec::new(),
                    }],
                };
                ProblemSummary::from_library(&Library::new(Vec::new()), Some(&report))
                    .problems
                    .remove(0)
            }
        }
    }

    const VAGUE_LABELS: &[&str] = &[
        "Fix",
        "Resolve",
        "Continue",
        "Repair",
        "Advanced",
        "Open specialist interface",
        "OK",
    ];

    #[test]
    fn every_problem_kind_has_a_truthful_action_or_is_informational() {
        let mut seen = std::collections::BTreeSet::new();
        for kind in ProblemKind::ALL {
            let problem = sample_problem(kind);
            assert_eq!(problem.kind, kind, "{kind:?} built a different kind");
            seen.insert(kind);
            assert_eq!(
                problem.state.is_actionable(),
                kind.is_actionable(),
                "{kind:?}: state and kind disagree about needing action"
            );
            if kind.is_actionable() {
                let primary = problem
                    .primary
                    .as_ref()
                    .unwrap_or_else(|| panic!("{kind:?} is actionable but has no action"));
                for action in std::iter::once(primary).chain(problem.secondary.as_ref()) {
                    assert!(!action.label.trim().is_empty(), "{kind:?}");
                    assert!(
                        !VAGUE_LABELS.contains(&action.label.as_str()),
                        "{kind:?}: `{}` does not say what will happen",
                        action.label
                    );
                    // No escape into the legacy window: a game-scoped Task route is
                    // only valid for the sections that have a native page.
                    if let Route::Task { section, .. } = &action.route {
                        assert!(
                            matches!(section, Section::Check | Section::Problems),
                            "{kind:?}: Task route into {section:?} would fall back to the legacy handoff"
                        );
                    }
                }
                assert_ne!(problem.severity, Severity::Informational, "{kind:?}");
            } else {
                assert!(problem.primary.is_none(), "{kind:?} must not have a button");
                assert!(problem.secondary.is_none(), "{kind:?}");
                assert_eq!(problem.severity, Severity::Informational, "{kind:?}");
                assert_eq!(problem.state, ProblemState::Informational, "{kind:?}");
            }
        }
        assert_eq!(seen.len(), ProblemKind::ALL.len());
    }

    #[test]
    fn the_primary_actions_land_on_the_documented_destinations_with_context() {
        let action = |kind| sample_problem(kind).primary.unwrap();
        let a = action(ProblemKind::FileMissing);
        assert_eq!(
            (a.label.as_str(), &a.route, &a.context),
            (
                "Review missing games",
                &Route::Section(Section::Problems),
                &ProblemContext::MissingReview
            )
        );
        let a = action(ProblemKind::FileFolderUnavailable);
        assert_eq!(
            (a.label.as_str(), &a.route),
            ("Review game folders", &Route::Section(Section::Sources))
        );
        let a = action(ProblemKind::FileUnhealthy);
        assert_eq!(a.label, "Check this game");
        assert!(matches!(
            a.route,
            Route::Task {
                section: Section::Check,
                game: 2
            }
        ));
        assert_eq!(a.context, ProblemContext::CheckPlatform("Arcade".into()));
        let a = action(ProblemKind::IdentityConflict);
        assert_eq!(
            (a.label.as_str(), &a.route),
            ("Review evidence", &Route::ReviewIdentity(3))
        );
        let a = action(ProblemKind::IdentityAmbiguous);
        assert_eq!(
            (a.label.as_str(), &a.route),
            ("Review matches", &Route::ReviewIdentity(3))
        );
        let a = action(ProblemKind::NoSystem);
        assert_eq!(a.route, Route::Section(Section::Games));
        assert_eq!(
            a.context,
            ProblemContext::GamesSystem(UNKNOWN_PLATFORM.into())
        );
        let a = action(ProblemKind::DatSetupRequired);
        assert_eq!(
            (a.label.as_str(), &a.route),
            ("Set up identification data", &Route::Section(Section::Dat))
        );
        let a = action(ProblemKind::DatMatchAvailable);
        assert_eq!(
            (a.label.as_str(), &a.route),
            ("Review matches", &Route::Section(Section::Check))
        );
        assert_eq!(a.context, ProblemContext::CheckPlatform("NES".into()));
        let a = action(ProblemKind::DuplicateGroup);
        assert_eq!(a.context, ProblemContext::DuplicateGroup("abc".into()));
        for kind in [ProblemKind::FileMame, ProblemKind::IdentityMame] {
            assert_eq!(action(kind).route, Route::MameWorkflow, "{kind:?}");
        }
    }

    #[test]
    fn a_missing_file_always_also_offers_the_game_itself() {
        for kind in [
            ProblemKind::FileMissing,
            ProblemKind::FileFolderUnavailable,
            ProblemKind::FileUnhealthy,
            ProblemKind::FileMame,
        ] {
            let secondary = sample_problem(kind).secondary.unwrap();
            assert_eq!(secondary.label, "Show game", "{kind:?}");
            assert!(matches!(secondary.route, Route::Game(_)), "{kind:?}");
        }
    }
}

/// Test seam: the route a per-game identity-choice finding sends the person to.
#[cfg(test)]
pub(super) fn tests_support_identity_choice(game: &Game) -> Route {
    identity_choice_problem(game, ChoiceReason::Ambiguous)
        .primary
        .map(|action| action.route)
        .unwrap()
}
