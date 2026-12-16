//! Restores a whole card from a verified backup, with Undo.
//!
//! The card is replaced by the same guarded path a PCSX2 save insert uses
//! (`memory_card_inventory::restore_guard`): operation lock, kernel leases,
//! process scan, a verified backup of what is on the card now, a durable
//! journal, one atomic exchange, a re-read, Undo and crash recovery. Where
//! there is no card (deleted, or a new place), one is put there the same way
//! and Undo leaves the place empty again. This module only says what the card
//! becomes, and which emulators may hold it.

use super::backup::{CardBackup, SourceStorage, load_backup, record_path};
use super::{CardError, CardFormat, CardHealth, io_error, read_card_bytes, report_bytes};
use super::{sha256_hex, write_new_file};
use crate::memory_card_inventory::restore_guard::RETROARCH_FOR_PLAYSTATION_CARDS;
use crate::memory_card_inventory::restore_guard::{
    self, CardChange, CardWriteLease, ProcScanQuiescence, Ps2RecoveryOutcome, Ps2RestoreDiscovery,
    Ps2RestoreGuardOptions, Ps2RestoreJournal, create, ps2_card_binding,
};
use crate::memory_card_inventory::{
    MemoryCardHealth, MemoryCardInventory, Ps2PsuRestoreError, inspect_memory_card_bytes,
};
use crate::save_library::storage::Guard;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every emulator that may keep a PS1 or PS2 card in memory and write it back
/// later. All are asked about, whichever folder the card is in: a card can be
/// opened from anywhere.
const EMULATORS: [&str; 6] = [
    "pcsx2",
    "duckstation",
    // RetroArch, unless it provably has only cores loaded that cannot open
    // a PlayStation card (a Game Boy game in RetroArch does not stop this).
    RETROARCH_FOR_PLAYSTATION_CARDS,
    "rpcs3",
    "other playstation",
    "flycast",
];

/// Asks about every emulator in [`EMULATORS`]; the most worrying answer wins.
struct AnyEmulator<'a> {
    inner: &'a dyn QuiescenceProvider,
    running: Cell<Option<&'static str>>,
    /// A Dreamcast card: RetroArch counts whatever core it has loaded (its
    /// Flycast core keeps VMU cards too).
    dreamcast: bool,
}

impl<'a> AnyEmulator<'a> {
    fn new(inner: &'a dyn QuiescenceProvider) -> Self {
        Self {
            inner,
            running: Cell::new(None),
            dreamcast: false,
        }
    }

    fn for_format(inner: &'a dyn QuiescenceProvider, format: CardFormat) -> Self {
        Self {
            dreamcast: format == CardFormat::DreamcastVmu,
            ..Self::new(inner)
        }
    }

    fn worst(
        &self,
        binding: &DirectorySaveBinding,
        ask: &dyn Fn(&DirectorySaveBinding) -> EmulatorQuiescence,
    ) -> EmulatorQuiescence {
        let rank = |state| match state {
            EmulatorQuiescence::Closed => 0,
            EmulatorQuiescence::Unknown => 1,
            EmulatorQuiescence::CardInUse => 2,
            EmulatorQuiescence::Running => 3,
        };
        let mut worst = EmulatorQuiescence::Closed;
        let extra: &[&str] = if self.dreamcast { &["retroarch"] } else { &[] };
        for emulator in EMULATORS.iter().chain(extra) {
            let mut binding = binding.clone();
            binding.emulator = emulator.to_string();
            let state = ask(&binding);
            if state == EmulatorQuiescence::Running && self.running.get().is_none() {
                self.running.set(Some(emulator));
            }
            if rank(state) > rank(worst) {
                worst = state;
            }
        }
        worst
    }

