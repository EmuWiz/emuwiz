//! Rename ONE library game to a file name the person types (Blue "Rename…").
//!
//! This is not a new rename engine. It feeds a single candidate, carrying the
//! typed name, to the organiser in [`OrganisationMode::RenameInPlace`], so the
//! existing safeguards all apply unchanged: review-time source identity,
//! collision and case-only collision refusal, apply-time revalidation, the
//! journalled no-clobber executor, catalogue rebinding (the same game row
//! keeps its id, metadata, favourites and collections) and History Undo.
//!
//! What this module adds is only what a typed name needs:
//! - the typed name is normalised and kept to the file's own extension;
//! - files that reference the game by name (`.cue`/`.m3u`/`.m3u8`/`.gdi` in
//!   its folder or any folder above it inside the library folder) would
//!   break, so such a rename is refused rather than silently breaking launch;
//! - RetroArch finds saves and save states by the game's file name, so they
//!   are renamed with the game in the same journalled transaction (one Undo
//!   puts both back). Nothing is guessed: a save another library game could
//!   own, a save name already taken, an unreadable save folder or a running
//!   RetroArch refuses the whole rename. Cheat files and play-time logs are
//!   found by the same name and follow afterwards ([`super::by_name_follow`]);
//! - the preview lists the consequences it cannot carry out yet.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::game_groups::GameGroups;
use super::model::{OrganisationMode, OrganisationPlan, OrganisationStatus};
use super::plan::{OrganisationCandidate, OrganisationPlanRequest, build_game_rename_plan};
use super::transaction::{
    apply_organisation_transaction, build_organisation_transaction, live_resolution_for,
    prepare_organisation_catalogue, revalidate_organisation_plan,
};
use crate::dat::classification::ContentSelectionPolicy;
use crate::dat::rename_apply::{ApplyOutcome, RenameTransaction, TransactionState};
use crate::dat::single_archive_rename::{self, SingleArchive, TitleOnly};
use crate::safe_read::TrustedRoots;

/// Longest file name accepted (bytes), well under common filesystem limits.
const MAX_NAME_BYTES: usize = 200;

/// Sidecar types whose text names other game files.
pub(crate) const REFERENCING_EXTENSIONS: [&str; 4] = ["cue", "m3u", "m3u8", "gdi"];

/// A reviewed one-game rename, ready to be confirmed.
#[derive(Debug, Clone)]
pub struct GameRenamePreview {
    pub plan: OrganisationPlan,
    pub approved: BTreeSet<String>,
    pub source: PathBuf,
    pub destination: PathBuf,
    /// The library source folder holding the game (the rename's trusted root).
    pub source_root: PathBuf,
    /// The full new file name (with extension) the apply must still produce.
    pub new_file_name: String,
    /// Plain-language consequences shown before confirming.
    pub notes: Vec<String>,
    /// Where RetroArch saves were looked for (re-checked at apply).
    pub save_locations: RetroArchSaveLocations,
    /// RetroArch saves and save states renamed with the game.
    pub saves: Vec<SaveRename>,
    /// Set when the game's own folder is renamed with it.
    pub folder: Option<FolderRename>,
    /// Set when the game is a multi-disc set renamed whole (see
    /// [`super::disc_set_rename`]).
    pub disc_set: Option<super::disc_set_rename::DiscSetRename>,
    /// Saves named after the game whose owner cannot be told (only from
    /// [`preview_game_rename_asking`]). Nothing is applied until the person
    /// chose with [`GameRenamePreview::choose_for_uncertain_saves`].
    pub uncertain_saves: Vec<UncertainSave>,
    /// What the person chose for [`Self::uncertain_saves`].
    pub uncertain_choice: Option<UncertainSaveChoice>,
    /// Set when the game trades names with others (see [`super::swap_groups`]):
    /// its new name is taken until they move, so it is applied only with them,
    /// never by [`apply_game_rename_batch`].
    pub swap: Option<super::swap_groups::SwapRole>,
}

/// A save named after the game that another library game could also own,
/// or whose name is not one RetroArch gives a save: whose it is cannot be
/// told, so the person decides.
#[derive(Debug, Clone)]
pub struct UncertainSave {
    pub source: PathBuf,
    /// Plain words: why its owner cannot be told.
    pub why: String,
    /// The rename if the person says it is this game's save; `Err` (why)
    /// when it could not be renamed safely even then.
    pub rename: Result<SaveRename, String>,
}

/// The person's choice for saves whose owner cannot be told. Skipping the
/// game is closing the preview: nothing changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncertainSaveChoice {
    /// Rename the game; the uncertain saves keep their names and places.
    LeaveInPlace,
    /// The person ticked that the saves are this game's: they are renamed
    /// with it in the same History record, and Undo puts them back.
    RenameWithGame,
}

impl GameRenamePreview {
    /// The system of the game being renamed, as the plan recorded it.
    #[must_use]
    pub fn platform_id(&self) -> Option<&str> {
        self.plan
            .entries
            .iter()
            .find(|entry| entry.source_path == self.source)
            .and_then(|entry| entry.platform.as_deref())
    }

    /// Whether this renames one checked 7z or RAR (see
    /// [`crate::dat::single_archive_rename`]).
    #[must_use]
    pub fn is_single_archive(&self) -> bool {
        self.plan
            .entries
            .iter()
            .any(|entry| entry.source_path == self.source && entry.is_single_archive(false))
    }

    /// Looks at a 7z or RAR again, inside and out, before it is renamed: why
    /// it keeps its file name, `None` for any other file and for one that may
    /// be renamed. Reads the archive's table of contents, so on a worker only.
    pub fn archive_refusal(
        &self,
        database: &crate::Database,
        mounts: &crate::dat::archive_mounts::ArchiveMounts,
        cancel: &AtomicBool,
    ) -> Result<Option<TitleOnly>, String> {
        if !self.is_single_archive() {
            return Ok(None);
        }
        let read = |error| format!("could not read the library: {error}");
        let id = database
            .find_archive_id_by_absolute_path(&self.source)
            .map_err(read)?;
        let (Some(id), Some(platform)) = (id, self.platform_id()) else {
            return Ok(Some(TitleOnly::NotIdentified));
        };
        let said = crate::dat::single_archive_rename::may_rename(
            database,
            id,
            &self.source,
            platform,
            mounts,
            cancel,
        )
        .map_err(read)?;
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(super::transaction::BUILD_CANCELLED.into());
        }
        Ok(said.err())
    }

    /// [`crate::dat::rename_policy::name_policy`] with the game's system.
    #[must_use]
    pub fn name_policy(&self) -> crate::dat::rename_policy::NamePolicy {
        if self.is_single_archive() {
            return crate::dat::rename_policy::NamePolicy::MayRename;
        }
        crate::dat::rename_policy::name_policy_for(&self.source, self.platform_id())
    }

    /// Why this game keeps its file name, `None` when it may be renamed.
    #[must_use]
    pub fn keeps_its_name(&self) -> Option<&'static str> {
        if self.is_single_archive() {
            return None;
        }
        crate::dat::rename_policy::keeps_its_name_for(&self.source, self.platform_id())
    }
}

/// A game's own folder renamed together with the game: the folder holds
/// nothing else, so it moves with the file and the empty old folder goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRename {
    pub old_dir: PathBuf,
    pub new_dir: PathBuf,
}

impl GameRenamePreview {
    /// Records the person's choice for [`Self::uncertain_saves`]. Refused
    /// when a save cannot be renamed safely even as this game's, or when a
    /// choice was already made (preview again to choose differently).
    pub fn choose_for_uncertain_saves(
        &mut self,
        choice: UncertainSaveChoice,
    ) -> Result<(), String> {
        if self.uncertain_choice.is_some() {
            return Err("A choice was already made for these saves. Preview again to choose differently. Nothing was changed.".into());
        }
        if choice == UncertainSaveChoice::RenameWithGame {
            let renames = self
                .uncertain_saves
                .iter()
                .map(|save| save.rename.clone())
                .collect::<Result<Vec<_>, _>>()?;
            self.saves.extend(renames);
            self.saves.sort_by(|a, b| a.source.cmp(&b.source));
        }
        for save in &self.uncertain_saves {
            self.notes.push(match choice {
                UncertainSaveChoice::LeaveInPlace => format!(
                    "{} keeps its name and place: you chose to leave it as it is.",
                    file_name_of(&save.source)
                ),
                UncertainSaveChoice::RenameWithGame => format!(
                    "{} is renamed with the game because you confirmed it is this game's save; Undo puts it back.",
                    file_name_of(&save.source)
                ),
            });
        }
        self.uncertain_choice = Some(choice);
        Ok(())
    }

    /// The person chose "Keep the library title as it is": the rename and its
    /// Undo leave the title alone (a title they set is never overwritten
    /// either way). Call before confirming.
    pub fn keep_library_title(&mut self) {
        for entry in &mut self.plan.entries {
            if let Some(serde_json::Value::Object(binding)) = &mut entry.catalogue_binding {
                binding.insert("keep_title".into(), serde_json::Value::Bool(true));
            }
        }
    }
}

/// Where the person gave the go-ahead for a rename. Recorded in the
/// journal, so History says who or what approved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalSurface {
    /// The Apply button on the Rename page.
    RenamePageButton,
    /// The person's explicit confirmation inside Mr Wizzy's conversation.
    AssistantConversation,
}

impl ApprovalSurface {
    fn key(self) -> &'static str {
        match self {
            Self::RenamePageButton => "rename_page",
            Self::AssistantConversation => "assistant_chat",
        }
    }

    /// The words History uses.
    pub fn plain(self) -> &'static str {
        match self {
            Self::RenamePageButton => "approved on the Rename page",
            Self::AssistantConversation => "approved in Mr Wizzy's chat",
        }
    }
}

/// Journal marker on a save entry carried with its game (for History wording).
/// Part of the reason a rename is refused because its save's new name is one
/// another game would use for its own saves.
pub const SAVE_NAME_SHARED: &str = "would use for its saves too";

/// Why a reviewed rename cannot be done: the plain words for the person,
/// and the kind when it is one pages group by. The kind is set where the
/// refusal is decided, so grouping never depends on the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub kind: Option<RefusalKind>,
    pub reason: String,
}

/// The refusals pages group by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalKind {
    /// The plan found a conflict ([`super::model::ConflictKind`]).
    Conflict(super::model::ConflictKind),
    /// The new name is held by another file with exactly the same bytes: an
    /// extra copy of a game that is already named correctly. It is left as
    /// it is; nothing is renamed, overwritten or deleted.
    ExtraCopy,
    /// A new save name is one another game would use for its saves.
    SaveNameTaken,
    /// A 7z or RAR that keeps its file name; its title may change.
    TitleOnly(TitleOnly),
    /// The wanted name is held by a file of the same size that is over the
    /// limit for comparing in the preview: maybe an extra copy, never called
    /// one until Duplicates has read both files.
    PossibleExtraCopy,
}

/// Largest file compared byte for byte to prove an extra copy.
const EXTRA_COPY_LIMIT: u64 = 256 * 1024 * 1024;

/// Why a plan entry was refused: its conflict, except that a name held by a
/// file with exactly the same bytes is an extra copy, which needs no decision.
fn refusal_kind(
    database: &crate::Database,
    entry: &super::model::OrganisationPlanEntry,
    source: &Path,
) -> Option<RefusalKind> {
    let conflict = entry.conflict?;
    if conflict == super::model::ConflictKind::DestinationExists {
        let destination = &entry.destination_path;
        // Over the comparing limit a copy is never called one here: a
        // clean-up could not prove it, so Duplicates gets the pair to read.
        let over_limit = same_size_over_limit(source, destination);
        match same_by_saved_checks(database, source, destination) {
            Some(false) => {}
            _ if over_limit => return Some(RefusalKind::PossibleExtraCopy),
            Some(true) => return Some(RefusalKind::ExtraCopy),
            None if same_bytes_elsewhere(source, destination) => {
                return Some(RefusalKind::ExtraCopy);
            }
            None => {}
        }
    }
    Some(RefusalKind::Conflict(conflict))
}

/// Whether two different files hold the same bytes by what their last checks
/// read: the SHA-1 of each whole file, while neither changed since. `None`
/// when either has no such check: only reading them tells. It decides what the
/// list SAYS; a clean-up compares both files again before it names a copy
/// ([`super::name_sources::RuleRow::extra_copy`]).
fn same_by_saved_checks(database: &crate::Database, first: &Path, second: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let plain = |path: &Path| {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|found| found.is_file())
    };
    let (a, b) = (plain(first)?, plain(second)?);
    if a.dev() == b.dev() && a.ino() == b.ino() {
        return Some(false);
    }
    if a.len() != b.len() {
        return Some(false);
    }
    Some(saved_sha1(database, first)? == saved_sha1(database, second)?)
}

/// The SHA-1 of the whole file at `path` as its saved checks recorded it, when
/// every check that read the file as it is now agrees on it.
fn saved_sha1(database: &crate::Database, path: &Path) -> Option<String> {
    use crate::dat::library_identity_summary::DiscFileState;
    let id = database
        .find_archive_id_by_absolute_path(path)
        .ok()
        .flatten()?;
    let mut found: Option<String> = None;
    for saved in database.library_dat_identities_for_item(id).ok()? {
        if !saved.disc_members.is_empty()
            || saved.file_state_for_path(path) != DiscFileState::Unchanged
        {
            continue;
        }
        let Some(sha1) = saved.audited_hashes.sha1.as_deref() else {
            continue;
        };
        let sha1 = sha1.to_ascii_lowercase();
        if found.as_ref().is_some_and(|earlier| *earlier != sha1) {
            return None;
        }
        found = Some(sha1);
    }
    found
}

/// Two different plain files of the same size, over the comparing limit:
/// decided from their sizes alone, nothing is read.
fn same_size_over_limit(first: &Path, second: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(a), Ok(b)) = (
        std::fs::symlink_metadata(first),
        std::fs::symlink_metadata(second),
    ) else {
        return false;
    };
    a.is_file()
        && b.is_file()
        && a.len() == b.len()
        && a.len() > EXTRA_COPY_LIMIT
        && !(a.dev() == b.dev() && a.ino() == b.ino())
}

/// How much is read of one file before the other, when two are compared.
const PIECE: usize = 4 * 1024 * 1024;

thread_local! {
    /// How many pairs of files this thread read to compare them.
    pub(super) static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// And how many bytes of them, both files together.
    static COMPARED_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// What [`same_bytes_elsewhere`] read on this thread since the last call:
/// pairs of files and bytes. Resets both.
pub(crate) fn take_compared() -> (usize, u64) {
    (
        COMPARED.with(|pairs| pairs.replace(0)),
        COMPARED_BYTES.with(|bytes| bytes.replace(0)),
    )
}

/// True only when both are plain files, are not the same file, and hold the
/// same bytes, read now. Any doubt (too large, unreadable) is false.
pub(crate) fn same_bytes_elsewhere(first: &Path, second: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let (Ok(a), Ok(b)) = (
        std::fs::symlink_metadata(first),
        std::fs::symlink_metadata(second),
    ) else {
        return false;
    };
    if !a.is_file() || !b.is_file() || a.len() != b.len() || a.len() > EXTRA_COPY_LIMIT {
        return false;
    }
    if a.dev() == b.dev() && a.ino() == b.ino() {
        return false;
    }
    let (Ok(mut x), Ok(mut y)) = (std::fs::File::open(first), std::fs::File::open(second)) else {
        return false;
    };
    COMPARED.with(|compared| compared.set(compared.get() + 1));
    // Large pieces: two files of one spinning disk are read in turn, and every
    // change from one to the other moves its head.
    let (mut left, mut right) = (vec![0u8; PIECE], vec![0u8; PIECE]);
    loop {
        let Ok(n) = x.read(&mut left) else {
            return false;
        };
        if n == 0 {
            return y.read(&mut right).is_ok_and(|m| m == 0);
        }
        COMPARED_BYTES.with(|bytes| bytes.set(bytes.get() + 2 * n as u64));
        if y.read_exact(&mut right[..n]).is_err() || left[..n] != right[..n] {
            return false;
        }
    }
}

impl From<TitleOnly> for Refusal {
    fn from(why: TitleOnly) -> Self {
        Self {
            kind: Some(RefusalKind::TitleOnly(why)),
            reason: why.refusal(),
        }
    }
}

impl From<String> for Refusal {
    fn from(reason: String) -> Self {
        Self { kind: None, reason }
    }
}

impl From<&str> for Refusal {
    fn from(reason: &str) -> Self {
        reason.to_string().into()
    }
}

impl From<Refusal> for String {
    fn from(refusal: Refusal) -> Self {
        refusal.reason
    }
}

pub const SAVE_ENTRY_KEY: &str = crate::database::organisation_paths::SAVE_KEY;

/// Journal marker on every renamed game: which surface approved it.
pub const APPROVAL_SURFACE_KEY: &str = "emuwiz_rename_approved_by_v1";

/// How long an approval stays good. A preview older than this is built again.
/// How long an approval (and so a preview shown for Apply) stays valid.
pub const APPROVAL_LIFETIME: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The person's go-ahead for ONE exact preview. It is created only by
/// [`approve_preview`], by the layer that showed the person that preview and
/// saw them confirm (the Rename page button, or the assistant's conversation
/// UI), never by a language model. Not `Clone`; every apply consumes it.
#[derive(Debug)]
pub struct RenameApproval {
    fingerprint: String,
    surface: ApprovalSurface,
    nonce: u64,
    minted: std::time::Instant,
}

static USED_APPROVALS: std::sync::Mutex<BTreeSet<u64>> = std::sync::Mutex::new(BTreeSet::new());

impl RenameApproval {
    pub fn surface(&self) -> ApprovalSurface {
        self.surface
    }
}

/// Hash of everything the person approved: every old to new name, the folder
/// change, each file's identity, each save, and the library-title choice
/// (carried in the catalogue binding).
fn preview_fingerprint(previews: &[&GameRenamePreview]) -> String {
    use sha2::{Digest, Sha256};
    let mut lines: Vec<String> = previews
        .iter()
        .map(|preview| {
            let identity = preview
                .plan
                .entries
                .iter()
                .map(|entry| {
                    serde_json::json!([
                        &entry.source_identity,
                        &entry.catalogue_binding,
                        entry.destination_path,
                        &entry.deferred_capture,
                    ])
                    .to_string()
                })
                .collect::<Vec<_>>()
                .join("|");
            let saves = preview
                .saves
                .iter()
                .map(|save| {
                    format!(
                        "{}>{}#{}",
                        save.source.display(),
                        save.destination.display(),
                        serde_json::to_string(&save.identity).unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let folder = preview
                .folder
                .as_ref()
                .map(|folder| format!("{}>{}", folder.old_dir.display(), folder.new_dir.display()))
                .unwrap_or_default();
            let set = preview
                .disc_set
                .as_ref()
                .map(|set| {
                    let members = set
                        .members
                        .iter()
                        .map(|(a, b)| format!("{}>{}", a.display(), b.display()))
                        .collect::<Vec<_>>()
                        .join(",");
                    let sheets = set
                        .rewrites
                        .iter()
                        .map(|r| {
                            format!(
                                "{}={}>{}",
                                r.old_path.display(),
                                crate::dat::rename_apply::sheet_text::digest(&r.original),
                                crate::dat::rename_apply::sheet_text::digest(&r.rewritten)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    format!("{members}#{sheets}")
                })
                .unwrap_or_default();
            let uncertain = preview
                .uncertain_saves
                .iter()
                .map(|save| save.source.display().to_string())
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "{}>{}|{}|{}|{}|{}|{}|g{}|{}={:?}",
                preview.source.display(),
                preview.destination.display(),
                preview.new_file_name,
                folder,
                saves,
                identity,
                set,
                preview.plan.generation,
                uncertain,
                preview.uncertain_choice
            )
        })
        .collect();
    lines.sort();
    let mut hasher = Sha256::new();
    for line in &lines {
        hasher.update(line.as_bytes());
        hasher.update([0u8]);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Mints the approval for exactly these previews. Call it only at the moment
/// the person confirms what they were shown: the Rename page's button, or the
/// assistant conversation UI after it showed the exact preview and the
/// person said yes. The model itself never calls this or an apply function.
pub fn approve_preview(
    previews: &[&GameRenamePreview],
    surface: ApprovalSurface,
) -> RenameApproval {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let clock = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64);
    RenameApproval {
        fingerprint: preview_fingerprint(previews),
        surface,
        nonce: clock
            ^ NEXT
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .rotate_left(48),
        minted: std::time::Instant::now(),
    }
}

/// Checks and consumes `approval` for these previews. Refuses a replayed,
/// expired or mismatched approval, and one when no History record can be
/// written (nothing could then be undone).
fn consume_approval(
    approval: &RenameApproval,
    previews: &[&GameRenamePreview],
    journal_dir: &Path,
) -> Result<(), String> {
    if approval.minted.elapsed() > APPROVAL_LIFETIME {
        return Err(
            "The approval has expired. Preview again and approve again. Nothing was changed."
                .into(),
        );
    }
    if approval.fingerprint != preview_fingerprint(previews) {
        return Err("This approval is for a different preview. Preview again and approve what you see. Nothing was changed.".into());
    }
    // Undo needs a History record: it must be writable before anything moves.
    std::fs::create_dir_all(journal_dir)
        .and_then(|()| {
            let probe = journal_dir.join(format!(".approval-probe-{}", approval.nonce));
            std::fs::write(&probe, b"")?;
            std::fs::remove_file(&probe)
        })
        .map_err(|error| {
            format!("History cannot be written ({error}), so nothing was renamed: it could not be undone.")
        })?;
    let mut used = USED_APPROVALS
        .lock()
        .map_err(|_| "approval state is unavailable".to_string())?;
    if !used.insert(approval.nonce) {
        return Err(
            "This approval was already used. Preview again and approve again. Nothing was changed."
                .into(),
        );
    }
    Ok(())
}

/// One RetroArch save or save state renamed with its game, in the same
/// folder, with the identity the preview saw (a save changed since refuses).
#[derive(Debug, Clone)]
pub struct SaveRename {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub identity: crate::dat::rename_apply::model::ObjectIdentity,
}

/// Folders where RetroArch may keep this game's saves and save states, from
/// RetroArch's own configuration (`savefile_directory`, `savestate_directory`
/// and per-core overrides). RetroArch also writes beside the game file when a
/// configured folder is unset or missing; that folder is always searched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetroArchSaveLocations {
    pub directories: Vec<PathBuf>,
    /// Configured folders that could not be examined reliably. Any entry
    /// refuses the rename: saves there could not be ruled out.
    pub uncheckable: Vec<String>,
    /// Configured save or state folders whose drive is away (a folder under
    /// /mnt, /media or /run/media that is not there or does not answer, or
    /// one on a drive the system table lists that is not mounted now). Any
    /// entry refuses the rename: the saves there would lose their game.
    pub unavailable: Vec<UnavailableSaveFolder>,
    /// RetroArch was running when this was read: it may be playing the game
    /// and write its save under the old name, so saves are not renamed then.
    pub retroarch_running: bool,
    /// What a running RetroArch names on its command line or holds open,
    /// read once with `retroarch_running` (a batch never scans per game).
    pub retroarch_open: Vec<PathBuf>,
    /// A RetroArch profile may write a game's first battery save beside the
    /// game (see [`first_save_lands_beside`]).
    pub first_save_beside: bool,
    /// Files other than saves that RetroArch finds by the game's file name:
    /// they follow a rename afterwards (see [`super::by_name_follow`]) and
    /// never refuse one.
    pub by_name: Vec<FilesByName>,
}

/// One folder where RetroArch keeps one file per game, named
/// `<the game's file stem>.<ending>`, such as a core's folder of cheats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesByName {
    pub folder: PathBuf,
    /// The ending, in lower case (`cht`, `lrtl`).
    pub ending: &'static str,
    /// Endings of the games this folder's core plays, in lower case; empty
    /// when not known. A game the core does not play only shares the name.
    pub plays: Vec<String>,
}

impl FilesByName {
    /// Where this folder keeps the file of a game with this file stem.
    pub(super) fn file_named(&self, stem: &str) -> PathBuf {
        self.folder.join(format!("{stem}.{}", self.ending))
    }

    /// [`Self::file_named`], when something is there.
    pub(super) fn named(&self, stem: &str) -> Option<PathBuf> {
        let file = self.file_named(stem);
        std::fs::symlink_metadata(&file).ok().map(|_| file)
    }

    /// Whether this folder's core could play `game`; what cannot be told is
    /// not ruled out.
    pub(super) fn could_play(&self, game: &Path) -> bool {
        let Some(ending) = game.extension().and_then(|ending| ending.to_str()) else {
            return false;
        };
        let ending = ending.to_ascii_lowercase();
        if self.plays.is_empty() || self.plays.contains(&ending) {
            return true;
        }
        // A core plays what is inside an archive.
        match ending.as_str() {
            "zip" => {
                let (zip, plays) = (game.to_path_buf(), self.plays.clone());
                // Through the storage gate: a silent drive is not waited for.
                crate::look_through_a_gate(game, move || {
                    std::fs::File::open(zip)
                        .ok()
                        .and_then(|zip| crate::zip_open::open_zip(zip).ok())
                        .is_none_or(|zip| {
                            zip.file_names().any(|name| {
                                // A name that cannot be read is not ruled out.
                                let Ok(name) = name else { return true };
                                name.rsplit_once('.').is_some_and(|(_, ending)| {
                                    plays.contains(&ending.to_ascii_lowercase())
                                })
                            })
                        })
                })
                .unwrap_or(true)
            }
            "7z" | "rar" => true,
            _ => false,
        }
    }

    /// This folder's file of `game`, when its core could play the game.
    fn of(&self, game: &Path) -> Option<PathBuf> {
        self.named(game.file_stem()?.to_str()?)
            .filter(|_| self.could_play(game))
    }
}

/// The cheat folder of every installed core: `<cheats>/<the core's own
/// name>`, which is where RetroArch loads a game's cheats from. The folders
/// of the downloaded cheat collection are named after systems and belong to
/// no game, so they are never among these.
fn cheat_folders(
    report: &crate::emulator_environment::retroarch::RetroArchEnvironmentReport,
) -> Vec<FilesByName> {
    use crate::emulator_environment::retroarch::PathPurpose;
    core_folders(report, PathPurpose::Cheats, None, "cht")
}

/// The play-time log folder of every installed core:
/// `<playlists>/logs/<the core's own name>`, where RetroArch keeps
/// `<game file stem>.lrtl`. A game's play time goes with it through a rename.
fn play_log_folders(
    report: &crate::emulator_environment::retroarch::RetroArchEnvironmentReport,
) -> Vec<FilesByName> {
    use crate::emulator_environment::retroarch::PathPurpose;
    core_folders(report, PathPurpose::Playlists, Some("logs"), "lrtl")
}

/// `<the folder of `purpose`>[/below]/<core's own name>` for every installed
/// core of every profile, each holding files ending `ending`.
fn core_folders(
    report: &crate::emulator_environment::retroarch::RetroArchEnvironmentReport,
    purpose: crate::emulator_environment::retroarch::PathPurpose,
    below: Option<&str>,
    ending: &'static str,
) -> Vec<FilesByName> {
    use crate::emulator_environment::retroarch::CoreInfoFinding;
    let mut out: Vec<FilesByName> = Vec::new();
    for profile in &report.profiles {
        let Some(root) = profile
            .paths
            .iter()
            .find(|path| path.purpose == purpose)
            .and_then(|path| path.resolved_path.as_ref())
            .filter(|path| !path.lossy)
        else {
            continue;
        };
        for core in &profile.cores {
            let CoreInfoFinding::Found {
                core_name: Some(name),
                supported_extensions,
                ..
            } = &core.info
            else {
                continue;
            };
            if name.is_empty() || name.contains('/') || name.starts_with('.') {
                continue;
            }
            let mut folder = PathBuf::from(&root.display);
            if let Some(below) = below {
                folder.push(below);
            }
            folder.push(name);
            let plays: Vec<String> = supported_extensions
                .iter()
                .map(|ending| ending.to_ascii_lowercase())
                .collect();
            match out.iter_mut().find(|known| known.folder == folder) {
                // Two cores of one name: what either plays, or not known.
                Some(known) if known.plays.is_empty() || plays.is_empty() => known.plays.clear(),
                Some(known) => known.plays.extend(plays),
                None => out.push(FilesByName {
                    folder,
                    ending,
                    plays,
                }),
            }
        }
    }
    out
}

/// A configured RetroArch folder whose drive is away, and where it is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableSaveFolder {
    pub folder: PathBuf,
    /// The setting and the settings file that name it.
    pub setting: String,
    /// It did not answer, or could not be read, rather than being not
    /// there: a slow or stuck drive, or no permission. It refuses the same,
    /// but the player is told to try again, not to connect a drive.
    pub no_answer: bool,
    /// What the folder is to RetroArch, so the sentence calls it that.
    pub kind: FolderKind,
}

/// What a refused folder is to RetroArch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    /// A save or save-state folder.
    Saves,
    /// RetroArch's own settings folder.
    Settings,
    /// The folder RetroArch loads its cores from.
    Cores,
    /// The folder of the cores' descriptions.
    CoreInfo,
    /// The folder of RetroArch's per-core and per-game settings.
    Overrides,
}

impl FolderKind {
    fn noun(self) -> &'static str {
        match self {
            Self::Saves => "your save folder",
            Self::Settings => "RetroArch's settings folder",
            Self::Cores => "RetroArch's cores folder",
            Self::CoreInfo => "RetroArch's core information folder",
            Self::Overrides => "RetroArch's folder of per-core and per-game settings",
        }
    }
}

/// What was refused because a save drive is away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwayFor {
    Rename,
    Move,
}

/// Each folder as what it is and where it is ("your save folder X",
/// "RetroArch's settings folder Y"), joined; and whether there is more than
/// one.
fn joined(folders: &[&UnavailableSaveFolder]) -> (String, bool) {
    let names: Vec<String> = folders
        .iter()
        .map(|a| format!("{} {}", a.kind.noun(), a.folder.display()))
        .collect();
    match names.as_slice() {
        [one] => (one.clone(), false),
        [rest @ .., last] => (format!("{} and {last}", rest.join(", ")), true),
        [] => (String::new(), false),
    }
}

/// `text` with its first letter a capital.
fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What the refused folders have in common to say.
struct AwayWords {
    /// One sentence per kind of trouble, naming every folder once.
    list: String,
    /// Some folder is not there (a drive away), not only silent.
    any_gone: bool,
    /// More than one folder did not answer ("them", not "it").
    quiet_many: bool,
    /// Where every refused folder is set.
    settings: String,
}

/// Every refused folder, named once as what it is, by what was wrong:
/// "Your save folder X is not available (is its drive connected?)." for one
/// not there, and "EmuWiz could not look into your save folder Y just now
/// (…)." for one that did not answer or could not be read.
fn away_folders(away: &[UnavailableSaveFolder]) -> AwayWords {
    let gone: Vec<&UnavailableSaveFolder> = away.iter().filter(|a| !a.no_answer).collect();
    let quiet: Vec<&UnavailableSaveFolder> = away.iter().filter(|a| a.no_answer).collect();
    let mut sentences = Vec::new();
    match joined(&gone) {
        (names, _) if names.is_empty() => {}
        (one, false) => sentences.push(format!(
            "{} is not available (is its drive connected?).",
            sentence_case(&one)
        )),
        (many, true) => sentences.push(format!(
            "{} are not available (are their drives connected?).",
            sentence_case(&many)
        )),
    }
    let (quiet_names, quiet_many) = joined(&quiet);
    if !quiet_names.is_empty() {
        sentences.push(if quiet_many {
            format!(
                "EmuWiz could not look into {quiet_names} just now (their drives may be slow or not responding, or EmuWiz may not be allowed to read them)."
            )
        } else {
            format!(
                "EmuWiz could not look into {quiet_names} just now (its drive may be slow or not responding, or EmuWiz may not be allowed to read it)."
            )
        });
    }
    let mut settings: Vec<&str> = Vec::new();
    for a in gone.iter().chain(&quiet) {
        if !settings.contains(&a.setting.as_str()) {
            settings.push(&a.setting);
        }
    }
    AwayWords {
        list: sentences.join(" "),
        any_gone: !gone.is_empty(),
        quiet_many,
        settings: settings.join("; "),
    }
}

/// For a folder that only did not answer: what to do if that never ends
/// (EmuWiz may never be allowed to read it), and where it is set.
fn if_it_keeps_happening(words: &AwayWords) -> String {
    let it = if words.quiet_many { "them" } else { "it" };
    format!(
        "If this keeps happening, check that EmuWiz may read {it}, or change the folder in RetroArch ({}).",
        words.settings
    )
}

/// The refusal for a rename or a move while a save drive is away or does
/// not answer.
pub fn save_drive_away_refusal(away: &[UnavailableSaveFolder], what: AwayFor) -> String {
    let words = away_folders(away);
    let done = match what {
        AwayFor::Rename => "Nothing was renamed",
        AwayFor::Move => "Nothing was moved",
    };
    if words.any_gone {
        format!(
            "{} {done}, so your saves stay with their games. Connect it and try again. If that drive is gone for good, change the folder in RetroArch ({}).",
            words.list, words.settings
        )
    } else {
        format!(
            "{} {done}, so your saves stay with their games. Try again in a moment. {}",
            words.list,
            if_it_keeps_happening(&words)
        )
    }
}

/// The refusal for an Undo (of a rename or a move) while a save drive is
/// away or does not answer: nothing is undone, so no game is parted from its
/// saves.
pub fn save_drive_away_on_undo(away: &[UnavailableSaveFolder], partly_undone: bool) -> String {
    let words = away_folders(away);
    let nothing = if partly_undone {
        "Nothing more was undone"
    } else {
        "Nothing was undone"
    };
    if words.any_gone {
        format!(
            "{} {nothing}, so your saves stay with their games. Connect the drive and press Undo again. If that drive is gone for good, change the folder in RetroArch ({}).",
            words.list, words.settings
        )
    } else {
        format!(
            "{} {nothing}, so your saves stay with their games. Press Undo again in a moment. {}",
            words.list,
            if_it_keeps_happening(&words)
        )
    }
}

/// `Err` with the Undo's words while a save drive is away.
pub(crate) fn refuse_undo_while_save_drive_away(
    locations: &RetroArchSaveLocations,
    partly_undone: bool,
) -> Result<(), String> {
    if locations.unavailable.is_empty() {
        Ok(())
    } else {
        Err(save_drive_away_on_undo(
            &locations.unavailable,
            partly_undone,
        ))
    }
}

/// `Err` with the move's words while a save drive is away.
pub(crate) fn refuse_move_while_save_drive_away(
    locations: &RetroArchSaveLocations,
) -> Result<(), String> {
    if locations.unavailable.is_empty() {
        Ok(())
    } else {
        Err(save_drive_away_refusal(
            &locations.unavailable,
            AwayFor::Move,
        ))
    }
}

/// The drives this computer knows: the mount points the system table
/// (/etc/fstab) lists, and the real filesystems mounted now (an automount
/// placeholder is not a mounted drive). Read from local files only; links in
/// the listed points are resolved before they are compared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveDriveView {
    pub listed: Vec<PathBuf>,
    pub mounted: Vec<PathBuf>,
}

