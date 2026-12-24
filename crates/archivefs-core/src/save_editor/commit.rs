//! Finding saves to edit, and getting an edited save back to disk.
//!
//! Two ways out, both reusing existing mechanisms:
//!
//! - **Replace** one RetroArch `.srm` file. The edited bytes are stored as a
//!   [`crate::save_snapshots`] snapshot and applied with the guarded
//!   single-file restore: proved-closed emulator, verified backup, journal
//!   before publication, atomic rename, read-back, and Undo.
//! - **Export** to a new file that must not exist yet.
//!
//! A shared memory card has no replace route here at all.

use super::template::{
    Template,
    store::{Listing, Remembered, SaveContext, Stored},
};
use super::{EditError, MAX_SAVE_BYTES, OpenError, SaveDocument, release};
use crate::memory_card_manager::{CardError, sha256_hex, write_new_file};
use crate::persistent_state_inventory::StateEmulator;
use crate::save_continuity::discover::{DiscoveryOptions, DiscoveryRoots, discover};
use crate::save_continuity::model::{AssociationStrength, SaveIdentity};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveRestoreApplyOptions,
    SaveRestoreError, SaveRestorePreflight, SaveRestoreReceipt, SaveRestoreRefusal, SaveSnapshot,
    SaveSnapshotRequest, SaveTargetBinding, build_single_file_restore_preflight, create_snapshot,
    default_single_file_restore_roots,
    history::restore_quiescence,
    list_single_file_restore_receipts,
    single_file_guard::{restore_single_file_guarded, undo_single_file_guarded},
    tree_restore::safety::QuiescenceProvider,
};
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum CommitError {
    Io(String),
    Open(OpenError),
    Edit(EditError),
    ExportOnly,
    /// The person has not accepted that this release was not tried.
    NotAccepted,
    NotARetroArchSave,
    ChangedOnDisk,
    /// The receipt belongs to another EmuWiz feature, or has no backup.
    NotAnEditorReceipt,
    Refused(SaveRestoreError),
    Export(CardError),
}

impl std::fmt::Display for CommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(why) => f.write_str(why),
            Self::Open(error) => error.fmt(f),
            Self::Edit(error) => error.fmt(f),
            Self::ExportOnly => f.write_str(
                "a memory card is shared with other games, so EmuWiz only exports an edited copy",
            ),
            Self::NotAccepted => f.write_str(
                "this edit was not fully tested, and replacing the save was not accepted",
            ),
            Self::NotARetroArchSave => f.write_str(
                "EmuWiz can only replace a .srm file in RetroArch's own save folder, because that \
                 is where it can prove the emulator is closed. Save an edited copy instead",
            ),
            Self::ChangedOnDisk => f.write_str(
                "the save changed on disk after you opened it. Open it again before editing",
            ),
            Self::NotAnEditorReceipt => f.write_str(
                "that restore was not made by the Save Editor. Undo it in Saves & States",
            ),
            Self::Refused(error) => error.fmt(f),
            Self::Export(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for CommitError {}

impl CommitError {
    /// Whether the live save may have been written before this error: a plain
    /// refusal happens first, anything later must be checked by reading it.
    pub fn may_have_changed_the_save(&self) -> bool {
        match self {
            Self::Refused(SaveRestoreError::Refused(reason)) => matches!(
                reason,
                SaveRestoreRefusal::RollbackFailed
                    | SaveRestoreRefusal::PostWriteVerificationFailed
            ),
            Self::Refused(_) => true,
            _ => false,
        }
    }
}

/// Marks this editor's snapshots, so its Undo never takes another feature's
/// receipt from the shared journal.
const SNAPSHOT_PREFIX: &str = "save-editor-";

pub fn is_editor_receipt(receipt: &SaveRestoreReceipt) -> bool {
    receipt.snapshot_id.starts_with(SNAPSHOT_PREFIX)
        && receipt.target_binding.game_identity.is_none()
        && !receipt.target_was_missing
        && receipt.pre_restore_target_sha256.is_some()
        && receipt.backup_snapshot_path.is_some()
}

/// Where edited saves are staged, backed up and journalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub staging: PathBuf,
    pub backups: PathBuf,
    pub receipts: PathBuf,
}

impl Dirs {
    pub fn live() -> crate::Result<Self> {
        let (backups, receipts) = default_single_file_restore_roots()?;
        Ok(Self {
            staging: crate::app_dirs::data_dir()?.join("save-editor-staging"),
            backups,
            receipts,
        })
    }
}