    /// The engine's error in the words of a card, not of a PS2 insert.
    fn explain(&self, error: Ps2PsuRestoreError) -> CardError {
        match error {
            Ps2PsuRestoreError::EmulatorRunning => {
                let who = match self.running.get() {
                    Some("pcsx2") => "PCSX2",
                    Some("duckstation") => "DuckStation",
                    Some(RETROARCH_FOR_PLAYSTATION_CARDS) => "RetroArch",
                    Some("rpcs3") => "RPCS3",
                    Some("flycast") => "Flycast",
                    Some("retroarch") => "RetroArch",
                    _ => "An emulator that uses memory cards",
                };
                CardError::Refused(format!(
                    "{who} is running. Close it and try again; the card was not changed"
                ))
            }
            Ps2PsuRestoreError::EmulatorStateUnknown => CardError::Refused(
                "EmuWiz could not tell whether an emulator is using the card, so it was not \
                 changed"
                    .into(),
            ),
            Ps2PsuRestoreError::SourceChanged => {
                CardError::Refused("the backup changed after it was shown".into())
            }
            Ps2PsuRestoreError::CardChanged => {
                CardError::Refused("the card changed after it was shown; look at it again".into())
            }
            Ps2PsuRestoreError::StaleUndo => CardError::Refused(
                "Undo is not possible: the card changed since, or was already undone".into(),
            ),
            Ps2PsuRestoreError::BackupVerificationFailed => CardError::Refused(
                "the backup this depends on is missing or changed; the card was not changed".into(),
            ),
            Ps2PsuRestoreError::BackupExists(path) => CardError::DestinationExists(path),
            Ps2PsuRestoreError::Io(error) => CardError::Io(error),
            Ps2PsuRestoreError::VerificationFailed(why) => CardError::VerificationFailed(why),
            Ps2PsuRestoreError::InvalidPlan(why) => CardError::Refused(why),
            other => CardError::Refused(other.to_string()),
        }
    }
}

impl QuiescenceProvider for AnyEmulator<'_> {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.worst(binding, &|binding| self.inner.observe(binding))
    }

    fn observe_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        lease: &CardWriteLease,
    ) -> EmulatorQuiescence {
        self.worst(binding, &|binding| {
            self.inner.observe_under_card_lease(binding, lease)
        })
    }
}

/// Where EmuWiz keeps what a change needs; nothing is written elsewhere
/// except the card itself and its staging file beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// The backup of the card as it is now goes here, beside the others.
    pub backups: PathBuf,
    /// Journals, one per change: what Undo and recovery read.
    pub journals: PathBuf,
}

impl Places {
    pub fn standard() -> crate::Result<Self> {
        Ok(Self {
            backups: super::backup::default_backup_root()?,
            journals: crate::app_dirs::data_path("card-change-journals")?,
        })
    }

    fn make(&self) -> Result<(), CardError> {
        for folder in [&self.backups, &self.journals] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)
                .map_err(|error| io_error("cannot create", folder, error))?;
        }
        Ok(())
    }
}

/// The folder a card goes into, or the innermost one there is. It stays open
/// as long as the preview is kept, so that nothing else can come to have its
/// device and inode: a drive that is taken away or exchanged meanwhile shows.
#[derive(Debug, Clone)]
struct Held {
    path: PathBuf,
    folder: Arc<fs::File>,
}

impl Held {
    fn open(path: PathBuf) -> Result<Self, CardError> {
        let folder = crate::safe_read::open_directory_no_symlinks(&path).map_err(|_| {
            CardError::Refused(format!(
                "the folder {} cannot be opened, or a link leads to it",
                path.display()
            ))
        })?;
        Ok(Self {
            path,
            folder: Arc::new(folder),
        })
    }

    fn id(&self) -> Result<(u64, u64), CardError> {
        folder_id(&self.folder, &self.path)
    }

    /// Refuses unless the path still leads to the folder that was shown.
    fn check(&self) -> Result<(), CardError> {
        let now = Self::open(self.path.clone()).and_then(|now| now.id());
        if now.is_ok_and(|now| self.id().is_ok_and(|then| then == now)) {
            return Ok(());
        }
        Err(CardError::Refused(format!(
            "{} is not the folder that was shown; its drive may have been taken away. Look at it \
             again",
            self.path.display()
        )))
    }
}

impl PartialEq for Held {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.id().ok() == other.id().ok()
    }
}
impl Eq for Held {}