/// Whether the folder of `file` is there with its drive, so that a file
/// missing from it is really gone and not only out of reach.
pub(crate) fn folder_is_connected(file: &Path) -> bool {
    use crate::bounded_paths::{Storage, storage_of};
    use crate::emulator_environment::retroarch::SaveDirectoryStatus;
    let Some(folder) = file.parent() else {
        return false;
    };
    if storage_of(folder) != Storage::Present {
        return false;
    }
    let prober = crate::source_availability::SourceProber::live();
    resolve_links(&prober, folder).is_some_and(|folder| {
        !SaveDriveView::read(&prober).drive_away(&folder, SaveDirectoryStatus::Usable)
    })
}

const REMOVABLE_ROOTS: [&str; 3] = ["/mnt", "/media", "/run/media"];

impl SaveDriveView {
    pub fn read(prober: &crate::source_availability::SourceProber) -> Self {
        let field = |raw: &str| PathBuf::from(unescape_mount_field(raw));
        let listed = std::fs::read_to_string("/etc/fstab")
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| line.split_whitespace().nth(1))
            .filter(|point| point.starts_with('/'))
            .map(field)
            .map(|point| resolve_links(prober, &point).unwrap_or(point))
            .collect();
        let mounted = std::fs::read_to_string("/proc/self/mountinfo")
            .unwrap_or_default()
            .lines()
            .filter(|line| {
                line.split(" - ")
                    .nth(1)
                    .and_then(|rest| rest.split(' ').next())
                    != Some("autofs")
            })
            .filter_map(|line| line.split(' ').nth(4))
            .map(field)
            .collect();
        Self { listed, mounted }
    }

    /// A drive the table lists, holding `path`, that is not mounted now.
    fn listed_but_away(&self, path: &Path) -> bool {
        self.listed
            .iter()
            .filter(|point| point.as_path() != Path::new("/"))
            .filter(|point| path.starts_with(point))
            .any(|point| !self.mounted.contains(point))
    }

    /// Whether a configured folder (links already resolved) with this status
    /// is on a drive that is away. Under /mnt, /media or /run/media a folder
    /// that is not there is away unless a real drive mounted below that root
    /// holds it (then it was only never created); one that does not answer
    /// is always away. Elsewhere only a listed drive that is not mounted is.
    pub fn drive_away(
        &self,
        resolved: &Path,
        status: crate::emulator_environment::retroarch::SaveDirectoryStatus,
    ) -> bool {
        self.trouble(resolved, status).is_some()
    }

    /// The same, and which of the two it is: `Some(false)` not there (a
    /// drive away), `Some(true)` no answer or not readable.
    pub fn trouble(
        &self,
        resolved: &Path,
        status: crate::emulator_environment::retroarch::SaveDirectoryStatus,
    ) -> Option<bool> {
        use crate::emulator_environment::retroarch::SaveDirectoryStatus as S;
        let root = REMOVABLE_ROOTS
            .iter()
            .map(Path::new)
            .find(|root| resolved.starts_with(root));
        let on_a_mounted_drive = root.is_some_and(|root| {
            self.mounted
                .iter()
                .any(|m| m.starts_with(root) && resolved.starts_with(m))
        });
        let gone = self.listed_but_away(resolved);
        let away = match status {
            S::Missing | S::NotADirectory => gone || (root.is_some() && !on_a_mounted_drive),
            // A listed drive that is not mounted is away; otherwise it did
            // not answer.
            S::Uncheckable => return (gone || root.is_some()).then_some(!gone),
            // An empty folder where a listed drive is not mounted.
            S::Usable | S::NotWritable => gone,
            // A link is judged by where it leads (see `resolve_links`).
            S::Symlink => false,
        };
        away.then_some(false)
    }
}

/// `path` with every link in it followed (at most 40), each look bounded;
/// `None` when a look got no answer. A part that is not there ends the walk
/// with the rest appended as written.
pub(crate) fn resolve_links(
    prober: &crate::source_availability::SourceProber,
    path: &Path,
) -> Option<PathBuf> {
    use crate::source_availability::{Bounded, FileKind};
    use std::path::Component;
    let mut done = PathBuf::from("/");
    let mut rest: std::collections::VecDeque<std::ffi::OsString> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect();
    let mut hops = 0;
    while let Some(part) = rest.pop_front() {
        if part == ".." {
            done.pop();
            continue;
        }
        let next = done.join(&part);
        match prober.stat_bounded(&next, false) {
            Bounded::Answered(facts) if facts.kind == FileKind::Link => {
                hops += 1;
                if hops > 40 {
                    return None;
                }
                let target = prober.read_link_bounded(&next).answered()?;
                if target.is_absolute() {
                    done = PathBuf::from("/");
                }
                for c in target.components().rev() {
                    match c {
                        Component::Normal(p) => rest.push_front(p.to_os_string()),
                        Component::ParentDir => rest.push_front("..".into()),
                        _ => {}
                    }
                }
            }
            Bounded::Answered(_) => done = next,
            Bounded::Absent => {
                done = next;
                done.extend(rest);
                return Some(done);
            }
            _ => return None,
        }
    }
    Some(done)
}

/// The host filesystem, with every look at a path that is not on this
/// computer's own disks bounded (a drive that does not answer is reported
/// as an error after the deadline, never waited on).
struct BoundedLookFilesystem {
    prober: crate::source_availability::SourceProber,
}

impl crate::emulator_environment::ReadOnlyHostFilesystem for BoundedLookFilesystem {
    fn probe(&self, path: &Path) -> crate::emulator_environment::FsProbe {
        use crate::emulator_environment::FsProbe;
        use crate::source_availability::{Bounded, FileKind};
        match self.prober.stat_bounded(path, false) {
            Bounded::Answered(facts) => match facts.kind {
                FileKind::File => FsProbe::PresentFile,
                FileKind::Folder => FsProbe::PresentDirectory,
                FileKind::Link => FsProbe::Symlink,
                FileKind::Other => FsProbe::WrongType,
            },
            Bounded::Absent => FsProbe::Missing,
            _ => FsProbe::IoError,
        }
    }
    fn directory_writable(&self, path: &Path) -> Option<bool> {
        crate::emulator_environment::HostReadOnlyFilesystem.directory_writable(path)
    }
    fn size_no_follow(&self, path: &Path) -> Option<u64> {
        crate::emulator_environment::HostReadOnlyFilesystem.size_no_follow(path)
    }
    fn probe_executable(&self, path: &Path) -> crate::emulator_environment::ExecutableProbe {
        crate::emulator_environment::HostReadOnlyFilesystem.probe_executable(path)
    }
    fn resolve_executable(&self, path: &Path) -> Option<PathBuf> {
        crate::emulator_environment::HostReadOnlyFilesystem.resolve_executable(path)
    }
    fn probe_firmware_candidate(&self, path: &Path) -> crate::emulator_environment::FsProbe {
        crate::emulator_environment::HostReadOnlyFilesystem.probe_firmware_candidate(path)
    }
    fn read_bounded(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> crate::emulator_environment::BoundedReadResult {
        crate::emulator_environment::HostReadOnlyFilesystem.read_bounded(path, max_bytes)
    }
    fn executable_header(&self, path: &Path) -> crate::emulator_environment::BoundedReadResult {
        crate::emulator_environment::HostReadOnlyFilesystem.executable_header(path)
    }
    fn list_dir_bounded(
        &self,
        path: &Path,
        max_entries: usize,
    ) -> crate::emulator_environment::BoundedListResult {
        crate::emulator_environment::HostReadOnlyFilesystem.list_dir_bounded(path, max_entries)
    }
    fn probe_regular_file_executable_bit(&self, path: &Path) -> Option<bool> {
        crate::emulator_environment::HostReadOnlyFilesystem.probe_regular_file_executable_bit(path)
    }
}

impl RetroArchSaveLocations {
    /// Reads the installed RetroArch configuration (read-only). No RetroArch
    /// profile means no configured folders; the game's own folder is still
    /// searched.
    pub fn discover() -> Self {
        let mut locations = Self::discover_in(
            &crate::emulator_environment::retroarch::DiscoveryEnvironment::from_process_environment(
            ),
        );
        locations.retroarch_running = crate::retroarch_playlist_relink::retroarch_is_running();
        if locations.retroarch_running {
            locations.retroarch_open = crate::retroarch_playlist_relink::retroarch_open_paths().1;
        }
        locations
    }

    /// [`Self::discover`] for a given environment (tests use a scratch home).
    pub fn discover_in(
        environment: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    ) -> Self {
        // The drives are read after the folders were looked at, so a drive
        // an automount brought in by that look counts as mounted.
        Self::discover_then(environment, SaveDriveView::read)
    }

    /// [`Self::discover_in`] with a given view of the drives (tests use a
    /// made-up table, never the real one).
    pub fn discover_with_drives(
        environment: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
        drives: &SaveDriveView,
    ) -> Self {
        Self::discover_then(environment, |_| drives.clone())
    }

    fn discover_then(
        environment: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
        drives: impl FnOnce(&crate::source_availability::SourceProber) -> SaveDriveView,
    ) -> Self {
        use crate::emulator_environment::FsProbe;
        use crate::emulator_environment::retroarch::{
            SaveDirectoryStatus, discover_retroarch_environment,
        };
        let filesystem = BoundedLookFilesystem {
            prober: crate::source_availability::SourceProber::live(),
        };
        let report = discover_retroarch_environment(&filesystem, environment);
        // A save folder that is itself an automount point is mounted only
        // when something looks inside it: one bounded look into each folder
        // under /mnt, /media and /run/media before the mount list is read.
        if let Ok(report) = &report {
            for finding in report.profiles.iter().flat_map(|p| &p.save_directories) {
                if let Some(directory) = &finding.directory {
                    let path = Path::new(&directory.display);
                    if REMOVABLE_ROOTS.iter().any(|root| path.starts_with(root)) {
                        let _ = filesystem.prober.list_bounded(path, 1);
                    }
                }
            }
        }
        let drives = drives(&filesystem.prober);
        let status_of = |probe: FsProbe| match probe {
            FsProbe::PresentDirectory => SaveDirectoryStatus::Usable,
            FsProbe::Missing => SaveDirectoryStatus::Missing,
            FsProbe::Symlink => SaveDirectoryStatus::Symlink,
            FsProbe::PresentFile | FsProbe::WrongType => SaveDirectoryStatus::NotADirectory,
            _ => SaveDirectoryStatus::Uncheckable,
        };
        // Links are followed (bounded) before a folder is judged, and a
        // folder that is itself a link is judged by the place it leads to,
        // looked at again (bounded). No answer counts as away.
        let resolve = |path: &Path, status: SaveDirectoryStatus| {
            let resolved = resolve_links(&filesystem.prober, path)?;
            let status = if status == SaveDirectoryStatus::Symlink {
                use crate::emulator_environment::ReadOnlyHostFilesystem;
                status_of(filesystem.probe(&resolved))
            } else {
                status
            };
            Some((resolved, status))
        };
        let away = |path: &Path, status: SaveDirectoryStatus| match resolve(path, status) {
            Some((resolved, status)) => drives.trouble(&resolved, status),
            // No answer while following its links.
            None => Some(true),
        };
        let report = match report {
            Ok(report) => report,
            Err(error) => {
                return Self {
                    directories: Vec::new(),
                    uncheckable: vec![format!("RetroArch settings could not be read ({error})")],
                    first_save_beside: true,
                    ..Self::default()
                };
            }
        };
        let mut locations = Self {
            first_save_beside: first_save_lands_beside(&report),
            by_name: cheat_folders(&report)
                .into_iter()
                .chain(play_log_folders(&report))
                .collect(),
            ..Self::default()
        };
        let away_at = |locations: &mut Self,
                       folder: PathBuf,
                       setting: String,
                       no_answer: bool,
                       kind: FolderKind| {
            if !locations
                .unavailable
                .iter()
                .any(|known| known.folder == folder)
            {
                locations.unavailable.push(UnavailableSaveFolder {
                    folder,
                    setting,
                    no_answer,
                    kind,
                });
            }
        };
        let home = environment
            .home
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_default();
        for profile in &report.profiles {
            let settings = &profile.config_file.path.display;
            // RetroArch's own folders on a drive that is away hide its save
            // folders (the settings, the per-core settings, the cores and
            // their descriptions): the same refusal.
            let config_dir = Path::new(&profile.config_directory.path.display);
            if let Some(no_answer) = away(config_dir, status_of(profile.config_directory.probe)) {
                away_at(
                    &mut locations,
                    config_dir.to_path_buf(),
                    "RetroArch's settings folder".into(),
                    no_answer,
                    FolderKind::Settings,
                );
            }
            for path in profile.paths.iter().filter(|path| {
                matches!(
                    path.purpose,
                    crate::emulator_environment::retroarch::PathPurpose::Cores
                        | crate::emulator_environment::retroarch::PathPurpose::CoreInfo
                )
            }) {
                if let (Some(resolved), Some(probe)) = (&path.resolved_path, path.probe)
                    && let Some(no_answer) = away(Path::new(&resolved.display), status_of(probe))
                {
                    away_at(
                        &mut locations,
                        PathBuf::from(&resolved.display),
                        format!("{} in {settings}", path.config_key),
                        no_answer,
                        if path.purpose
                            == crate::emulator_environment::retroarch::PathPurpose::Cores
                        {
                            FolderKind::Cores
                        } else {
                            FolderKind::CoreInfo
                        },
                    );
                }
            }
            if let Some(overrides) =
                crate::emulator_environment::retroarch::configured_override_folder(
                    &filesystem,
                    Path::new(settings),
                    &home,
                )
            {
                use crate::emulator_environment::ReadOnlyHostFilesystem;
                if let Some(no_answer) = away(&overrides, status_of(filesystem.probe(&overrides))) {
                    away_at(
                        &mut locations,
                        overrides,
                        format!("rgui_config_directory in {settings}"),
                        no_answer,
                        FolderKind::Overrides,
                    );
                }
            }
        }
        for profile in &report.profiles {
            // A settings file that exists but was not read completely could
            // name a save folder this check never sees.
            use crate::emulator_environment::retroarch::ConfigReadOutcome;
            let read_fully = matches!(
                profile.config_file.read,
                ConfigReadOutcome::Parsed { complete: true, .. }
            );
            if !read_fully && profile.config_file.probe != FsProbe::Missing {
                locations.uncheckable.push(format!(
                    "{} (RetroArch settings not fully readable)",
                    profile.config_file.path.display
                ));
            }
        }
        for finding in report
            .profiles
            .iter()
            .flat_map(|profile| &profile.save_directories)
        {
            // A folder whose drive is away: the saves there would lose
            // their game, so the rename waits for it.
            if let Some(directory) = &finding.directory
                && let Some(no_answer) = away(Path::new(&directory.display), finding.status)
            {
                away_at(
                    &mut locations,
                    PathBuf::from(&directory.display),
                    format!(
                        "{} in {}",
                        finding.config_key, finding.settings_file.display
                    ),
                    no_answer,
                    FolderKind::Saves,
                );
                continue;
            }
            // A folder that is a link to a healthy place: searched where it
            // leads; nothing there: no saves there.
            if let Some(directory) = &finding.directory
                && finding.status == SaveDirectoryStatus::Symlink
                && !directory.lossy
                && let Some((resolved, status)) =
                    resolve(Path::new(&directory.display), finding.status)
            {
                match status {
                    SaveDirectoryStatus::Usable | SaveDirectoryStatus::NotWritable => {
                        if !locations.directories.contains(&resolved) {
                            locations.directories.push(resolved);
                        }
                        continue;
                    }
                    SaveDirectoryStatus::Missing | SaveDirectoryStatus::NotADirectory => continue,
                    _ => {}
                }
            }
            match (&finding.directory, finding.status) {
                // Nothing there: RetroArch writes beside the game instead.
                (Some(_), SaveDirectoryStatus::Missing | SaveDirectoryStatus::NotADirectory) => {}
                (
                    Some(directory),
                    SaveDirectoryStatus::Usable | SaveDirectoryStatus::NotWritable,
                ) if !directory.lossy => {
                    let path = PathBuf::from(&directory.display);
                    if !locations.directories.contains(&path) {
                        locations.directories.push(path);
                    }
                }
                // Unresolvable values, unreadable per-core settings, links and
                // anything else: saves there cannot be ruled out.
                (directory, _) => locations.uncheckable.push(format!(
                    "{} ({} in {})",
                    directory
                        .as_ref()
                        .map_or("an unresolved folder", |directory| directory
                            .display
                            .as_str()),
                    finding.config_key,
                    finding.settings_file.display
                )),
            }
        }
        locations
    }
}

impl RetroArchSaveLocations {
    /// [`RetroArchHas`](crate::retroarch_playlist_relink::RetroArchHas) for
    /// `games`, from what was read with `retroarch_running` (no new scan).
    pub fn retroarch_has(&self, games: &[&Path]) -> crate::retroarch_playlist_relink::RetroArchHas {
        crate::retroarch_playlist_relink::retroarch_has_among(
            self.retroarch_running,
            &self.retroarch_open,
            games,
        )
    }
}

/// Whether a RetroArch profile could write a game's first battery save
/// beside the game: per profile, from `savefile_directory` alone (unset,
/// missing or not a folder: beside), or `savefiles_in_content_dir`. Any doubt
/// (settings not fully read, an unresolved or unusable folder, a per-core
/// override that cannot be ruled out) counts as beside.
fn first_save_lands_beside(
    report: &crate::emulator_environment::retroarch::RetroArchEnvironmentReport,
) -> bool {
    use crate::emulator_environment::FsProbe;
    use crate::emulator_environment::retroarch::{ConfigReadOutcome, SaveDirectoryStatus};
    report.profiles.iter().all(|profile| {
        profile.config_file.probe == FsProbe::Missing
            && profile.config_directory.probe == FsProbe::Missing
    }) || report.profiles.iter().any(|profile| {
        let file = &profile.config_file;
        // A place discovery looks at where RetroArch has never been:
        // nothing of it decides anything.
        if file.probe == FsProbe::Missing && profile.config_directory.probe == FsProbe::Missing {
            return false;
        }
        if file.probe == FsProbe::Missing {
            return true;
        }
        if !matches!(file.read, ConfigReadOutcome::Parsed { complete: true, .. }) || file.path.lossy
        {
            return true;
        }
        let in_content_dir = match std::fs::read(&file.path.display) {
            Ok(bytes) if bytes.len() <= 4 * 1024 * 1024 => String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|line| line.split_once('='))
                .rfind(|(name, _)| name.trim() == "savefiles_in_content_dir")
                .is_some_and(|(_, value)| value.trim().trim_matches('"') == "true"),
            _ => true,
        };
        if in_content_dir {
            return true;
        }
        let mut set_here = false;
        for finding in profile
            .save_directories
            .iter()
            .filter(|finding| finding.config_key == "savefile_directory")
        {
            match (&finding.directory, finding.status) {
                (
                    Some(directory),
                    SaveDirectoryStatus::Usable | SaveDirectoryStatus::NotWritable,
                ) if !directory.lossy => {
                    if finding.core_name.is_none() {
                        set_here = true;
                    }
                }
                _ => return true,
            }
        }
        !set_here
    })
}

/// Rename refusal (O8): RetroArch names saves after the game file, so a
/// first save of a game it has loaded would keep the old name.
pub(crate) const FIRST_SAVE_RENAME: &str = "RetroArch has this game open and it has no save yet: RetroArch names saves after the game file, so a first save it writes when you quit would keep the old name and not be found under the new one. Quit the game in RetroArch first. Nothing was changed.";

/// Rename notice (O8): RetroArch is open, and EmuWiz cannot tell which game.
pub(crate) const FIRST_SAVE_RENAME_MAYBE: &str = "RetroArch was open. If you were playing this game, quit it in RetroArch, then check that its save has the game's new name.";

/// O8 for a game with no RetroArch save yet whose file is renamed or moved:
/// `Err` when RetroArch has it loaded and a first save would be left under
/// the old name or in the old folder; a notice when RetroArch is open and
/// cannot be read. A renamed game is at risk wherever RetroArch keeps saves
/// (it finds them by the game's file name); a game that only moves, only
/// where a first save lands beside the game.
pub(crate) fn first_save_check(
    game: &Path,
    destination: &Path,
    locations: &RetroArchSaveLocations,
) -> Result<Option<&'static str>, String> {
    use crate::retroarch_playlist_relink::RetroArchHas;
    if !locations.retroarch_running {
        return Ok(None);
    }
    let renamed = game.file_name() != destination.file_name();
    let moved = game.parent() != destination.parent();
    if !(renamed || (moved && locations.first_save_beside)) {
        return Ok(None);
    }
    match locations.retroarch_has(&[game]) {
        RetroArchHas::Loaded if renamed => Err(FIRST_SAVE_RENAME.into()),
        RetroArchHas::Loaded => Err(format!(
            "{} Nothing was changed.",
            crate::transform::plan::FIRST_SAVE_LOADED
        )),
        RetroArchHas::CannotTell => Ok(Some(FIRST_SAVE_RENAME_MAYBE)),
        RetroArchHas::NotRunning => Ok(None),
    }
}

/// What an Undo of a rename or move must leave alone because of RetroArch
/// or a newer save, what it carries back, and what it should say.
#[derive(Debug, Default)]
pub(crate) struct UndoFirstSave {
    /// Destinations of the entries to leave as they are (whole disc sets).
    pub keep: std::collections::BTreeSet<PathBuf>,
    /// The games left as they are, each with why (one per game).
    pub held: Vec<HeldGame>,
    /// RetroArch was open and EmuWiz cannot tell which game it has.
    pub notice: Option<&'static str>,
    /// Saves made under the new name or at the new place since the change,
    /// certainly the game's: journalled entries (already `Applied`, from the
    /// old name to the new) that the Undo reverses with the game.
    pub carry: Vec<crate::dat::rename_apply::model::TransactionEntry>,
    /// Saves renamed with their game that playing has changed since: each
    /// goes back with its game under its fresh identity, which is written to
    /// the journal before anything moves (destination, identity, game).
    pub refresh: Vec<(
        PathBuf,
        crate::dat::rename_apply::model::ObjectIdentity,
        PathBuf,
    )>,
}

/// A game an Undo leaves as it is, and why. A list, one per game, so every
/// page can name each game, its reason and the file in its way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldGame {
    /// The game where it is now (its new name or place).
    pub game: PathBuf,
    /// One plain sentence: why, and what to do.
    pub reason: String,
    /// The save at the old name that the game's newer save would replace.
    pub in_the_way: Option<PathBuf>,
}

/// Why `carry_newer_saves` keeps a game.
struct Kept {
    reason: String,
    in_the_way: Option<PathBuf>,
}

impl From<String> for Kept {
    fn from(reason: String) -> Self {
        Self {
            reason,
            in_the_way: None,
        }
    }
}