/// Where RetroArch keeps its saves on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Saves whose content one supported format, or a user template,
    /// recognises.
    pub saves: Vec<FoundSave>,
    /// Places that could not be read, so the list may be incomplete.
    pub incomplete: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundSave {
    pub path: PathBuf,
    /// `native` or `flatpak`.
    pub profile: String,
    pub game: String,
    pub platform: String,
    /// The user template (its store key) for this save: no built-in format
    /// recognises it, and exactly one template fits it and is bound to its
    /// game ([`game_key`]). Fitting by size alone never sets this.
    pub template: Option<String>,
    /// The save's game as the existing save identity names it, if it does.
    pub game_key: Option<String>,
    /// The one game file RetroArch's history gives this save.
    pub played: Option<PathBuf>,
    /// What save discovery knows about it, kept with a remembered template.
    pub context: SaveContext,
    /// Why a template remembered for it no longer applies, if one did.
    pub note: Option<String>,
}

/// The save's game, as the existing save identity names it: the product code
/// the game wrote into the save, else the one game file the emulator ties it
/// to. `None` when nothing but the file name suggests a game. This is what a
/// user template is bound to ([`super::template::Recognise::games`]).
pub fn game_key(identity: &SaveIdentity) -> Option<String> {
    match identity.strength {
        AssociationStrength::ContentProven => identity
            .product_code
            .as_deref()
            .filter(|code| !code.trim().is_empty())
            .map(|code| format!("product code {}", code.trim())),
        AssociationStrength::EmulatorConvention => {
            let content = identity.evidence.first()?.value.as_deref()?;
            let file = content.rsplit('/').next().unwrap_or(content);
            (!file.trim().is_empty()).then(|| format!("game file {}", file.trim()))
        }
        AssociationStrength::None | AssociationStrength::NameOnly => None,
    }
}

/// RetroArch saves the editor supports, found by the existing discovery.
pub fn find(roots: &DiscoveryRoots) -> Found {
    find_with(roots, &[])
}

/// Like [`find`], also listing saves that none of the built-in formats
/// recognises but one of the person's `templates` fits.
pub fn find_with(roots: &DiscoveryRoots, templates: &[Stored]) -> Found {
    find_in(roots, templates, &std::collections::BTreeMap::new())
}

/// Like [`find_with`] over a store's listing, also using the templates the
/// person remembered for single save files.
pub fn find_listed(roots: &DiscoveryRoots, listing: &Listing) -> Found {
    find_in(roots, &listing.templates, &listing.remembered)
}

