//! Read-only, provider-neutral inventory of emulator persistent state.
//!
//! Callers supply effective paths from their emulator/profile discovery. This
//! module never guesses a default path and never copies, converts, restores,
//! deletes, or uploads state. Opaque multi-game containers remain one record;
//! PS1/PS2 memory-card members are expanded only through the existing,
//! read-only card parser's proven observations.

use crate::game_identity::{
    IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
};
use crate::memory_card_inventory::{
    MemoryCardEntryIdentity, MemoryCardFormat, MemoryCardIdentityConfidence, Ps2SaveDirectory,
    inspect_memory_card,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_INVENTORY_ENTRIES: usize = 4_096;
pub const MAX_RECURSION_DEPTH: usize = 16;
pub const MAX_HASH_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistentStateType {
    NativeSave,
    MemoryCard,
    SaveState,
    NandOrVirtualDisk,
    ConfigBoundState,
    CloudManaged,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortabilityClass {
    SafeToCopy,
    CopyWithMetadata,
    VersionBound,
    EmulatorBound,
    NeedsReview,
    DoNotTouch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatePathOrigin {
    Native,
    Flatpak,
    Portable,
    ExplicitCustom,
    Configured,
}

/// The warning every save state carries: compatibility is never claimed. It
/// says what a state is, not that something is wrong with this one: pages
/// show it and still list the state.
pub const SAVE_STATE_VERSION_WARNING: &str =
    "savestate is emulator/core/version bound; no cross-version portability is claimed";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateEmulator {
    RetroArch,
    DuckStation,
    Pcsx2,
    Rpcs3,
    Ppsspp,
    Dolphin,
    Flycast,
    Mame,
    Hatari,
    FsUae,
    Xemu,
    Xenia,
    Cemu,
    Vita3k,
    Snes9x,
    Unknown,
}

impl StateEmulator {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RetroArch => "RetroArch",
            Self::DuckStation => "DuckStation",
            Self::Pcsx2 => "PCSX2",
            Self::Rpcs3 => "RPCS3",
            Self::Ppsspp => "PPSSPP",
            Self::Dolphin => "Dolphin",
            Self::Flycast => "Flycast",
            Self::Mame => "MAME",
            Self::Hatari => "Hatari",
            Self::FsUae => "FS-UAE",
            Self::Xemu => "xemu",
            Self::Xenia => "Xenia",
            Self::Cemu => "Cemu",
            Self::Vita3k => "Vita3K",
            Self::Snes9x => "Snes9x",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateInstallation {
    pub installation_id: String,
    pub executable: Option<PathBuf>,
    pub version: Option<String>,
    pub profile: Option<String>,
    pub firmware_context: Option<String>,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentStateRoot {
    pub emulator: StateEmulator,
    pub installation: Option<StateInstallation>,
    pub path: PathBuf,
    pub path_origin: StatePathOrigin,
    pub effective_from_configuration: bool,
    pub state_type_hint: Option<PersistentStateType>,
    pub container_path: Option<PathBuf>,
    pub identity_evidence: Vec<IdentityEvidence>,
}

impl PersistentStateRoot {
    pub fn configured(
        emulator: StateEmulator,
        path: impl Into<PathBuf>,
        state_type_hint: Option<PersistentStateType>,
    ) -> Self {
        Self {
            emulator,
            installation: None,
            path: path.into(),
            path_origin: StatePathOrigin::Configured,
            effective_from_configuration: true,
            state_type_hint,
            container_path: None,
            identity_evidence: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentStateRecord {
    pub emulator: StateEmulator,
    pub selected_installation: Option<StateInstallation>,
    pub state_type: PersistentStateType,
    pub game_identity: Vec<IdentityEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sram_origin: Option<crate::sram_provenance::SramOrigin>,
    pub path: PathBuf,
    pub container_path: Option<PathBuf>,
    pub slot_profile_account: Option<String>,
    pub emulator_version: Option<String>,
    pub firmware_context: Option<String>,
    pub portability_class: PortabilityClass,
    pub source_path_origin: StatePathOrigin,
    pub provenance: String,
    pub sha256: Option<String>,
    pub size_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentStateInventory {
    pub records: Vec<PersistentStateRecord>,
    pub warnings: Vec<String>,
    pub roots_inspected: usize,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistentStateInventoryError {
    InvalidRoot(PathBuf, String),
    Io(PathBuf, String),
}

impl std::fmt::Display for PersistentStateInventoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRoot(path, message) => {
                write!(f, "invalid state root {}: {message}", path.display())
            }
            Self::Io(path, message) => write!(
                f,
                "state inventory I/O error at {}: {message}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for PersistentStateInventoryError {}

impl PersistentStateInventory {
    /// A file that is a memory card is listed as that card, once. When a
    /// broader root (a saves folder) and a card root reach the same file, a
    /// plain save record for the card file is dropped (the card record wins),
    /// and a card or a save inside it that both roots recognised is kept
    /// once. Distinct saves inside one card are all kept: they differ in what
    /// they name.
    pub fn keep_cards_as_cards(&mut self) {
        let cards: std::collections::BTreeSet<PathBuf> = self
            .records
            .iter()
            .filter(|record| record.state_type == PersistentStateType::MemoryCard)
            .map(|record| record.path.clone())
            .collect();
        self.records.retain(|record| {
            record.state_type == PersistentStateType::MemoryCard
                || record.container_path.is_some()
                || !cards.contains(&record.path)
        });
        let mut seen = std::collections::BTreeSet::new();
        self.records.retain(|record| {
            let from_a_card = record.state_type == PersistentStateType::MemoryCard
                || record
                    .container_path
                    .as_ref()
                    .is_some_and(|card| cards.contains(card));
            !from_a_card
                || seen.insert((
                    record.path.clone(),
                    record.container_path.clone(),
                    record.state_type,
                    record.warnings.clone(),
                    format!("{:?}", record.game_identity),
                ))
        });
    }
}

pub fn inventory_persistent_state(roots: &[PersistentStateRoot]) -> PersistentStateInventory {
    let mut inventory = PersistentStateInventory {
        records: Vec::new(),
        warnings: Vec::new(),
        roots_inspected: roots.len(),
        read_only: true,
    };
    // A drive mounted inside a save folder is read as a root of its own,
    // through its own mount's look (review: the outer folder's walk never
    // enters it, so a silent inner drive holds up nothing, and one pulled
    // out is named and its saves kept).
    let mut queue: std::collections::VecDeque<PersistentStateRoot> =
        roots.iter().cloned().collect();
    let mut seen: Vec<PathBuf> = roots.iter().map(|root| root.path.clone()).collect();
    while let Some(root) = queue.pop_front() {
        let root = &root;
        let (inner, gone) = crate::bounded_paths::current_gate()
            .map(|gate| gate.mounts_inside(&root.path))
            .unwrap_or_default();
        for point in &gone {
            crate::bounded_paths::note_unreachable(
                point,
                crate::bounded_paths::Storage::Disconnected,
            );
        }
        for point in &inner {
            if !seen.contains(point) {
                seen.push(point.clone());
                queue.push_back(PersistentStateRoot {
                    path: point.clone(),
                    ..root.clone()
                });
            }
        }
        let skip: Vec<PathBuf> = inner.into_iter().chain(gone).collect();
        if inventory.records.len() >= MAX_INVENTORY_ENTRIES {
            inventory.warnings.push(format!(
                "inventory entry limit ({MAX_INVENTORY_ENTRIES}) reached; remaining state was not inspected"
            ));
            break;
        }
        // Each folder is read through the reading check's gate (directly
        // outside a check): a folder whose storage stops answering is given
        // up and noted for the check, never reported as empty or missing.
        let asked = root.clone();
        let found = crate::bounded_paths::look_while_progressing(&root.path, move || {
            let mut found = PersistentStateInventory {
                records: Vec::new(),
                warnings: Vec::new(),
                roots_inspected: 0,
                read_only: true,
            };
            if let Err(error) = inspect_root(&asked, &skip, &mut found) {
                found.warnings.push(error.to_string());
            }
            found
        });
        match found {
            // A read that met an error may have met a drive whose connection
            // ended (during the walk too): looked at once more, and then the
            // folder is noted and kept as it was, never read as emptier.
            crate::bounded_paths::Looked::Answered(found)
                if !found.warnings.is_empty()
                    && crate::bounded_paths::storage_of(&root.path).keeps_last_known() =>
            {
                crate::bounded_paths::note_unreachable(
                    &root.path,
                    crate::bounded_paths::storage_of(&root.path),
                );
            }
            crate::bounded_paths::Looked::Answered(found) => {
                crate::bounded_paths::note_answered(&root.path);
                inventory.records.extend(found.records);
                inventory.warnings.extend(found.warnings);
            }
            crate::bounded_paths::Looked::NotAnswering => {
                crate::bounded_paths::note_not_answering(&root.path);
            }
        }
    }
    inventory.records.sort_by(|a, b| {
        a.emulator
            .cmp(&b.emulator)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.state_type.cmp(&b.state_type))
    });
    inventory
}

fn inspect_root(
    root: &PersistentStateRoot,
    skip: &[PathBuf],
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    let metadata = fs::symlink_metadata(&root.path)
        .map_err(|error| PersistentStateInventoryError::Io(root.path.clone(), error.to_string()))?;
    if metadata.file_type().is_symlink() {
        return Err(PersistentStateInventoryError::InvalidRoot(
            root.path.clone(),
            "symlink roots are not followed".into(),
        ));
    }
    if metadata.is_file() {
        inspect_path(root, &root.path, root.container_path.clone(), inventory)?;
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(PersistentStateInventoryError::InvalidRoot(
            root.path.clone(),
            "root is not a regular file or directory".into(),
        ));
    }
    if is_system_container_root(&root.path, root.emulator) {
        add_record(
            root,
            &root.path,
            root.container_path.clone(),
            PersistentStateType::NandOrVirtualDisk,
            vec![
                "opaque system container retained as one record; contained games were not guessed"
                    .into(),
            ],
            inventory,
        )?;
        return Ok(());
    }
    walk_directory(root, &root.path, 0, skip, inventory)
}

fn walk_directory(
    root: &PersistentStateRoot,
    directory: &Path,
    depth: usize,
    skip: &[PathBuf],
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    if depth > MAX_RECURSION_DEPTH {
        inventory.warnings.push(format!(
            "state path depth limit reached at {}",
            directory.display()
        ));
        return Ok(());
    }
    let entries = fs::read_dir(directory).map_err(|error| {
        PersistentStateInventoryError::Io(directory.to_path_buf(), error.to_string())
    })?;
    for item in entries.take(MAX_INVENTORY_ENTRIES) {
        crate::bounded_paths::still_going();
        if inventory.records.len() >= MAX_INVENTORY_ENTRIES {
            inventory
                .warnings
                .push("inventory entry limit reached".into());
            break;
        }
        let item = item.map_err(|error| {
            PersistentStateInventoryError::Io(directory.to_path_buf(), error.to_string())
        })?;
        let path = item.path();
        // A drive mounted here is read as its own root (never stat'ed here:
        // a silent one would hold this walk).
        if skip.contains(&path) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| PersistentStateInventoryError::Io(path.clone(), error.to_string()))?;
        if metadata.file_type().is_symlink() {
            inventory
                .warnings
                .push(format!("symlink skipped: {}", path.display()));
        } else if metadata.is_dir() {
            if should_record_directory(root, &path) {
                inspect_path(root, &path, root.container_path.clone(), inventory)?;
            }
            walk_directory(root, &path, depth + 1, skip, inventory)?;
        } else if metadata.is_file() {
            inspect_path(root, &path, root.container_path.clone(), inventory)?;
        }
    }
    Ok(())
}

fn inspect_path(
    root: &PersistentStateRoot,
    path: &Path,
    container_path: Option<PathBuf>,
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    // A file under a memory card root (a RetroArch `.srm` card, say) is read
    // whatever its extension, but then only a proven card format counts.
    let named_like_card = is_memory_card_candidate(path, root.emulator);
    let under_card_root = root.state_type_hint == Some(PersistentStateType::MemoryCard);
    if (named_like_card || under_card_root)
        && let Ok(card) = inspect_memory_card(path)
        && (named_like_card || card.format != MemoryCardFormat::Unknown)
    {
        add_memory_card_records(root, path, card, inventory)?;
        return Ok(());
    }
    let mut state_type = root
        .state_type_hint
        .unwrap_or_else(|| classify_path(root.emulator, path));
    // RetroArch's save folder also holds cores' own folders (the Dolphin
    // core's `User/Config/Dolphin.ini`, its caches, the console's own system
    // files): the folder's hint never makes those a game save (owner
    // 2026-12-25: settings files were listed as saves).
    if root.emulator == StateEmulator::RetroArch {
        match retroarch_core_data(&root.path, path) {
            Some(CoreData::SettingsOrCache) => return Ok(()),
            Some(CoreData::ConsoleSystem) => state_type = PersistentStateType::NandOrVirtualDisk,
            Some(CoreData::Unrecognised) => state_type = PersistentStateType::Unknown,
            None => {}
        }
    }
    // An unrecognised file in RetroArch's save folder is listed as unknown
    // (no restore), never left out: the player sees everything that is there.
    let listed_as_unknown =
        root.emulator == StateEmulator::RetroArch && root.state_type_hint.is_some();
    if state_type == PersistentStateType::Unknown
        && !listed_as_unknown
        && !should_record_unknown(path)
    {
        return Ok(());
    }
    let mut warnings = Vec::new();
    if root.emulator == StateEmulator::Xenia {
        warnings.push(
            "Linux Xenia state layout is not stable; explicit configured evidence required".into(),
        );
    }
    if state_type == PersistentStateType::SaveState {
        warnings.push(SAVE_STATE_VERSION_WARNING.into());
    }
    let before = inventory.records.len();
    add_record(root, path, container_path, state_type, warnings, inventory)?;
    note_recognition(inventory, before, FOLDER_PROVENANCE);
    Ok(())
}

fn add_memory_card_records(
    root: &PersistentStateRoot,
    path: &Path,
    card: crate::memory_card_inventory::MemoryCardInventory,
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    let mut warnings = card.warnings.clone();
    if card.format == MemoryCardFormat::Unknown {
        warnings.push("bytes did not prove a supported card format".into());
    }
    let before = inventory.records.len();
    add_record(
        root,
        path,
        None,
        PersistentStateType::MemoryCard,
        warnings,
        inventory,
    )?;
    note_recognition(
        inventory,
        before,
        match card.format {
            MemoryCardFormat::Ps1Raw => {
                "recognised as a PS1 memory card by its own format mark and layout"
            }
            MemoryCardFormat::Ps2 => {
                "recognised as a PS2 memory card by its own format mark and layout"
            }
            MemoryCardFormat::DreamcastVmu => {
                "recognised as a Dreamcast VMU by its own format mark and layout"
            }
            MemoryCardFormat::Unknown => {
                "kept in a memory-card place, but its contents did not prove a card format"
            }
        },
    );
    for entry in card.entries {
        if inventory.records.len() >= MAX_INVENTORY_ENTRIES {
            break;
        }
        let identity = memory_card_identity(&entry.identity, path);
        let before = inventory.records.len();
        add_record_with_identity(
            root,
            path,
            Some(path.to_path_buf()),
            PersistentStateType::NativeSave,
            vec![format!("validated card entry: {}", entry.name)],
            identity.into_iter().collect(),
            inventory,
        )?;
        note_recognition(inventory, before, CARD_ENTRY_PROVENANCE);
    }
    if let Some(ps2) = card.ps2_inventory {
        for directory in ps2.save_directories {
            if inventory.records.len() >= MAX_INVENTORY_ENTRIES {
                break;
            }
            add_ps2_directory_record(root, path, &directory, inventory)?;
        }
    }
    Ok(())
}

fn add_ps2_directory_record(
    root: &PersistentStateRoot,
    card_path: &Path,
    directory: &Ps2SaveDirectory,
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    let identity = identity_from_name(
        &directory.entry.display_name,
        IdentityKind::Ps2Serial,
        card_path,
        "PS2 card directory name; review evidence only",
    );
    let before = inventory.records.len();
    add_record_with_identity(
        root,
        card_path,
        Some(card_path.to_path_buf()),
        PersistentStateType::NativeSave,
        vec![format!(
            "validated PS2 card save directory: {}",
            directory.entry.display_name
        )],
        identity.into_iter().collect(),
        inventory,
    )?;
    note_recognition(inventory, before, PS2_CARD_DIRECTORY_PROVENANCE);
    Ok(())
}

/// How a save inside a card was found: in the card's own directory.
pub const CARD_ENTRY_PROVENANCE: &str =
    "a save inside the memory card, read from the card's own directory";
pub const PS2_CARD_DIRECTORY_PROVENANCE: &str =
    "PS2 card save directory, read from the card's own directory";
/// A file with no format mark EmuWiz checks: what it is comes from the
/// emulator folder it is in and its name, and the record says so (owner
/// 2026-12-26: use the emulator's folder as provenance, never a guess).
pub const FOLDER_PROVENANCE: &str =
    "recognised by the emulator folder it is in and its file name; its contents are not checked";

/// Says, on the record just added (if one was), how EmuWiz knows what it is.
fn note_recognition(inventory: &mut PersistentStateInventory, before: usize, how: &str) {
    if inventory.records.len() > before
        && let Some(record) = inventory.records.last_mut()
    {
        record.provenance = format!("{}; {how}", record.provenance);
    }
}

fn add_record(
    root: &PersistentStateRoot,
    path: &Path,
    container_path: Option<PathBuf>,
    state_type: PersistentStateType,
    warnings: Vec<String>,
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    add_record_with_identity(
        root,
        path,
        container_path,
        state_type,
        warnings,
        root.identity_evidence.clone(),
        inventory,
    )
}

fn add_record_with_identity(
    root: &PersistentStateRoot,
    path: &Path,
    container_path: Option<PathBuf>,
    state_type: PersistentStateType,
    mut warnings: Vec<String>,
    identity: Vec<IdentityEvidence>,
    inventory: &mut PersistentStateInventory,
) -> Result<(), PersistentStateInventoryError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        PersistentStateInventoryError::Io(path.to_path_buf(), error.to_string())
    })?;
    if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
        return Ok(());
    }
    let sha256 = if metadata.is_file() && metadata.len() <= MAX_HASH_BYTES {
        Some(
            hash_file(path)
                .map_err(|error| PersistentStateInventoryError::Io(path.to_path_buf(), error))?,
        )
    } else {
        if metadata.is_file() {
            warnings.push(format!(
                "file exceeds bounded hash limit ({MAX_HASH_BYTES} bytes)"
            ));
        }
        None
    };
    let portability_class = portability_for(state_type, !identity.is_empty());
    let provenance = if root.effective_from_configuration {
        "effective configured emulator/profile path; read-only observation".into()
    } else {
        "explicit caller-supplied path; not a guessed default".into()
    };
    inventory.records.push(PersistentStateRecord {
        emulator: root.emulator,
        selected_installation: root.installation.clone(),
        state_type,
        game_identity: identity,
        sram_origin: None,
        path: path.to_path_buf(),
        container_path,
        slot_profile_account: root
            .installation
            .as_ref()
            .and_then(|item| item.profile.clone()),
        emulator_version: root
            .installation
            .as_ref()
            .and_then(|item| item.version.clone()),
        firmware_context: root
            .installation
            .as_ref()
            .and_then(|item| item.firmware_context.clone()),
        portability_class,
        source_path_origin: root.path_origin,
        provenance,
        sha256,
        size_bytes: metadata.len(),
        warnings,
    });
    Ok(())
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count =
            std::io::Read::read(&mut file, &mut buffer).map_err(|error| error.to_string())?;
        // Each block read: a slow but healthy drive is still getting on.
        crate::bounded_paths::still_going();
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn memory_card_identity(
    identity: &MemoryCardEntryIdentity,
    path: &Path,
) -> Option<IdentityEvidence> {
    identity
        .product_code
        .as_ref()
        .map(|value| IdentityEvidence {
            kind: if value.starts_with(['B', 'S', 'L', 'U', 'E', 'P']) {
                IdentityKind::Ps1Serial
            } else {
                IdentityKind::Ps2Serial
            },
            status: match identity.confidence {
                MemoryCardIdentityConfidence::ConfirmedIdentity => IdentityStatus::Candidate,
                MemoryCardIdentityConfidence::SupportingEvidence => IdentityStatus::Candidate,
                MemoryCardIdentityConfidence::HeuristicOnly => IdentityStatus::Candidate,
                MemoryCardIdentityConfidence::Unknown => IdentityStatus::Missing,
            },
            value: Some(value.clone()),
            confidence: match identity.confidence {
                MemoryCardIdentityConfidence::ConfirmedIdentity => {
                    IdentityConfidence::StructuredMetadata
                }
                MemoryCardIdentityConfidence::SupportingEvidence => {
                    IdentityConfidence::StructuredMetadata
                }
                MemoryCardIdentityConfidence::HeuristicOnly => IdentityConfidence::FilenameOnly,
                MemoryCardIdentityConfidence::Unknown => IdentityConfidence::Unavailable,
            },
            provenance: IdentityProvenance {
                archive_path: path.to_path_buf(),
                member_path: None,
                member_index: None,
                method: "read-only memory-card entry inspection".into(),
            },
            diagnostic: identity.evidence.join("; "),
        })
}

fn identity_from_name(
    name: &str,
    kind: IdentityKind,
    path: &Path,
    diagnostic: &str,
) -> Option<IdentityEvidence> {
    let value = name
        .split(|character: char| !character.is_ascii_alphanumeric())
        .find(|part| {
            part.len() >= 8 && part.len() <= 16 && part.chars().any(|c| c.is_ascii_digit())
        })?;
    Some(IdentityEvidence {
        kind,
        status: IdentityStatus::Candidate,
        value: Some(value.to_string()),
        confidence: IdentityConfidence::FilenameOnly,
        provenance: IdentityProvenance {
            archive_path: path.to_path_buf(),
            member_path: None,
            member_index: None,
            method: "bounded container-name review evidence".into(),
        },
        diagnostic: diagnostic.into(),
    })
}

fn classify_path(emulator: StateEmulator, path: &Path) -> PersistentStateType {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "mlc01" | "dev_hdd0" | "nand" | "hdd" | "eeprom"
    ) || matches!(
        emulator,
        StateEmulator::Xemu | StateEmulator::Rpcs3 | StateEmulator::Cemu
    ) && matches!(extension.as_str(), "vhd" | "vhdx" | "qcow2" | "img" | "bin")
    {
        return PersistentStateType::NandOrVirtualDisk;
    }
    if matches!(extension.as_str(), "state" | "savestate" | "sta" | "sst" | "uss")
        // RetroArch slots `game.state1`..`game.state999` and `game.state.auto`.
        || extension
            .strip_prefix("state")
            .is_some_and(|slot| !slot.is_empty() && slot.len() <= 3 && slot.bytes().all(|b| b.is_ascii_digit()))
        || (extension == "auto" && name.ends_with(".state.auto"))
    {
        return PersistentStateType::SaveState;
    }
    if matches!(extension.as_str(), "mcr" | "mcd" | "mc2" | "ps2" | "vmu") {
        return PersistentStateType::MemoryCard;
    }
    if emulator == StateEmulator::Mame && extension == "cfg" {
        return PersistentStateType::ConfigBoundState;
    }
    if matches!(emulator, StateEmulator::Hatari | StateEmulator::FsUae)
        && matches!(extension.as_str(), "st" | "msa" | "adf" | "hdf")
    {
        return PersistentStateType::NativeSave;
    }
    // Snes9x: `<rom stem>.srm` battery save (`.rtc` clock beside it) and
    // numbered state slots `<rom stem>.000` to `.009`.
    if emulator == StateEmulator::Snes9x {
        if matches!(extension.as_str(), "srm" | "rtc") {
            return PersistentStateType::NativeSave;
        }
        if extension.len() == 3 && extension.bytes().all(|b| b.is_ascii_digit()) {
            return PersistentStateType::SaveState;
        }
    }
    if emulator == StateEmulator::Ppsspp && name == "savedata" {
        return PersistentStateType::NativeSave;
    }
    if matches!(extension.as_str(), "sav" | "save" | "dat" | "nv" | "nvram") {
        return PersistentStateType::NativeSave;
    }
    if emulator == StateEmulator::Pcsx2 && extension == "psu" {
        return PersistentStateType::NativeSave;
    }
    PersistentStateType::Unknown
}

/// What a file in RetroArch's save folder is when it is not a game's save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreData {
    /// A core's settings, log or cache: not saved progress, never listed.
    SettingsOrCache,
    /// A console's own system files a core keeps (the GameCube's SRAM, the
    /// Wii's system and network data): shown as system storage, not one
    /// game's save.
    ConsoleSystem,
    /// A file of a kind EmuWiz does not know: listed as unknown, no restore.
    Unrecognised,
}

/// `None` for a file of a kind games save in: it is listed as before.
fn retroarch_core_data(root: &Path, path: &Path) -> Option<CoreData> {
    // A root may be the file itself (a save confirmed by a witnessed session
    // is read again on its own): then it is judged by its own name.
    let relative = match path.strip_prefix(root) {
        Ok(inside) if inside.as_os_str().is_empty() => path.file_name().map_or(path, Path::new),
        Ok(inside) => inside,
        Err(_) => path,
    };
    let inside: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let (folders, name) = inside.split_at(inside.len().saturating_sub(1));
    let name = name.first().map_or("", String::as_str);
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    // Folders cores keep whole saves in, whatever the files are called: the
    // PSP's memory stick SAVEDATA (data, PARAM.SFO and icons belong together),
    // WHDLoad's per-game saves, the NVRAM folders of MAME-based cores and
    // Citra's SD card. Checked first, so no other rule can hide them.
    if folders
        .iter()
        .any(|folder| matches!(folder.as_str(), "savedata" | "whdsaves" | "nvram" | "sdmc"))
    {
        return None;
    }
    // The kinds of file RetroArch's cores keep a game's progress in (battery
    // saves, N64 paks, Saturn and Dreamcast backup memory, GameCube saves,
    // ScummVM's numbered saves) and save states; anything else is unknown.
    let save_like = matches!(
        extension,
        "srm"
            | "sav"
            | "save"
            | "rtc"
            | "eep"
            | "mpk"
            | "sra"
            | "fla"
            | "ram"
            | "bkr"
            | "bcr"
            | "smpc"
            | "nv"
            | "nvram"
            | "dat"
            | "gci"
            | "bin"
            | "vmu"
            | "mcd"
            | "mcr"
            | "mc2"
            | "psv"
            | "ps2"
            | "hi"
            | "highs"
            | "nvr"
            | "ngf"
            | "ldci"
            | "flash"
            | "dsv"
            | "dsg"
            | "eeprom"
            | "sto"
            | "state"
            | "auto"
    ) || extension
        .strip_prefix("state")
        .is_some_and(|slot| slot.bytes().all(|b| b.is_ascii_digit()))
        || (extension.len() == 3
            && extension.starts_with('s')
            && extension[1..].bytes().all(|b| b.is_ascii_digit()))
        // DOSBox Pure keeps a game's saved changes in `<game>.pure.zip`.
        || name.ends_with(".pure.zip");
    // Caches are never progress, wherever they are.
    if matches!(
        extension,
        "uidcache" | "cache" | "vkshadercache" | "shadercache"
    ) {
        return Some(CoreData::SettingsOrCache);
    }
    // Settings are dropped only where cores keep them: a MAME-based core's
    // own `cfg` folder (`<core>/cfg`) and the Dolphin core's `User` folders
    // below. Never the first folder under the save folder, nor at any depth:
    // with "sort saves by content folder" a game folder may be called
    // anything (even "dump" or "cache"). A loose settings-type file elsewhere is listed as unknown
    // (a PICO-8 core keeps cart data in `<game>.p8d.txt`), never hidden.
    let settings_folder = |folder: &str| {
        matches!(
            folder,
            "config" | "cfg" | "cache" | "shadercache" | "logs" | "dump" | "screenshots"
        )
    };
    let user = folders.iter().position(|folder| folder == "user");
    // Dolphin's own settings and cache folders hold no saves at all (its
    // shader caches are `.bin`); elsewhere a file of a save kind is never
    // dropped, even in a folder with a settings-like name.
    if user.is_some_and(|at| folders.get(at + 1).is_some_and(|f| settings_folder(f)))
        || (!save_like && folders.len() == 2 && folders[1] == "cfg")
    {
        return Some(CoreData::SettingsOrCache);
    }
    // The Dolphin core's own `User` folder: GameCube card saves (`.gci`, or a
    // card folder) and a Wii game's `title/<kind>/<id>/data` are saves; the
    // rest of `GC` and `Wii` belongs to the console.
    if let Some(user) = user {
        match folders.get(user + 1).map(String::as_str) {
            Some("gc") => {
                // Dolphin's whole-card files (`MemoryCardA.USA.raw`) are the
                // GameCube's default save, like a PS1 card; `SRAM.raw` is the
                // console's clock and settings.
                let card = extension == "gci"
                    || (extension == "raw" && name.starts_with("memorycard"))
                    || folders[user + 2..].iter().any(|f| f.starts_with("card "));
                return (!card).then_some(CoreData::ConsoleSystem);
            }
            Some("wii") => {
                let rest = &folders[user + 2..];
                let game_data = rest.len() >= 4
                    && rest[0] == "title"
                    && rest[1] != "00000001"
                    && rest[3] == "data";
                return (!game_data).then_some(CoreData::ConsoleSystem);
            }
            _ => {}
        }
    }
    // A core's own support files beside the saves (the Amiga core's WHDLoad
    // boot folder, the PSP's SYSTEM folder): the console's, not a game's.
    if folders.first().is_some_and(|f| f == "whdload")
        || (folders.first().is_some_and(|f| f == "psp")
            && folders.get(1).is_some_and(|f| f == "system"))
    {
        return Some(CoreData::ConsoleSystem);
    }
    (!save_like).then_some(CoreData::Unrecognised)
}

fn portability_for(state_type: PersistentStateType, has_identity: bool) -> PortabilityClass {
    match state_type {
        PersistentStateType::NativeSave if has_identity => PortabilityClass::SafeToCopy,
        PersistentStateType::NativeSave => PortabilityClass::NeedsReview,
        PersistentStateType::MemoryCard => PortabilityClass::CopyWithMetadata,
        PersistentStateType::SaveState => PortabilityClass::EmulatorBound,
        PersistentStateType::NandOrVirtualDisk => PortabilityClass::NeedsReview,
        PersistentStateType::ConfigBoundState => PortabilityClass::NeedsReview,
        PersistentStateType::CloudManaged | PersistentStateType::Unknown => {
            PortabilityClass::DoNotTouch
        }
    }
}

fn is_memory_card_candidate(path: &Path, emulator: StateEmulator) -> bool {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(extension.as_str(), "mcr" | "mcd" | "mc2" | "ps2")
        || matches!(emulator, StateEmulator::DuckStation | StateEmulator::Pcsx2)
            && extension.is_empty()
}

fn is_system_container_root(path: &Path, emulator: StateEmulator) -> bool {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(name.as_str(), "mlc01" | "dev_hdd0" | "nand")
        || matches!(emulator, StateEmulator::Xemu) && matches!(name.as_str(), "hdd" | "eeprom")
}

fn should_record_directory(root: &PersistentStateRoot, path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // RetroArch's saves and states are always files. Its sort-by-core and
    // sort-by-content-folder settings only make plain folders (`saves/Gambatte`)
    // to hold them: a folder is not a save.
    (root.state_type_hint.is_some() && root.emulator != StateEmulator::RetroArch)
        || matches!(
            name.as_str(),
            "savedata" | "states" | "savestates" | "nvram" | "cfg" | "mlc01" | "dev_hdd0"
        )
}

fn should_record_unknown(path: &Path) -> bool {
    path.file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| {
            name.starts_with("save") || name.starts_with("state") || name.starts_with("card")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn numbered_and_automatic_states_are_states_and_only_those() {
        for name in [
            "Game.state",
            "Game.state1",
            "Game.state42",
            "Game.state999",
            "Game.state.auto",
            "Game_1.uss",
        ] {
            assert_eq!(
                classify_path(StateEmulator::RetroArch, Path::new(name)),
                PersistentStateType::SaveState,
                "{name}"
            );
        }
        for name in [
            "Game.state1000",
            "Game.statex",
            "Game.auto",
            "Game.srm.auto",
            "Game.stated",
        ] {
            assert_ne!(
                classify_path(StateEmulator::RetroArch, Path::new(name)),
                PersistentStateType::SaveState,
                "{name}"
            );
        }
    }

    /// Owner 2026-12-25: the Save Centre listed "DSUClient", "Dolphin" and
    /// "FreeLook" as game saves: the RetroArch Dolphin core's settings files
    /// in RetroArch's save folder. Settings and caches are no save; the
    /// console's own files are system storage; an unknown kind is listed as
    /// unknown with no restore; real saves stay saves.
    #[test]
    fn a_cores_settings_in_the_retroarch_save_folder_are_never_game_saves() {
        let directory = tempdir().unwrap();
        let saves = directory.path();
        let file = |relative: &str| {
            let path = saves.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"made-up").unwrap();
            path
        };
        let settings = [
            file("User/Config/DSUClient.ini"),
            file("User/Config/Dolphin.ini"),
            file("User/Config/FreeLook.ini"),
        ];
        let cache = file("User/Cache/GZLE01.uidcache");
        let shader = file("User/Cache/Shaders/vulkan-pipeline.bin");
        let sram = file("User/GC/SRAM.raw");
        let wii_system = file("User/Wii/shared2/sys/SYSCONF");
        let card_save = file("User/GC/USA/Card A/01-GZLE-gczelda2.gci");
        let wii_save = file("User/Wii/title/00010000/534d4e45/data/banner.bin");
        let battery = file("Gem Gem.srm");
        let odd = file("Gem Gem.xyz");
        // Shapes of a real RetroArch save folder: arcade NVRAM, a Neo Geo
        // Pocket flash save, WHDLoad high scores, a PSP memory-stick save with
        // its PARAM.SFO and icon, a CD-i NVRAM folder; and beside them the
        // Amiga core's WHDLoad boot files, the PSP's system folder and caches.
        let real_saves = [
            file("Gem Gem.nvr"),
            file("Gem Pocket.ngf"),
            file("WHDSaves/GemGame/GemGame.highs"),
            file("PSP/SAVEDATA/ULUS00000-0000-0000/PARAM.SFO"),
            file("PSP/SAVEDATA/ULUS00000-0000-0000/ICON0.PNG"),
            file("PSP/SAVEDATA/ULUS00000-0000-0000/DATA.BIN"),
            file("same_cdi/nvram/Gem Gem (Europe)/cdimono1"),
            // Independent review 2026-12-25: Dolphin's whole GameCube card, a
            // save in a content folder that happens to be called "config",
            // DeSmuME, PrBoom, DOSBox Pure and Citra's SD card.
            file("User/GC/MemoryCardA.USA.raw"),
            file("config/Gem Gem.srm"),
            file("dump/Gem Gem.srm"),
            file("Gem Gem.dsv"),
            file("Gem Gem.dsg"),
            file("Gem Gem.pure.zip"),
            file("Citra/sdmc/Nintendo 3DS/0/0/title/00040000/0/data/00000001/save"),
        ];
        // A settings-type file outside the places cores keep settings is listed
        // as unknown, never hidden (PICO-8 cart data is `<game>.p8d.txt`).
        let loose = [
            file("Gem Gem.p8d.txt"),
            file("Gem Gem.cfg"),
            file("cache/Gem Gem.xyz"),
        ];
        let core_support = [file("WHDLoad/C/WHDLoad"), file("PSP/SYSTEM/ppsspp.dat")];
        let more_settings = [
            file("PSP/SYSTEM/CACHE/ULUS00000.vkshadercache"),
            file("same_cdi/cfg/cdimono1"),
        ];
        let root = PersistentStateRoot::configured(
            StateEmulator::RetroArch,
            saves,
            Some(PersistentStateType::NativeSave),
        );
        let inventory = inventory_persistent_state(&[root]);
        let of = |path: &Path| {
            inventory
                .records
                .iter()
                .find(|r| r.path == path)
                .map(|r| (r.state_type, r.portability_class))
        };
        for path in settings
            .iter()
            .chain([&cache, &shader])
            .chain(&more_settings)
        {
            assert_eq!(of(path), None, "not a save: {}", path.display());
        }
        for path in [&sram, &wii_system].into_iter().chain(&core_support) {
            assert_eq!(
                of(path).map(|(kind, _)| kind),
                Some(PersistentStateType::NandOrVirtualDisk),
                "{}",
                path.display()
            );
        }
        for path in [&card_save, &wii_save, &battery]
            .into_iter()
            .chain(&real_saves)
        {
            assert_eq!(
                of(path).map(|(kind, _)| kind),
                Some(PersistentStateType::NativeSave),
                "{}",
                path.display()
            );
        }
        for path in [&odd].into_iter().chain(&loose) {
            assert_eq!(
                of(path),
                Some((PersistentStateType::Unknown, PortabilityClass::DoNotTouch)),
                "{}",
                path.display()
            );
        }
    }

    /// RetroArch sorts saves into a folder per core: the folder is not a
    /// second "save" beside the file inside it (Save Centre counted 2 where
    /// the game's own page counted 1).
    #[test]
    fn a_retroarch_sort_folder_is_not_a_save_but_its_files_are() {
        let directory = tempdir().unwrap();
        let sorted = directory.path().join("Gambatte");
        fs::create_dir(&sorted).unwrap();
        fs::write(sorted.join("zelda.srm"), b"battery").unwrap();
        fs::write(sorted.join("zelda.state1"), b"state").unwrap();
        for hint in [
            Some(PersistentStateType::NativeSave),
            Some(PersistentStateType::SaveState),
            None,
        ] {
            let root =
                PersistentStateRoot::configured(StateEmulator::RetroArch, directory.path(), hint);
            let inventory = inventory_persistent_state(&[root]);
            let paths: Vec<_> = inventory.records.iter().map(|r| r.path.clone()).collect();
            assert!(
                !paths.contains(&sorted),
                "the sort folder is not a record: {paths:?}"
            );
            // The files inside are still found: a state by its name, and the
            // battery save through the hint the saves root is given.
            assert!(paths.contains(&sorted.join("zelda.state1")), "{paths:?}");
            if hint == Some(PersistentStateType::NativeSave) {
                assert!(paths.contains(&sorted.join("zelda.srm")), "{paths:?}");
            }
        }
        // Another emulator's hinted root still records the directories it saves as.
        let root = PersistentStateRoot::configured(
            StateEmulator::Ppsspp,
            directory.path(),
            Some(PersistentStateType::NativeSave),
        );
        assert!(
            inventory_persistent_state(&[root])
                .records
                .iter()
                .any(|r| r.path == sorted)
        );
    }

    /// Owner 2026-12-26: each record says how EmuWiz knows what it is. A
    /// card by its own format marks (a VMU by its root block, not its size);
    /// its saves by the card's directory, with no warning of their own; a
    /// file with no mark EmuWiz checks by its emulator folder and name.
    #[test]
    fn each_record_says_how_it_was_recognised() {
        let directory = tempdir().unwrap();
        let save = directory.path().join("game.sav");
        fs::write(&save, b"native-save").unwrap();
        let ps1 = directory.path().join("card.mcd");
        fs::write(&ps1, crate::memory_card_inventory::tests::fixture()).unwrap();
        let vmu = directory.path().join("vmu_save_A1.bin");
        fs::write(&vmu, crate::memory_card_manager::vmu::tests::test_card()).unwrap();
        let roots = [
            PersistentStateRoot::configured(StateEmulator::DuckStation, directory.path(), None),
            PersistentStateRoot::configured(
                StateEmulator::Flycast,
                &vmu,
                Some(PersistentStateType::MemoryCard),
            ),
        ];
        let inventory = inventory_persistent_state(&roots);
        let find = |path: &Path, state_type: PersistentStateType, inside: bool| {
            inventory
                .records
                .iter()
                .find(|record| {
                    record.path == path
                        && record.state_type == state_type
                        && record.container_path.is_some() == inside
                })
                .unwrap_or_else(|| panic!("{path:?} {state_type:?}: {:?}", inventory.records))
        };
        let plain = find(&save, PersistentStateType::NativeSave, false);
        assert!(
            plain.provenance.ends_with(FOLDER_PROVENANCE),
            "{}",
            plain.provenance
        );
        let card = find(&ps1, PersistentStateType::MemoryCard, false);
        assert!(
            card.provenance
                .contains("PS1 memory card by its own format mark")
        );
        assert!(card.warnings.is_empty(), "{:?}", card.warnings);
        let entry = find(&ps1, PersistentStateType::NativeSave, true);
        assert!(entry.provenance.ends_with(CARD_ENTRY_PROVENANCE));
        let vmu_card = find(&vmu, PersistentStateType::MemoryCard, false);
        assert!(
            vmu_card
                .provenance
                .contains("Dreamcast VMU by its own format mark")
        );
        assert!(vmu_card.warnings.is_empty(), "{:?}", vmu_card.warnings);
    }

    #[test]
    fn inventory_is_read_only_and_classifies_state_types() {
        let directory = tempdir().unwrap();
        let save = directory.path().join("game.sav");
        let state = directory.path().join("slot0.state");
        fs::write(&save, b"native-save").unwrap();
        fs::write(&state, b"savestate").unwrap();
        let before = (
            fs::metadata(&save).unwrap().len(),
            fs::metadata(&state).unwrap().len(),
        );
        let root =
            PersistentStateRoot::configured(StateEmulator::DuckStation, directory.path(), None);
        let inventory = inventory_persistent_state(&[root]);
        assert!(inventory.read_only);
        assert!(
            inventory
                .records
                .iter()
                .any(|record| record.state_type == PersistentStateType::NativeSave)
        );
        assert!(
            inventory
                .records
                .iter()
                .any(|record| record.state_type == PersistentStateType::SaveState)
        );
        assert_eq!(
            before,
            (
                fs::metadata(&save).unwrap().len(),
                fs::metadata(&state).unwrap().len()
            )
        );
    }

    #[test]
    fn configured_flatpak_and_custom_roots_are_preserved() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("PSP/SAVEDATA/ULUS12345");
        fs::create_dir_all(&path).unwrap();
        let file = path.join("PARAM.SFO");
        fs::File::create(&file)
            .unwrap()
            .write_all(b"synthetic")
            .unwrap();
        let mut root = PersistentStateRoot::configured(
            StateEmulator::Ppsspp,
            directory.path(),
            Some(PersistentStateType::NativeSave),
        );
        root.path_origin = StatePathOrigin::Flatpak;
        root.effective_from_configuration = true;
        let inventory = inventory_persistent_state(&[root]);
        assert!(
            inventory
                .records
                .iter()
                .all(|record| record.source_path_origin == StatePathOrigin::Flatpak)
        );
        assert!(
            inventory
                .records
                .iter()
                .any(|record| record.path.ends_with("PARAM.SFO"))
        );
    }

    #[test]
    fn ambiguous_identity_is_not_promoted_to_safe_native_save() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("ULUS12345.sav"), b"save").unwrap();
        let root = PersistentStateRoot::configured(StateEmulator::Ppsspp, directory.path(), None);
        let inventory = inventory_persistent_state(&[root]);
        let record = inventory
            .records
            .iter()
            .find(|record| record.path.ends_with("ULUS12345.sav"))
            .unwrap();
        assert_eq!(record.portability_class, PortabilityClass::NeedsReview);
    }

    #[test]
    fn missing_root_is_reported_without_creation() {
        let directory = tempdir().unwrap();
        let missing = directory.path().join("does-not-exist");
        let inventory = inventory_persistent_state(&[PersistentStateRoot::configured(
            StateEmulator::Mame,
            &missing,
            None,
        )]);
        assert!(inventory.records.is_empty());
        assert!(!missing.exists());
        assert!(
            inventory
                .warnings
                .iter()
                .any(|warning| warning.contains("does-not-exist"))
        );
    }

    #[test]
    fn system_containers_are_not_flattened() {
        let directory = tempdir().unwrap();
        let mlc = directory.path().join("mlc01");
        fs::create_dir_all(mlc.join("usr/save/00050000")).unwrap();
        fs::write(mlc.join("usr/save/00050000/save.dat"), b"opaque").unwrap();
        let inventory = inventory_persistent_state(&[PersistentStateRoot::configured(
            StateEmulator::Cemu,
            &mlc,
            None,
        )]);
        assert_eq!(inventory.records.len(), 1);
        assert_eq!(
            inventory.records[0].state_type,
            PersistentStateType::NandOrVirtualDisk
        );
    }

    #[test]
    fn multiple_installations_and_version_context_are_preserved() {
        let directory = tempdir().unwrap();
        let save = directory.path().join("save.dat");
        fs::write(&save, b"save").unwrap();
        let mut first = PersistentStateRoot::configured(
            StateEmulator::Pcsx2,
            &save,
            Some(PersistentStateType::NativeSave),
        );
        first.installation = Some(StateInstallation {
            installation_id: "native-old".into(),
            executable: None,
            version: Some("1.6.0".into()),
            profile: Some("default".into()),
            firmware_context: Some("BIOS-A".into()),
            selected: false,
        });
        let mut second = first.clone();
        second.installation = Some(StateInstallation {
            installation_id: "flatpak-new".into(),
            executable: None,
            version: Some("2.0.0".into()),
            profile: Some("default".into()),
            firmware_context: Some("BIOS-B".into()),
            selected: true,
        });
        second.path_origin = StatePathOrigin::Flatpak;
        let inventory = inventory_persistent_state(&[first, second]);
        assert_eq!(inventory.records.len(), 2);
        assert!(
            inventory
                .records
                .iter()
                .any(|record| record.emulator_version.as_deref() == Some("1.6.0"))
        );
        assert!(inventory.records.iter().any(|record| {
            record
                .selected_installation
                .as_ref()
                .is_some_and(|item| item.selected)
        }));
    }

    /// ORACLE: a drive mounted INSIDE a save folder is read as its own root.
    /// Silent, it holds up nothing and the outer saves are listed; one that
    /// was mounted there and has gone is named as disconnected (its saves
    /// kept), never walked as an empty folder.
    #[test]
    fn a_drive_mounted_inside_a_save_folder_is_read_on_its_own() {
        use crate::bounded_paths::{PathGate, Storage, with_gate};
        use crate::repair::duplicate_storage::StorageMap;
        use std::time::{Duration, Instant};
        let home = tempfile::tempdir().unwrap();
        let saves = home.path().join("saves");
        let inner = saves.join("usb");
        let gone = saves.join("usb2");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir_all(&gone).unwrap();
        fs::write(saves.join("a.srm"), b"a").unwrap();
        let gate = std::sync::Arc::new(PathGate::with(
            StorageMap::from_mountinfo(&format!(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:53 / {} rw - nfs4 a:/x rw\n",
                inner.display()
            )),
            Duration::from_millis(200),
            Duration::MAX,
        ));
        let mut known = std::collections::BTreeMap::new();
        known.insert(gone.clone(), gone.clone());
        gate.remember_mounts(known);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let _ = gate.ask(&inner.join("x"), move || held.recv().is_ok());
        let started = Instant::now();
        let found = with_gate(&gate, || {
            inventory_persistent_state(&[PersistentStateRoot::configured(
                StateEmulator::RetroArch,
                saves.clone(),
                Some(PersistentStateType::NativeSave),
            )])
        });
        assert!(started.elapsed() < Duration::from_secs(2), "held up");
        assert!(
            found
                .records
                .iter()
                .any(|record| record.path == saves.join("a.srm"))
        );
        assert!(
            !found
                .records
                .iter()
                .any(|record| record.path.starts_with(&inner))
        );
        let noted = gate.not_answering();
        assert!(
            noted.contains(&(inner.clone(), Storage::NotAnswering)),
            "{noted:?}"
        );
        assert!(
            noted.contains(&(gone.clone(), Storage::Disconnected)),
            "{noted:?}"
        );
        let _ = release.send(());
    }
}