/// Undo notice (O8): RetroArch is open, and EmuWiz cannot tell which game.
pub const FIRST_SAVE_UNDO_MAYBE: &str = "RetroArch was open. If you were playing one of these games, quit it in RetroArch, then check that its save has the game's old name.";

/// Marks a save entry that an Undo added to carry a newer save back.
pub(crate) const CARRIED_ON_UNDO: &str = "carried_on_undo";

/// Whether `entry` is a save made since a rename that its Undo carried back.
pub fn is_carried_on_undo(entry: &crate::dat::rename_apply::model::TransactionEntry) -> bool {
    entry
        .unknown
        .get(SAVE_ENTRY_KEY)
        .and_then(|value| value.get(CARRIED_ON_UNDO))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Heading of an Undo held back because an older save is where the game's
/// newer save would go back. Calm: nothing is wrong and nothing changed.
pub const UNDO_SAVE_IN_THE_WAY: &str = "Not undone yet: an older save is in the way.";

/// What an Undo of `transaction` would do with saves made since, read now
/// and read-only (for the preview; the Undo checks again when it runs).
#[derive(Debug, Default, Clone)]
pub struct UndoSaveOutlook {
    /// Every game the Undo would put back (its old file name), with how many
    /// newer saves come back with it. Held games are not here.
    pub games: Vec<(String, usize)>,
    /// Games that stay as they are, each with why.
    pub held: Vec<HeldGame>,
    /// RetroArch is open and EmuWiz cannot tell which game.
    pub notice: Option<&'static str>,
    /// Files an interrupted rename or Undo was moving. Undo settles those
    /// first, whatever else is held.
    pub in_flight: usize,
}

/// [`UndoSaveOutlook`] for `transaction`. `Err` when Undo would be refused
/// outright (RetroArch running while saves would go back). Reads RetroArch's
/// settings, the process list and the library: run it off the window thread.
pub fn undo_save_outlook(
    transaction: &crate::dat::rename_apply::RenameTransaction,
) -> Result<UndoSaveOutlook, String> {
    use crate::dat::rename_apply::model::EntryState;
    // Each file's identity is read once for this preview, as for Undo.
    let _reads = crate::dat::rename_apply::identity::ReuseReads::enter();
    // As Undo itself begins: with the numbers the drives have now.
    #[cfg(unix)]
    let transaction = &*crate::dat::rename_apply::with_numbers_now(transaction);
    let mut found = first_save_on_undo(transaction, &live_save_locations())?;
    let groups = GameGroups::new(&transaction.entries);
    // A game whose own file is no longer the recorded one is refused by the
    // Undo itself; one without saves was not looked at above.
    for entry in transaction.entries.iter().filter(|e| is_game_entry(e)) {
        if found.keep.contains(&entry.destination_path) {
            continue;
        }
        let group = groups.of(entry);
        let differs = group.iter().find(|member| {
            matches!(
                member.state,
                EntryState::Applied | EntryState::RollbackFailed
            ) && !member.unknown.contains_key(SAVE_ENTRY_KEY)
                && !crate::dat::rename_apply::rollback::looks_unchanged(member)
        });
        let Some(member) = differs else { continue };
        #[cfg(unix)]
        let unproven = crate::dat::rename_apply::unproven_drive(member);
        #[cfg(not(unix))]
        let unproven: Option<&str> = None;
        let name = file_name_of(&member.destination_path);
        let why = match unproven {
            Some(why) => format!("{why}."),
            None if std::fs::symlink_metadata(&member.destination_path).is_err() => format!(
                "{name} is not where the rename left it. If its drive is not connected, connect it and press Undo again. {MOVED_SINCE}"
            ),
            None => format!(
                "{name} has changed since the rename, so Undo leaves it as it is. {}",
                hand_rename_advice(&group)
            ),
        };
        let game = file_name_of(&entry.destination_path);
        let reason = format!(
            "{game} keeps its new name or place: {why} Nothing is changed for it, and this stays in History."
        );
        hold_game(&mut found, &groups, entry, reason);
    }
    // Saves made since, and saves renamed with the game that playing has
    // changed: both go back with it. A save is recorded under the file it was
    // found by, which for a disc set may be another disc than the one that
    // counts as the game (review C #1244 L2): it counts for the whole set.
    let saves_of = |game: &crate::dat::rename_apply::model::TransactionEntry| {
        let members: Vec<&Path> = groups
            .of(game)
            .iter()
            .map(|member| member.source_path.as_path())
            .collect();
        let ours = |path: &Path| members.contains(&path);
        found
            .carry
            .iter()
            .filter(|save| save_game_of(save).is_some_and(ours))
            .count()
            + found
                .refresh
                .iter()
                .filter(|(_, _, owner)| ours(owner))
                .count()
    };
    let games = transaction
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applied | EntryState::RollbackFailed
            ) && is_game_entry(entry)
                && !found.keep.contains(&entry.destination_path)
        })
        .map(|entry| (file_name_of(&entry.source_path), saves_of(entry)))
        .collect();
    Ok(UndoSaveOutlook {
        games,
        held: found.held,
        notice: found.notice,
        in_flight: transaction
            .entries
            .iter()
            .filter(|entry| matches!(entry.state, EntryState::Applying | EntryState::RollingBack))
            .count(),
    })
}

/// O8 and the owner's Undo rule (2026-12-22) for an Undo of a rename or
/// move: an Undo that takes saves back is refused while RetroArch runs
/// (`Err`, nothing undone). Saved progress made since under the game's new
/// name or at its new place goes back with the game when RetroArch is closed
/// and the save is certainly this game's (no other library game could own it
/// under either name); every part of it, or none. Otherwise that game keeps
/// its new name or place, with the reason, both files are kept and Undo
/// stays in History for it: a newer save is never overwritten, lost or left
/// behind. A game RetroArch has loaded is kept the same way.
pub(crate) fn first_save_on_undo(
    transaction: &crate::dat::rename_apply::RenameTransaction,
    locations: &RetroArchSaveLocations,
) -> Result<UndoFirstSave, String> {
    use crate::dat::rename_apply::model::{EntryState, TransactionOperation};
    refuse_undo_while_save_drive_away(
        locations,
        transaction
            .entries
            .iter()
            .any(|entry| entry.state == EntryState::RolledBack),
    )?;
    use crate::database::organisation_paths::SAVE_KEY;
    let applied: Vec<_> = transaction
        .entries
        .iter()
        // A retry after a failed Undo puts these back too: it looks again.
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applied | EntryState::RollbackFailed
            ) && matches!(entry.operation, TransactionOperation::RenameMove)
        })
        .collect();
    let mut out = UndoFirstSave::default();
    if locations.retroarch_running
        && applied
            .iter()
            .any(|entry| entry.unknown.contains_key(SAVE_KEY))
    {
        return Err("RetroArch is running and may be writing these saves, so Undo would not put them back safely. Close RetroArch, then press Undo again. Nothing was undone.".into());
    }
    // Files the run itself put or left there. An entry that never ran (the
    // run stopped or EmuWiz ended first) put nothing at its destination: a
    // file there now, such as a save made under the game's new name after a
    // crash, is a save made since and is never taken for the run's own.
    // A failed entry is never the run's own either: whatever is at its new
    // name now is judged as a save made since (carried with its game, or the
    // game held), never left behind. A file number alone cannot tell (a
    // replaced file frees its number for the next one).
    let known: Vec<&Path> = transaction
        .entries
        .iter()
        .flat_map(|entry| {
            let ran = !matches!(
                entry.state,
                EntryState::Planned | EntryState::Skipped | EntryState::ApplyFailed
            );
            [
                Some(entry.source_path.as_path()),
                ran.then_some(entry.destination_path.as_path()),
            ]
        })
        .flatten()
        .collect();
    let groups = GameGroups::new(&transaction.entries);
    let mut index = SaveSearchIndex::default();
    let mut libraries: std::collections::BTreeMap<PathBuf, Option<crate::Database>> =
        Default::default();
    // Every file saves can be named after, each disc of a set moved by
    // Folder platform check included (a track finds no save; the group keeps
    // the set together). is_game_entry is for counting games, not for this.
    for entry in applied
        .iter()
        .filter(|entry| !entry.unknown.contains_key(SAVE_KEY) && groups.can_own_saves(entry))
    {
        // Already held with its group (another disc of the same set).
        if out.keep.contains(&entry.destination_path) {
            continue;
        }
        let (now, before) = (
            entry.destination_path.as_path(),
            entry.source_path.as_path(),
        );
        // The game's own files as the rename left them. A save renamed with
        // it and changed by playing goes back with it, under the same checks
        // as a save made since; any other change keeps the whole game.
        // The library of any file of the game (a playlist may have no row).
        let bound = groups
            .of(entry)
            .into_iter()
            .find_map(crate::database::organisation_paths::entry_database);
        if let Some(path) = &bound {
            libraries
                .entry(path.clone())
                .or_insert_with(|| crate::Database::open_read_only(path).ok());
        }
        let library = bound
            .as_ref()
            .and_then(|path| libraries.get(path)?.as_ref());
        match changed_saves(&groups, entry, locations, library) {
            // Each changed save once, however many discs share it.
            Ok(changed) => {
                for save in changed {
                    if !out.refresh.iter().any(|known| known.0 == save.0) {
                        out.refresh.push(save);
                    }
                }
            }
            Err(why) => {
                hold(&mut out, &groups, entry, why);
                continue;
            }
        }
        // Saves that could not be searched for are never assumed absent: the
        // game stays, with why, so no save made since is left behind.
        let since: Vec<PathBuf> = match find_retroarch_saves_with(now, locations, &mut index) {
            Ok(found) => found
                .into_iter()
                .filter(|save| !known.contains(&save.as_path()))
                .collect(),
            Err(error) => {
                hold(
                    &mut out,
                    &groups,
                    entry,
                    Kept::from(format!(
                        "{} keeps its new name or place: EmuWiz could not look for saves made since ({error}), so none is left behind. Nothing was changed for it, and this stays in History: press Try Undo again once that is fixed.",
                        file_name_of(now)
                    )),
                );
                continue;
            }
        };
        let reason: Option<Kept> = if since.is_empty() {
            match first_save_check(now, before, locations) {
                Err(_) => Some(Kept::from(format!(
                    "RetroArch has {} open, so it keeps its new name or place (a save it writes when you quit would be left behind). Quit the game in RetroArch, then press Undo again.",
                    file_name_of(now)
                ))),
                Ok(notice) => {
                    out.notice = out.notice.or(notice.map(|_| FIRST_SAVE_UNDO_MAYBE));
                    None
                }
            }
        } else {
            let library = bound
                .as_ref()
                .and_then(|path| libraries.get(path)?.as_ref());
            match carry_newer_saves(entry, &since, locations, library) {
                Ok(entries) => {
                    for save in entries {
                        if !out
                            .carry
                            .iter()
                            .any(|known| known.destination_path == save.destination_path)
                        {
                            out.carry.push(save);
                        }
                    }
                    None
                }
                Err(why) => Some(why),
            }
        };
        let Some(reason) = reason else { continue };
        hold(&mut out, &groups, entry, reason);
    }
    Ok(out)
}

/// Whether `entry` is a game of its rename (counted once): not a save, not a
/// file of a disc set other than its lead, and not a companion (a track, a
/// set member moved by Folder platform check) of another file.
pub(crate) fn is_game_entry(entry: &crate::dat::rename_apply::model::TransactionEntry) -> bool {
    use crate::dat::rename_apply::model::TransactionOperation;
    use crate::database::organisation_paths::disc_set_of;
    let own = |lead: &str| Path::new(lead) == entry.source_path.as_path();
    matches!(entry.operation, TransactionOperation::RenameMove)
        && !entry.unknown.contains_key(SAVE_ENTRY_KEY)
        && match disc_set_of(entry) {
            Some(lead) => own(&lead),
            None => entry
                .unknown
                .get(crate::database::organisation_paths::COMPANION_KEY)
                .and_then(|value| value.get("lead"))
                .and_then(serde_json::Value::as_str)
                .is_none_or(own),
        }
}

/// What a held game can do now. A 7z or RAR (by its name or its first
/// bytes) may keep its name, so it is told that Undo stays available;
/// any other game can be given its old name by renaming it again.
pub(crate) fn hand_rename_advice(
    group: &[&crate::dat::rename_apply::model::TransactionEntry],
) -> &'static str {
    let archive = group.iter().any(|member| {
        !member.unknown.contains_key(SAVE_ENTRY_KEY)
            && (member
                .destination_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(crate::dat::rename_policy::name_says_7z_or_rar)
                || crate::dat::rename_policy::content_says_7z_or_rar(&member.destination_path))
    });
    if archive {
        UNDO_STAYS_AVAILABLE
    } else {
        "To give it its old name now, rename the game again; its saves go with it."
    }
}

/// Said of a file that is gone from its new place: the entry may be old news.
const MOVED_SINCE: &str =
    "If you have renamed or moved it since, there is nothing left to do here.";

/// The advice for a held 7z or RAR (not always renamed by hand).
pub(crate) const UNDO_STAYS_AVAILABLE: &str = "Undo stays available for it in History: press Undo again once this is resolved. (Renaming a 7z or RAR file back by hand may be refused.)";

/// The game a save entry was renamed with (or carried back with).
pub(super) fn save_game_of(
    entry: &crate::dat::rename_apply::model::TransactionEntry,
) -> Option<&Path> {
    entry
        .unknown
        .get(SAVE_ENTRY_KEY)?
        .get("game")?
        .as_str()
        .map(Path::new)
}

/// The saves renamed with the game `entry` (or carried back by an earlier
/// Undo) that playing has changed since, each with its fresh identity, when
/// all of them can go back with it: RetroArch closed, no other library game
/// could own them, nothing at their old names. `Err` keeps the whole game:
/// one of its own files changed or is missing, or a changed save cannot be
/// proven to be only this game's.
fn changed_saves(
    groups: &GameGroups,
    entry: &crate::dat::rename_apply::model::TransactionEntry,
    locations: &RetroArchSaveLocations,
    library: Option<&crate::Database>,
) -> Result<
    Vec<(
        PathBuf,
        crate::dat::rename_apply::model::ObjectIdentity,
        PathBuf,
    )>,
    Kept,
> {
    use crate::dat::rename_apply::identity::{capture_identity, identity_matches};
    use crate::dat::rename_apply::model::EntryState;
    let group = groups.of(entry);
    // A rename without saves is judged by the engine file by file.
    if !group
        .iter()
        .any(|member| member.unknown.contains_key(SAVE_ENTRY_KEY))
    {
        return Ok(Vec::new());
    }
    let game = file_name_of(&entry.destination_path);
    // Worked out only when the game is really held.
    let advice = || hand_rename_advice(&group);
    let kept = |why: String| {
        Kept::from(format!(
            "{game} keeps its new name or place with its saves: {why} Nothing was changed for it, and this stays in History. {}",
            advice()
        ))
    };
    let mut changed = Vec::new();
    for member in group.iter().filter(|member| {
        matches!(
            member.state,
            EntryState::Applied | EntryState::RollbackFailed
        )
    }) {
        let name = file_name_of(&member.destination_path);
        let current = capture_identity(&member.destination_path).map_err(|error| {
            let gone = format!("{name} is not where the rename left it ({error}). {MOVED_SINCE}");
            // Renaming the game again cannot take a file along that is gone.
            if advice() != UNDO_STAYS_AVAILABLE {
                return Kept::from(format!(
                    "{game} keeps its new name or place with its saves: {gone} If its drive is not connected, connect it and press Undo again. Nothing was changed for it, and this stays in History."
                ));
            }
            kept(gone)
        })?;
        if identity_matches(&member.identity, &current) {
            continue;
        }
        #[cfg(unix)]
        if !member.unknown.contains_key(SAVE_ENTRY_KEY)
            && crate::dat::rename_apply::drive_number::only_number_differs(
                &member.identity,
                &current,
            )
        {
            return Err(Kept::from(format!(
                "{game} keeps its new name or place with its saves: {}. Nothing was changed for it, and this stays in History.",
                crate::dat::rename_apply::drive_number::unproven(&member.destination_path)
            )));
        }
        if !member.unknown.contains_key(SAVE_ENTRY_KEY) {
            return Err(kept(format!(
                "{name} has changed since the rename, so Undo leaves the game and its saves as they are."
            )));
        }
        if !current_is_plain_file(&member.destination_path) {
            return Err(kept(format!("{name} is not a plain file.")));
        }
        // Played since, or an older copy of the drive connected in its place:
        // taking that one along would part the game from its newest save.
        #[cfg(unix)]
        if member.identity.dev != current.dev
            && !crate::dat::rename_apply::drive_number::only_number_differs(
                &member.identity,
                &current,
            )
        {
            let by_hand = match advice() {
                UNDO_STAYS_AVAILABLE => UNDO_STAYS_AVAILABLE,
                _ => {
                    "If it is the same drive and you played since, rename the game again to give it its old name; its saves go with it."
                }
            };
            return Err(Kept::from(format!(
                "{game} keeps its new name or place with its saves: {name} is on a drive that has another number than at the rename, and it has changed since, so EmuWiz cannot tell whether this is the same drive. If another drive is connected there, connect the right one and press Undo again. {by_hand} Nothing was changed for it, and this stays in History."
            )));
        }
        changed.push((member, current));
    }
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    let names = changed
        .iter()
        .map(|(member, _)| file_name_of(&member.destination_path))
        .collect::<Vec<_>>()
        .join(", ");
    let played = |why: String| {
        Kept::from(format!(
            "{game} keeps its new name or place: {why} Its save ({names}) changed since the rename (it was played) and stays with it; nothing is overwritten, and this stays in History. {}",
            advice()
        ))
    };
    if locations.retroarch_running {
        return Err(played(
            "RetroArch is running, so its saves cannot be moved safely. Close RetroArch, then press Undo again.".into(),
        ));
    }
    let Some(library) = library else {
        return Err(played(
            "EmuWiz cannot check that no other game could own these saves.".into(),
        ));
    };
    let stem = |path: &Path| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    for name in [stem(&entry.destination_path), stem(&entry.source_path)] {
        if let Some((other, _)) = other_library_stems(library, &entry.destination_path, &name)
            .map_err(|error| {
                played(format!(
                    "EmuWiz could not check which games could own these saves ({error})."
                ))
            })?
            .into_iter()
            .next()
        {
            return Err(played(format!(
                "{} could also own saves by that name, so they are not certainly this game's.",
                file_name_of(&other)
            )));
        }
    }
    let mut out = Vec::new();
    for (member, current) in changed {
        if std::fs::symlink_metadata(&member.source_path).is_ok() {
            return Err(in_the_way(
                &member.source_path,
                &game,
                &member.destination_path,
            ));
        }
        out.push((
            member.destination_path.clone(),
            current,
            save_game_of(member)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| entry.source_path.clone()),
        ));
    }
    Ok(out)
}

fn current_is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Keeps the game `entry` belongs to as it is, with why: every file of its
/// group (each disc, companion files, the saves renamed with it and any an
/// Undo carried), and drops what this Undo would have carried or refreshed
/// for it. A disc set is one game with one reason.
fn hold(
    out: &mut UndoFirstSave,
    groups: &GameGroups,
    entry: &crate::dat::rename_apply::model::TransactionEntry,
    why: Kept,
) {
    use crate::database::organisation_paths::disc_set_of;
    let group = groups.of(entry);
    let shown = disc_set_of(entry)
        .and_then(|lead| {
            group
                .iter()
                .find(|member| member.source_path.as_path() == Path::new(&lead))
        })
        .map_or(&entry.destination_path, |lead| &lead.destination_path);
    let sources: std::collections::BTreeSet<&Path> = group
        .iter()
        .map(|member| member.source_path.as_path())
        .collect();
    let destinations: std::collections::BTreeSet<&Path> = group
        .iter()
        .map(|member| member.destination_path.as_path())
        .collect();
    // Held with its group already: one game, one reason.
    if !destinations.iter().any(|place| out.keep.contains(*place)) {
        out.held.push(HeldGame {
            game: shown.clone(),
            reason: why.reason,
            in_the_way: why.in_the_way,
        });
    }
    out.keep
        .extend(group.iter().map(|member| member.destination_path.clone()));
    out.carry
        .retain(|save| !save_game_of(save).is_some_and(|game| sources.contains(game)));
    out.refresh
        .retain(|(save, _, _)| !destinations.contains(save.as_path()));
}

/// [`hold`] with a plain reason, for the journal step that finds RetroArch
/// started or a journal that cannot take saves.
pub(crate) fn hold_game(
    out: &mut UndoFirstSave,
    groups: &GameGroups,
    entry: &crate::dat::rename_apply::model::TransactionEntry,
    reason: String,
) {
    hold(out, groups, entry, Kept::from(reason));
}

/// The held-back reason when a save is already where the game's newer save
/// would go back. Both are named with when they were saved; "older" only
/// when the times show it. The advice is about the save in the way, never
/// the newer one. Calm: nothing is wrong and nothing changed.
fn in_the_way(existing: &Path, game: &str, newer: &Path) -> Kept {
    let saved = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_secs() as i64)
    };
    let (then, now) = (saved(existing), saved(newer));
    let when = |at: Option<i64>| {
        at.map(|at| {
            let text = crate::database::format_unix_timestamp_utc(at);
            format!(", saved {} {} UTC", &text[..10], &text[11..16])
        })
        .unwrap_or_default()
    };
    let older = matches!((then, now), (Some(then), Some(now)) if then < now);
    Kept {
        reason: format!(
            "{} {} ({}{}) is already where {game}'s newer save ({}{}) would go back, so {game} stays as it is for now and nothing was changed. Move or rename {}, then press Try Undo again.",
            if older {
                UNDO_SAVE_IN_THE_WAY
            } else {
                UNDO_ANOTHER_SAVE_IN_THE_WAY
            },
            if older {
                "The older save"
            } else {
                "Another save"
            },
            file_name_of(existing),
            when(then),
            file_name_of(newer),
            when(now),
            file_name_of(existing),
        ),
        in_the_way: Some(existing.to_path_buf()),
    }
}

/// The same hold when the times do not show which save is older.
pub const UNDO_ANOTHER_SAVE_IN_THE_WAY: &str = "Not undone yet: another save is in the way.";

/// Whether `reason` is a hold because a save is in the way (either heading).
pub fn is_save_in_the_way(reason: &str) -> bool {
    reason.starts_with(UNDO_SAVE_IN_THE_WAY) || reason.starts_with(UNDO_ANOTHER_SAVE_IN_THE_WAY)
}

/// The journal entries that carry `saves` (made since under the game's new
/// name or at its new place) back with the game `entry`, or why they cannot
/// be carried safely: RetroArch running, another library game that could
/// own the save under either name (or no library to ask), an older save
/// already at the old name or place. All of the game's saves, or none.
fn carry_newer_saves(
    entry: &crate::dat::rename_apply::model::TransactionEntry,
    saves: &[PathBuf],
    locations: &RetroArchSaveLocations,
    library: Option<&crate::Database>,
) -> Result<Vec<crate::dat::rename_apply::model::TransactionEntry>, Kept> {
    use crate::dat::rename_apply::model::{EntryState, TransactionEntry, TransactionOperation};
    let (now, before) = (
        entry.destination_path.as_path(),
        entry.source_path.as_path(),
    );
    let names = saves
        .iter()
        .map(|save| file_name_of(save))
        .collect::<Vec<_>>()
        .join(", ");
    let kept = |why: String| {
        Kept::from(format!(
            "{} keeps its new name or place: {why} Saved progress made since ({names}) is kept where it is, nothing is overwritten, and this stays in History.",
            file_name_of(now)
        ))
    };
    if locations.retroarch_running {
        return Err(kept(
            "RetroArch is running, so its saves made since cannot be moved safely. Close RetroArch, then press Undo again.".into(),
        ));
    }
    let stem = |path: &Path| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (new_stem, old_stem) = (stem(now), stem(before));
    let Some(library) = library else {
        return Err(kept(
            "EmuWiz cannot check that no other game could own these saves.".into(),
        ));
    };
    for name in [&new_stem, &old_stem] {
        if let Some((other, _)) = other_library_stems(library, now, name)
            .map_err(|error| {
                kept(format!(
                    "EmuWiz could not check which games could own these saves ({error})."
                ))
            })?
            .into_iter()
            .next()
        {
            return Err(kept(format!(
                "{} could also own saves by that name, so they are not certainly this game's.",
                file_name_of(&other)
            )));
        }
    }
    let mut carried = Vec::new();
    for save in saves {
        let name = file_name_of(save);
        let Some(rest) = name.strip_prefix(new_stem.as_str()) else {
            return Err(kept(format!("{name} is not named after the game.")));
        };
        let folder = if save.parent() == now.parent() {
            before.parent()
        } else {
            save.parent()
        };
        let Some(folder) = folder else {
            return Err(kept(format!("{name} has no folder.")));
        };
        let target = folder.join(format!("{old_stem}{rest}"));
        if target == *save {
            continue;
        }
        if std::fs::symlink_metadata(&target).is_ok() {
            return Err(in_the_way(&target, &file_name_of(now), save));
        }
        let metadata =
            std::fs::symlink_metadata(save).map_err(|error| kept(unreadable(save, error)))?;
        if !metadata.is_file() {
            return Err(kept(format!("{name} is not a plain file.")));
        }
        let identity = crate::dat::rename_apply::identity::capture_identity(save)
            .map_err(|error| kept(unreadable(save, error)))?;
        carried.push(TransactionEntry {
            source_path: target.clone(),
            destination_path: save.clone(),
            original_basename: file_name_of(&target),
            proposed_basename: name,
            identity,
            operation: TransactionOperation::RenameMove,
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state: EntryState::Applied,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: std::collections::BTreeMap::from([(
                crate::database::organisation_paths::SAVE_KEY.to_string(),
                serde_json::json!({
                    "game": before.to_string_lossy(),
                    CARRIED_ON_UNDO: true,
                }),
            )]),
        });
    }
    Ok(carried)
}

/// Where RetroArch keeps saves and what it has open, read now (unit tests
/// never read this machine's RetroArch).
pub(crate) fn live_save_locations() -> RetroArchSaveLocations {
    #[cfg(test)]
    return TEST_LIVE_LOCATIONS.with(|l| l.borrow().clone());
    #[cfg(not(test))]
    RetroArchSaveLocations::discover()
}

#[cfg(test)]
thread_local!(pub(crate) static TEST_LIVE_LOCATIONS: std::cell::RefCell<RetroArchSaveLocations> =
    std::cell::RefCell::new(RetroArchSaveLocations::default()));

/// Turns what the person typed into the full new file name. The file keeps its
/// own extension: typing it is optional, typing a different one is refused,
/// because the extension decides which emulator can open the game.
pub fn normalise_new_file_name(source: &Path, typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type a new name first.".into());
    }
    if typed.contains('/') || typed.contains('\\') || typed.contains('\0') {
        return Err("A name cannot contain / or \\.".into());
    }
    if typed == "." || typed == ".." || typed.starts_with('.') {
        return Err("A name cannot start with a dot.".into());
    }
    if typed.chars().any(char::is_control) {
        return Err("A name cannot contain control characters.".into());
    }
    let extension = source
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned());
    let name = match &extension {
        Some(ext) => {
            let suffix = format!(".{ext}");
            let tail = typed
                .len()
                .checked_sub(suffix.len())
                .filter(|&start| start > 0)
                .and_then(|start| typed.get(start..).map(|tail| (start, tail)));
            match tail {
                Some((start, tail)) if tail.eq_ignore_ascii_case(&suffix) => {
                    format!("{}{suffix}", &typed[..start])
                }
                _ => match typed.rsplit_once('.') {
                    Some((_, other)) if looks_like_extension(other) => {
                        return Err(format!(
                            "The file must keep its .{ext} extension (you typed .{other})."
                        ));
                    }
                    _ => format!("{typed}{suffix}"),
                },
            }
        }
        None => typed.to_string(),
    };
    if name.len() > MAX_NAME_BYTES {
        return Err(format!(
            "That name is too long (max {MAX_NAME_BYTES} bytes)."
        ));
    }
    Ok(name)
}

/// "zip", "iso", "nes": 2-4 ASCII letters/digits with at least one letter.
/// "Game v1.2" or "Vol.2" end in a number, not an extension.
fn looks_like_extension(text: &str) -> bool {
    (2..=4).contains(&text.len())
        && text.chars().all(|c| c.is_ascii_alphanumeric())
        && text.chars().any(|c| c.is_ascii_alphabetic())
}

/// Builds the read-only preview for renaming `source` to `typed`.
pub fn preview_game_rename(
    database: &crate::Database,
    source: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
) -> Result<GameRenamePreview, String> {
    preview_game_rename_with(
        database,
        source,
        typed,
        generation,
        save_locations,
        Extra::None,
        false,
    )
}

/// [`preview_game_rename`] that also renames the game's own folder (named
/// like the new file, without its extension). Refused in words unless the
/// folder holds only this game.
pub fn preview_game_folder_rename(
    database: &crate::Database,
    source: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
) -> Result<GameRenamePreview, String> {
    preview_game_rename_with(
        database,
        source,
        typed,
        generation,
        save_locations,
        Extra::Folder,
        false,
    )
}