fn find_in(
    roots: &DiscoveryRoots,
    templates: &[Stored],
    remembered: &std::collections::BTreeMap<PathBuf, Remembered>,
) -> Found {
    let mut found = Found::default();
    for profile in ["native", "flatpak"] {
        let report = match discover(
            roots,
            DiscoveryOptions {
                only: Some(("RetroArch", profile)),
                ..DiscoveryOptions::default()
            },
        ) {
            Ok(report) => report,
            Err(error) => {
                found.incomplete.push(error.to_string());
                continue;
            }
        };
        found.incomplete.extend(report.incomplete);
        for save in report.saves {
            if save.artifact_type != SaveArtifactType::Sram || save.size_bytes > MAX_SAVE_BYTES {
                continue;
            }
            let game_key = game_key(&save.identity);
            let context = SaveContext {
                emulator: save.emulator.clone(),
                profile: save.profile.clone(),
                system: save.platform.clone(),
                game: game_key.clone(),
                size: save.size_bytes,
            };
            let mut note = None;
            let (game, platform, template) = match read(&save.source_path) {
                Ok(opened) => {
                    let info = opened.document.info();
                    (info.game.to_string(), info.platform.to_string(), None)
                }
                Err(CommitError::Open(OpenError::Unsupported)) => {
                    let Ok(bytes) = read_bytes(&save.source_path) else {
                        continue;
                    };
                    let fitting: Vec<&Stored> = templates
                        .iter()
                        .filter(|stored| stored.template.fits(&bytes).is_ok())
                        .collect();
                    // Only a template bound to this save's game is offered
                    // for it; one that merely fits its size is not.
                    let bound: Vec<&Stored> = fitting
                        .iter()
                        .copied()
                        .filter(|stored| {
                            game_key
                                .as_deref()
                                .is_some_and(|key| stored.template.is_for(key))
                        })
                        .collect();
                    // A template remembered for exactly this file, while
                    // what is known about the file is unchanged and it still
                    // fits; otherwise the person is asked again, with why.
                    let kept = remembered.get(&save.source_path);
                    let mut lapsed = Vec::new();
                    let kept_fits = kept.and_then(|kept| {
                        lapsed = kept.context.differences(&context);
                        match templates.iter().find(|s| s.key == kept.template) {
                            None => lapsed.push("the remembered template is gone".into()),
                            Some(stored) if !fitting.iter().any(|s| s.key == stored.key) => {
                                lapsed.push(format!("“{}” no longer fits it", stored.template.name))
                            }
                            Some(_) => {}
                        }
                        let fits = fitting.iter().find(|s| s.key == kept.template);
                        fits.filter(|_| lapsed.is_empty())
                    });
                    if kept.is_some() && kept_fits.is_none() {
                        note = Some(format!(
                            "The template remembered for this save no longer matches it: {}.",
                            lapsed.join("; ")
                        ));
                    }
                    match (bound.as_slice(), fitting.len()) {
                        (_, 0) if kept.is_none() => continue,
                        ([], _) if kept_fits.is_some() => {
                            let only = kept_fits.expect("checked");
                            (
                                format!(
                                    "{} (user template remembered for this save, not verified)",
                                    template_title(&only.template)
                                ),
                                only.template.platform.clone(),
                                Some(only.key.clone()),
                            )
                        }
                        ([], fits) if kept.is_some() => (
                            format!(
                                "The template remembered for this save no longer matches it: \
                                 {fits} of yours fit its size, choose one"
                            ),
                            String::new(),
                            None,
                        ),
                        ([only], _) => (
                            format!("{} (user template)", template_title(&only.template)),
                            only.template.platform.clone(),
                            Some(only.key.clone()),
                        ),
                        ([], fits) => (
                            format!(
                                "Not linked to a template: {fits} of yours fit its size, choose one"
                            ),
                            String::new(),
                            None,
                        ),
                        (several, _) => (
                            format!("{} user templates are linked to this game", several.len()),
                            String::new(),
                            None,
                        ),
                    }
                }
                Err(_) => continue,
            };
            {
                let identity = &save.identity;
                let played = (identity.strength == AssociationStrength::EmulatorConvention)
                    .then(|| identity.evidence.first()?.value.as_deref())
                    .flatten()
                    // RetroArch names a file inside an archive `a.zip#b.rom`.
                    .map(|content| {
                        content
                            .split_once(".zip#")
                            .map_or(content.into(), |(zip, _)| format!("{zip}.zip"))
                    })
                    .map(PathBuf::from);
                found.saves.push(FoundSave {
                    context,
                    note,
                    game_key,
                    played,
                    path: save.source_path,
                    profile: save.profile,
                    game,
                    platform,
                    template,
                });
            }
        }
    }
    found.saves.sort_by(|a, b| a.path.cmp(&b.path));
    found.saves.dedup_by(|a, b| a.path == b.path);
    found
}

/// A save as read from disk, with the hash that later proves it is unchanged.
#[derive(Debug, Clone)]
pub struct Opened {
    pub path: PathBuf,
    pub sha256: String,
    pub document: SaveDocument,
}

/// Reads a regular file without following a link and recognises it.
pub fn read(path: &Path) -> Result<Opened, CommitError> {
    let bytes = read_bytes(path)?;
    let sha256 = sha256_hex(&bytes);
    let document = SaveDocument::open(bytes).map_err(CommitError::Open)?;
    Ok(Opened {
        path: path.to_path_buf(),
        sha256,
        document,
    })
}

/// What a user template is called in lists: the game it is for, if given.
fn template_title(template: &Template) -> &str {
    if template.game.trim().is_empty() {
        &template.name
    } else {
        &template.game
    }
}

/// Reads a save and opens it with a user template the person chose.
pub fn read_with_template(
    path: &Path,
    template: &Template,
    accepted: bool,
) -> Result<Opened, CommitError> {
    let bytes = read_bytes(path)?;
    let sha256 = sha256_hex(&bytes);
    let document =
        SaveDocument::open_with_template(bytes, template, accepted).map_err(CommitError::Open)?;
    Ok(Opened {
        path: path.to_path_buf(),
        sha256,
        document,
    })
}

/// Bounded read of a regular file, never through a symbolic link.
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, CommitError> {
    read_at_most(path, MAX_SAVE_BYTES)
}

fn read_at_most(path: &Path, most: u64) -> Result<Vec<u8>, CommitError> {
    let fail = |why: String| CommitError::Io(format!("{}: {why}", path.display()));
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| fail(error.to_string()))?;
    let metadata = file.metadata().map_err(|error| fail(error.to_string()))?;
    if !metadata.is_file() || metadata.len() > most {
        return Err(fail("it is not a save file of a supported size".into()));
    }
    let mut bytes = Vec::new();
    file.take(most + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| fail(error.to_string()))?;
    if bytes.len() as u64 > most {
        return Err(fail("it is larger than any supported save".into()));
    }
    Ok(bytes)
}