fn folder_id(folder: &fs::File, path: &Path) -> Result<(u64, u64), CardError> {
    let now = folder
        .metadata()
        .map_err(|error| io_error("cannot read", path, error))?;
    Ok((now.dev(), now.ino()))
}

/// What a restore would do, from one read of the backup and of the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePreview {
    pub backup: CardBackup,
    pub card: PathBuf,
    pub format: CardFormat,
    /// Saves that come back, and those on the card now that are not in the
    /// backup (they stay in the backup made first).
    pub saves_after: Vec<String>,
    pub saves_lost: Vec<String>,
    /// The card cannot be read now; what is on it is kept as it is.
    pub card_unreadable: bool,
    /// What is there now is cut short or too long: its size in bytes.
    pub wrong_size: Option<u64>,
    /// What is there now; nothing if a new card is put there.
    now: Option<Now>,
    /// Folders that are missing too, outermost first; made only once
    /// confirmed.
    pub folders_to_make: Vec<PathBuf>,
    folders_confirmed: bool,
    into: Held,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Now {
    sha256: String,
    size: u64,
}

impl RestorePreview {
    /// There is no card there now: one is put there.
    pub fn creates(&self) -> bool {
        self.now.is_none()
    }

    /// SHA-256 of the card as this preview read it (the restore is bound to
    /// it); nothing if no card is there.
    pub fn card_sha256(&self) -> Option<&str> {
        self.now.as_ref().map(|now| now.sha256.as_str())
    }

    /// The person was shown [`Self::folders_to_make`] and agreed.
    pub fn confirm_folders(&mut self) {
        self.folders_confirmed = true;
    }
}