/// [`preview_game_rename`] for a multi-disc set, by its top sheet (`.m3u`,
/// `.cue`, `.gdi`): every disc, track and sheet of the set is renamed
/// consistently and the sheets' text is rewritten, as ONE transaction with
/// ONE Undo. Refused in words unless every referenced file is covered.
pub fn preview_disc_set_rename(
    database: &crate::Database,
    sheet: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
) -> Result<GameRenamePreview, String> {
    preview_game_rename_with(
        database,
        sheet,
        typed,
        generation,
        save_locations,
        Extra::DiscSet,
        false,
    )
}

/// [`preview_game_rename`] (or, `with_folder`, [`preview_game_folder_rename`])
/// for the one-game Rename, which asks: a save whose owner cannot be told is
/// listed in [`GameRenamePreview::uncertain_saves`] instead of refusing, and
/// Apply waits for [`GameRenamePreview::choose_for_uncertain_saves`].
pub fn preview_game_rename_asking(
    database: &crate::Database,
    source: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
    with_folder: bool,
) -> Result<GameRenamePreview, String> {
    preview_game_rename_with(
        database,
        source,
        typed,
        generation,
        save_locations,
        if with_folder {
            Extra::Folder
        } else {
            Extra::None
        },
        true,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Extra {
    None,
    Folder,
    DiscSet,
}

/// The parts of a game's rename preview that are timed (see
/// [`take_preview_times`]).
#[derive(Clone, Copy)]
enum PreviewPart {
    Library,
    Sidecars,
    Saves,
    SaveOwners,
    Plan,
    Catalogue,
    /// From the last of these to the end, which is soon when nothing refused.
    Rest,
}

thread_local! {
    static PREVIEW_NANOS: std::cell::Cell<[u64; 7]> = const { std::cell::Cell::new([0; 7]) };
}

/// Times the parts of one preview, adding each to this thread's totals. What
/// is left when it ends is mostly what led to a refusal.
struct PreviewLap(std::time::Instant);

impl Drop for PreviewLap {
    fn drop(&mut self) {
        self.mark(PreviewPart::Rest);
    }
}

impl PreviewLap {
    fn start() -> Self {
        Self(std::time::Instant::now())
    }

    fn mark(&mut self, part: PreviewPart) {
        let now = std::time::Instant::now();
        let spent = u64::try_from(now.duration_since(self.0).as_nanos()).unwrap_or(u64::MAX);
        self.0 = now;
        PREVIEW_NANOS.with(|all| {
            let mut all_now = all.get();
            all_now[part as usize] = all_now[part as usize].saturating_add(spent);
            all.set(all_now);
        });
    }
}

/// The seconds this thread's previews spent since the last call, as
/// `(library lookups, sidecar scan, save search, save owners, plan, catalogue,
/// the rest: mostly what led to a refusal)`,
/// and reset.
pub(crate) fn take_preview_times() -> [f64; 7] {
    PREVIEW_NANOS.with(|all| {
        let now = all.replace([0; 7]);
        now.map(|nanos| nanos as f64 / 1e9)
    })
}

fn preview_game_rename_with(
    database: &crate::Database,
    source: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
    extra: Extra,
    ask: bool,
) -> Result<GameRenamePreview, String> {
    preview_refusing(
        database,
        source,
        typed,
        generation,
        save_locations,
        extra,
        ask,
    )
    .map_err(String::from)
}

/// [`preview_game_rename`] (or, for a playlist or cue sheet,
/// [`preview_disc_set_rename`]) with the refusal's kind kept, for pages that
/// group refusals.
pub fn preview_rename_refusal(
    database: &crate::Database,
    source: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
    disc_set: bool,
) -> Result<GameRenamePreview, Refusal> {
    preview_refusing(
        database,
        source,
        typed,
        generation,
        save_locations,
        if disc_set {
            Extra::DiscSet
        } else {
            Extra::None
        },
        false,
    )
}

fn preview_refusing(
    database: &crate::Database,
    source: &Path,
    typed: &str,
    generation: u64,
    save_locations: &RetroArchSaveLocations,
    extra: Extra,
    ask: bool,
) -> Result<GameRenamePreview, Refusal> {
    let with_folder = extra == Extra::Folder;
    let new_file_name = normalise_new_file_name(source, typed)?;
    let current = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or("This game has no file name.")?;
    if current == new_file_name {
        return Err("That is already the game's file name.".into());
    }
    // A 7z or RAR gets another name only on evidence, typed names included
    // (owner decision 28 Dec 2026). One game: its name, and its first bytes too.
    let single_archive = single_archive_rename::may_ask(source);
    if !single_archive && let Some(why) = crate::dat::rename_policy::keeps_its_name(source) {
        return Err(format!(
            "{}: {why}. Nothing was changed.",
            crate::dat::rename_policy::KEEPS_ITS_NAME
        )
        .into());
    }
    let registered = database
        .find_archive_id_by_absolute_path(source)
        .map_err(|error| format!("could not read the library: {error}"))?;
    if single_archive && let Some(id) = registered {
        let mounts = single_archive_rename::mounts_for_preview();
        single_archive_rename::known(database, id, source, &mounts)
            .map_err(|error| format!("could not read the library: {error}"))??;
    }
    let registered = registered.is_some();
    // A playlist is not a library game itself (a scan registers its discs):
    // it leads its set when one of the discs it names is in the library.
    if !registered && !(extra == Extra::DiscSet && playlist_has_library_disc(database, source)) {
        return Err("This file is not in the library any more. Rescan, then try again.".into());
    }
    let mut lap = PreviewLap::start();
    let source_root = owning_source_root(database, source)?;
    refuse_arcade_set(database, source, &source_root, generation)?;
    lap.mark(PreviewPart::Library);
    if let Some(referrer) = referencing_sidecar(source, &source_root)? {
        return Err(format!(
            "{} names this file, so renaming it alone would stop the game launching. Nothing was changed.",
            referrer.display()
        ).into());
    }
    lap.mark(PreviewPart::Sidecars);
    if let Some(folder) = source.parent() {
        super::run_cache::note_linked_files(database, folder);
    }
    let found = find_retroarch_saves(source, save_locations)?;
    // O8: no save yet, but RetroArch may be playing it.
    let mut first_save_notice = if found.is_empty() {
        first_save_check(
            source,
            &source.with_file_name(&new_file_name),
            save_locations,
        )?
    } else {
        None
    };
    lap.mark(PreviewPart::Saves);
    let (saves, uncertain_saves) = plan_save_renames_sorting(
        database,
        source,
        &new_file_name,
        &found,
        save_locations.retroarch_running,
        ask,
    )?;
    lap.mark(PreviewPart::SaveOwners);
    let candidate = OrganisationCandidate {
        source_path: source.to_path_buf(),
        resolution: live_resolution_for(database, source, generation),
        canonical_name: Some(new_file_name.clone()),
        content_classification: None,
        original_metadata: Default::default(),
    };
    // No game is read for its preview: Apply reads each once.
    let mut plan = build_game_rename_plan(&OrganisationPlanRequest {
        master_root: &source_root,
        mode: OrganisationMode::RenameInPlace,
        content_policy: ContentSelectionPolicy::AllEntries,
        candidates: std::slice::from_ref(&candidate),
        generation,
        unknown_folder: None,
        preferred_folders: None,
        link_target_roots: None,
    });
    let entry = plan
        .entries
        .first()
        .ok_or("The rename could not be planned. Nothing was changed.")?;
    if entry.status != OrganisationStatus::Suggested {
        let reason = entry
            .reason
            .clone()
            .unwrap_or_else(|| format!("{:?}", entry.status));
        return Err(Refusal {
            kind: refusal_kind(database, entry, source),
            reason: format!("This rename cannot be done: {reason}. Nothing was changed."),
        });
    }
    let mut destination = entry.destination_path.clone();
    if destination.parent() != source.parent() {
        return Err("A rename must stay in the same folder. Nothing was changed.".into());
    }
    if single_archive {
        // Without a recorded state a change since the preview would not show.
        let deferred = plan.entries[0].deferred_capture.as_mut();
        deferred.ok_or(TitleOnly::Remote)?.single_archive = Some(SingleArchive::Shown);
    }
    let folder = if with_folder {
        let folder = plan_folder_rename(source, &source_root, &new_file_name)?;
        destination = folder.new_dir.join(&new_file_name);
        plan.entries[0].destination_path = destination.clone();
        Some(folder)
    } else {
        None
    };
    let mut saves = saves;
    let mut approved: BTreeSet<String> = [source.to_string_lossy().into_owned()].into();
    let disc_set = if extra == Extra::DiscSet {
        let set = super::disc_set_rename::plan_disc_set(source, &new_file_name)?;
        plan.entries[0].disc_set = Some(source.to_path_buf());
        let owners = save_owner_members(source, &set.members);
        for (old, new) in &set.members {
            let mut member = plan.entries[0].clone();
            member.source_path = old.clone();
            member.destination_path = new.clone();
            member.catalogue_binding = None;
            let (identity, deferred) = super::plan::capture_for_preview(old)
                .map_err(|error| format!("could not read {}: {error}", old.display()))?;
            member.source_identity = Some(identity);
            member.deferred_capture = deferred;
            plan.entries.push(member);
            approved.insert(old.to_string_lossy().into_owned());
            // A disc sheet or image's own saves follow it (by its name):
            // every sheet and every image such as a .chd; a track shares its
            // sheet's name and rides with the sheet.
            if owners.contains(&old) {
                let found = find_retroarch_saves(old, save_locations)?;
                if found.is_empty() {
                    first_save_notice =
                        first_save_check(old, new, save_locations)?.or(first_save_notice);
                }
                let new_name = file_name_of(new);
                saves.extend(plan_save_renames(
                    database,
                    old,
                    &new_name,
                    &found,
                    save_locations.retroarch_running,
                )?);
            }
        }
        Some(set)
    } else {
        None
    };
    lap.mark(PreviewPart::Plan);
    prepare_organisation_catalogue(&mut plan, database)?;
    lap.mark(PreviewPart::Catalogue);
    if let Some(entry) = plan
        .entries
        .first()
        .filter(|entry| entry.status != OrganisationStatus::Suggested)
    {
        return Err(Refusal {
            kind: refusal_kind(database, entry, source),
            reason: format!(
                "{}. Nothing was changed.",
                entry
                    .reason
                    .clone()
                    .unwrap_or_else(|| { "This rename cannot be done".to_string() })
            ),
        });
    }
    let mut notes = vec![
        match &folder {
            Some(folder) => format!(
                "The file and its folder are renamed together: {} to {} (folder {} to {}). The empty old folder is removed; Undo puts it back.",
                current,
                new_file_name,
                file_name_of(&folder.old_dir),
                file_name_of(&folder.new_dir)
            ),
            None => format!("The file is renamed in place: {} to {}", current, new_file_name),
        },
        "The game keeps its EmuWiz library entry: favourites, collections, play history and EmuWiz artwork stay with it.".into(),
        "RetroArch playlists that list the old file name are updated to the new one (not while RetroArch is open; a backup of each is kept), and back again on Undo. ES-DE gamelists and ES-DE artwork follow the same way (not while ES-DE may be open).".into(),
        if saves.is_empty() {
            "Undo is available in History.".into()
        } else {
            "Undo (in History) puts the game and its saves back together.".into()
        },
        "A catalogue verification is tied to the file's name, so the game is re-checked against its catalogue straight after the rename (and after an Undo). It stays verified only if the file still matches.".into(),
        "RomM is not told about the rename. It catches up at its next scan of this system (its scheduled scan, or Scan in RomM), where RomM 5.3 matches the renamed file to its existing entry by file hash if hashing is on. For games RomM never identified, its displayed title stays the old one.".into(),
    ];
    if saves.is_empty() {
        notes.push("No RetroArch saves or save states were found for this game.".into());
    }
    if let Some(notice) = first_save_notice {
        notes.push(notice.into());
    }
    for file in files_by_name(source, save_locations) {
        notes.push(format!(
            "RetroArch's {} follows the new name straight after the rename, and the old one after an Undo. If it cannot, it stays as it is and EmuWiz says why.",
            file_name_of(&file)
        ));
    }
    for save in &saves {
        notes.push(format!(
            "Its RetroArch save {} is renamed with it to {}",
            save.source.display(),
            file_name_of(&save.destination)
        ));
    }
    if let Some(set) = &disc_set {
        notes.push(format!(
            "This is a multi-disc set: {} other file(s) are renamed with it and the text of {} playlist or cue sheet(s) is rewritten to the new names. Undo puts every name and every sheet's text back.",
            set.members.len(),
            set.rewrites.len()
        ));
    }
    notes.push("Saves kept by standalone emulators are not checked or renamed.".into());
    Ok(GameRenamePreview {
        plan,
        approved,
        source: source.to_path_buf(),
        destination,
        source_root,
        new_file_name,
        notes,
        save_locations: save_locations.clone(),
        saves,
        folder,
        disc_set,
        uncertain_saves,
        uncertain_choice: None,
        swap: None,
    })
}

/// How deep below the library folder a renamed game folder may sit: the
/// organiser owns (creates, and on Undo removes) folders one or two levels
/// beneath its root, and no deeper.
const MAX_FOLDER_DEPTH: usize = 2;

/// Checks that `source`'s folder may be renamed with it, and names the new
/// folder. Refuses in words when the folder holds anything else.
fn plan_folder_rename(
    source: &Path,
    source_root: &Path,
    new_file_name: &str,
) -> Result<FolderRename, String> {
    let old_dir = source
        .parent()
        .ok_or("This game has no folder. Nothing was changed.")?;
    let relative = old_dir.strip_prefix(source_root).map_err(|_| {
        "This game's folder is outside its library folder. Nothing was changed.".to_string()
    })?;
    let depth = relative.components().count();
    if depth == 0 {
        return Err("This game sits directly in the library folder, so there is no folder of its own to rename. Nothing was changed.".into());
    }
    if depth > MAX_FOLDER_DEPTH {
        return Err(
            "This game's folder is nested too deeply to rename safely. Nothing was changed.".into(),
        );
    }
    let metadata = std::fs::symlink_metadata(old_dir)
        .map_err(|error| format!("could not read the game's folder: {error}"))?;
    if !metadata.file_type().is_dir() {
        return Err(
            "The game's folder is a link, so it is not renamed. Nothing was changed.".into(),
        );
    }
    let new_name = Path::new(new_file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| crate::dat::rename_apply::preflight::is_safe_basename(stem))
        .ok_or("That name cannot be used as a folder name. Nothing was changed.")?;
    let new_dir = old_dir
        .parent()
        .ok_or("This game has no folder. Nothing was changed.")?
        .join(&new_name);
    if new_dir == old_dir {
        return Err("The folder already has that name. Nothing was changed.".into());
    }
    if std::fs::symlink_metadata(&new_dir).is_ok() {
        return Err(format!(
            "A folder named {new_name} already exists, so the folder is not renamed. Nothing was changed."
        ));
    }
    require_folder_holds_only(old_dir, source)?;
    Ok(FolderRename {
        old_dir: old_dir.to_path_buf(),
        new_dir,
    })
}

/// The folder holds `source` and nothing else, so renaming it cannot touch
/// another game or a file nothing here accounts for.
fn require_folder_holds_only(folder: &Path, source: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|error| format!("could not read the game's folder: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not read the game's folder: {error}"))?;
        if entry.path() != source {
            return Err(format!(
                "The folder {} also holds {}, so it is not renamed with this game (it may be another game or a file that belongs to it). Nothing was changed.",
                file_name_of(folder),
                entry.file_name().to_string_lossy()
            ));
        }
    }
    Ok(())
}

/// Everything a confirmed preview is re-checked against before it may be
/// applied (live library, disk, saves, History). `Err` refuses with nothing
/// changed.
pub(super) fn recheck_preview(
    preview: &GameRenamePreview,
    database: &crate::Database,
    journal_dir: &Path,
    save_locations: &RetroArchSaveLocations,
) -> Result<(), String> {
    if !preview.uncertain_saves.is_empty() && preview.uncertain_choice.is_none() {
        return Err(UNCERTAIN_SAVES_UNCHOSEN.into());
    }
    refuse_if_unfinished_rename(preview, journal_dir)?;
    if let Some(referrer) = referencing_sidecar(&preview.source, &preview.source_root)? {
        return Err(format!(
            "{} now names this file, so the rename was refused. Nothing was changed.",
            referrer.display()
        ));
    }
    // The library folder must still be the same one the preview trusted.
    if owning_source_root(database, &preview.source)? != preview.source_root {
        return Err(
            "This game's library folder changed since the preview. Nothing was changed.".into(),
        );
    }
    refuse_arcade_set(
        database,
        &preview.source,
        &preview.source_root,
        preview.plan.generation,
    )?;
    // The saves must be exactly the ones the preview showed: one made since
    // (the game was played) or a folder that changed refuses.
    let mut owners: Vec<&Path> = vec![preview.source.as_path()];
    if let Some(set) = &preview.disc_set {
        for old in save_owner_members(&preview.source, &set.members) {
            owners.push(old.as_path());
        }
        // Every sheet is still exactly what the preview read, and no new
        // name has been taken.
        for rewrite in &set.rewrites {
            let now = {
                use std::io::Read;
                let mut bytes = Vec::new();
                // Sheets over 1 MiB were never read, so none is read whole here.
                let _ = std::fs::File::open(&rewrite.old_path)
                    .and_then(|file| file.take((1 << 20) + 1).read_to_end(&mut bytes));
                bytes
            };
            if crate::dat::rename_apply::sheet_text::digest(&now)
                != crate::dat::rename_apply::sheet_text::digest(&rewrite.original)
            {
                return Err(format!(
                    "{} changed since the preview, so the set was not renamed. Preview again. Nothing was changed.",
                    file_name_of(&rewrite.old_path)
                ));
            }
        }
        // No playlist or cue added since the preview may name a member of
        // this set from outside it.
        for (old, _) in &set.members {
            if let Some(referrer) =
                referencing_sidecar_except(old, &preview.source_root, &|sheet| {
                    sheet == preview.source || set.members.iter().any(|(member, _)| member == sheet)
                })?
            {
                return Err(format!(
                    "{} now names {}, which belongs to this set, so the set was not renamed. Preview again. Nothing was changed.",
                    file_name_of(&referrer),
                    file_name_of(old)
                ));
            }
        }
        for (_, new) in &set.members {
            if std::fs::symlink_metadata(new).is_ok() {
                return Err(format!(
                    "{} appeared after the preview, so the set was not renamed: nothing is overwritten. Nothing was changed.",
                    file_name_of(new)
                ));
            }
        }
    }
    let mut now: Vec<PathBuf> = Vec::new();
    for owner in &owners {
        now.extend(find_retroarch_saves(owner, &preview.save_locations)?);
        now.extend(find_retroarch_saves(owner, save_locations)?);
    }
    now.sort();
    now.dedup();
    // A save the person chose to leave where it is was seen by the preview
    // too: it stays, and anything else new still refuses.
    let left_in_place = (preview.uncertain_choice == Some(UncertainSaveChoice::LeaveInPlace))
        .then_some(&preview.uncertain_saves)
        .into_iter()
        .flatten()
        .map(|save| save.source.as_path());
    let mut previewed: Vec<&Path> = preview
        .saves
        .iter()
        .map(|save| save.source.as_path())
        .chain(left_in_place)
        .collect();
    previewed.sort();
    previewed.dedup();
    if now.iter().map(PathBuf::as_path).collect::<Vec<_>>() != previewed {
        return Err(
            "This game's RetroArch saves changed since the preview. Preview again. Nothing was changed."
                .into(),
        );
    }
    if !preview.saves.is_empty() && save_locations.retroarch_running {
        return Err(RETROARCH_RUNNING.into());
    }
    // O8: a game with no save yet that RetroArch loaded since the preview.
    if preview.saves.is_empty()
        && save_locations.retroarch_has(&owners)
            == crate::retroarch_playlist_relink::RetroArchHas::Loaded
    {
        return Err(FIRST_SAVE_RENAME.into());
    }
    for save in &preview.saves {
        if std::fs::symlink_metadata(&save.destination).is_ok() {
            return Err(format!(
                "{} appeared after the preview, so this rename was refused: no save is overwritten. Nothing was changed.",
                save.destination.display()
            ));
        }
    }
    if let Some(folder) = &preview.folder {
        require_folder_holds_only(&folder.old_dir, &preview.source)?;
        if std::fs::symlink_metadata(&folder.new_dir).is_ok() {
            return Err(format!(
                "{} appeared after the preview, so this rename was refused. Nothing was changed.",
                folder.new_dir.display()
            ));
        }
    }
    // A file that took the new name since the preview is named plainly here;
    // the plan check below would refuse too, with a less direct reason.
    if preview.destination != preview.source
        && std::fs::symlink_metadata(&preview.destination).is_ok()
    {
        return Err(format!(
            "{} appeared after the preview, so this rename was refused: nothing is overwritten. Nothing was changed.",
            preview.destination.display()
        ));
    }
    Ok(())
}

/// Applies several confirmed previews as ONE journalled transaction with ONE
/// Undo: every game and every one of its saves is renamed together or not at
/// all. Each is re-checked
/// exactly as [`apply_game_rename`] does.
pub fn apply_game_rename_batch(
    previews: &[&GameRenamePreview],
    approval: &RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
    save_locations: &RetroArchSaveLocations,
) -> Result<ApplyOutcome, String> {
    apply_game_rename_batch_in_group(
        previews,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
        None,
    )
}

/// One step of a bulk rename that was split into several transactions.
/// Every step's journal carries it, so History can show the steps as one
/// bulk rename and one Undo can put them all back, after a restart too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameGroup {
    pub id: String,
    /// 1-based position of this step.
    pub step: usize,
    /// Steps in all.
    pub of: usize,
    /// Games in the whole bulk rename.
    pub games: usize,
    /// The one Apply this group belongs to, when it made more than one group
    /// (the games that trade names are a group of their own). Absent in
    /// journals written before and in an Apply that made one group, whose own
    /// id then names the operation. An older reader ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

impl RenameGroup {
    /// The operation (one Apply) this group is part of.
    #[must_use]
    pub fn operation(&self) -> &str {
        self.parent.as_deref().unwrap_or(&self.id)
    }
}

/// The one Apply a journalled rename step belongs to, if it is part of one.
pub fn rename_operation_of(transaction: &RenameTransaction) -> Option<String> {
    rename_group_of(transaction).map(|group| group.operation().to_string())
}

/// How many games and steps the groups noted in `transaction` say they have.
/// The games that trade names are a group beside the other renames of an
/// Apply, and one record shown for a whole Apply holds entries of both.
pub fn games_and_steps_said(transaction: &RenameTransaction) -> Option<(usize, usize)> {
    let mut groups: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    for entry in &transaction.entries {
        let noted = entry.unknown.get(RENAME_GROUP_KEY);
        if let Some(group) =
            noted.and_then(|noted| serde_json::from_value::<RenameGroup>(noted.clone()).ok())
        {
            let said = groups.entry(group.id).or_default();
            *said = (said.0.max(group.games), said.1.max(group.of));
        }
    }
    (!groups.is_empty()).then(|| {
        groups
            .values()
            .fold((0, 0), |(games, steps), one| (games + one.0, steps + one.1))
    })
}

/// The parts of one Apply in the order they were renamed: its groups as they
/// were begun, and each group's own steps.
pub fn in_order_of_rename(parts: &mut [&RenameTransaction]) {
    let group = |part: &RenameTransaction| {
        rename_group_of(part).map_or_else(
            || (part.transaction_id.clone(), 1),
            |group| (group.id, group.step),
        )
    };
    let mut begun = std::collections::HashMap::new();
    for part in parts.iter() {
        let first = begun.entry(group(part).0).or_insert(part.created_at_unix);
        *first = part.created_at_unix.min(*first);
    }
    parts.sort_by_cached_key(|part| {
        let (id, step) = group(part);
        (begun.get(&id).copied(), id, step)
    });
}

/// Journal marker holding the [`RenameGroup`] on every entry of a step.
pub const RENAME_GROUP_KEY: &str = "emuwiz_rename_group_v1";

/// The group a journalled rename step belongs to, if any. A rename of one part
/// is no group: it is told and undone as the one rename it is (see
/// [`super::bulk_request::request_id_of`] for the request it came from).
pub fn rename_group_of(transaction: &RenameTransaction) -> Option<RenameGroup> {
    transaction
        .entries
        .first()?
        .unknown
        .get(RENAME_GROUP_KEY)
        .and_then(|value| serde_json::from_value::<RenameGroup>(value.clone()).ok())
        .filter(|group| group.of > 1 || group.parent.is_some())
}

/// How far a run of renames got, counted from its journals: the one source
/// for every sentence that says it (the recovery card, History, the resume
/// note), so they cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunCounts {
    /// Games of the whole run (as stamped on its parts, or the approved
    /// request's total when the run was never journaled in full).
    pub total: usize,
    /// Games that have their new names.
    pub renamed: usize,
    /// Games EmuWiz was renaming when it stopped (not known to be either).
    pub in_flight: usize,
    /// Games not renamed and not being renamed: never negative.
    pub not_started: usize,
    /// Those of them that were renamed and put back since.
    pub put_back: usize,
    /// Parts of the run that finished, and parts in all.
    pub parts_done: usize,
    pub parts_total: usize,
}

/// [`RunCounts`] of the run `group_id` (a group's id or its Apply's id) from
/// `journals`. A game is one that is not a save or a companion file, and a
/// move to a temporary name of a game that trades names does not count as
/// that game's rename. `request_total` is the approved request's total, used
/// when no part says how many games the run has.
#[must_use]
pub fn run_counts(
    journals: &[RenameTransaction],
    group_id: &str,
    request_total: Option<usize>,
) -> RunCounts {
    use crate::database::organisation_paths::{COMPANION_KEY, SAVE_KEY};
    let parts: Vec<(&RenameTransaction, RenameGroup)> = journals
        .iter()
        .filter_map(|journal| rename_group_of(journal).map(|group| (journal, group)))
        .filter(|(_, group)| group.id == group_id || group.operation() == group_id)
        .collect();
    let counted = |entry: &&crate::dat::rename_apply::TransactionEntry| {
        !entry.unknown.contains_key(COMPANION_KEY)
            && !entry.unknown.contains_key(SAVE_KEY)
            && !entry
                .destination_path
                .to_string_lossy()
                .contains(" (swapping")
    };
    let of_state = |state: crate::dat::rename_apply::model::EntryState| {
        parts
            .iter()
            .flat_map(|(journal, _)| journal.entries.iter())
            .filter(counted)
            .filter(|entry| entry.state == state)
            .count()
    };
    let renamed = of_state(crate::dat::rename_apply::model::EntryState::Applied);
    let in_flight = of_state(crate::dat::rename_apply::model::EntryState::Applying);
    // A game that was put back and then renamed in a later part is renamed.
    let named_in = |state: crate::dat::rename_apply::model::EntryState| {
        parts
            .iter()
            .flat_map(|(journal, _)| journal.entries.iter())
            .filter(counted)
            .filter(move |entry| entry.state == state)
            .map(|entry| entry.source_path.as_path())
            .collect::<std::collections::BTreeSet<&Path>>()
    };
    let put_back = named_in(crate::dat::rename_apply::model::EntryState::RolledBack)
        .difference(&named_in(
            crate::dat::rename_apply::model::EntryState::Applied,
        ))
        .count();
    // Each group says its own number of games and parts: those that trade
    // names are a group beside the ordinary renames of the same Apply.
    let mut groups: std::collections::BTreeMap<&str, (usize, usize)> = Default::default();
    for (_, group) in &parts {
        let said = groups.entry(&group.id).or_default();
        *said = (said.0.max(group.games), said.1.max(group.of));
    }
    let stamped = groups.values().map(|(games, _)| games).sum::<usize>();
    let total = stamped
        .max(request_total.unwrap_or(0))
        .max(renamed + in_flight);
    let parts_total = groups.values().map(|(_, of)| of).sum();
    let parts_done = parts
        .iter()
        .filter(|(journal, _)| {
            journal.entries.iter().filter(counted).all(|entry| {
                !matches!(
                    entry.state,
                    crate::dat::rename_apply::model::EntryState::Planned
                        | crate::dat::rename_apply::model::EntryState::PreflightPassed
                        | crate::dat::rename_apply::model::EntryState::Applying
                        | crate::dat::rename_apply::model::EntryState::RollingBack
                )
            })
        })
        .count();
    RunCounts {
        total,
        renamed,
        in_flight,
        not_started: total.saturating_sub(renamed + in_flight),
        put_back: put_back.min(total.saturating_sub(renamed + in_flight)),
        parts_done,
        parts_total,
    }
}

/// [`apply_game_rename_batch`] stamping the step's group on its journal.
pub fn apply_game_rename_batch_in_group(
    previews: &[&GameRenamePreview],
    approval: &RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
    save_locations: &RetroArchSaveLocations,
    group: Option<&RenameGroup>,
) -> Result<ApplyOutcome, String> {
    apply_game_rename_batch_detailed(
        previews,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
        group,
    )
    .map_err(|stopped| stopped.message)
}