/// Opens a save and works out, as far as that can be done without asking,
/// which release of the game wrote it.
pub fn read_and_identify(
    path: &Path,
    found: &Found,
    database: Option<&Path>,
) -> Result<(Opened, Option<String>), CommitError> {
    let mut opened = read(path)?;
    let played = found.saves.iter().find(|save| save.path == path);
    let played = played.and_then(|save| save.played.as_deref());
    let automatic = release::automatic(&opened.document, path, played, database);
    if automatic.identified.is_some() {
        opened
            .document
            .identify(automatic.identified)
            .map_err(CommitError::Edit)?;
    }
    Ok((opened, automatic.note))
}

/// Largest file [`export_unchanged`] copies.
const MAX_COPY_BYTES: u64 = 64 * 1024 * 1024;

/// Copies a save exactly as it is, whatever it holds, to `destination`,
/// which must not exist.
pub fn export_unchanged(path: &Path, destination: &Path) -> Result<(), CommitError> {
    let bytes = read_at_most(path, MAX_COPY_BYTES)?;
    write_new_file(destination, &bytes).map_err(CommitError::Export)?;
    verify_copy(destination, &bytes)
}

fn verify_copy(destination: &Path, bytes: &[u8]) -> Result<(), CommitError> {
    if read_at_most(destination, MAX_COPY_BYTES)? == bytes {
        return Ok(());
    }
    let _ = fs::remove_file(destination);
    Err(CommitError::Io(
        "the copy did not read back as written, so it was removed".into(),
    ))
}

/// Writes the edited save to `destination`, which must not exist.
pub fn export(opened: &Opened, destination: &Path) -> Result<(), CommitError> {
    let bytes = opened.document.finished().map_err(CommitError::Edit)?;
    write_new_file(destination, bytes).map_err(CommitError::Export)?;
    verify_copy(destination, bytes)
}

/// What will be replaced, for the person to confirm. Holds the staged bytes.
#[derive(Debug)]
pub struct Prepared {
    snapshot: SaveSnapshot,
    pub preflight: SaveRestorePreflight,
    edited_sha256: String,
    /// The release was not tried, and the person has not accepted that.
    unaccepted: bool,
    /// Removed again when this is dropped; the backup is kept elsewhere.
    _staging: tempfile::TempDir,
}

impl Prepared {
    /// Whether this is still exactly what `opened` proposes.
    pub fn matches(&self, opened: &Opened) -> bool {
        self.snapshot.manifest.original_save_path == opened.path
            && self.edited_sha256 == sha256_hex(opened.document.working())
    }

    /// Whether the person still has to accept that this was not fully tested.
    pub fn needs_acceptance(&self) -> bool {
        self.unaccepted
    }

    /// The person accepts replacing the save although it was not fully tested.
    pub fn accept(&mut self) {
        self.unaccepted = false;
    }

    /// Why it cannot be replaced right now, in plain words.
    pub fn refusals(&self) -> Vec<String> {
        self.preflight
            .refusals
            .iter()
            .map(ToString::to_string)
            .collect()
    }
}

/// Stages the edited save and checks that the live file may be replaced.
/// `found` is the discovery result that proves it is a RetroArch save.
pub fn prepare(
    opened: &Opened,
    found: &Found,
    dirs: &Dirs,
    observer: &dyn QuiescenceProvider,
) -> Result<Prepared, CommitError> {
    prepare_for(opened, found, None, dirs, observer)
}