/// Reads a backup and the card it would replace. Writes nothing.
///
/// `card` is where it goes: a card to replace, or a place where nothing is
/// yet. The backup's own place when it is `None`.
pub fn preview(
    record_file: &Path,
    card: Option<&Path>,
    guard: &Guard,
) -> Result<RestorePreview, CardError> {
    local(guard, record_file)?;
    let backup = load_backup(record_file)?;
    let card_chosen = card.is_some();
    let chosen = card.unwrap_or(&backup.source);
    local(guard, &backup.backup_file)?;
    // Only the backup's own folder is ever made again.
    let folders_to_make = if chosen == backup.source {
        missing_folders(guard, chosen)?
    } else {
        Vec::new()
    };
    let (card, missing) = match folders_to_make.first() {
        Some(_) => (guard.mounts().resolved(chosen), true),
        None => {
            let missing = local_or_missing(guard, chosen)?;
            let place = real_place(chosen)?;
            if local_or_missing(guard, &place)? != missing {
                return Err(CardError::Refused(
                    "the place changed while it was looked at; try again".into(),
                ));
            }
            (place, missing)
        }
    };
    let into = Held::open(folder_there(&card, &folders_to_make)?)?;
    if guard.mounts().resolved(&backup.source) == card {
        // A drive that is mounted there is not taken for the one the card was
        // on. Where that cannot be told, only a place the person chose
        // themselves, in a folder that is there, will do.
        if let Some(storage) = &backup.source_storage {
            same_storage(guard, storage, &folder_there(&card, &folders_to_make)?)?;
        }
        let known = backup
            .source_storage
            .as_ref()
            .is_some_and(|storage| storage.filesystem_id.is_some());
        if !known && !(card_chosen && folders_to_make.is_empty()) {
            return Err(CardError::Refused(
                "EmuWiz cannot tell whether the drive there is the one this card was on. Choose \
                 where the card goes"
                    .into(),
            ));
        }
    }
    if let Some(folder) = record_file.parent()
        && fs::canonicalize(folder).is_ok_and(|folder| card.starts_with(folder))
    {
        return Err(CardError::Refused(
            "a card is not put among EmuWiz's own backups".into(),
        ));
    }
    let content = verified_backup(&backup)?;
    let report = report_bytes(&backup.backup_file, &content);
    if !matches!(
        report.format,
        CardFormat::Ps1Raw
            | CardFormat::Ps2WithEcc
            | CardFormat::Ps2DataOnly
            | CardFormat::DreamcastVmu
    ) {
        return Err(CardError::Unsupported(format!(
            "{} is not restored over a card",
            report.format.label()
        )));
    }
    let inspected = inspect_memory_card_bytes(&card, &content);
    // The PlayStation inspector knows nothing of a VMU: its own report decides.
    let sound =
        report.format == CardFormat::DreamcastVmu || inspected.health == MemoryCardHealth::Healthy;
    if report.health != CardHealth::Healthy || !sound {
        return Err(CardError::Refused(format!(
            "the backup is intact, but the card in it is not read without warnings: {}",
            report.notes.join("; ")
        )));
    }
    let saves_after: Vec<String> = report.saves.iter().map(|save| save.name.clone()).collect();
    if backup.repair.is_some()
        && (missing || !real_place(&backup.source).is_ok_and(|source| source == card))
    {
        return Err(CardError::Refused(
            "a repaired card goes only back on the card it was made from".into(),
        ));
    }
    if missing {
        return Ok(RestorePreview {
            format: report.format,
            saves_after,
            saves_lost: Vec::new(),
            card_unreadable: false,
            wrong_size: None,
            now: None,
            folders_to_make,
            folders_confirmed: false,
            into,
            backup,
            card,
        });
    }
    let now = read_card_bytes(&card)?;
    if let Some(repair) = &backup.repair
        && sha256_hex(&now) != repair.card_sha256
    {
        return Err(CardError::Refused(
            "the card has changed since this repair was made (was a game saved?), so the \
             repaired copy would lose that. Nothing was changed; repair the save again"
                .into(),
        ));
    }
    let now_report = report_bytes(&card, &now);
    let card_unreadable =
        now_report.format == CardFormat::NotACard || now_report.health != CardHealth::Healthy;
    // A damaged card is replaced only where the backup came from; anywhere
    // else it must be a card of the same kind and size.
    let own_place = real_place(&backup.source).is_ok_and(|source| source == card);
    let damaged_here = own_place && card_unreadable;
    if now_report.format != report.format && !damaged_here {
        return Err(CardError::Refused(format!(
            "the backup is a {}, and the file there is: {}",
            report.format.label(),
            now_report.format.label()
        )));
    }
    if now.len() != content.len() && !damaged_here {
        return Err(CardError::Refused(format!(
            "the card there is {} bytes and the backup {}; a sound card is replaced only by one of \
             the same size",
            now.len(),
            content.len()
        )));
    }
    let saves_lost = now_report
        .saves
        .iter()
        .map(|save| save.name.clone())
        .filter(|name| !saves_after.contains(name))
        .collect();
    Ok(RestorePreview {
        format: report.format,
        saves_after,
        saves_lost,
        card_unreadable,
        wrong_size: (now.len() != content.len()).then_some(now.len() as u64),
        now: Some(Now {
            sha256: sha256_hex(&now),
            size: now.len() as u64,
        }),
        folders_to_make: Vec::new(),
        folders_confirmed: false,
        into,
        backup,
        card,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub card: PathBuf,
    /// The card as it was before, verified; nothing if there was none.
    pub previous: Option<PathBuf>,
    pub journal: PathBuf,
    /// Something that does not undo the restore but should be said.
    pub notice: Option<String>,
}

/// Puts the previewed backup on the card. The card as it is now is backed up
/// first; a running emulator, an open card or any change since the preview
/// refuses it.
pub fn restore(
    preview: &RestorePreview,
    places: &Places,
    guard: &Guard,
) -> Result<Restored, CardError> {
    restore_with(preview, places, guard, &ProcScanQuiescence::new())
}

pub fn restore_with(
    preview: &RestorePreview,
    places: &Places,
    guard: &Guard,
    quiescence: &dyn QuiescenceProvider,
) -> Result<Restored, CardError> {
    restore_hooked(preview, places, guard, quiescence, &|_| Ok(()))
}

pub(crate) fn restore_hooked(
    preview: &RestorePreview,
    places: &Places,
    guard: &Guard,
    quiescence: &dyn QuiescenceProvider,
    hook: &dyn Fn(restore_guard::Ps2RestoreStep) -> std::io::Result<()>,
) -> Result<Restored, CardError> {
    let missing = if preview.folders_to_make.is_empty() {
        local_or_missing(guard, &preview.card)?
    } else {
        if !preview.folders_confirmed {
            return Err(CardError::Refused(
                "the card's folder is missing, and making it again was not confirmed".into(),
            ));
        }
        if missing_folders(guard, &preview.card)? != preview.folders_to_make {
            return Err(CardError::Refused(
                "the folder changed after it was shown; look at it again".into(),
            ));
        }
        true
    };
    if let Some(storage) = &preview.backup.source_storage
        && guard.mounts().resolved(&preview.backup.source) == preview.card
    {
        let folder = folder_there(&preview.card, &preview.folders_to_make)?;
        same_storage(guard, storage, &folder)?;
    }
    preview.into.check()?;
    local(guard, &preview.backup.backup_file)?;
    for folder in [&places.backups, &places.journals] {
        // Not made yet, perhaps: what it would be made in decides.
        let there = folder.ancestors().find(|at| at.exists());
        local(guard, there.unwrap_or(folder))?;
    }
    if missing != preview.creates() {
        return Err(CardError::Refused(
            "the card changed after it was shown; look at it again".into(),
        ));
    }
    if preview
        .now
        .as_ref()
        .is_some_and(|now| now.sha256 == preview.backup.sha256)
    {
        return Err(CardError::Refused(
            "the card already has exactly this content".into(),
        ));
    }
    places.make()?;
    local(guard, &places.backups)?;
    local(guard, &places.journals)?;
    for folder in [&places.backups, &places.journals] {
        if fs::canonicalize(folder).is_ok_and(|folder| preview.card.starts_with(folder)) {
            return Err(CardError::Refused(
                "a card is not put among EmuWiz's own files".into(),
            ));
        }
    }
    let now = restore_guard::unix_now();
    let name = preview
        .card
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "card".into());
    let options = Ps2RestoreGuardOptions {
        journal_dir: places.journals.clone(),
        unix_seconds: now,
    };
    let any = AnyEmulator::for_format(quiescence, preview.format);
    let Some(there) = &preview.now else {
        // Nothing is made while an emulator runs or with a damaged backup.
        let mut made = Vec::new();
        let mut folder_id = preview.into.id()?;
        if !preview.folders_to_make.is_empty() {
            let folder = folder_there(&preview.card, &preview.folders_to_make)?;
            if any.observe(&ps2_card_binding(&folder, &name)) == EmulatorQuiescence::Running {
                return Err(any.explain(Ps2PsuRestoreError::EmulatorRunning));
            }
            verified_backup(&preview.backup)?;
            folder_id = make_folders(preview, &mut made)?;
        }
        let journal = create::create_with_hook(
            &create::NewCard {
                card: &preview.card,
                folder: folder_id,
                storage: SourceStorage::of(&preview.card),
                source: &preview.backup.backup_file,
                source_sha256: &preview.backup.sha256,
                size: preview.backup.size_bytes,
                label: &format!("Restore of {name}, which was missing"),
                file_count: preview.saves_after.len(),
            },
            &any,
            &options,
            hook,
        )
        .map_err(|error| {
            remove_made(&made);
            any.explain(error)
        })?;
        return Ok(Restored {
            card: preview.card.clone(),
            previous: None,
            journal,
            notice: None,
        });
    };
    // Two restores in one second do not share a name. The engine itself never
    // writes over a file that is there.
    let previous = (0..100)
        .map(|turn| {
            let turn = if turn == 0 {
                String::new()
            } else {
                format!("{turn}-")
            };
            places.backups.join(format!(
                "{now}-{}-before-restore-{turn}{name}",
                &there.sha256[..12]
            ))
        })
        .find(|file| {
            fs::symlink_metadata(file).is_err() && fs::symlink_metadata(record_path(file)).is_err()
        })
        .ok_or_else(|| CardError::Refused("too many restores at once; try again".into()))?;
    let change = WholeCard {
        preview,
        there,
        previous: &previous,
        label: format!("Restore of {name}"),
    };
    let done = restore_guard::apply_with_hook(&change, &any, &options, hook)
        .map_err(|error| any.explain(error))?;
    let notice = record_previous(preview, &previous, now).err().map(|error| {
        format!(
            "The previous card is kept at {}, but is not in the list of backups: {error}",
            previous.display()
        )
    });
    Ok(Restored {
        card: preview.card.clone(),
        previous: Some(previous),
        journal: done.journal_path,
        notice,
    })
}

/// Lists the previous card among the backups, like any other.
fn record_previous(preview: &RestorePreview, previous: &Path, now: u64) -> Result<(), CardError> {
    let bytes = read_card_bytes(previous)?;
    let report = report_bytes(previous, &bytes);
    let record = CardBackup {
        format_version: 1,
        source: preview.card.clone(),
        backup_file: previous.to_path_buf(),
        size_bytes: bytes.len() as u64,
        sha256: sha256_hex(&bytes),
        created_unix_seconds: now,
        card_kind: report.format.label().to_string(),
        save_names: report.saves.iter().map(|save| save.name.clone()).collect(),
        source_storage: SourceStorage::of(&preview.card),
        // Made by the restore itself; Undo keeps it while it can use it.
        kind: super::backup::BackupKind::Automatic,
        repair: None,
    };
    let record = serde_json::to_vec_pretty(&record)
        .map_err(|error| CardError::Io(format!("cannot write the backup record: {error}")))?;
    write_new_file(&record_path(previous), &record)
}

/// Every change made, with whether it can be undone.
pub fn changes(places: &Places) -> Ps2RestoreDiscovery {
    restore_guard::discover_ps2_restore_journals(&places.journals)
}

/// Puts back the card as it was before a change. Refused when the card was
/// changed since, or is in use.
pub fn undo(journal: &Path, guard: &Guard) -> Result<(), CardError> {
    undo_with(journal, guard, &ProcScanQuiescence::new())
}

pub fn undo_with(
    journal: &Path,
    guard: &Guard,
    quiescence: &dyn QuiescenceProvider,
) -> Result<(), CardError> {
    let first = AnyEmulator::new(quiescence);
    let recorded =
        restore_guard::load_ps2_restore_journal(journal).map_err(|error| first.explain(error))?;
    // A card that cannot be read now is asked about as a Dreamcast one too: more care, never less.
    let any = AnyEmulator::for_format(
        quiescence,
        read_card_bytes(&recorded.card_path)
            .map(|bytes| report_bytes(&recorded.card_path, &bytes).format)
            .ok()
            .filter(|format| *format != CardFormat::NotACard)
            .unwrap_or(CardFormat::DreamcastVmu),
    );
    local_or_missing(guard, &recorded.card_path)?;
    local(guard, &recorded.backup_path)?;
    restore_guard::undo_ps2_psu_restore_guarded(journal, &any, restore_guard::unix_now())
        .map_err(|error| any.explain(error))
}

/// Judges a change that was interrupted. Never writes the card.
pub fn recover(journal: &Path, guard: &Guard) -> Result<Ps2RecoveryOutcome, CardError> {
    let explain = |error: Ps2PsuRestoreError| CardError::Refused(error.to_string());
    let recorded = restore_guard::load_ps2_restore_journal(journal).map_err(explain)?;
    // Either may not be there: that is what is being judged.
    local_or_missing(guard, &recorded.card_path)?;
    local_or_missing(guard, &recorded.backup_path)?;
    if recorded.created {
        on_its_drive(guard, &recorded)?;
    }
    restore_guard::recover_ps2_psu_restore(journal, restore_guard::unix_now()).map_err(explain)
}

/// Refuses to judge a card that was put where there was none unless the drive
/// it was put on is there. Where a drive cannot be told from another, only
/// finding the very content that was put there will do.
fn on_its_drive(guard: &Guard, recorded: &Ps2RestoreJournal) -> Result<(), CardError> {
    let later = || {
        CardError::Refused(format!(
            "an interrupted restore to {} cannot be judged until the drive it was on is there",
            recorded.card_path.display()
        ))
    };
    let folder = recorded.card_path.parent().ok_or_else(later)?;
    if let Some(storage) = &recorded.card_storage {
        same_storage(guard, storage, folder).map_err(|_| later())?;
        if storage.filesystem_id.is_some() {
            return Ok(());
        }
    }
    let ours = |path: &Path| {
        read_card_bytes(path).is_ok_and(|bytes| Some(sha256_hex(&bytes)) == recorded.post_sha256)
    };
    let aside = restore_guard::undo_temp_path(folder, &recorded.operation_id);
    if ours(&recorded.card_path)
        || ours(&aside)
        || recorded.staged_path.as_deref().is_some_and(ours)
    {
        return Ok(());
    }
    Err(later())
}

fn local(guard: &Guard, path: &Path) -> Result<(), CardError> {
    guard.require_local(path).map_err(CardError::Refused)
}

/// Whether nothing is at `path`, in a folder that is on local storage. A link
/// to nowhere is something, and a folder that is not there may be storage that
/// is not connected; both are refused.
fn local_or_missing(guard: &Guard, path: &Path) -> Result<bool, CardError> {
    let place = guard.place(path);
    if !place.absent || place.through_link {
        local(guard, path)?;
        return Ok(false);
    }
    let folder = path
        .parent()
        .ok_or_else(|| CardError::NotAFile(path.to_path_buf()))?;
    if guard.place(folder).absent {
        return Err(CardError::Refused(format!(
            "the folder {} is not there; its storage may not be connected. Choose another place \
             for the card",
            folder.display()
        )));
    }
    local(guard, folder)?;
    Ok(true)
}

/// The folders `card` would be in that are not there, outermost first. What is
/// above them must be a real folder on local storage, and no link may lead on.
fn missing_folders(guard: &Guard, card: &Path) -> Result<Vec<PathBuf>, CardError> {
    let place = guard.place(card);
    if !place.absent || place.through_link {
        return Ok(Vec::new());
    }
    let resolved = guard.mounts().resolved(card);
    if resolved
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(CardError::NotAFile(card.to_path_buf()));
    }
    let mut missing: Vec<PathBuf> = resolved
        .ancestors()
        .skip(1)
        .take_while(|folder| guard.place(folder).absent)
        .map(Path::to_path_buf)
        .collect();
    missing.reverse();
    Ok(missing)
}