/// A step of a rename that stopped with games renamed that could not be put
/// back: which games have their new names and which were not reached, from
/// the transaction (and, for a game in flight, its name on disk).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedPartWay {
    pub transaction_id: String,
    pub renamed: Vec<PathBuf>,
    pub not_reached: Vec<PathBuf>,
}

/// Why a step did not complete. `part_way` is set only when something it
/// renamed is still renamed: a bulk rename must not go on past it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchStopped {
    pub message: String,
    pub part_way: Option<StoppedPartWay>,
    /// The writer gate stayed closed (another EmuWiz running): later steps
    /// would only wait and stop the same way, so a bulk rename ends here.
    pub gate_closed: bool,
}

/// [`apply_game_rename_batch_in_group`], saying per game what a step that
/// stopped part-way left.
pub fn apply_game_rename_batch_detailed(
    previews: &[&GameRenamePreview],
    approval: &RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
    save_locations: &RetroArchSaveLocations,
    group: Option<&RenameGroup>,
) -> Result<ApplyOutcome, BatchStopped> {
    let mut part_way = None;
    let mut gate_closed = false;
    apply_batch_inner(
        previews,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
        group,
        &mut part_way,
        &mut gate_closed,
    )
    .map_err(|message| BatchStopped {
        message,
        part_way,
        gate_closed,
    })
}

/// The cause of a stopped step in plain words, without the "Nothing was
/// changed" the refusal carries (it is no longer true once files moved).
/// A cause in words a player reads, and the raw text kept as technical
/// detail (MORPHEUS 2026-12-25: no paths, process numbers or database text
/// in the sentence itself).
struct Cause {
    words: String,
    detail: Option<String>,
}

impl Cause {
    fn add_detail(&mut self, more: &str) {
        if !more.is_empty() {
            self.detail = Some(match self.detail.take() {
                Some(detail) => format!("{detail} {more}"),
                None => more.to_string(),
            });
        }
    }

    /// " Technical details: ..." to end a message with, or nothing.
    fn technical(&self) -> String {
        self.detail
            .as_ref()
            .map(|detail| format!(" Technical details: {detail}"))
            .unwrap_or_default()
    }
}

/// Where a result's long account starts: the summary and the next step come
/// before it, the full wording after.
pub const DETAILS_MARK: &str = " Technical details: ";

/// Several messages as one: every summary first, every account of details
/// last, so a line that follows another message is never folded away with
/// its details.
pub fn summaries_first<S: AsRef<str>>(parts: &[S]) -> String {
    let mut summaries: Vec<&str> = Vec::new();
    let mut details: Vec<&str> = Vec::new();
    for part in parts {
        let part = part.as_ref().trim();
        match part.split_once(DETAILS_MARK) {
            Some((summary, detail)) => {
                summaries.push(summary.trim());
                details.push(detail.trim());
            }
            None => summaries.push(part),
        }
    }
    summaries.retain(|summary| !summary.is_empty());
    let mut out = summaries.join(" ");
    for detail in details {
        out.push_str(DETAILS_MARK);
        out.push_str(detail);
    }
    out
}

fn plain_cause(cause: &str) -> Cause {
    let cause = cause.trim();
    // A step that itself stopped part way has already said why: its cause
    // only, not its counts again.
    if cause.starts_with("Partly undone:")
        && let Some(at) = cause.rfind("It stopped because ")
    {
        let rest = &cause[at + "It stopped because ".len()..];
        let (words, detail) = match rest.split_once(DETAILS_MARK) {
            Some((words, detail)) => (words, Some(detail.trim().to_string())),
            None => (rest, None),
        };
        // The cause ends where the next sentence (it starts with a count)
        // begins.
        let end = words
            .match_indices(". ")
            .find(|(at, _)| {
                words[at + 2..]
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_digit())
            })
            .map_or(words.len(), |(at, _)| at);
        return Cause {
            words: words[..end].trim().trim_end_matches('.').to_string(),
            detail,
        };
    }
    // A program EmuWiz could not look inside whose name looks like EmuWiz: it
    // was never established to be an older EmuWiz, so it is not called one.
    if cause.contains(crate::dat::rename_apply::writer_gate::HIDDEN_WRITER_RUNNING)
        && !cause.contains(crate::dat::rename_apply::writer_gate::OLDER_WRITER_RUNNING)
    {
        return Cause {
            words: "a program that looks like another EmuWiz was running, so EmuWiz stopped to protect your Undo records"
                .into(),
            detail: Some(cause.to_string()),
        };
    }
    if crate::dat::rename_apply::writer_gate::is_older_writer_refusal(cause) {
        let marker = format!(
            "{}: ",
            crate::dat::rename_apply::writer_gate::OLDER_WRITER_RUNNING
        );
        let list = cause.find(&marker).map(|start| {
            let rest = &cause[start + marker.len()..];
            rest.split(". It could rewrite")
                .next()
                .unwrap_or(rest)
                .to_string()
        });
        return Cause {
            words: if list.is_some() {
                "another EmuWiz that could write to this library's folders stayed open"
            } else {
                "another EmuWiz that cannot be checked stayed open"
            }
            .into(),
            detail: Some(list.unwrap_or_else(|| cause.to_string())),
        };
    }
    let lower = cause.to_lowercase();
    if lower.contains("database is locked") || lower.contains("database is busy") {
        return Cause {
            words: "EmuWiz was saving something else in your library at the time".into(),
            detail: Some(cause.to_string()),
        };
    }
    // Already said in plain words, its details apart.
    if let Some((words, detail)) = cause.split_once(DETAILS_MARK) {
        return Cause {
            words: words.trim().trim_end_matches('.').to_string(),
            detail: Some(detail.replace(DETAILS_MARK, " ").trim().to_string()),
        };
    }
    let mut cause = cause.to_string();
    for tail in ["Nothing was changed.", "Nothing was changed"] {
        if let Some(stripped) = cause.trim_end().strip_suffix(tail) {
            cause = stripped
                .trim_end()
                .trim_end_matches(['.', ';', ','])
                .to_string();
        }
    }
    Cause {
        words: cause,
        detail: None,
    }
}

/// Each file a rename stopped at, with its folder, both names and every
/// reason recorded for it, for the technical details.
fn stopped_entries(transaction: &RenameTransaction) -> String {
    const SHOWN: usize = 20;
    let mut lines: Vec<String> = Vec::new();
    for entry in &transaction.entries {
        let mut why: Vec<&str> = Vec::new();
        for reason in entry
            .failure_reason
            .iter()
            .chain(&entry.preflight_failures)
            .map(String::as_str)
        {
            if !why.contains(&reason) {
                why.push(reason);
            }
        }
        if !why.is_empty() {
            lines.push(format!(
                "In {}: \"{}\" to \"{}\": {}.",
                entry
                    .source_path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .display(),
                entry.original_basename,
                entry.proposed_basename,
                why.join("; ")
            ));
        }
    }
    let more = lines.len().saturating_sub(SHOWN);
    lines.truncate(SHOWN);
    if more > 0 {
        lines.push(format!("And {more} more."));
    }
    lines.join(" ")
}

/// "1 game", "3 games": a count with its own words.
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Whether the entry for `source` is renamed now: recorded as done, or in
/// flight with its new name on disk and the old one gone.
fn entry_renamed_now(transaction: &RenameTransaction, source: &Path) -> bool {
    use crate::dat::rename_apply::model::EntryState as E;
    transaction
        .entries
        .iter()
        .find(|entry| entry.source_path == source)
        .is_some_and(|entry| match entry.state {
            E::Applied | E::RollbackFailed => true,
            E::Applying | E::RollingBack => {
                std::fs::symlink_metadata(&entry.destination_path).is_ok()
                    && std::fs::symlink_metadata(&entry.source_path).is_err()
            }
            _ => false,
        })
}

/// Looks at every 7z and RAR of a batch again and marks it as confirmed: the
/// transaction takes no other. One that may not be renamed after all stops the
/// batch; a page that renames many asks [`GameRenamePreview::archive_refusal`]
/// first and leaves it out.
fn confirm_single_archives(
    previews: &[&GameRenamePreview],
    plan: &mut super::model::OrganisationPlan,
    database: &crate::Database,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let archives = || {
        previews
            .iter()
            .filter(|preview| preview.is_single_archive())
    };
    if archives().next().is_none() {
        return Ok(());
    }
    let mounts = crate::dat::archive_mounts::ArchiveMounts::load();
    for preview in archives() {
        if let Some(why) = preview.archive_refusal(database, &mounts, cancel)? {
            return Err(format!(
                "{}: {}",
                file_name_of(&preview.source),
                why.refusal()
            ));
        }
        for entry in &mut plan.entries {
            if entry.source_path == preview.source
                && let Some(deferred) = &mut entry.deferred_capture
            {
                deferred.single_archive = Some(SingleArchive::Confirmed);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_batch_inner(
    previews: &[&GameRenamePreview],
    approval: &RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
    save_locations: &RetroArchSaveLocations,
    group: Option<&RenameGroup>,
    part_way: &mut Option<StoppedPartWay>,
    gate_closed: &mut bool,
) -> Result<ApplyOutcome, String> {
    let _reads = crate::dat::rename_apply::identity::ReuseReads::enter();
    let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
    if previews.is_empty() {
        return Err("There is nothing to rename. Nothing was changed.".into());
    }
    // Before anything is read or changed: the go-ahead must be for exactly
    // these previews, fresh, unused, with a History record writable.
    consume_approval(approval, previews, journal_dir)?;
    // A game that trades names with others is renamed only with them.
    if previews.iter().any(|preview| preview.swap.is_some()) {
        return Err("A game that swaps names with others can only be renamed together with them. Nothing was changed.".into());
    }
    // A 7z or RAR without evidence keeps its file name, whatever an old
    // preview says: checked again here, by name and by content, on the
    // apply side only (undo and recovery never come through here). The other
    // games of the batch go through; a kept game's saves stay with it.
    let kept = previews
        .iter()
        .filter(|preview| {
            preview.name_policy() == crate::dat::rename_policy::NamePolicy::KeepsItsName
        })
        .count();
    let allowed: Vec<&GameRenamePreview> = previews
        .iter()
        .copied()
        .filter(|preview| preview.name_policy() == crate::dat::rename_policy::NamePolicy::MayRename)
        .collect();
    let previews_all = previews;
    let previews = allowed.as_slice();
    let Some(first) = previews.first() else {
        let why = previews_all
            .iter()
            .find_map(|preview| preview.keeps_its_name())
            .unwrap_or(crate::dat::rename_policy::KEEPS_ITS_NAME_WHY);
        return Err(format!(
            "{kept} game(s) keep their file name: {why}. Nothing was changed."
        ));
    };
    let mut plan = first.plan.clone();
    let mut approved = BTreeSet::new();
    let mut roots = vec![first.source_root.clone()];
    let mut wanted: std::collections::HashMap<PathBuf, String> = Default::default();
    plan.entries.clear();
    // Every pre-flight recheck of this batch reads each shared folder, the
    // library folders and History once (a fresh read for every batch), not
    // once per game; the executor still checks each file again as it moves it.
    let mut rechecks = |previews: &[&GameRenamePreview]| -> Result<(), String> {
        for preview in previews {
            if preview.source_root != first.source_root {
                // Games in several library folders still apply as ONE
                // transaction with ONE Undo (plain renames in place). A game that
                // also renames its folder is created beneath one root only.
                if previews
                    .iter()
                    .any(|other| other.folder.is_some() || other.disc_set.is_some())
                {
                    return Err("A folder or a multi-disc set renames only together with games of its own library folder. Nothing was changed.".into());
                }
                if !roots.contains(&preview.source_root) {
                    roots.push(preview.source_root.clone());
                }
            }
            recheck_preview(preview, database, journal_dir, save_locations)?;
            plan.entries.extend(preview.plan.entries.iter().cloned());
            approved.extend(preview.approved.iter().cloned());
            wanted.insert(preview.source.clone(), preview.new_file_name.clone());
        }
        Ok(())
    };
    let began = std::time::Instant::now();
    super::run_cache::scoped_for(database, previews.len(), || rechecks(previews))?;
    let checked = began.elapsed();
    confirm_single_archives(previews, &mut plan, database, cancel)?;
    let name_for = move |path: &Path| wanted.get(path).cloned();
    // The live re-check plans a rename in place; a game that also moves into
    // its renamed folder is checked as that same-folder rename.
    let mut check_plan = plan.clone();
    for preview in previews.iter().filter(|preview| preview.folder.is_some()) {
        if let Some(entry) = check_plan
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == preview.source)
            && let Some(folder) = &preview.folder
        {
            entry.destination_path = folder.old_dir.join(&preview.new_file_name);
        }
    }
    // A multi-disc set is checked live through its top sheet, as the same
    // rename in place; its other files were read at the preview and are
    // compared with the disk again when the transaction is built.
    for preview in previews.iter().filter(|preview| preview.disc_set.is_some()) {
        if let Some(set) = &preview.disc_set {
            check_plan
                .entries
                .retain(|entry| !set.members.iter().any(|(old, _)| *old == entry.source_path));
        }
        if let Some(entry) = check_plan
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == preview.source)
        {
            entry.disc_set = None;
        }
    }
    revalidate_organisation_plan(&check_plan, database.path(), &name_for)?;
    let mut transaction: RenameTransaction =
        build_organisation_transaction(&plan, &approved, plan.generation)?;
    super::transaction::bind_what_apply_read(&mut transaction, &plan, database)?;
    let expected_entries: usize = previews
        .iter()
        .map(|preview| 1 + preview.disc_set.as_ref().map_or(0, |set| set.members.len()))
        .sum();
    if transaction.entries.len() != expected_entries {
        return Err("A game changed since the preview. Nothing was changed.".into());
    }
    for entry in &mut transaction.entries {
        entry.unknown.insert(
            APPROVAL_SURFACE_KEY.into(),
            serde_json::Value::String(approval.surface.key().into()),
        );
        if let Some(group) = group
            && let Ok(value) = serde_json::to_value(group)
        {
            entry.unknown.insert(RENAME_GROUP_KEY.into(), value);
        }
    }
    for preview in previews {
        if let Some(folder) = &preview.folder
            && let Some(entry) = transaction
                .entries
                .iter_mut()
                .find(|entry| entry.source_path == preview.source)
        {
            entry.unknown.insert(
                crate::dat::rename_apply::model::RECREATE_SOURCE_DIR_KEY.into(),
                serde_json::Value::String(folder.old_dir.to_string_lossy().into_owned()),
            );
        }
        if let Some(set) = &preview.disc_set {
            for rewrite in &set.rewrites {
                if let Some(entry) = transaction
                    .entries
                    .iter_mut()
                    .find(|entry| entry.source_path == rewrite.old_path)
                {
                    entry.unknown.insert(
                        crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY.into(),
                        crate::dat::rename_apply::sheet_text::marker(
                            &rewrite.original,
                            &rewrite.rewritten,
                        ),
                    );
                }
            }
        }
        for save in &preview.saves {
            transaction.entries.push(save_entry(&preview.source, save));
            // (ordered after the loop: each game's saves right after it)
            approved.insert(save.source.to_string_lossy().into_owned());
            if let Some(folder) = save.source.parent()
                && !roots.iter().any(|root| folder.starts_with(root))
            {
                roots.push(folder.to_path_buf());
            }
        }
    }
    // Each game's saves straight after it (as the old page and Organise
    // order them): a step stopped part-way never leaves renamed games whose
    // saves were all queued behind every other game of the step.
    super::rename_guard::saves_after_their_games(&mut transaction.entries);
    std::fs::create_dir_all(journal_dir)
        .map_err(|error| format!("could not create the History folder: {error}"))?;
    super::playlist_follow::mark_follow_pending(journal_dir, &transaction.transaction_id);
    let ready = began.elapsed();
    let result = apply_organisation_transaction(
        &mut transaction,
        &approved,
        plan.generation,
        TrustedRoots::from_paths(roots),
        journal_dir,
        cancel,
        OrganisationMode::RenameInPlace,
        &first.source_root,
        database,
    );
    super::rename_timings::note(
        journal_dir,
        &format!(
            "rename part {} of {}: {} games, checked again in {:.1} s, read and planned in {:.1} s, renamed in {:.1} s",
            group.map_or(1, |group| group.step),
            group.map_or(1, |group| group.of),
            previews.len(),
            checked.as_secs_f64(),
            (ready - checked).as_secs_f64(),
            (began.elapsed() - ready).as_secs_f64()
        ),
    );
    let complete =
        matches!(&result, Ok(outcome) if outcome.transaction.state == TransactionState::Applied);
    let cause = match &result {
        Err(error) => Some(error.to_string()),
        Ok(outcome) if outcome.transaction.state != TransactionState::Applied => Some(
            outcome
                .transaction
                .entries
                .iter()
                .find_map(|entry| {
                    entry
                        .failure_reason
                        .clone()
                        .or_else(|| entry.preflight_failures.first().cloned())
                })
                .unwrap_or_else(|| format!("{:?}", outcome.transaction.state)),
        ),
        Ok(_) => None,
    };
    let refused_by_gate = cause
        .as_deref()
        .is_some_and(crate::dat::rename_apply::writer_gate::is_gate_refusal);
    // The automatic put-back's outcome is kept and told (F3). Not while
    // another EmuWiz keeps the record from being written: the put-back
    // would wait for it all over again, so the rename stops part-way at
    // once, as the Paused line says, and Undo on the card puts the games
    // back when the person chooses.
    let put_back = (!complete && !refused_by_gate && transaction.applied_count() > 0).then(|| {
        super::rollback_organisation_transaction(
            &mut transaction,
            journal_dir,
            &AtomicBool::new(false),
            &first.source_root,
        )
    });
    if let Some(cause) = cause {
        *gate_closed = refused_by_gate;
        let taken = crate::dat::rename_apply::preflight::says_name_is_taken(&cause);
        let mut said = plain_cause(&cause);
        if let Ok(outcome) = &result {
            said.add_detail(&stopped_entries(&outcome.transaction));
        }
        let (cause, technical) = (said.words.clone(), said.technical());
        // Only the person can decide which of the two files keeps the name.
        let technical = if taken {
            format!(
                " Rename or move the file that is in the way, or choose another name for this game, then look again.{technical}"
            )
        } else {
            technical
        };
        let (renamed, not_reached): (Vec<PathBuf>, Vec<PathBuf>) = previews
            .iter()
            .map(|preview| preview.source.clone())
            .partition(|source| entry_renamed_now(&transaction, source));
        let anything_left = transaction
            .entries
            .iter()
            .any(|entry| entry_renamed_now(&transaction, &entry.source_path));
        if !anything_left {
            // No game carries a new name: checked in the record, and on
            // disk for any entry in flight. What the person meets next
            // depends on whether the record could be ended.
            return Err(match &put_back {
                None => {
                    // Nothing moved, so no list or picture has to follow.
                    super::playlist_follow::clear_follow_pending(
                        journal_dir,
                        &transaction.transaction_id,
                    );
                    format!(
                        "The rename did not complete ({cause}). Nothing was changed.{technical}"
                    )
                }
                Some(Ok(done))
                    if done.rollback.result
                        == crate::dat::rename_apply::RollbackResult::FullyRolledBack =>
                {
                    format!(
                        "The rename did not complete ({cause}). Every game has its old name again.{technical}"
                    )
                }
                Some(_) => format!(
                    "The rename did not complete ({cause}). Every game still has its old name, but EmuWiz could not finish its History record, so these games are not renamed again until you press Resume or Undo on the card at the top of Rename Games.{technical}"
                ),
            });
        }
        let back = match &put_back {
            Some(Ok(_)) => {
                " EmuWiz could give only some of them their old names again.".to_string()
            }
            Some(Err(why)) => format!(
                " EmuWiz could not give them their old names again: {}.",
                plain_cause(why).words
            ),
            None => String::new(),
        };
        let message = format!(
            "The rename stopped part-way: {} and {} (they keep their old names). Why: {cause}.{back} On the card at the top of Rename Games, Resume finishes the rename and Undo brings the old names back; until then these games are not renamed again.{technical}",
            count(
                renamed.len(),
                "game has its new name",
                "games have their new names"
            ),
            count(
                not_reached.len(),
                "game was not reached",
                "games were not reached"
            ),
        );
        *part_way = Some(StoppedPartWay {
            transaction_id: transaction.transaction_id.clone(),
            renamed,
            not_reached,
        });
        return Err(message);
    }
    let mut outcome = result.map_err(|error| error.to_string())?;
    // The sheets' text is rewritten now that every file has its new name. A
    // failure puts everything back through the same Undo.
    if previews.iter().any(|preview| preview.disc_set.is_some()) {
        if let Err(reason) = rewrite_sheets(&mut transaction, previews, journal_dir, database) {
            let undone = super::rollback_organisation_transaction(
                &mut transaction,
                journal_dir,
                &AtomicBool::new(false),
                &first.source_root,
            );
            return Err(match undone {
                Ok(done)
                    if done.rollback.result
                        == crate::dat::rename_apply::RollbackResult::FullyRolledBack =>
                {
                    format!(
                        "The set's sheets could not be rewritten ({reason}); everything was put back. Nothing was changed."
                    )
                }
                other => format!(
                    "The set's sheets could not be rewritten ({reason}) and putting everything back did not finish ({other:?}). Open History, choose Open Undo in Rename Games on this entry, then press Undo this rename."
                ),
            });
        }
        outcome.transaction = transaction.clone();
    }
    // The old folders are empty now: take them away (never one that still
    // holds anything). Undo puts each back.
    for preview in previews {
        if let Some(folder) = &preview.folder {
            let _ = std::fs::remove_dir(&folder.old_dir);
        }
    }
    Ok(outcome)
}

/// Undoes the rename (or batch, or disc set) recorded in History under
/// `transaction_id`, exactly as History's Undo does: the journal is opened
/// verified and rolled back as one. Returns a short plain-words result.
pub fn undo_rename_by_id(
    journal_dir: &Path,
    transaction_id: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    undo_rename_by_id_with_held(journal_dir, transaction_id, cancel).0
}

/// [`undo_rename_by_id`], and the games it left as they are, each with why.
pub fn undo_rename_by_id_with_held(
    journal_dir: &Path,
    transaction_id: &str,
    cancel: &AtomicBool,
) -> (Result<String, String>, Vec<HeldGame>) {
    let mut held = Vec::new();
    let result = undo_one(journal_dir, transaction_id, cancel, &mut held);
    (result, held)
}

fn undo_one(
    journal_dir: &Path,
    transaction_id: &str,
    cancel: &AtomicBool,
    held_out: &mut Vec<HeldGame>,
) -> Result<String, String> {
    let _reads = crate::dat::rename_apply::identity::ReuseReads::enter();
    let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let found = journals
        .into_iter()
        .find(|journal| journal.transaction_id == transaction_id)
        .ok_or("That rename is no longer in History. Nothing was changed.")?;
    let mut opened = super::open_history_transaction_for_undo(journal_dir, &found)?;
    let root = PathBuf::from(&opened.source_scan_root);
    let folder_put_back = opened.entries.iter().any(|entry| {
        entry
            .unknown
            .contains_key(crate::dat::rename_apply::model::RECREATE_SOURCE_DIR_KEY)
    });
    let owed_before =
        super::playlist_follow::follow_is_pending(journal_dir, &opened.transaction_id);
    let states_before: Vec<_> = opened.entries.iter().map(|entry| entry.state).collect();
    super::playlist_follow::mark_follow_pending(journal_dir, &opened.transaction_id);
    let done = match super::rollback_organisation_transaction(
        &mut opened,
        journal_dir,
        cancel,
        &root,
    ) {
        Ok(done) => done,
        Err(error) => {
            // ORACLE review R3: an Undo stopped part-way (the writer gate, a
            // busy library) never says "Nothing was changed" when some games
            // are already back: say what is true, from the record as it is.
            let error = error.to_string();
            let now = crate::dat::rename_apply::journal::list_journals(journal_dir)
                .0
                .into_iter()
                .find(|journal| journal.transaction_id == transaction_id)
                .unwrap_or(opened);
            // The record is written once for many files: one it still calls
            // in flight may be back already, and only the disk says so.
            let is_back = |entry: &crate::dat::rename_apply::TransactionEntry| match entry.state {
                crate::dat::rename_apply::model::EntryState::RolledBack => true,
                crate::dat::rename_apply::model::EntryState::RollingBack => {
                    std::fs::symlink_metadata(&entry.source_path).is_ok()
                        && std::fs::symlink_metadata(&entry.destination_path).is_err()
                }
                _ => false,
            };
            let some_back = now.entries.iter().any(is_back);
            if !some_back {
                // Refused before the first file: only what the rename itself
                // still owed, if anything, stays noted.
                if !owed_before
                    && now
                        .entries
                        .iter()
                        .map(|entry| entry.state)
                        .eq(states_before)
                {
                    super::playlist_follow::clear_follow_pending(journal_dir, transaction_id);
                }
                return Err(error);
            }
            let cause = plain_cause(&error);
            let back = now.entries.iter().filter(|entry| is_back(entry)).count();
            let left = now
                .entries
                .iter()
                .filter(|entry| {
                    !is_back(entry)
                        && entry.state != crate::dat::rename_apply::model::EntryState::Planned
                })
                .count();
            if left == 0 {
                return Err(format!(
                    "Every file is back under its old name, but this Undo is not finished. Press Undo again to finish it. It stopped because {}.{}",
                    cause.words.trim_end_matches('.'),
                    cause.technical()
                ));
            }
            return Err(format!(
                "Partly undone: {} {} back under {} old {}; {} still {} the new {}. Press Undo again to put {} back. It stopped because {}.{}",
                count(back, "file", "files"),
                if back == 1 { "is" } else { "are" },
                if back == 1 { "its" } else { "their" },
                if back == 1 { "name" } else { "names" },
                count(left, "file", "files"),
                if left == 1 { "has" } else { "have" },
                if left == 1 { "name" } else { "names" },
                if left == 1 { "it" } else { "them" },
                cause.words.trim_end_matches('.'),
                cause.technical()
            ));
        }
    };
    held_out.extend(done.kept_for_retroarch.iter().cloned());
    let notice = done
        .retroarch_notice
        .map(|notice| format!(" {notice}"))
        .unwrap_or_default();
    // Undone only when the engine and the journal agree and no game was held.
    if done.rollback.result == crate::dat::rename_apply::RollbackResult::FullyRolledBack
        && done.kept_for_retroarch.is_empty()
        && opened.is_fully_rolled_back()
    {
        Ok(format!(
            "{}{notice}",
            if folder_put_back {
                "Undone: every name, save and sheet is back as it was, the game's old folder was put back and the renamed folder it left empty was removed."
            } else {
                "Undone: every name, save and sheet is back as it was."
            }
        ))
    } else if !done.kept_for_retroarch.is_empty()
        && opened.entries.iter().all(|entry| match entry.state {
            // A retry of a failed Undo may hold the same game again.
            crate::dat::rename_apply::model::EntryState::Applied
            | crate::dat::rename_apply::model::EntryState::RollbackFailed => {
                done.kept_paths.contains(&entry.destination_path)
            }
            crate::dat::rename_apply::model::EntryState::RollingBack
            | crate::dat::rename_apply::model::EntryState::Applying => false,
            _ => true,
        })
    {
        // Only the held games are left: name each with why, and that Undo
        // still covers them.
        Err(held_message(&opened, &done.kept_for_retroarch, &notice))
    } else if let crate::dat::rename_apply::RollbackResult::RollbackFailed { failed }
    | crate::dat::rename_apply::RollbackResult::PartiallyRolledBack { failed, .. } =
        &done.rollback.result
        && failed
            .iter()
            .any(|(_, why)| why.starts_with(crate::dat::rename_apply::rollback::PLAYED_SINCE_HOLD))
    {
        // Games held for their saves stay with the newest save: each named
        // with its save and why (both kinds of hold); the others are back.
        Err(played_since_message(
            &opened,
            failed,
            &done.kept_for_retroarch,
            &notice,
        ))
    } else {
        Err(files_left_renamed_message(&opened))
    }
}

/// "Partly undone: 2 of 4 games are back. The game is B (USA).sfc …": every
/// game Undo could not put back, held by the engine for its save or by the
/// save checks before it, each by name with why.
fn played_since_message(
    transaction: &RenameTransaction,
    failed: &[(PathBuf, String)],
    kept: &[HeldGame],
    notice: &str,
) -> String {
    use crate::dat::rename_apply::model::EntryState;
    let (back, total) = games_back(transaction);
    // A game back under its old name whose save is still held is not back.
    let save_held = transaction
        .entries
        .iter()
        .filter(|entry| is_game_entry(entry) && entry.state == EntryState::RolledBack)
        .filter(|game| {
            transaction.entries.iter().any(|save| {
                matches!(
                    save.state,
                    EntryState::Applied | EntryState::Applying | EntryState::RollingBack
                ) && save
                    .unknown
                    .get(SAVE_ENTRY_KEY)
                    .and_then(|value| value.get("game"))
                    .and_then(|value| value.as_str())
                    .is_some_and(|owner| std::path::Path::new(owner) == game.source_path)
            })
        })
        .count();
    let back = back.saturating_sub(save_held);
    let head = if back == 0 {
        "Not undone yet. ".to_string()
    } else {
        format!(
            "Partly undone: {back} of {total} game{} {} back. ",
            if total == 1 { "" } else { "s" },
            if back == 1 { "is" } else { "are" }
        )
    };
    let mut said: Vec<String> = Vec::new();
    let reasons = failed
        .iter()
        .filter_map(|(_, why)| {
            why.strip_prefix(crate::dat::rename_apply::rollback::PLAYED_SINCE_HOLD)
        })
        .map(|why| format!("{}.", why.trim_end_matches('.')))
        .chain(kept.iter().map(|held| held.reason.clone()));
    for reason in reasons {
        if !said.contains(&reason) {
            said.push(reason);
        }
    }
    format!(
        "{head}{} The rest stays in History.{notice}",
        said.join(" ")
    )
}

/// Games in `transaction` (a disc set counts once, its saves not at all):
/// how many are back under their old names, and how many there are.
pub fn games_back(transaction: &RenameTransaction) -> (usize, usize) {
    use crate::dat::rename_apply::model::EntryState;
    let games = transaction
        .entries
        .iter()
        .filter(|entry| is_game_entry(entry));
    let back = games
        .clone()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .count();
    (back, games.count())
}

/// Games in `transaction`, counted as [`games_back`] counts them, that really
/// were renamed: the others have nothing to put back.
pub fn games_moved(transaction: &RenameTransaction) -> usize {
    let entries = transaction.entries.iter();
    entries
        .filter(|entry| is_game_entry(entry) && was_moved(entry))
        .count()
}

/// What a rename did with its games, from its journal: how many it was for,
/// and how many were renamed, failed, and left as they were.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GamesDone {
    pub total: usize,
    pub renamed: usize,
    pub failed: usize,
    pub left: usize,
}

pub fn games_done(transaction: &RenameTransaction) -> GamesDone {
    use crate::dat::rename_apply::model::EntryState;
    let mut done = GamesDone::default();
    for entry in transaction.entries.iter().filter(|e| is_game_entry(e)) {
        done.total += 1;
        if was_moved(entry) {
            done.renamed += 1;
        } else if entry.state == EntryState::ApplyFailed {
            done.failed += 1;
        } else {
            done.left += 1;
        }
    }
    done
}

/// "Partly undone: 4 of 5 games are back. Not undone yet: …" (or "Not
/// undone yet: …" when none is), each held game with its own reason.
pub fn held_message(transaction: &RenameTransaction, held: &[HeldGame], notice: &str) -> String {
    let (back, total) = games_back(transaction);
    let reasons = held
        .iter()
        .map(|held| held.reason.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let head = if back == 0 {
        String::new()
    } else {
        format!(
            "Partly undone: {back} of {total} game{} {} back. ",
            if total == 1 { "" } else { "s" },
            if back == 1 { "is" } else { "are" }
        )
    };
    format!("{head}{reasons} The rest stays in History.{notice}")
}

/// Which files an unfinished Undo left under their new names, why, and what to
/// do: the first few by name, then a count. Read-only; never a dump of the
/// record.
pub fn files_left_renamed_message(transaction: &RenameTransaction) -> String {
    use crate::dat::rename_apply::model::EntryState;
    let left: Vec<_> = transaction
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applied
                    | EntryState::RollbackFailed
                    | EntryState::Applying
                    | EntryState::RollingBack
            )
        })
        .collect();
    let mut message = format!("{} file(s) could not be put back.", left.len());
    for entry in left.iter().take(3) {
        let why = if std::fs::symlink_metadata(&entry.destination_path).is_err() {
            "it was moved or deleted"
        } else if std::fs::symlink_metadata(&entry.source_path).is_ok() {
            "something else now has its old name"
        } else if matches!(entry.state, EntryState::Applying | EntryState::RollingBack) {
            "its rename was cut short and EmuWiz cannot tell yet where it is"
        } else if entry.state == EntryState::Applied && entry.failure_reason.is_none() {
            "not reached yet"
        } else {
            "it has changed since the rename, or could not be checked"
        };
        message.push_str(&format!(" {}: {why}.", entry.proposed_basename));
    }
    if left.len() > 3 {
        message.push_str(&format!(" And {} more.", left.len() - 3));
    }
    message.push_str(
        " Put that right, then press Undo again. If a file is gone for good, leave it: the others are already back and nothing else needs doing.",
    );
    message
}