/// [`prepare`], where the opened file may be EmuWiz's working copy of a
/// RetroArch save (`crate::save_storage_guard`): the copy is replaced under
/// the same rules (closure check at the copy, verified backup, journal,
/// Undo), and the save the game uses is never touched. The copy is accepted
/// only when its record names the opened file and discovery proves the
/// original is a RetroArch `.srm`.
pub fn prepare_for(
    opened: &Opened,
    found: &Found,
    working_copy: Option<&crate::save_storage_guard::WorkingCopy>,
    dirs: &Dirs,
    observer: &dyn QuiescenceProvider,
) -> Result<Prepared, CommitError> {
    if opened.document.export_only() {
        return Err(CommitError::ExportOnly);
    }
    let proved = match working_copy {
        Some(copy) if copy.copy == opened.path => copy.original.as_path(),
        Some(_) => return Err(CommitError::NotARetroArchSave),
        None => opened.path.as_path(),
    };
    if !opened
        .path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("srm"))
    {
        return Err(CommitError::NotARetroArchSave);
    }
    let known = found
        .saves
        .iter()
        .find(|save| save.path == proved)
        .filter(|save| {
            save.path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("srm"))
        })
        .ok_or(CommitError::NotARetroArchSave)?;
    let bytes = opened.document.finished().map_err(CommitError::Edit)?;
    let name = opened
        .path
        .file_name()
        .ok_or(CommitError::NotARetroArchSave)?;
    let fail = |error: std::io::Error| CommitError::Io(format!("staging failed: {error}"));
    fs::create_dir_all(&dirs.staging).map_err(fail)?;
    let staging = tempfile::Builder::new()
        .prefix("edit-")
        .tempdir_in(&dirs.staging)
        .map_err(fail)?;
    let edited = staging.path().join(name);
    write_new_file(&edited, bytes).map_err(CommitError::Export)?;
    let location = |path: PathBuf| SaveLocation {
        path,
        emulator: Some("retroarch".into()),
        profile: Some(known.profile.clone()),
        artifact_type: SaveArtifactType::Sram,
        provenance: SaveProvenance::ConfiguredPath,
    };
    let mut snapshot = create_snapshot(&SaveSnapshotRequest {
        location: location(edited),
        game_identity: None,
        platform: Some(known.platform.to_string()),
        storage_root: staging.path().join("snapshot"),
        available_space_bytes: None,
        snapshot_id: Some(format!(
            "{SNAPSHOT_PREFIX}{}",
            staging
                .path()
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        )),
        now_unix_seconds: None,
        // The staged copy is EmuWiz's own; the live file is checked below.
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .map_err(|error| CommitError::Refused(error.into()))?;
    snapshot.manifest.original_save_path = opened.path.clone();
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let quiescence = restore_quiescence(StateEmulator::RetroArch, &opened.path, observer);
    let preflight = build_single_file_restore_preflight(&snapshot, &binding, quiescence);
    if preflight.target_fingerprint.as_deref() != Some(opened.sha256.as_str()) {
        return Err(CommitError::ChangedOnDisk);
    }
    Ok(Prepared {
        snapshot,
        preflight,
        edited_sha256: sha256_hex(bytes),
        unaccepted: opened.document.untried(),
        _staging: staging,
    })
}

#[derive(Debug, Clone)]
pub struct Applied {
    pub receipt: SaveRestoreReceipt,
    /// A program may have opened the save during the replacement.
    pub opened_meanwhile: bool,
}

/// Replaces the live save with the confirmed, staged bytes.
pub fn apply(
    prepared: &Prepared,
    dirs: &Dirs,
    now_unix_seconds: u64,
    observer: &dyn QuiescenceProvider,
) -> Result<Applied, CommitError> {
    if prepared.unaccepted {
        return Err(CommitError::NotAccepted);
    }
    restore_single_file_guarded(
        &prepared.snapshot,
        &prepared.preflight,
        StateEmulator::RetroArch,
        observer,
        &SaveRestoreApplyOptions {
            backup_root: dirs.backups.clone(),
            receipt_root: dirs.receipts.clone(),
            now_unix_seconds,
        },
    )
    .map(|done| Applied {
        receipt: done.result.receipt,
        opened_meanwhile: done.opened_during_restore,
    })
    .map_err(CommitError::Refused)
}

/// The newest replacement of `path` that can still be undone: the file must
/// hold exactly the bytes it published. Found from the journal, so it also
/// works after EmuWiz was closed.
pub fn undoable(path: &Path, dirs: &Dirs) -> Option<SaveRestoreReceipt> {
    let current = sha256_hex(&read_bytes(path).ok()?);
    crate::save_snapshots::newest_not_undone(
        list_single_file_restore_receipts(&dirs.receipts, &dirs.backups)
            .into_iter()
            .filter(|receipt| {
                is_editor_receipt(receipt)
                    && receipt.target_binding.target_path == path
                    && receipt.rollback_eligible
                    && receipt.post_restore_actual_sha256 == current
                    && receipt.pre_restore_target_sha256.as_deref() != Some(current.as_str())
            }),
    )
}

/// Puts the previous save back. Returns whether a program opened it meanwhile.
pub fn undo(
    receipt: &SaveRestoreReceipt,
    observer: &dyn QuiescenceProvider,
) -> Result<bool, CommitError> {
    if !is_editor_receipt(receipt) {
        return Err(CommitError::NotAnEditorReceipt);
    }
    undo_single_file_guarded(receipt, StateEmulator::RetroArch, observer)
        .map(|done| done.opened_during_undo)
        .map_err(CommitError::Refused)
}