/// The folder to check or to start from: the card's, or the innermost there is.
fn folder_there(card: &Path, missing: &[PathBuf]) -> Result<PathBuf, CardError> {
    missing
        .first()
        .map_or(card, PathBuf::as_path)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| CardError::NotAFile(card.to_path_buf()))
}

/// Refuses unless `folder` is on the storage the card was on: an unmounted
/// drive's mount point is an ordinary folder of the drive below.
fn same_storage(guard: &Guard, then: &SourceStorage, folder: &Path) -> Result<(), CardError> {
    local(guard, folder)?;
    let refused = || {
        CardError::Refused(format!(
            "the drive the card was on is not connected at {}, so nothing is put there. Connect \
             it, or choose another place",
            then.mount_point.display()
        ))
    };
    if guard.mounts().mount_point(folder).as_ref() != Some(&then.mount_point) {
        return Err(refused());
    }
    if let Some(id) = then.filesystem_id {
        let open = crate::safe_read::open_directory_no_symlinks(folder).map_err(|_| refused())?;
        crate::recovery::disk_identity::verify_id_on(&open, folder, id).map_err(|_| refused())?;
    }
    Ok(())
}

/// A folder made here: what it was made in, and its name.
type Made = (fs::File, std::ffi::CString);

/// Makes the confirmed folders, each inside the one just checked or made, so
/// that a drive that is taken away meanwhile cannot redirect them.
fn make_folders(preview: &RestorePreview, made: &mut Vec<Made>) -> Result<(u64, u64), CardError> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let result = (|| {
        let start = folder_there(&preview.card, &preview.folders_to_make)?;
        let changed =
            || CardError::Refused("the folder changed after it was shown; look at it again".into());
        let mut at = crate::safe_read::open_directory_no_symlinks(&start).map_err(|_| changed())?;
        if folder_id(&at, &start)? != preview.into.id()? {
            return Err(changed());
        }
        let storage = preview.backup.source_storage.as_ref();
        if let Some(id) = storage.and_then(|storage| storage.filesystem_id) {
            crate::recovery::disk_identity::verify_id_on(&at, &start, id).map_err(|_| changed())?;
        }
        for folder in &preview.folders_to_make {
            let name = folder.file_name().ok_or_else(changed)?;
            let name = std::ffi::CString::new(name.as_bytes()).map_err(|_| changed())?;
            // SAFETY: an open folder and a NUL-terminated name.
            if unsafe { libc::mkdirat(at.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                return Err(io_error(
                    "cannot create",
                    folder,
                    std::io::Error::last_os_error(),
                ));
            }
            // SAFETY: as above.
            let inner = unsafe {
                libc::openat(
                    at.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            let error = std::io::Error::last_os_error();
            let outer = at;
            let _ = outer.sync_all();
            made.push((outer, name));
            if inner < 0 {
                return Err(io_error("cannot open", folder, error));
            }
            // SAFETY: a descriptor just opened, owned here.
            at = unsafe { fs::File::from_raw_fd(inner) };
        }
        // The path leads to what was made.
        let folder = preview.card.parent().ok_or_else(changed)?;
        let there = fs::symlink_metadata(folder).map_err(|_| changed())?;
        let ours = folder_id(&at, folder)?;
        if (there.dev(), there.ino()) != ours {
            return Err(changed());
        }
        Ok(ours)
    })();
    if result.is_err() {
        remove_made(made);
    }
    result
}

/// The restore did not go ahead: the folders just made are taken away again,
/// unless something is in them by now.
fn remove_made(made: &[Made]) {
    use std::os::fd::AsRawFd;
    for (outer, name) in made.iter().rev() {
        // SAFETY: an open folder and a NUL-terminated name. Only an empty
        // folder is ever removed by this.
        unsafe { libc::unlinkat(outer.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
    }
}

/// The card with its folder resolved, so that what is checked is what is
/// replaced. The card itself must not be a link.
fn real_place(card: &Path) -> Result<PathBuf, CardError> {
    let (Some(folder), Some(name)) = (card.parent(), card.file_name()) else {
        return Err(CardError::NotAFile(card.to_path_buf()));
    };
    Ok(fs::canonicalize(folder)
        .map_err(|error| io_error("cannot read", folder, error))?
        .join(name))
}

fn verified_backup(backup: &CardBackup) -> Result<Vec<u8>, CardError> {
    let content = read_card_bytes(&backup.backup_file)?;
    if content.len() as u64 != backup.size_bytes || sha256_hex(&content) != backup.sha256 {
        return Err(CardError::Refused(
            "the backup no longer matches its record, so it is not restored".into(),
        ));
    }
    Ok(content)
}

struct WholeCard<'a> {
    preview: &'a RestorePreview,
    there: &'a Now,
    previous: &'a Path,
    label: String,
}

impl CardChange for WholeCard<'_> {
    fn card_path(&self) -> &Path {
        &self.preview.card
    }
    fn card_sha256(&self) -> &str {
        &self.there.sha256
    }
    fn card_size(&self) -> u64 {
        self.there.size
    }
    fn new_size(&self) -> u64 {
        self.preview.backup.size_bytes
    }
    fn source_path(&self) -> &Path {
        &self.preview.backup.backup_file
    }
    fn source_sha256(&self) -> &str {
        &self.preview.backup.sha256
    }
    fn backup_path(&self) -> &Path {
        self.previous
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn file_count(&self) -> usize {
        self.preview.saves_after.len()
    }
    fn allowed(&self) -> Result<(), Ps2PsuRestoreError> {
        Ok(())
    }
    fn candidate(&self, _: &[u8]) -> Result<Vec<u8>, Ps2PsuRestoreError> {
        verified_backup(&self.preview.backup).map_err(|_| Ps2PsuRestoreError::SourceChanged)
    }
    fn accepts(&self, _: &MemoryCardInventory, path: &Path) -> bool {
        // The whole card is known, so the check is exact.
        read_card_bytes(path).is_ok_and(|bytes| sha256_hex(&bytes) == self.preview.backup.sha256)
    }
}