/// One Undo for a whole bulk rename: when `transaction_id` is a step of a
/// group, every step still applied is undone, last step first. A step that
/// cannot be undone does not hold back the others (they are separate files,
/// and each rollback checks its own and never overwrites); the failures are
/// reported together at the end with what is and is not back. A rename that
/// is not part of a group is undone like [`undo_rename_by_id`].
pub fn undo_rename_group(
    journal_dir: &Path,
    transaction_id: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    undo_rename_group_with_held(journal_dir, transaction_id, cancel).0
}

/// Undoes everything one Apply did, from any journal of it: the page's Undo
/// and History's Undo are this one function, so their scope is the same.
/// An Apply can make more than one group (the games that trade names are one,
/// the ordinary renames another); every group the Apply made is undone, the
/// one made last first, and each of its parts last step first. Says truthfully
/// what was and was not put back: "all back" only when every group said so.
pub fn undo_rename_groups(
    journal_dir: &Path,
    ids: &[String],
    cancel: &AtomicBool,
) -> Result<String, String> {
    let report = undo_rename_groups_report(journal_dir, ids, cancel);
    if report.failed {
        Err(report.words)
    } else {
        Ok(report.words)
    }
}

/// What an Undo of one Apply did, as data, for a page that must not read the
/// sentence: "Undone" may be shown only when `all_back`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    /// Journals (parts) of the Apply, in every group asked for.
    pub parts_total: usize,
    /// Parts of the groups that said everything was put back.
    pub parts_back: usize,
    pub groups_total: usize,
    pub groups_back: usize,
    /// Every group said "all back" and none failed.
    pub all_back: bool,
    /// At least one group failed or was held.
    pub failed: bool,
    /// The sentence for the person.
    pub words: String,
}

/// [`undo_rename_groups`] with the numbers behind its sentence.
pub fn undo_rename_groups_report(
    journal_dir: &Path,
    ids: &[String],
    cancel: &AtomicBool,
) -> UndoReport {
    undo_rename_groups_with_held(journal_dir, ids, cancel).0
}

/// [`undo_rename_groups_report`], and the games it left as they are, each with
/// why, from every group.
pub fn undo_rename_groups_with_held(
    journal_dir: &Path,
    ids: &[String],
    cancel: &AtomicBool,
) -> (UndoReport, Vec<HeldGame>) {
    let mut held = Vec::new();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let operation_of = |journal: &RenameTransaction| -> String {
        rename_group_of(journal).map_or_else(
            || journal.transaction_id.clone(),
            |group| group.operation().to_string(),
        )
    };
    let wanted: std::collections::HashSet<String> = ids
        .iter()
        .map(|id| {
            journals
                .iter()
                .find(|journal| journal.transaction_id == *id)
                .map_or_else(|| id.clone(), &operation_of)
        })
        .collect();
    // One journal to name each group: its last step; groups newest first.
    let mut groups = std::collections::BTreeMap::new();
    for journal in &journals {
        if !wanted.contains(&operation_of(journal)) {
            continue;
        }
        let (key, step) = match rename_group_of(journal) {
            Some(group) => (group.id, group.step),
            None => (journal.transaction_id.clone(), 1),
        };
        let order = (journal.created_at_unix, journal.transaction_id.clone());
        let entry = groups
            .entry(key.clone())
            .or_insert((step, order.clone(), 0));
        entry.2 += 1;
        if (step, &order) > (entry.0, &entry.1) {
            entry.0 = step;
            entry.1 = order.clone();
        }
    }
    let mut picks: Vec<(u64, String)> =
        groups.values().map(|(_, order, _)| order.clone()).collect();
    let parts_of: std::collections::HashMap<String, usize> = groups
        .values()
        .map(|(_, order, parts)| (order.1.clone(), *parts))
        .collect();
    // Only ids the caller named that are not in History any more are kept as
    // they were asked for.
    for id in ids {
        if !journals.iter().any(|journal| journal.transaction_id == *id) {
            picks.push((0_u64, id.clone()));
        }
    }
    picks.sort();
    picks.reverse();
    // A picture repair is undone first: its moves are not in the follow
    // records, so the games stay put unless every picture came back.
    for operation in &wanted {
        // Every repair of it, the latest first.
        let stuck = loop {
            match super::picture_repair::saved_plan(journal_dir, operation) {
                Ok(None) => break 0,
                Ok(Some(_)) => {}
                Err(_) => break 1,
            }
            match super::picture_repair::undo(journal_dir, operation) {
                Ok(report) if report.failed.is_empty() => {}
                Ok(report) => break report.failed.len(),
                Err(_) => break 1,
            }
        };
        if stuck > 0 {
            let report = UndoReport {
                parts_total: groups.values().map(|(_, _, parts)| parts).sum(),
                parts_back: 0,
                groups_total: picks.len(),
                groups_back: 0,
                all_back: false,
                failed: true,
                words: "The pictures and manuals the repair changed could not all be put back, \
                        so the games were left where their pictures are. Nothing was overwritten."
                    .to_string(),
            };
            return (report, held);
        }
    }
    let (mut said, mut failed) = (Vec::new(), Vec::new());
    let mut parts_back = 0;
    let mut groups_back = 0;
    for (_, id) in &picks {
        let (result, left) = undo_rename_group_with_held(journal_dir, id, cancel);
        held.extend(left);
        match result {
            // The outcome is the Result, never the wording: an Undo answers
            // Ok only when everything the run changed is back (all parts, or
            // the parts that ran when it had stopped, or nothing had changed);
            // every partial or held state is an Err.
            Ok(words) => {
                parts_back += parts_of.get(id).copied().unwrap_or(1);
                groups_back += 1;
                said.push(words);
            }
            Err(words) => failed.push(words),
        }
    }
    let parts_total: usize = groups.values().map(|(_, _, parts)| parts).sum();
    let all_back = failed.is_empty() && groups_back == picks.len() && !picks.is_empty();
    let words = if failed.is_empty() {
        if said.len() > 1 && said.iter().all(|words| words.starts_with("Undone: all")) {
            format!(
                "Undone: all {parts_total} parts of this rename, in {} groups, are back as they were.",
                picks.len()
            )
        } else {
            said.join(" ")
        }
    } else if said.is_empty() {
        failed.join(" ")
    } else {
        format!(
            "{} Part of this rename was put back and part was not: look in History for what is left.",
            failed.join(" ")
        )
    };
    let report = UndoReport {
        parts_total,
        parts_back,
        groups_total: picks.len(),
        groups_back,
        all_back,
        failed: !failed.is_empty(),
        words,
    };
    (report, held)
}

/// [`undo_rename_group`], and the games it left as they are, each with why,
/// from every step.
pub fn undo_rename_group_with_held(
    journal_dir: &Path,
    transaction_id: &str,
    cancel: &AtomicBool,
) -> (Result<String, String>, Vec<HeldGame>) {
    let mut held = Vec::new();
    let result = undo_group(journal_dir, transaction_id, cancel, &mut held);
    (result, held)
}

fn undo_group(
    journal_dir: &Path,
    transaction_id: &str,
    cancel: &AtomicBool,
    held: &mut Vec<HeldGame>,
) -> Result<String, String> {
    let _reads = crate::dat::rename_apply::identity::ReuseReads::enter();
    let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
    let _ = crate::dat::rename_apply::journal::take_journal_folder_reads();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let Some(found) = journals
        .iter()
        .find(|journal| journal.transaction_id == transaction_id)
    else {
        return Err("That rename is no longer in History. Nothing was changed.".into());
    };
    // ORACLE 2026-12-25 (J2): the disk, not the record, decides. An item the
    // record still calls Planned that is already under its new name (and no
    // longer under its old one) is named, and nothing is changed.
    let group_of_found = rename_group_of(found);
    let targets: Vec<&RenameTransaction> = match &group_of_found {
        None => vec![found],
        // Only the steps this Undo acts on: a step that never renamed
        // anything is skipped below, and so is it here.
        Some(group) => journals
            .iter()
            .filter(|journal| rename_group_of(journal).is_some_and(|g| g.id == group.id))
            .filter(|journal| !never_changed(journal))
            .collect(),
    };
    for journal in &targets {
        super::bulk_request::take_up_undo(journal_dir, &journal.transaction_id);
    }
    let moved: Vec<String> = targets
        .iter()
        .flat_map(|journal| planned_but_already_moved(journal))
        .collect();
    if !moved.is_empty() {
        return Err(planned_but_moved_words(&moved));
    }
    // A record that changed nothing: every item still Planned, every file
    // under its old name (just checked). Settled the usual way; said plainly.
    let nothing_changed = targets.iter().all(|journal| {
        journal
            .entries
            .iter()
            .all(|entry| entry.state == crate::dat::rename_apply::model::EntryState::Planned)
    });
    let Some(group) = group_of_found else {
        let said = undo_one(journal_dir, transaction_id, cancel, held)?;
        return Ok(if nothing_changed {
            NOTHING_WAS_CHANGED.to_string()
        } else {
            said
        });
    };
    if nothing_changed {
        for journal in &targets {
            undo_one(journal_dir, &journal.transaction_id, cancel, held)?;
        }
        return Ok(NOTHING_WAS_CHANGED.to_string());
    }
    let mut steps: Vec<(usize, String, bool)> = journals
        .iter()
        // A step that never renamed anything has nothing to undo.
        .filter(|journal| !never_changed(journal))
        .filter_map(|journal| {
            let other = rename_group_of(journal)?;
            (other.id == group.id).then(|| {
                let settled = journal.state
                    == crate::dat::rename_apply::model::TransactionState::RolledBack
                    && journal.is_fully_rolled_back();
                (other.step, journal.transaction_id.clone(), settled)
            })
        })
        .collect();
    steps.sort_by_key(|step| std::cmp::Reverse(step.0));
    let mut failures: Vec<(String, Cause)> = Vec::new();
    for (step, id, settled) in &steps {
        if *settled {
            continue;
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            failures.push((
                format!("Step {step} of {}", group.of),
                Cause {
                    words: "you cancelled it".into(),
                    detail: None,
                },
            ));
            continue;
        }
        if let Err(why) = undo_one(journal_dir, id, cancel, held) {
            failures.push((format!("Step {step} of {}", group.of), plain_cause(&why)));
        }
    }
    if !failures.is_empty() {
        return Err(partly_undone_message(journal_dir, &group.id, &failures));
    }
    log::info!(
        "undo of a rename in {} parts: the History folder was read in full {} times",
        steps.len(),
        crate::dat::rename_apply::journal::take_journal_folder_reads()
    );
    let applied = steps.len();
    // MORPHEUS 2026-12-25: "part", never "step"; no empty suffix.
    Ok(if applied >= group.of {
        format!("Undone: all {applied} parts of this rename are back as they were.")
    } else {
        format!(
            "Undone: the {} of this rename that ran {} back as {}; the rename had stopped before the rest.",
            if applied == 1 {
                "part".to_string()
            } else {
                format!("{applied} parts")
            },
            if applied == 1 { "is" } else { "are" },
            if applied == 1 { "it was" } else { "they were" },
        )
    })
}

/// What the press says for a rename that had changed nothing.
pub const NOTHING_WAS_CHANGED: &str = "Nothing was changed by this rename: every game still had its old name. Its games can be renamed again.";

/// Items `journal` still calls Planned that are no longer under their old
/// name but are under their new one: the record is behind the disk.
fn planned_but_already_moved(journal: &RenameTransaction) -> Vec<String> {
    use crate::dat::rename_apply::model::EntryState;
    let there = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    journal
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Planned)
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| !there(&entry.source_path) && there(&entry.destination_path))
        .map(|entry| {
            entry
                .destination_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.destination_path.display().to_string())
        })
        .collect()
}

fn planned_but_moved_words(moved: &[String]) -> String {
    let shown: Vec<&str> = moved.iter().take(3).map(String::as_str).collect();
    format!(
        "Nothing was changed. {} already {} the new name although this rename's record says {} not reached: {}{}. EmuWiz records a rename before it moves a file, so something else renamed {}: if a later change in EmuWiz did, undo that change in History first; if you did it yourself, give the old name back; then press Undo again.",
        if moved.len() == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", moved.len())
        },
        if moved.len() == 1 { "has" } else { "have" },
        if moved.len() == 1 {
            "it was"
        } else {
            "they were"
        },
        shown.join(", "),
        if moved.len() > shown.len() {
            format!(" (and {} more)", moved.len() - shown.len())
        } else {
            String::new()
        },
        if moved.len() == 1 { "it" } else { "them" },
    )
}

/// A journalled step that never renamed anything: there is nothing to undo.
pub fn never_changed(journal: &RenameTransaction) -> bool {
    use crate::dat::rename_apply::model::{EntryState, TransactionState};
    matches!(
        journal.state,
        TransactionState::Planned | TransactionState::ApplyFailed
    ) && !journal.entries.iter().any(|entry| {
        matches!(
            entry.state,
            EntryState::Applied
                | EntryState::Applying
                | EntryState::RollingBack
                | EntryState::RollbackFailed
        )
    })
}

/// What a group Undo that could not finish left behind, read from the
/// journals as they are now.
fn partly_undone_message(journal_dir: &Path, group: &str, failures: &[(String, Cause)]) -> String {
    use crate::dat::rename_apply::model::EntryState;
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let (mut back, mut still, mut unsure) = (0, 0, 0);
    for entry in journals
        .iter()
        .filter(|journal| rename_group_of(journal).is_some_and(|g| g.id == group))
        .flat_map(|journal| &journal.entries)
        // Games, not their saves or the other files of a set.
        .filter(|entry| is_game_entry(entry))
    {
        match entry.state {
            EntryState::RolledBack => back += 1,
            EntryState::Applied | EntryState::RollbackFailed => still += 1,
            EntryState::Applying | EntryState::RollingBack => unsure += 1,
            _ => {}
        }
    }
    let mut message = format!(
        "Partly undone: {back} of {} games are back under their old names.",
        back + still + unsure
    );
    if let Some((_, first)) = failures.first() {
        message.push_str(&format!(
            " It stopped because {}.",
            first.words.trim_end_matches('.')
        ));
    }
    if still > 0 {
        message.push_str(&format!(
            " {} still {} new {}. Press Undo again to put {} back.",
            count(still, "game", "games"),
            if still == 1 { "has its" } else { "have their" },
            if still == 1 { "name" } else { "names" },
            if still == 1 { "it" } else { "them" },
        ));
    }
    if unsure > 0 {
        message.push_str(&format!(
            " {unsure} game(s) were interrupted mid-rename and need checking."
        ));
    }
    // What stopped it: a short line to act on, the full wording under the
    // technical details (the page shows them folded).
    if !failures.is_empty() {
        let mut lines: Vec<String> = failures
            .iter()
            .take(3)
            .map(|(step, cause)| {
                format!(
                    "{step}: {}{}",
                    cause.words,
                    cause
                        .detail
                        .as_ref()
                        .map(|detail| format!(" ({detail})"))
                        .unwrap_or_default()
                )
            })
            .collect();
        if failures.len() > 3 {
            lines.push(format!("And {} more step(s).", failures.len() - 3));
        }
        message.push_str(" Technical details: ");
        message.push_str(&lines.join(" "));
    }
    message
}

/// Rewrites each sheet of every disc set (atomically, only while it is still
/// the bytes the preview read), then records each sheet's new identity in the
/// journal so Undo judges the rewritten file.
fn rewrite_sheets(
    transaction: &mut RenameTransaction,
    previews: &[&GameRenamePreview],
    journal_dir: &Path,
    database: &crate::Database,
) -> Result<(), String> {
    // Whatever happens, the journal records the sheets written so far, so
    // Undo (or the automatic put-back) judges the files as they are.
    let written = write_sheets(transaction, previews, database);
    crate::dat::rename_apply::journal::write_journal(journal_dir, transaction)
        .map_err(|error| format!("could not record the rewritten sheets: {error}"))?;
    written?;
    // The disc is the one that was checked: only the names in its sheet are new.
    crate::database::organisation_paths::follow_rewritten_sheets(transaction);
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Fault injection: panic (a crash) once this many sheets were rewritten.
    pub(crate) static CRASH_AFTER_SHEETS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Completes, forward, the sheet rewrites of an applied set whose rewrite was
/// interrupted: each sheet still holding its recorded original text is
/// rewritten (atomically) and the journal and library are brought up to date.
/// A sheet already rewritten is left alone; one holding anything else
/// refuses. The alternative is Undo, which puts the original back.
pub fn finish_sheet_rewrites(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    database: &crate::Database,
) -> Result<(), String> {
    use crate::dat::rename_apply::sheet_text;
    for entry in &mut transaction.entries {
        // A set that is not renamed (put back, or never reached) keeps its text.
        if entry.state != crate::dat::rename_apply::model::EntryState::Applied {
            continue;
        }
        let Some(recorded) = entry.unknown.get(sheet_text::SHEET_REWRITE_KEY).cloned() else {
            continue;
        };
        let path = entry.destination_path.clone();
        crate::dat::rename_apply::gate_pause::before_file_change();
        sheet_text::finish_rewrite(&path, &recorded)?;
        entry.identity = crate::dat::rename_apply::identity::capture_identity(&path)
            .map_err(|error| format!("could not read the rewritten sheet: {error}"))?;
        database
            .record_file_metadata(
                &path,
                entry.identity.size_bytes,
                entry.identity.modified_unix,
            )
            .map_err(|error| error.to_string())?;
    }
    crate::dat::rename_apply::journal::write_journal(journal_dir, transaction)
        .map_err(|error| format!("could not record the rewritten sheets: {error}"))
}

fn write_sheets(
    transaction: &mut RenameTransaction,
    previews: &[&GameRenamePreview],
    database: &crate::Database,
) -> Result<(), String> {
    use crate::dat::rename_apply::sheet_text;
    #[cfg(test)]
    let mut written = 0usize;
    for preview in previews {
        let Some(set) = &preview.disc_set else {
            continue;
        };
        for rewrite in &set.rewrites {
            crate::dat::rename_apply::gate_pause::before_file_change();
            let entry = transaction
                .entries
                .iter_mut()
                .find(|entry| entry.source_path == rewrite.old_path)
                .ok_or("a sheet is missing from the journal")?;
            let recorded = entry
                .unknown
                .get(sheet_text::SHEET_REWRITE_KEY)
                .cloned()
                .ok_or("a sheet has no journal record")?;
            #[cfg(test)]
            {
                if CRASH_AFTER_SHEETS.with(|c| c.get()) == Some(written) {
                    panic!("simulated crash during the sheet rewrites");
                }
                written += 1;
            }
            sheet_text::write_rewritten(&rewrite.new_path, &recorded, &rewrite.rewritten)?;
            entry.identity =
                crate::dat::rename_apply::identity::capture_identity(&rewrite.new_path)
                    .map_err(|error| format!("could not read the rewritten sheet: {error}"))?;
            // The library holds the sheet as it now is; Undo checks it so.
            database
                .record_file_metadata(
                    &rewrite.new_path,
                    entry.identity.size_bytes,
                    entry.identity.modified_unix,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Applies a confirmed preview with the journalled executor. Everything is
/// re-checked against the live library and disk first; any change since the
/// preview refuses with nothing renamed.
/// `save_locations` is read again just before confirming: RetroArch may
/// have run, or its settings changed, since the preview.
pub fn apply_game_rename(
    preview: &GameRenamePreview,
    approval: &RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
    save_locations: &RetroArchSaveLocations,
) -> Result<ApplyOutcome, String> {
    apply_game_rename_batch(
        &[preview],
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
    )
}

/// RetroArch save and save-state names beside the game: `<file stem>.<one
/// of these>`, with numbered and auto states (`.state1`, `.state.auto`),
/// their thumbnails, and numbered memory cards (`.1.mcr`).
/// `nvr`: the CD32/CDTV NVRAM the Amiga core (PUAE) writes as
/// `<game>.nvr` in the save folder; without it a CD32 game with a save was
/// refused as "could belong to another game". `ngf`: the Neo Geo Pocket
/// flash save (RACE/NeoPop), already a battery save in `save_continuity`.
const RETROARCH_SAVE_SUFFIXES: [&str; 17] = [
    "srm", "sav", "rtc", "ram", "eep", "fla", "mpk", "ldci", "state", "bsv", "dsv", "bkr", "bcr",
    "smpc", "mcr", "nvr", "ngf",
];
/// Bound on folders examined in one save folder; more refuses.
const MAX_SAVE_SUBFOLDERS: usize = 4096;

/// The earlier paths Rename History proves the game now at `path` had,
/// newest first: each step is one applied, not undone, rename or move of a
/// game (never a save) whose destination was the previous path. `Err` (with
/// why) when History cannot settle it: an unreadable journal, or two entries
/// that both produced the same path.
pub fn earlier_paths_from_history(journal_dir: &Path, path: &Path) -> Result<Vec<PathBuf>, String> {
    use crate::dat::rename_apply::model::{EntryState, TransactionOperation};
    let (transactions, problems) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    if !problems.is_empty() {
        return Err("part of Rename History could not be read".into());
    }
    let mut earlier: Vec<PathBuf> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        let mut sources: Vec<&Path> = transactions
            .iter()
            .filter(|transaction| {
                transaction.state == TransactionState::Applied
                    && super::transaction::is_organisation_transaction(transaction)
            })
            .flat_map(|transaction| &transaction.entries)
            .filter(|entry| {
                entry.state == EntryState::Applied
                    && entry.operation == TransactionOperation::RenameMove
                    && !entry
                        .unknown
                        .contains_key(crate::database::organisation_paths::SAVE_KEY)
                    && entry.destination_path == current
            })
            .map(|entry| entry.source_path.as_path())
            .collect();
        sources.sort();
        sources.dedup();
        let source = match sources.as_slice() {
            [] => break,
            [source] => source.to_path_buf(),
            _ => {
                return Err(format!(
                    "Rename History has more than one rename that produced {}",
                    current.display()
                ));
            }
        };
        // Renamed back and forth: every name is already known.
        if source == path || earlier.contains(&source) {
            break;
        }
        earlier.push(source.clone());
        current = source;
    }
    Ok(earlier)
}

/// Whether `transaction` is a rename that stopped part-way: interrupted
/// (a crash, a failure), or settled by recovery with the game renamed but
/// one of its saves not (recovery proved that save's rename never ran).
/// Undo of that History entry puts the game and its saves back.
pub fn is_unfinished_rename(transaction: &RenameTransaction) -> bool {
    rename_lock(transaction).is_some()
}

/// After an Undo that did not finish, or one that held games back: each
/// renamed file not yet back whose old name is still free, as (its old name,
/// where it is now). Those names stay reserved for that Undo: no other file
/// may take one, though the game itself may be renamed back. The reservation
/// ends by itself when the Undo finishes or the old name is no longer free
/// (the game renamed back by hand, for example). An ordinary rename never
/// undone, and an export's links (whose source is the real game), reserve
/// nothing. One bounded look per name; no answer keeps it reserved.
pub fn names_an_undo_needs(transaction: &RenameTransaction) -> Vec<(PathBuf, PathBuf)> {
    names_an_undo_may_need(transaction)
        .into_iter()
        .filter(|(old, _)| old_name_still_free(old))
        .collect()
}

/// Whether a reserved old name is still free: one bounded look; no answer
/// keeps it reserved. Asked only for a name a move would really take.
pub fn old_name_still_free(old: &Path) -> bool {
    #[cfg(test)]
    FREE_LOOKS.with(|looks| looks.set(looks.get() + 1));
    !matches!(
        crate::source_availability::SourceProber::live().stat_bounded(old, false),
        crate::source_availability::Bounded::Answered(_)
    )
}

#[cfg(test)]
thread_local!(pub(crate) static FREE_LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

/// [`names_an_undo_needs`] without looking at the disk: the candidates, to
/// compare in memory first.
pub fn names_an_undo_may_need(transaction: &RenameTransaction) -> Vec<(PathBuf, PathBuf)> {
    use crate::dat::rename_apply::model::{EntryState, TransactionOperation, TransactionState};
    let undo_started = match transaction.state {
        // `RollingBack`: cut off by a crash, or still running.
        TransactionState::RollbackFailed | TransactionState::RollingBack => true,
        // A held game: the Undo put the others back and kept the
        // transaction Applied for it.
        TransactionState::Applied => transaction.entries.iter().any(|entry| {
            matches!(
                entry.state,
                EntryState::RolledBack | EntryState::RollingBack
            )
        }),
        _ => false,
    };
    if !undo_started {
        return Vec::new();
    }
    transaction
        .entries
        .iter()
        .filter(|entry| {
            matches!(entry.operation, TransactionOperation::RenameMove)
                && matches!(
                    entry.state,
                    EntryState::Applied | EntryState::RollbackFailed | EntryState::RollingBack
                )
        })
        .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
        .collect()
}

/// The game a journal entry belongs to: a save's game, a disc set's or a
/// companion's lead, otherwise the file itself.
pub(crate) fn game_key_of(entry: &crate::dat::rename_apply::model::TransactionEntry) -> PathBuf {
    if let Some(game) = save_game_of(entry) {
        return game.to_path_buf();
    }
    if let Some(lead) = crate::database::organisation_paths::disc_set_of(entry) {
        return PathBuf::from(lead);
    }
    entry
        .unknown
        .get(crate::database::organisation_paths::COMPANION_KEY)
        .and_then(|value| value.get("lead"))
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| entry.source_path.clone(), PathBuf::from)
}

#[derive(Debug, Clone)]
struct Reserved {
    old: PathBuf,
    now: PathBuf,
    history: String,
}

/// The old names that Undos which did not finish still need, read once per
/// run. Compared without regard to case (a drive may ignore it): refusing a
/// little more is harmless, and the file itself stays free to go back.
#[derive(Debug, Clone, Default)]
pub struct ReservedNames {
    by_name: std::collections::BTreeMap<String, Vec<Reserved>>,
    /// History records that are damaged (do not parse), named once.
    pub damaged: Vec<String>,
    /// Records whose places on disk could not be confirmed; the names in
    /// them count all the same.
    unchecked: Vec<String>,
}

/// What one History record says about reserved names.
#[derive(Debug, Clone)]
struct RecordNames {
    reserved: Vec<Reserved>,
    fault: Option<RecordFault>,
}

#[derive(Debug, Clone)]
enum RecordFault {
    Unread(String),
    Damaged(String),
    Unchecked(String),
}

impl RecordNames {
    fn read(path: &Path) -> Self {
        use crate::dat::rename_apply::journal::{JournalFaultKind, read_journal_or_fault};
        let (transaction, fault) = match read_journal_or_fault(path) {
            Ok(transaction) => (Some(Box::new(transaction)), None),
            Err(found) => {
                let why = format!("{}: {}", path.display(), found.error);
                match found.kind {
                    JournalFaultKind::Unread => (None, Some(RecordFault::Unread(why))),
                    JournalFaultKind::Damaged => (None, Some(RecordFault::Damaged(why))),
                    JournalFaultKind::Unchecked(transaction) => (
                        Some(transaction),
                        Some(RecordFault::Unchecked(file_name_of(path))),
                    ),
                }
            }
        };
        Self {
            reserved: transaction.map_or_else(Vec::new, |found| reserved_in(&found)),
            fault,
        }
    }
}

/// In memory only: the disk is asked for a name really wanted.
fn reserved_in(transaction: &RenameTransaction) -> Vec<Reserved> {
    names_an_undo_may_need(transaction)
        .into_iter()
        .map(|(old, now)| Reserved {
            old,
            now,
            history: transaction.transaction_id.clone(),
        })
        .collect()
}

fn fold_case(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

impl ReservedNames {
    pub fn from_journals(journals: &[RenameTransaction]) -> Self {
        let mut names = Self::default();
        for transaction in journals {
            names.reserve(reserved_in(transaction));
        }
        names
    }

    fn reserve(&mut self, reserved: Vec<Reserved>) {
        for one in reserved {
            self.by_name
                .entry(fold_case(&one.old))
                .or_default()
                .push(one);
        }
    }

    fn from_records<'a>(
        records: impl Iterator<Item = &'a RecordNames>,
        listing: &[String],
    ) -> Result<Self, String> {
        let unreachable = |problem: &str| {
            format!(
                "History could not be read ({problem}). It may hold an Undo that did not finish and still needs a name this would take, so nothing was changed. Check that the drive with your EmuWiz data is connected and try again."
            )
        };
        if let Some(problem) = listing.first() {
            return Err(unreachable(problem));
        }
        let mut names = Self::default();
        for record in records {
            match &record.fault {
                Some(RecordFault::Unread(why)) => return Err(unreachable(why)),
                Some(RecordFault::Damaged(why)) => names.damaged.push(why.clone()),
                Some(RecordFault::Unchecked(name)) => names.unchecked.push(name.clone()),
                None => (),
            }
            names.reserve(record.reserved.clone());
        }
        Ok(names)
    }

    /// Reads History once for this run. A damaged record is named in
    /// `damaged` and the run goes on; History that cannot be reached (a
    /// folder or a record that did not answer) refuses, as the names could
    /// be read a moment later.
    pub fn read(journal_dir: &Path) -> Result<Self, String> {
        let listed = super::run_cache::journals(journal_dir);
        if listed.1.is_empty() {
            return Ok(Self::from_journals(&listed.0));
        }
        // Something is wrong with a record: read once more, by kind.
        let (files, problems) = crate::dat::rename_apply::journal::journal_files(journal_dir);
        let records: Vec<_> = files.iter().map(|path| RecordNames::read(path)).collect();
        Self::from_records(records.iter(), &problems)
    }

    /// As [`read`](Self::read), for Organise and folder moves, which refuse
    /// while any History record cannot be read.
    pub fn read_whole(journal_dir: &Path) -> Result<Self, String> {
        Self::read(journal_dir)?.whole()
    }

    fn whole(self) -> Result<Self, String> {
        match self.damaged_notice() {
            Some(notice) => Err(format!("{notice} Nothing was moved.")),
            None => Ok(self),
        }
    }

    /// Why `from` may not take the name `to`, if it is one an unfinished
    /// Undo needs and `from` is not that very file where the rename left it.
    pub fn conflict(&self, from: &Path, to: &Path) -> Option<String> {
        let own = fold_case(from);
        self.by_name
            .get(&fold_case(to))?
            .iter()
            .find(|r| fold_case(&r.now) != own && old_name_still_free(&r.old))
            .map(|r| {
                format!(
                    "{} is the old name of a file that an earlier Undo could not put back yet (History: {}). Choose another name, or finish that Undo first in History.",
                    file_name_of(&r.old),
                    r.history
                )
            })
    }

    /// Why a whole folder may not move from `source` to `destination`: a file
    /// an unfinished Undo still needs is inside one of them (it would be
    /// carried off, or its old name taken).
    pub fn conflict_in_folders(&self, source: &Path, destination: &Path) -> Option<String> {
        let (source, destination) = (fold_case(source), fold_case(destination));
        let inside = |path: &Path, folder: &str| {
            let path = fold_case(path);
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        self.by_name.values().flatten().find_map(|r| {
            (inside(&r.now, &source)
                || inside(&r.old, &source)
                || inside(&r.old, &destination))
                .then_some(r)
                .filter(|r| old_name_still_free(&r.old))
                .map(|r| {
                    format!(
                        "{} belongs to an earlier Undo that could not finish yet (History: {}), so this folder does not move. Finish that Undo first in History.",
                        file_name_of(&r.old),
                        r.history
                    )
                })
        })
    }

    /// One sentence for the whole run when a History record is damaged.
    pub fn damaged_notice(&self) -> Option<String> {
        let named = |records: &[String]| {
            let first = records.first()?;
            Some(match records.len() {
                1 => first.clone(),
                n => format!("{first} and {} more", n - 1),
            })
        };
        let damaged = named(&self.damaged).map(|which| {
            format!(
                "A History record could not be read ({which}). If it is an Undo that did not finish, a name it needs is not protected in this run. Open History to see it."
            )
        });
        let unchecked = named(&self.unchecked).map(|which| {
            format!(
                "A History record names a folder that is somewhere else now ({which}). Names its Undo needs are protected only at the place it names. Open History to see it."
            )
        });
        match (damaged, unchecked) {
            (Some(damaged), Some(unchecked)) => Some(format!("{damaged} {unchecked}")),
            (damaged, unchecked) => damaged.or(unchecked),
        }
    }
}

/// When a file or folder last changed, and its size.
type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp_of(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// [`ReservedNames`] for a run that writes: History is looked at again when
/// its folder changed (an Undo may start meanwhile), and then only the
/// records that changed are read. The run's own record is left out: it
/// changes with every step and reserves nothing for itself.
#[derive(Debug)]
pub struct ReservedWatch {
    dir: PathBuf,
    own: Option<PathBuf>,
    whole: bool,
    folder: Option<Stamp>,
    records: std::collections::BTreeMap<PathBuf, (Stamp, RecordNames)>,
    names: Result<ReservedNames, String>,
}

impl ReservedWatch {
    /// `whole`: any record with a problem refuses, as
    /// [`ReservedNames::read_whole`].
    pub fn open(journal_dir: &Path, own_id: &str, whole: bool) -> Result<Self, String> {
        let mut watch = Self {
            dir: journal_dir.to_path_buf(),
            own: crate::dat::rename_apply::journal_path(journal_dir, own_id),
            whole,
            folder: None,
            records: std::collections::BTreeMap::new(),
            names: Ok(ReservedNames::default()),
        };
        watch.current()?;
        Ok(watch)
    }

    /// The names reserved now.
    pub fn current(&mut self) -> Result<&ReservedNames, String> {
        // Taken before reading: a change during it is seen next time.
        let folder = stamp_of(&self.dir);
        if self.names.is_err() || self.folder != Some(folder) {
            let (files, problems) = crate::dat::rename_apply::journal::journal_files(&self.dir);
            let mut before = std::mem::take(&mut self.records);
            for path in files {
                if self.own.as_ref() == Some(&path) {
                    continue;
                }
                let stamp = stamp_of(&path);
                let known = before.remove(&path).filter(|(was, names)| {
                    stamp.is_some()
                        && *was == stamp
                        && !matches!(names.fault, Some(RecordFault::Unread(_)))
                });
                let names = known.map_or_else(|| RecordNames::read(&path), |(_, names)| names);
                self.records.insert(path, (stamp, names));
            }
            let records = self.records.values().map(|(_, names)| names);
            let names = ReservedNames::from_records(records, &problems);
            self.names = if self.whole {
                names.and_then(ReservedNames::whole)
            } else {
                names
            };
            self.folder = Some(folder);
        }
        self.names.as_ref().map_err(Clone::clone)
    }
}

/// The paths of what is unfinished in `transaction`, or `None` when it is
/// finished. Interrupted (an entry renaming or being put back, or a state
/// recovery must settle), or sheets not rewritten: every path of it. After
/// an Undo that did not finish, judged per game: a game whose files are not
/// all in one place (a failed Undo leaves its file under the new name) is
/// unfinished, with its own paths only; a game wholly back or wholly still
/// renamed is finished, so it can be renamed again by hand.
pub fn unfinished_rename_paths(transaction: &RenameTransaction) -> Option<Vec<PathBuf>> {
    use crate::dat::rename_apply::model::{EntryState, TransactionState};
    let every = || {
        Some(
            transaction
                .entries
                .iter()
                .flat_map(|entry| [entry.source_path.clone(), entry.destination_path.clone()])
                .collect::<Vec<_>>(),
        )
    };
    if transaction.state != TransactionState::RollbackFailed && transaction.state.needs_recovery() {
        return every();
    }
    let in_flight = |entry: &&crate::dat::rename_apply::model::TransactionEntry| {
        matches!(entry.state, EntryState::Applying | EntryState::RollingBack)
    };
    if transaction
        .entries
        .iter()
        .filter(in_flight)
        .any(|entry| !entry.unknown.contains_key(SAVE_ENTRY_KEY))
    {
        return every();
    }
    // Only saves are still in flight (held with their games after an Undo):
    // only those games are unfinished; games that are back can be renamed
    // again.
    if transaction.entries.iter().any(|entry| in_flight(&entry)) {
        let groups = crate::dat::rename_apply::rollback::undo_groups(transaction);
        let held: std::collections::BTreeSet<&String> = transaction
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| in_flight(entry))
            .filter_map(|(index, _)| groups.get(index)?.as_ref())
            .collect();
        let paths: Vec<PathBuf> = transaction
            .entries
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                groups
                    .get(*index)
                    .and_then(Option::as_ref)
                    .is_none_or(|lead| held.contains(lead))
            })
            .flat_map(|(_, entry)| [entry.source_path.clone(), entry.destination_path.clone()])
            .collect();
        return Some(paths);
    }
    // Renamed, but a disc sheet still has the old text: the rename was cut
    // short before the sheets were rewritten (Undo puts everything back).
    let sheet_pending = transaction.entries.iter().any(|entry| {
        entry.state == EntryState::Applied
            && entry
                .unknown
                .get(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)
                .is_some_and(|recorded| {
                    crate::dat::rename_apply::sheet_text::rewrite_pending(
                        &entry.destination_path,
                        recorded,
                    )
                })
    });
    if sheet_pending {
        return every();
    }
    // A game split: some of its files still under the new name (renamed, or
    // an Undo that failed for them) and others not.
    let at_new =
        |state: EntryState| matches!(state, EntryState::Applied | EntryState::RollbackFailed);
    let groups = GameGroups::new(&transaction.entries);
    let mut paths = Vec::new();
    for entry in transaction
        .entries
        .iter()
        .filter(|entry| !entry.unknown.contains_key(SAVE_ENTRY_KEY))
    {
        let group = groups.of(entry);
        let new = group.iter().filter(|member| at_new(member.state)).count();
        if new > 0 && new < group.len() {
            for member in group {
                paths.push(member.source_path.clone());
                paths.push(member.destination_path.clone());
            }
        }
    }
    (!paths.is_empty()).then_some(paths)
}

/// Where the person's way out of a lock is (ORACLE review B1, 2026-12-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WayOut {
    /// The interrupted-rename card at the top of Rename Games, "Undo it".
    Card,
    /// History, "Try Undo again" on that record (an Undo that failed).
    HistoryTryAgain,
    /// Organise Library, which lists an interrupted move with its Undo.
    Organise,
    /// History, on a record that is not a rename (Organise is a rename too),
    /// or one only its own page can finish (a MAME rebuild finalising).
    History,
}

/// Whether `transaction` changed nothing on disk and has nothing in flight:
/// every item still Planned, already put back, or refused by the check just
/// before its move (`ApplyFailed` carrying the executor's NOTHING_MOVED mark,
/// as the loser of two renames of one game at once is). Decided from the
/// record's items alone, never from the disk. Any item Applied, Applying,
/// RollingBack, RollbackFailed or Skipped, or an `ApplyFailed` without the mark
/// (older records, a failure after a move began), keeps the record locking.
/// Such a record never locks a game (nothing of it is out of place); the card
/// can still close it.
pub fn moved_nothing(transaction: &RenameTransaction) -> bool {
    use crate::dat::rename_apply::model::{EntryState, NOTHING_MOVED_KEY};
    transaction.entries.iter().all(|entry| match entry.state {
        EntryState::Planned | EntryState::RolledBack => true,
        EntryState::ApplyFailed => {
            entry
                .unknown
                .get(NOTHING_MOVED_KEY)
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        }
        _ => false,
    })
}

/// A rename in place (a bulk rename group, or every file keeping its
/// folder), as opposed to an Organise move into other folders. The card of
/// Rename Games shows exactly these; Organise Library lists the moves.
pub fn is_rename_in_place(transaction: &RenameTransaction) -> bool {
    super::is_organisation_transaction(transaction)
        && (super::bulk_request::request_id_of(transaction).is_some()
            || transaction
                .entries
                .iter()
                .all(|entry| entry.source_path.parent() == entry.destination_path.parent()))
}

/// THE one decision (ORACLE review B1): which paths `transaction` locks and
/// where the person's way out is. The refusal and the card both read it, so
/// a locked game always has a named, reachable button.
pub fn rename_lock(transaction: &RenameTransaction) -> Option<(Vec<PathBuf>, WayOut)> {
    use crate::dat::rename_apply::model::TransactionState;
    if moved_nothing(transaction) {
        return None;
    }
    let paths = unfinished_rename_paths(transaction)?;
    let way = if transaction.state == TransactionState::RollbackFailed {
        WayOut::HistoryTryAgain
    } else if transaction.state == TransactionState::Finalising {
        // Only a MAME rebuild finalises; its own page completes or cancels it.
        WayOut::History
    } else if is_rename_in_place(transaction) {
        WayOut::Card
    } else if super::is_organisation_transaction(transaction) {
        // A move into other folders: the Organise page lists it with its Undo.
        WayOut::Organise
    } else {
        WayOut::History
    };
    Some((paths, way))
}

/// For an Apply of several parts: while the answer lives, a folder that has
/// not changed since it was listed is not listed again, nor a settled History
/// record read again. Every part still asks each folder whether it changed.
pub use super::run_cache::{KeptFolders, keep_operation_folders};

/// The files an unfinished record of History still holds ([`rename_lock`]).
#[derive(Debug, Clone)]
pub(super) struct HeldByRecord {
    history: String,
    paths: std::collections::HashSet<PathBuf>,
    way: WayOut,
}

/// What one History record holds back; nothing for one that is settled.
#[derive(Debug, Clone, Default)]
pub(super) struct RecordHolds {
    lock: Option<HeldByRecord>,
    reserved: Vec<Reserved>,
    /// A disc sheet of this record is read to tell whether it is finished, so
    /// the record's own file alone does not say.
    reads_a_sheet: bool,
}

impl RecordHolds {
    pub(super) fn of(transaction: &RenameTransaction) -> Self {
        Self {
            lock: rename_lock(transaction).map(|(paths, way)| HeldByRecord {
                history: transaction.transaction_id.clone(),
                paths: paths.into_iter().collect(),
                way,
            }),
            reserved: reserved_in(transaction),
            reads_a_sheet: transaction.entries.iter().any(|entry| {
                (entry.unknown)
                    .contains_key(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)
            }),
        }
    }

    /// Nothing held back, and only a change of the record could alter that.
    pub(super) fn is_settled(&self) -> bool {
        self.lock.is_none() && self.reserved.is_empty() && !self.reads_a_sheet
    }
}

/// What all of History holds back, in the order of its records.
#[derive(Debug, Clone, Default)]
pub(super) struct HistoryHolds {
    locks: Vec<HeldByRecord>,
    reserved: ReservedNames,
    problems: Vec<String>,
}

impl HistoryHolds {
    pub(super) fn of(records: Vec<RecordHolds>, problems: Vec<String>) -> Self {
        let mut all = Self {
            problems,
            ..Self::default()
        };
        for record in records {
            all.locks.extend(record.lock);
            all.reserved.reserve(record.reserved);
        }
        all
    }
}

/// Refuses while an earlier rename of this game (or of one of its saves)
/// is unfinished: renaming again on top of it could split the game from its
/// saves for good. The message names the History entry whose Undo fixes it.
/// Read-only. Blue also runs it for the preview, so this shows before
/// anything is confirmed.
pub fn refuse_if_unfinished_rename(
    preview: &GameRenamePreview,
    journal_dir: &Path,
) -> Result<(), String> {
    let mut paths = vec![preview.source.as_path(), preview.destination.as_path()];
    for save in &preview.saves {
        paths.push(&save.source);
        paths.push(&save.destination);
    }
    // What History holds back, worked out once for all games of a check.
    let history = super::run_cache::history_holds(journal_dir);
    // Only the game that is unfinished refuses, not every game of its batch.
    if let Some(held) =
        (history.locks.iter()).find(|held| paths.iter().any(|path| held.paths.contains(*path)))
    {
        // Sent to where the button really is (rename_lock decides both).
        let way = match held.way {
            WayOut::HistoryTryAgain => "Open History and press Try Undo again on it",
            WayOut::Card => "Press Undo on the card at the top of Rename Games",
            WayOut::History => "Open History: that record says how to finish it",
            WayOut::Organise => "Open Organise Library and press Undo on the interrupted move",
        };
        return Err(format!(
            "An earlier rename of this game did not finish (History: {}). {way}: the game and its saves get their old names back. Nothing was changed.",
            held.history
        ));
    }
    // A name an unfinished Undo still needs is never taken by another file;
    // a file going back to its own old name is that Undo's own wish.
    let mut moves = vec![(preview.source.as_path(), preview.destination.as_path())];
    for save in &preview.saves {
        moves.push((save.source.as_path(), save.destination.as_path()));
    }
    for (from, to) in moves {
        if let Some(why) = history.reserved.conflict(from, to) {
            return Err(format!("{why} Nothing was changed."));
        }
    }
    if let Some(problem) = history.problems.first() {
        return Err(format!(
            "History could not be read completely ({problem}), so an unfinished rename of this game cannot be ruled out. Nothing was changed."
        ));
    }
    Ok(())
}

/// Apply of a preview with saves whose owner cannot be told, before the
/// person chose what happens to them.
pub const UNCERTAIN_SAVES_UNCHOSEN: &str = "Choose what happens to the save EmuWiz cannot match to this game first: keep it where it is, or rename it with the game. Nothing was changed.";

const RETROARCH_RUNNING: &str = "RetroArch is running, so this game's saves cannot be renamed safely (it could write a save under the old name). Close RetroArch, then preview again. Nothing was changed.";

/// Every RetroArch save or state for `source`: beside the game or one folder
/// below it (sorted by core), or anything named after the game in a
/// configured save folder and its by-core / by-folder subfolders. Sorted.
/// A folder that cannot be checked refuses rather than being skipped.
pub(crate) fn find_retroarch_saves(
    source: &Path,
    locations: &RetroArchSaveLocations,
) -> Result<Vec<PathBuf>, String> {
    super::run_cache::with_save_index(|index| find_retroarch_saves_with(source, locations, index))
}

/// The [`FilesByName`] files of a game: its cheats and the like.
pub(crate) fn files_by_name(source: &Path, locations: &RetroArchSaveLocations) -> Vec<PathBuf> {
    locations
        .by_name
        .iter()
        .filter_map(|place| place.of(source))
        .collect()
}

/// [`find_retroarch_saves`] for a move (and its Undo): a refusal says
/// "Nothing was moved".
pub(crate) fn find_retroarch_saves_for_move(
    source: &Path,
    locations: &RetroArchSaveLocations,
) -> Result<Vec<PathBuf>, String> {
    super::run_cache::with_save_index(|index| {
        find_saves_refusing_as(source, locations, index, AwayFor::Move)
    })
}

/// [`find_retroarch_saves`] reading folders through `index`, so a bulk check
/// lists each shared folder once instead of once per game. The index belongs
/// to one check: build a new one for every preview and every Apply.
pub(crate) fn find_retroarch_saves_with(
    source: &Path,
    locations: &RetroArchSaveLocations,
    index: &mut SaveSearchIndex,
) -> Result<Vec<PathBuf>, String> {
    find_saves_refusing_as(source, locations, index, AwayFor::Rename)
}

/// The search; `what` words a refusal for a folder that is away.
fn find_saves_refusing_as(
    source: &Path,
    locations: &RetroArchSaveLocations,
    index: &mut SaveSearchIndex,
    what: AwayFor,
) -> Result<Vec<PathBuf>, String> {
    if !locations.unavailable.is_empty() {
        return Err(save_drive_away_refusal(&locations.unavailable, what));
    }
    if let Some(folder) = locations.uncheckable.first() {
        return Err(format!(
            "RetroArch's save setting {folder} could not be checked, so saves for this game cannot be ruled out. Nothing was changed."
        ));
    }
    let Some(stem) = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
    else {
        return Ok(Vec::new());
    };
    // A sub-folder that is a mount boundary (a mounted archive, for example)
    // is never searched below its top level: see `refuse_if_mount_is_relevant`.
    let mut saves = Vec::new();
    if let Some(game_folder) = source.parent() {
        saves.extend(index.saves_named_after(game_folder, &stem, source, false)?);
        let children = index.subdirectories(game_folder)?;
        for child in &children.plain {
            saves.extend(index.saves_named_after(child, &stem, source, false)?);
        }
        for mount in &children.mounts {
            index.refuse_if_mount_is_relevant(mount, &stem, source, false, false)?;
        }
    }
    for root in &locations.directories {
        // Discovery saw this folder; gone now means its drive went away
        // between the look and the rename, never "no saves there".
        if index.listing(root)?.is_none() {
            return Err(save_drive_away_refusal(
                &[UnavailableSaveFolder {
                    folder: root.clone(),
                    setting: "RetroArch's settings".into(),
                    no_answer: false,
                    kind: FolderKind::Saves,
                }],
                what,
            ));
        }
        saves.extend(index.saves_named_after(root, &stem, source, true)?);
        let children = index.subdirectories(root)?;
        for child in &children.plain {
            saves.extend(index.saves_named_after(child, &stem, source, true)?);
            let grandchildren = index.subdirectories(child)?;
            for grandchild in &grandchildren.plain {
                saves.extend(index.saves_named_after(grandchild, &stem, source, true)?);
            }
            for mount in &grandchildren.mounts {
                index.refuse_if_mount_is_relevant(mount, &stem, source, true, false)?;
            }
        }
        for mount in &children.mounts {
            index.refuse_if_mount_is_relevant(mount, &stem, source, true, true)?;
        }
    }
    saves.sort();
    saves.dedup();
    Ok(saves)
}

/// Where each found save goes: `<old stem>.<rest>` becomes `<new stem>.<rest>`
/// in the same folder. Refuses (nothing guessed) when RetroArch is running,
/// when another library game could own a save under the old or the new name
/// (the same name, or `Gradius Vol.2` beside `Gradius Vol`), when a save's
/// name could be another game's, when a save is not a plain file or is itself
/// a library file, or when a new save name is already taken. A longer name
/// that only starts the same way (`Super Mario Bros. 3` beside
/// `Super Mario Bros`) is a different game and does not refuse.
pub(crate) fn plan_save_renames(
    database: &crate::Database,
    source: &Path,
    new_file_name: &str,
    found: &[PathBuf],
    retroarch_running: bool,
) -> Result<Vec<SaveRename>, String> {
    plan_save_renames_sorting(
        database,
        source,
        new_file_name,
        found,
        retroarch_running,
        false,
    )
    .map(|(renames, _)| renames)
    .map_err(String::from)
}

/// [`plan_save_renames`]; with `ask`, a save whose owner cannot be told is
/// listed as an [`UncertainSave`] for the person to decide instead of
/// refusing the rename. Everything else refuses exactly as before.
fn plan_save_renames_sorting(
    database: &crate::Database,
    source: &Path,
    new_file_name: &str,
    found: &[PathBuf],
    retroarch_running: bool,
    ask: bool,
) -> Result<(Vec<SaveRename>, Vec<UncertainSave>), Refusal> {
    if found.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    if retroarch_running {
        return Err(RETROARCH_RUNNING.into());
    }
    let old_stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let new_stem = Path::new(new_file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .ok_or("The new name has no file name.")?;
    let old_others = other_library_stems(database, source, &old_stem)?;
    // The new name must not be another game's either: its saves would then
    // share RetroArch's save names, and either game could load or overwrite
    // the other's progress.
    let new_others = other_library_stems(database, source, &new_stem)?;
    let mut renames = Vec::new();
    let mut uncertain = Vec::new();
    for save in found {
        let metadata = std::fs::symlink_metadata(save).map_err(|error| unreadable(save, error))?;
        if !metadata.is_file() {
            return Err(format!(
                "{} is not a plain file, so it is not renamed. Rename refused. Nothing was changed.",
                save.display()
            ).into());
        }
        if database
            .find_archive_id_by_absolute_path(save)
            .map_err(|error| format!("could not read the library: {error}"))?
            .is_some()
        {
            return Err(format!(
                "{} is itself a library file, so it is not treated as a save. Rename refused. Nothing was changed.",
                save.display()
            ).into());
        }
        let rest = file_name_of(save)
            .strip_prefix(&format!("{old_stem}."))
            .map(str::to_owned)
            .ok_or_else(|| format!("{} is not named after the game.", save.display()))?;
        // A save named for this game that another library game's saves
        // could also be called: whose it is cannot be told.
        // Only a recognised RetroArch save name is this game's. Anything else
        // named after it in a save folder (`Zelda.zip`, or `Zelda.Quest.srm`,
        // which may be a game called `Zelda.Quest`) is not proof of a save,
        // so nothing is guessed.
        let doubt = if let Some(other) =
            claimed_by_another_game(&old_others, &old_stem, &file_name_of(save))
        {
            Some((
                format!(
                    "{} could be the save of {} as well, so RetroArch's saves for the two games cannot be told apart.",
                    save.display(),
                    other.display()
                ),
                format!("It could also be the save of {}.", file_name_of(other)),
            ))
        } else if !is_save_suffix(&rest.to_ascii_lowercase()) {
            Some((
                format!(
                    "{} could belong to another game, so this game's saves cannot be told apart.",
                    save.display()
                ),
                "Its name is not one RetroArch gives a save, so it may belong to another game."
                    .to_string(),
            ))
        } else {
            None
        };
        if let Some((refusal, _)) = &doubt
            && !ask
        {
            return Err(format!("{refusal} Rename refused. Nothing was changed.").into());
        }
        let destination = save.with_file_name(format!("{new_stem}.{rest}"));
        let shared_with =
            claimed_by_another_game(&new_others, &new_stem, &file_name_of(&destination));
        let rename = (|| {
            if let Some(other) = shared_with {
                return Err(format!(
                    "{} is a name {} {SAVE_NAME_SHARED}, so the renamed save would be shared with it. Rename refused. Nothing was changed.",
                    destination.display(),
                    other.display()
                ));
            }
            if std::fs::symlink_metadata(&destination).is_ok() {
                return Err(format!(
                    "{} already exists, so renaming the save {} would overwrite it. Rename refused. Nothing was changed.",
                    destination.display(),
                    save.display()
                ));
            }
            let identity = crate::dat::rename_apply::identity::capture_identity(save)
                .map_err(|error| unreadable(save, error))?;
            Ok(SaveRename {
                source: save.clone(),
                destination: destination.clone(),
                identity,
            })
        })();
        match doubt {
            Some((_, why)) => uncertain.push(UncertainSave {
                source: save.clone(),
                why,
                rename,
            }),
            None => renames.push(rename.map_err(|reason| Refusal {
                kind: shared_with.is_some().then_some(RefusalKind::SaveNameTaken),
                reason,
            })?),
        }
    }
    Ok((renames, uncertain))
}

/// What one rename transaction changed, counted in the person's terms.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenameCounts {
    /// Games (a multi-disc set is one game).
    pub games: usize,
    /// The other files of multi-disc sets (discs, tracks), beyond the set's top sheet.
    pub disc_files: usize,
    /// RetroArch saves and save states renamed with their games.
    pub saves: usize,
    /// Playlist or cue sheet texts rewritten.
    pub sheets: usize,
    /// Game folders renamed with their games.
    pub folders: usize,
    /// Saves made since the rename that its Undo brought back with the game
    /// (owner 2026-12-22): not counted in `saves`, which the rename took.
    pub carried_on_undo: usize,
}

impl RenameCounts {
    /// Files on disk renamed: every game file, disc file and save.
    pub fn files(&self) -> usize {
        self.games + self.disc_files + self.saves
    }
}

/// Counts what `transaction` set out to rename, moved or not.
pub fn rename_counts(transaction: &RenameTransaction) -> RenameCounts {
    counts_of(transaction.entries.iter())
}

/// Of [`rename_counts`], what the journal says really was renamed (and
/// perhaps put back since).
pub fn moved_counts(transaction: &RenameTransaction) -> RenameCounts {
    counts_of(transaction.entries.iter().filter(|entry| was_moved(entry)))
}

/// Whether the journal says this file got its new name at some time: it has
/// it, an Undo had to put it back, or the time of the move is recorded.
pub fn was_moved(entry: &crate::dat::rename_apply::model::TransactionEntry) -> bool {
    use crate::dat::rename_apply::model::EntryState;
    entry.applied_at_unix.is_some()
        || matches!(
            entry.state,
            EntryState::Applied
                | EntryState::RollingBack
                | EntryState::RolledBack
                | EntryState::RollbackFailed
        )
}

fn counts_of<'a>(
    entries: impl Iterator<Item = &'a crate::dat::rename_apply::model::TransactionEntry>,
) -> RenameCounts {
    use crate::database::organisation_paths::disc_set_of;
    let mut counts = RenameCounts::default();
    for entry in entries {
        if is_carried_on_undo(entry) {
            counts.carried_on_undo += 1;
            continue;
        }
        if entry.unknown.contains_key(SAVE_ENTRY_KEY) {
            counts.saves += 1;
        } else if disc_set_of(entry)
            .is_some_and(|lead| Path::new(&lead) != entry.source_path.as_path())
        {
            counts.disc_files += 1;
        } else {
            counts.games += 1;
        }
        if entry
            .unknown
            .contains_key(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)
        {
            counts.sheets += 1;
        }
        if entry
            .unknown
            .contains_key(crate::dat::rename_apply::model::RECREATE_SOURCE_DIR_KEY)
        {
            counts.folders += 1;
        }
    }
    counts
}

/// The members of a disc set whose saves are looked for: every sheet, and
/// every disc image (a .chd named by a playlist) whose name is not already
/// carried by a sheet. A track file shares its cue sheet's name, so the sheet
/// stands for both.
fn save_owner_members<'a>(source: &Path, members: &'a [(PathBuf, PathBuf)]) -> Vec<&'a PathBuf> {
    let stem_of = |path: &Path| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
    claimed.insert(stem_of(source));
    for (old, _) in members {
        if super::disc_sets::sheet_kind(old).is_some() {
            claimed.insert(stem_of(old));
        }
    }
    members
        .iter()
        .map(|(old, _)| old)
        .filter(|old| super::disc_sets::sheet_kind(old).is_some() || claimed.insert(stem_of(old)))
        .collect()
}

/// Whether `playlist` names at least one disc that is a library game.
fn playlist_has_library_disc(database: &crate::Database, playlist: &Path) -> bool {
    use super::disc_sets::{SheetKind, is_plain_reference, read_references, sheet_kind};
    let (Some(SheetKind::Playlist), Some(folder)) = (sheet_kind(playlist), playlist.parent())
    else {
        return false;
    };
    read_references(playlist, SheetKind::Playlist)
        .unwrap_or_default()
        .iter()
        .filter(|reference| is_plain_reference(reference))
        .any(|reference| {
            database
                .find_archive_id_by_absolute_path(&folder.join(reference))
                .ok()
                .flatten()
                .is_some()
        })
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The journal entry renaming one save with its game. It has no library row
/// and no catalogue binding: the executor renames the file (no-clobber,
/// identity re-checked) and Undo renames it back.
pub(crate) fn save_entry(
    game: &Path,
    save: &SaveRename,
) -> crate::dat::rename_apply::model::TransactionEntry {
    use crate::dat::rename_apply::model::{EntryState, TransactionEntry, TransactionOperation};
    TransactionEntry {
        source_path: save.source.clone(),
        destination_path: save.destination.clone(),
        original_basename: file_name_of(&save.source),
        proposed_basename: file_name_of(&save.destination),
        identity: save.identity.clone(),
        operation: TransactionOperation::RenameMove,
        preflight_passed: false,
        preflight_failures: Vec::new(),
        state: EntryState::Planned,
        failure_reason: None,
        applied_at_unix: None,
        rolled_back_at_unix: None,
        unknown: std::collections::BTreeMap::from([(
            crate::database::organisation_paths::SAVE_KEY.to_string(),
            serde_json::json!({"game": game.to_string_lossy()}),
        )]),
    }
}

fn unreadable(folder: &Path, error: impl std::fmt::Display) -> String {
    format!(
        "{} could not be read ({error}), so saves for this game cannot be ruled out. Nothing was changed.",
        folder.display()
    )
}

/// Counts of the real folder reads a [`SaveSearchIndex`] made.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SaveSearchStats {
    /// `read_dir` calls: one per distinct folder, however many games ask.
    pub folder_reads: u64,
    /// Directory entries read from disk across those folders.
    pub entries_read: u64,
    /// Entries compared while answering games (binary search keeps this
    /// close to the number of matches, not the folder size).
    pub entries_compared: u64,
    /// Distinct mount boundaries met (each listed at its top level only).
    pub mounts_seen: u64,
    /// Links followed to see whether they lead to a folder.
    pub links_followed: u64,
}

/// A folder's real sub-folders, split at mount boundaries.
#[derive(Debug, Clone, Default)]
pub(crate) struct Subfolders {
    pub(crate) plain: Vec<PathBuf>,
    /// On another filesystem than the folder, or a mount point: listed at
    /// their top level only, never searched below it.
    pub(crate) mounts: Vec<PathBuf>,
}

/// One folder as read once: its entries sorted by name, plus each entry's
/// kind as `read_dir` reported it (or the error reading that entry).
pub(super) struct FolderEntries {
    names: Vec<(String, PathBuf)>,
    kinds: Vec<(PathBuf, Result<std::fs::FileType, String>)>,
}

impl FolderEntries {
    pub(super) fn file_names(&self) -> impl Iterator<Item = String> + '_ {
        self.names.iter().map(|(name, _)| name.clone())
    }
}

/// A folder as listed; `Ok(None)` when it does not exist.
type ListedFolder = Result<Option<std::rc::Rc<FolderEntries>>, String>;

/// Read-only cache of the folders a save search lists. Every folder is read
/// at most once per index, and so is its sub-folder check; an error is kept
/// and returned to every game that asks, exactly as if each had read it. It
/// holds no state between checks: a preview and an Apply each build their own.
#[derive(Default)]
pub struct SaveSearchIndex {
    listings: std::collections::HashMap<PathBuf, ListedFolder>,
    subfolders: std::collections::HashMap<PathBuf, Result<Subfolders, String>>,
    /// Mount points from `/proc/self/mountinfo`, read once when first needed
    /// (catches bind mounts that share the parent's device number).
    mount_points: Option<Result<std::collections::HashSet<PathBuf>, String>>,
    /// Links the library knows as files, for a run that only proposes names:
    /// they are not followed to rule out a linked folder.
    linked_files: std::collections::HashSet<PathBuf>,
    pub stats: SaveSearchStats,
}

impl SaveSearchIndex {
    /// An index that takes these as the system's mount points instead of
    /// reading `/proc/self/mountinfo` (tests cannot mount without root).
    #[cfg(test)]
    pub(crate) fn with_mount_points(points: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            mount_points: Some(Ok(points.into_iter().collect())),
            ..Self::default()
        }
    }

    /// The links in `folder` not judged yet; none once its sub-folders are
    /// known.
    pub(crate) fn links_to_judge(&mut self, folder: &Path) -> Vec<PathBuf> {
        if self.subfolders.contains_key(folder) {
            return Vec::new();
        }
        let Ok(Some(listing)) = self.listing(folder) else {
            return Vec::new();
        };
        (listing.kinds.iter())
            .filter(|(_, kind)| kind.as_ref().is_ok_and(|kind| kind.is_symlink()))
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub(crate) fn take_as_files(&mut self, files: std::collections::HashSet<PathBuf>) {
        self.linked_files.extend(files);
    }

    fn mount_points(&mut self) -> Result<&std::collections::HashSet<PathBuf>, String> {
        let loaded = self.mount_points.get_or_insert_with(read_mount_points);
        loaded.as_ref().map_err(Clone::clone)
    }

    /// A mount sub-folder, met where saves may be: it is listed at its top
    /// level (one read per check, shared by every game), never below it.
    /// - nothing there named after this game: unrelated, skipped;
    /// - a save named after this game: refused (it cannot move with the game);
    /// - unreadable: refused (it cannot be ruled out);
    /// - `searched_deeper` (the search would also look one level inside it)
    ///   and it holds folders: refused, as relevance cannot be shown without
    ///   entering the mount.
    fn refuse_if_mount_is_relevant(
        &mut self,
        mount: &Path,
        stem: &str,
        source: &Path,
        any_suffix: bool,
        searched_deeper: bool,
    ) -> Result<(), String> {
        let found = self.saves_named_after(mount, stem, source, any_suffix)?;
        if !found.is_empty() {
            return Err(format!(
                "{} is a separate mounted filesystem (a mounted archive, for example) holding {} named after this game; it cannot be renamed with the game. Nothing was changed.",
                mount.display(),
                if found.len() == 1 {
                    "a save".to_string()
                } else {
                    format!("{} saves", found.len())
                }
            ));
        }
        if searched_deeper && let Some(listing) = self.listing(mount)? {
            for (path, kind) in &listing.kinds {
                if kind.clone()?.is_dir() {
                    return Err(format!(
                        "{} is a separate mounted filesystem inside RetroArch's save folder with folders of its own ({}); saves in them cannot be ruled out without searching the mount. Nothing was changed.",
                        mount.display(),
                        path.display()
                    ));
                }
            }
        }
        Ok(())
    }

    /// `Ok(None)`: the folder does not exist (no saves there).
    fn listing(&mut self, folder: &Path) -> Result<Option<&FolderEntries>, String> {
        if !self.listings.contains_key(folder) {
            let stats = &mut self.stats;
            let read = super::run_cache::folder_entries(folder, || Self::read(folder, stats));
            self.listings.insert(folder.to_path_buf(), read);
        }
        match &self.listings[folder] {
            Ok(listing) => Ok(listing.as_deref()),
            Err(error) => Err(error.clone()),
        }
    }

    /// The whole listing of `folder`; `None` when it is not there or could
    /// not be read to its end.
    pub(super) fn entries_of(&mut self, folder: &Path) -> Option<std::rc::Rc<FolderEntries>> {
        self.listing(folder).ok()??;
        self.listings.get(folder)?.as_ref().ok()?.clone()
    }

    fn read(folder: &Path, stats: &mut SaveSearchStats) -> Result<Option<FolderEntries>, String> {
        stats.folder_reads += 1;
        let entries = match std::fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unreadable(folder, error)),
        };
        let mut names = Vec::new();
        let mut kinds = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| unreadable(folder, error))?;
            stats.entries_read += 1;
            let path = entry.path();
            let kind = entry.file_type().map_err(|error| unreadable(&path, error));
            names.push((
                entry.file_name().to_string_lossy().into_owned(),
                path.clone(),
            ));
            kinds.push((path, kind));
        }
        names.sort();
        Ok(Some(FolderEntries { names, kinds }))
    }

    /// Real sub-folders of `folder`. A linked sub-folder, a sub-folder on
    /// another filesystem (a mounted archive, for example), an unreadable
    /// entry or more than [`MAX_SAVE_SUBFOLDERS`] refuses rather than being
    /// skipped or searched.
    fn subdirectories(&mut self, folder: &Path) -> Result<Subfolders, String> {
        if let Some(known) = self.subfolders.get(folder) {
            return known.clone();
        }
        let found = self.find_subdirectories(folder);
        self.subfolders.insert(folder.to_path_buf(), found.clone());
        found
    }

    fn find_subdirectories(&mut self, folder: &Path) -> Result<Subfolders, String> {
        self.listing(folder)?;
        let Some(Ok(Some(listing))) = self.listings.get(folder) else {
            return Ok(Subfolders::default());
        };
        let mut candidates = Vec::new();
        for (path, kind) in &listing.kinds {
            let kind = kind.clone()?;
            let follow = kind.is_symlink() && !self.linked_files.contains(path);
            self.stats.links_followed += u64::from(follow);
            if follow && path.is_dir() {
                return Err(format!(
                    "{} is a linked folder, so saves inside it cannot be ruled out. Nothing was changed.",
                    path.display()
                ));
            }
            if kind.is_dir() {
                candidates.push(path.clone());
                if candidates.len() > MAX_SAVE_SUBFOLDERS {
                    return Err(format!(
                        "{} holds too many folders to check for saves. Nothing was changed.",
                        folder.display()
                    ));
                }
            }
        }
        let mut found = Subfolders::default();
        if candidates.is_empty() {
            return Ok(found);
        }
        use std::os::unix::fs::MetadataExt;
        // The device of the folder as listed (followed: a configured save
        // folder may itself be a link to another disk).
        let device = std::fs::metadata(folder)
            .map_err(|error| unreadable(folder, error))?
            .dev();
        for path in candidates {
            let child =
                std::fs::symlink_metadata(&path).map_err(|error| unreadable(&path, error))?;
            let canonical =
                std::fs::canonicalize(&path).map_err(|error| unreadable(&path, error))?;
            let mount_point = self.mount_points()?.contains(&canonical);
            if child.dev() != device || mount_point {
                self.stats.mounts_seen += 1;
                found.mounts.push(path);
            } else {
                found.plain.push(path);
            }
        }
        Ok(found)
    }

    /// Entries in `folder` named `<stem>.` plus a save suffix (or, in a
    /// configured save folder, any suffix: nothing else lives there).
    fn saves_named_after(
        &mut self,
        folder: &Path,
        stem: &str,
        source: &Path,
        any_suffix: bool,
    ) -> Result<Vec<PathBuf>, String> {
        let prefix = format!("{stem}.");
        let mut compared = 0u64;
        let found = {
            let Some(listing) = self.listing(folder)? else {
                return Ok(Vec::new());
            };
            let start = listing
                .names
                .partition_point(|(name, _)| name.as_str() < prefix.as_str());
            let mut found = Vec::new();
            for (name, path) in &listing.names[start..] {
                compared += 1;
                let Some(rest) = name.strip_prefix(&prefix) else {
                    break; // sorted: no later name starts with the prefix
                };
                if path == source {
                    continue;
                }
                // "Super Mario Bros. 3.srm" starts with "Super Mario Bros." too, but
                // its remainder (" 3.srm") is not a plain extension: it is named
                // after another game and is left alone.
                if is_extension_chain(rest)
                    && (any_suffix || is_save_suffix(&rest.to_ascii_lowercase()))
                {
                    found.push(path.clone());
                }
            }
            found
        };
        self.stats.entries_compared += compared;
        Ok(found)
    }
}

/// Mount points of this process's mount namespace. Unreadable means mount
/// boundaries cannot be told apart, so every save check that needs it refuses.
fn read_mount_points() -> Result<std::collections::HashSet<PathBuf>, String> {
    let text = std::fs::read_to_string("/proc/self/mountinfo").map_err(|error| {
        format!("the system's mount list could not be read ({error}), so mounted folders cannot be recognised and saves cannot be ruled out. Nothing was changed.")
    })?;
    Ok(text
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(unescape_mount_field(field)))
        .collect())
}

/// `/proc/self/mountinfo` writes space, tab, newline and backslash as
/// three-digit octal escapes (`\040`).
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && (b'0'..=b'3').contains(&bytes[index + 1])
            && bytes[index + 2..index + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            // At most \377: always fits a byte.
            let value = (bytes[index + 1] - b'0') * 64
                + (bytes[index + 2] - b'0') * 8
                + (bytes[index + 3] - b'0');
            out.push(value);
            index += 4;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `srm`, `state1.png`, `1.mcr`: dot-separated parts of letters, digits,
/// `_` or `-`. A space or bracket means the file is named after a longer name.
fn is_extension_chain(rest: &str) -> bool {
    rest.split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// The stems of the other library files whose names start with `<stem>.`:
/// the only games whose RetroArch saves could share this game's names.
pub(crate) fn other_library_stems(
    database: &crate::Database,
    source: &Path,
    stem: &str,
) -> Result<Vec<(PathBuf, String)>, String> {
    Ok(super::run_cache::present_paths_named_after(database, stem)
        .map_err(|error| format!("could not read the library: {error}"))?
        .into_iter()
        .filter(|path| path != source)
        .filter_map(|path| {
            let other = path.file_stem()?.to_string_lossy().into_owned();
            Some((path, other))
        })
        .collect())
}

/// The other library game that could also own the save named `save_name`:
/// one with exactly this stem, or a longer one (`Gradius Vol.2` beside
/// `Gradius Vol`) whose own save names include it.
pub(crate) fn claimed_by_another_game<'a>(
    others: &'a [(PathBuf, String)],
    stem: &str,
    save_name: &str,
) -> Option<&'a Path> {
    others
        .iter()
        .find(|(_, other)| {
            other == stem
                || save_name
                    .strip_prefix(&format!("{other}."))
                    .is_some_and(is_extension_chain)
        })
        .map(|(path, _)| path.as_path())
}

fn is_save_suffix(rest: &str) -> bool {
    // `.1.mcr`: a numbered memory card.
    let rest = match rest.split_once('.') {
        Some((number, more))
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            more
        }
        _ => rest,
    };
    RETROARCH_SAVE_SUFFIXES
        .iter()
        .any(|suffix| match rest.strip_prefix(suffix) {
            Some("") => true,
            Some(more) => more.starts_with(|c: char| c.is_ascii_digit() || c == '.'),
            None => false,
        })
}

/// Arcade romsets must keep their set names: MAME and FBNeo find a game by
/// its zip name, so renaming one stops it launching.
pub(crate) fn refuse_arcade_set(
    database: &crate::Database,
    source: &Path,
    source_root: &Path,
    generation: u64,
) -> Result<(), String> {
    let folders = super::run_cache::source_folders(database)?;
    let resolution = live_resolution_for(database, source, generation);
    refuse_arcade_set_in(&folders, &resolution, source_root)
}

/// [`refuse_arcade_set`] with the library folders read and the game's live
/// platform identity resolved by the caller (a bulk check reads both once
/// per run instead of once per game).
pub(crate) fn refuse_arcade_set_in(
    folders: &[crate::SourceFolderRecord],
    resolution: &crate::platform::identity::PlatformIdentityResolution,
    source_root: &Path,
) -> Result<(), String> {
    let arcade_folder = folders
        .iter()
        .any(|folder| folder.path == source_root && folder.role == crate::SourceRole::ArcadeRomset);
    // Every arcade-machine system, by the game's system and not by where the
    // file sits: Arcade, Neo Geo cartridge sets and laserdisc arcade games.
    let arcade_platform = matches!(
        resolution,
        crate::platform::identity::PlatformIdentityResolution::Resolved { platform, .. }
            if crate::dat::rename_policy::system_keeps_file_names(Some(&platform[..]))
    );
    if arcade_folder || arcade_platform {
        return Err("Arcade games must keep their set name (MAME and FBNeo find them by it), so this one cannot be renamed. Nothing was changed.".into());
    }
    Ok(())
}

/// The enabled library source folder that holds `source` (longest match).
pub(crate) fn owning_source_root(
    database: &crate::Database,
    source: &Path,
) -> Result<PathBuf, String> {
    let folders = super::run_cache::source_folders(database)?;
    owning_source_root_in(&folders, source)
}

/// [`owning_source_root`] with the library folders already read.
pub(crate) fn owning_source_root_in(
    folders: &[crate::SourceFolderRecord],
    source: &Path,
) -> Result<PathBuf, String> {
    folders
        .iter()
        .map(|folder| &folder.path)
        .filter(|root| source.starts_with(root) && source != root.as_path())
        .max_by_key(|root| root.components().count())
        .cloned()
        .ok_or_else(|| "This game is not inside a library folder. Nothing was changed.".into())
}

/// A `.cue`/`.m3u`/`.m3u8`/`.gdi` in the game's folder, or in any folder
/// above it up to and including the library folder, whose text names it.
fn referencing_sidecar(source: &Path, source_root: &Path) -> Result<Option<PathBuf>, String> {
    referencing_sidecar_except(source, source_root, &|_| false)
}

/// [`referencing_sidecar`] skipping the sheets `ignore` accepts (a set's own),
/// so a sheet from outside the set is found even when one of its own sorts first.
fn referencing_sidecar_except(
    source: &Path,
    source_root: &Path,
    ignore: &dyn Fn(&Path) -> bool,
) -> Result<Option<PathBuf>, String> {
    let Some(name) = source.file_name() else {
        return Ok(None);
    };
    let name = name.to_string_lossy().to_lowercase();
    let mut folder = source.parent();
    while let Some(dir) = folder {
        if let Some(found) = sidecar_in(dir, source, &name, ignore)? {
            return Ok(Some(found));
        }
        if dir == source_root || !dir.starts_with(source_root) {
            break;
        }
        folder = dir.parent();
    }
    Ok(None)
}

fn sidecar_in(
    folder: &Path,
    source: &Path,
    name: &str,
    ignore: &dyn Fn(&Path) -> bool,
) -> Result<Option<PathBuf>, String> {
    Ok(super::run_cache::sidecars(folder)?
        .iter()
        .find(|(path, text)| path != source && !ignore(path) && text.contains(name))
        .map(|(path, _)| path.clone()))
}

/// Every `.cue`/`.m3u`/`.m3u8`/`.gdi` directly in `folder`, with its text in
/// lower case. Sidecars are small text files; one over 1 MiB is not a
/// sidecar and is left out. A sidecar that cannot be read refuses: it may
/// name the file. Shared by the one-game Rename and the bulk rename guard,
/// which reads each folder once.
pub(crate) fn folder_sidecars(folder: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    super::run_cache::sidecars(folder).map(|found| found.as_ref().clone())
}

/// [`folder_sidecars`] reading the folder now.
pub(super) fn read_folder_sidecars(folder: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|error| format!("could not read {}: {error}", folder.display()))?;
    sidecars_among(
        entries
            .flatten()
            .map(|entry| (entry.path(), entry.file_type().ok())),
    )
}

/// [`read_folder_sidecars`] from a folder already listed: each sheet's text is
/// still read now.
pub(super) fn sidecars_listed(listing: &FolderEntries) -> Result<Vec<(PathBuf, String)>, String> {
    sidecars_among(
        listing
            .kinds
            .iter()
            .map(|(path, kind)| (path.clone(), kind.as_ref().ok().copied())),
    )
}

fn sidecars_among(
    entries: impl Iterator<Item = (PathBuf, Option<std::fs::FileType>)>,
) -> Result<Vec<(PathBuf, String)>, String> {
    let mut found = Vec::new();
    for (path, kind) in entries {
        let referencing = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
            .is_some_and(|ext| REFERENCING_EXTENSIONS.contains(&ext.as_str()));
        if !referencing || !kind.is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.len() > 1 << 20) {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|error| {
            format!(
                "{} could not be read ({error}), so it may name this file. Nothing was changed.",
                path.display()
            )
        })?;
        found.push((path, String::from_utf8_lossy(&bytes).to_lowercase()));
    }
    Ok(found)
}

#[cfg(test)]
mod mount_list_tests {
    use super::{read_mount_points, unescape_mount_field};
    use std::path::Path;

    #[test]
    fn mountinfo_escapes_are_decoded() {
        assert_eq!(
            unescape_mount_field(r"/mnt/usb\040drive/a\134b"),
            r"/mnt/usb drive/a\b"
        );
        assert_eq!(
            unescape_mount_field(r"/x\0"),
            r"/x\0",
            "short escape left as is"
        );
        assert_eq!(
            unescape_mount_field(r"/x\777y"),
            r"/x\777y",
            "out of range left as is"
        );
    }

    #[test]
    fn the_real_mount_list_is_read_and_holds_the_root() {
        let points = read_mount_points().expect("/proc/self/mountinfo is readable");
        assert!(points.contains(Path::new("/")), "{points:?}");
    }
}

#[cfg(test)]
mod plain_words_tests {
    use super::*;
    use crate::dat::rename_apply::writer_gate::{HIDDEN_WRITER_RUNNING, OLDER_WRITER_RUNNING};

    /// A program EmuWiz could not look inside is never called an older EmuWiz,
    /// and the refusal's raw words (PID, program) stay as technical detail.
    #[test]
    fn a_hidden_program_is_not_called_an_older_emuwiz() {
        let refusal = format!(
            "{HIDDEN_WRITER_RUNNING} (PID 4242, \"python3\") and EmuWiz cannot look inside it. Close that EmuWiz window or terminal copy, then try again. Nothing was changed"
        );
        let cause = plain_cause(&refusal);
        assert!(
            cause.words.contains("looks like another EmuWiz"),
            "{}",
            cause.words
        );
        assert!(!cause.words.contains("older"), "{}", cause.words);
        assert!(!cause.words.contains("4242"), "no PID in the sentence");
        assert_eq!(cause.detail.as_deref(), Some(refusal.as_str()));
    }

    /// A line that follows an error is never folded away with the error's
    /// details: every summary comes first, every account of details last.
    #[test]
    fn a_following_line_stays_in_the_summary_and_details_go_last() {
        let error = format!(
            "Partly undone: 34 of 114 games are back. It stopped because a program that looks like another EmuWiz was running. 80 games still have their new names. Press Undo again to put them back.{DETAILS_MARK}Step 2 of 12: (PID 4242)"
        );
        let follow = format!(
            "Followed: 166 files. 24 files were left as they are (not changed).{DETAILS_MARK}a.lpl (not valid UTF-8); b.lpl (not valid UTF-8)."
        );
        let joined = summaries_first(&[error, follow]);
        let (summary, details) = joined.split_once(DETAILS_MARK).unwrap();
        assert!(summary.contains("were left as they are"), "{summary}");
        assert!(summary.contains("Press Undo again"), "{summary}");
        assert!(
            !summary.contains("PID 4242") && !summary.contains(".lpl"),
            "{summary}"
        );
        assert!(
            details.contains("PID 4242") && details.contains("a.lpl"),
            "{details}"
        );
        assert_eq!(summaries_first(&["One.", "Two."]), "One. Two.");
    }

    /// A step that stopped part way has said why already: its cause is taken
    /// once, not wrapped in its counts a second time.
    #[test]
    fn a_stopped_step_is_not_wrapped_in_its_own_counts_again() {
        let step = format!(
            "Partly undone: 3 files are back. It stopped because the library was busy. 2 files still have their new names.{DETAILS_MARK}raw text"
        );
        let cause = plain_cause(&step);
        assert_eq!(cause.words, "the library was busy");
        assert_eq!(cause.detail.as_deref(), Some("raw text"));
    }

    /// A refusal that names the other EmuWiz says what was found, not a guess
    /// at its version.
    #[test]
    fn a_named_emuwiz_is_said_without_guessing_its_version() {
        let refusal = format!(
            "{OLDER_WRITER_RUNNING}: /home/user/emuwiz (PID 7). It could rewrite Undo records while they are being saved"
        );
        let cause = plain_cause(&refusal);
        assert_eq!(
            cause.words,
            "another EmuWiz that could write to this library's folders stayed open"
        );
        assert_eq!(cause.detail.as_deref(), Some("/home/user/emuwiz (PID 7)"));
    }
}
