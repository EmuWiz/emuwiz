//! Disc orders the player confirmed by hand.
//!
//! When no catalogue verifies a multi-disc game, the player may say "these
//! files are discs 1..N of one game, in this order". That statement is kept
//! here and is never evidence of identity: a confirmed set is not verified,
//! not proven and not a complete set in the topology sense. It is labelled
//! [`PLAYER_CONFIRMED_LABEL`] wherever it is shown, and the launch composer
//! accepts it for a playlist only through [`player_confirmed_launchable`].
//!
//! A confirmation is bound to the files it names: each disc, and each file a
//! CUE or GDI sheet references, by path, size and modification time. When
//! one of them is missing or different, the confirmation no longer counts
//! until the player confirms again. A catalogue-verified set for the same
//! files always wins; the confirmation is then kept but not used.
//!
//! Confirmations live in one owner-only file beside the library database,
//! not in it: a row in `media_topology_evidence` would mark every Discovery
//! import as modified and so refuse its Undo. The file holds paths and file
//! facts only.
use super::model::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Release key namespace of every set built from a confirmation.
pub const PLAYER_CONFIRMED_NAMESPACE: &str = "player-confirmed";
/// How a confirmed set is named to the player. Never "verified".
pub const PLAYER_CONFIRMED_LABEL: &str = "Confirmed by you";
/// The store's file name, beside the library database.
pub const PLAYER_CONFIRMED_STORE_FILE: &str = "player-confirmed-disc-orders.json";
/// The most discs one confirmation may name.
pub const MAX_CONFIRMED_DISCS: usize = 32;

const STORE_VERSION: u64 = 1;
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ORDERS: usize = 4096;
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_RETRY: Duration = Duration::from_millis(25);
const LOCKED: &str = "the confirmed disc orders";

/// One file a confirmation is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmedFile {
    pub path: PathBuf,
    pub size: u64,
    /// Modification time as (seconds, nanoseconds) since the Unix epoch.
    pub modified: Option<(u64, u32)>,
}

impl ConfirmedFile {
    /// The file as it is now. Only a regular file that is not a link counts.
    pub fn capture(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() || path.to_str().is_none() {
            return Err(format!(
                "{} cannot be recorded: its path is not absolute or not plain text",
                path.display()
            ));
        }
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("{} could not be read ({error})", path.display()))?;
        if !metadata.file_type().is_file() {
            return Err(format!(
                "{} is not an ordinary file, so it cannot be confirmed as a disc",
                path.display()
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
            size: metadata.len(),
            modified: metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|since| (since.as_secs(), since.subsec_nanos())),
        })
    }

    /// Whether the file is still the one that was confirmed.
    pub fn still_matches(&self) -> bool {
        Self::capture(&self.path).is_ok_and(|now| now == *self)
    }
}

/// "These files are discs 1..N of one game, in this order", as the player
/// confirmed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerConfirmedOrder {
    /// The discs, first disc first.
    pub discs: Vec<ConfirmedFile>,
    /// Every file a CUE or GDI disc references, in disc order.
    pub companions: Vec<ConfirmedFile>,
    /// When the player confirmed it (UTC).
    pub confirmed_at: String,
    /// The set's own id, chosen once when it is first confirmed and kept
    /// when its discs are renamed or moved and confirmed again (#774,
    /// ORACLE condition 1): the playlist, and so its save, is named after
    /// it, never after a path. Absent in confirmations written before it
    /// existed; those keep the id their paths gave them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_id: Option<String>,
}

/// Most confirmations kept after they were removed or replaced, only so a
/// set confirmed again (after a rename, a move or Remove confirmation) gets
/// its id back.
const MAX_RETIRED: usize = 64;

fn new_set_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "a new id for the set could not be made".to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn plain_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_sheet(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
        })
}

impl PlayerConfirmedOrder {
    /// Binds `discs`, in the order given, to the files as they are now.
    /// Reads file metadata and each sheet's own text; hashes nothing.
    pub fn capture(discs: &[PathBuf]) -> Result<Self, String> {
        if discs.len() < 2 {
            return Err("a disc order needs at least two discs".into());
        }
        if discs.len() > MAX_CONFIRMED_DISCS {
            return Err(format!(
                "a disc order can name at most {MAX_CONFIRMED_DISCS} discs"
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        if let Some(repeated) = discs.iter().find(|disc| !seen.insert(disc.as_path())) {
            return Err(format!(
                "{} is listed twice; each disc can appear once",
                repeated.display()
            ));
        }
        let mut captured = Vec::with_capacity(discs.len());
        let mut companions = Vec::new();
        for disc in discs {
            captured.push(ConfirmedFile::capture(disc)?);
            if is_sheet(disc) {
                let listed =
                    crate::ingestion::disc_sheet::inspect_listed_sheet(disc).map_err(|error| {
                        format!("{} is incomplete or unsafe ({error})", disc.display())
                    })?;
                for companion in listed {
                    companions.push(ConfirmedFile::capture(&companion)?);
                }
            }
        }
        Ok(Self {
            discs: captured,
            companions,
            confirmed_at: crate::database::now_utc_string(),
            set_id: Some(new_set_id()?),
        })
    }

    /// The discs in the confirmed order.
    pub fn disc_paths(&self) -> Vec<PathBuf> {
        self.discs.iter().map(|disc| disc.path.clone()).collect()
    }

    /// Whether `path` is one of the confirmed discs.
    pub fn names(&self, path: &Path) -> bool {
        self.discs.iter().any(|disc| disc.path == path)
    }

    /// The first file that is missing or no longer the one confirmed. `None`
    /// while the confirmation still counts. Looks at files.
    pub fn changed_file(&self) -> Option<&Path> {
        self.discs
            .iter()
            .chain(&self.companions)
            .find(|file| !file.still_matches())
            .map(|file| file.path.as_path())
    }

    /// Stable id of this set: its own id, or for a confirmation written
    /// before ids existed, the one its disc paths gave it.
    pub fn key(&self) -> String {
        if let Some(id) = self.set_id.as_deref().filter(|id| plain_id(id)) {
            return id.to_string();
        }
        let mut hash = Sha256::new();
        for disc in &self.discs {
            hash.update(disc.path.as_os_str().as_encoded_bytes());
            hash.update([0]);
        }
        hash.finalize()
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Whether `self` is `earlier` confirmed again, in any order: the same
    /// number of discs, each paired with a different earlier disc of the same
    /// size that is either at the same path (a file that changed in place) or,
    /// when it was renamed or moved, has the same modification time while
    /// nothing is left at its old path. Putting the discs in another order
    /// keeps the set's id. Reads only file metadata.
    fn continues(&self, earlier: &PlayerConfirmedOrder) -> bool {
        if self.discs.len() != earlier.discs.len() {
            return false;
        }
        let mut paired = vec![false; earlier.discs.len()];
        // Discs still at their own path first, so a moved disc of the same
        // size cannot take the place of one that stayed put.
        let mut unpaired = Vec::new();
        for now in &self.discs {
            match earlier.discs.iter().enumerate().position(|(index, then)| {
                !paired[index] && now.size == then.size && now.path == then.path
            }) {
                Some(index) => paired[index] = true,
                None => unpaired.push(now),
            }
        }
        unpaired.into_iter().all(|now| {
            let found = earlier.discs.iter().enumerate().position(|(index, then)| {
                !paired[index]
                    && now.size == then.size
                    && now.modified == then.modified
                    && std::fs::symlink_metadata(&then.path).is_err()
            });
            found.map(|index| paired[index] = true).is_some()
        })
    }
}

/// Whether `set` was built from a player's confirmation.
pub fn is_player_confirmed_set(set: &MediaSet) -> bool {
    set.identity.key.namespace == PLAYER_CONFIRMED_NAMESPACE
}

/// Whether the launch composer may order a playlist from `set` although it is
/// not a verified complete set: it is a player-confirmed set exactly as
/// [`player_confirmed_set`] builds one. Says nothing about the files being
/// unchanged; callers check [`PlayerConfirmedOrder::changed_file`] first, and
/// the playlist's own re-checks apply as for every set.
pub fn player_confirmed_launchable(set: &MediaSet) -> bool {
    is_player_confirmed_set(set)
        && !set.identity.verified
        && set.state == MediaSetState::UnverifiedSet
        && set.members.len() >= 2
        && set.conflicts.iter().all(|conflict| !conflict.blocking)
        && set.members.iter().enumerate().all(|(index, member)| {
            member
                .ordinal
                .as_ref()
                .is_some_and(|ordinal| usize::from(ordinal.number) == index + 1)
                && matches!(member.representations.as_slice(), [only]
                    if only.record.availability == MediaAvailability::Observed
                        && only.record.source.archive_member.is_none())
        })
}

/// A name for a confirmed set, from its own file names: what they share,
/// without a trailing disc word. Never taken from a catalogue or online.
pub fn player_confirmed_title(set: &MediaSet) -> String {
    let stems = set
        .members
        .iter()
        .flat_map(|member| &member.representations)
        .filter_map(|representation| {
            representation
                .record
                .source
                .path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    shared_title(&stems)
}

fn shared_title(stems: &[String]) -> String {
    let Some(first) = stems.first() else {
        return "Multi-disc game".into();
    };
    let mut shared = first.chars().count();
    for stem in &stems[1..] {
        shared = shared.min(
            first
                .chars()
                .zip(stem.chars())
                .take_while(|(a, b)| a == b)
                .count(),
        );
    }
    let prefix = first.chars().take(shared).collect::<String>();
    let tidy = |text: &str| {
        text.trim_end_matches(|c: char| !c.is_alphanumeric() && c != ')')
            .to_string()
    };
    let mut title = tidy(&prefix);
    for word in ["disc", "disk", "tape", "side", "cd"] {
        let lower = title.to_lowercase();
        if lower.ends_with(word)
            && title.len() == lower.len()
            && !lower[..lower.len() - word.len()]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
        {
            title.truncate(title.len() - word.len());
            title = tidy(&title);
            break;
        }
    }
    // A disc word inside a bracket ("Quest (EU - Disc 1)") leaves the bracket
    // open once it is taken off: close it, so the title is whole.
    let open = title.matches('(').count();
    let closed = title.matches(')').count();
    if open > closed {
        title.extend(std::iter::repeat_n(')', open - closed));
    }
    if title.chars().count() < 3 {
        first.clone()
    } else {
        title
    }
}

/// What the Confirm dialog must say plainly before the player confirms:
/// file names that look like different releases, or that carry the same disc
/// number twice. The player may still confirm. `names` are the files' own
/// names without their extension, in the proposed order.
pub fn confirm_warnings(names: &[String], family: Option<MediaFamily>) -> Vec<String> {
    let evidence = names
        .iter()
        .map(|name| super::naming::filename_evidence(name, family))
        .collect::<Vec<_>>();
    let mut warnings = Vec::new();
    let distinct = |pick: fn(&MediaEvidence) -> Option<&String>| {
        evidence
            .iter()
            .filter_map(pick)
            .map(|value| value.to_lowercase())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let regions = distinct(|e| e.variant.region.as_ref());
    let revisions = distinct(|e| e.variant.revision.as_ref());
    let mut differing = Vec::new();
    if regions.len() > 1 {
        differing.push(format!(
            "regions {}",
            regions.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if revisions.len() > 1 {
        differing.push(format!(
            "revisions {}",
            revisions.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if !differing.is_empty() {
        warnings.push(format!(
            "These files look like different releases: their names carry {}.",
            differing.join(" and ")
        ));
    }
    let mut numbers = std::collections::BTreeSet::new();
    if let Some(repeated) = evidence
        .iter()
        .filter_map(|e| e.ordinal.as_ref().map(|ordinal| ordinal.number))
        .find(|number| !numbers.insert(*number))
    {
        warnings.push(format!("Two of these files are named as disc {repeated}."));
    }
    warnings
}

/// The set a confirmation stands for. `records` describe the confirmed discs
/// as the library knows them, one per disc in the confirmed order. `None`
/// unless they are exactly those files, on one system and of one media
/// family. Does not look at files.
pub fn player_confirmed_set(
    order: &PlayerConfirmedOrder,
    records: &[MediaRecord],
) -> Option<MediaSet> {
    if order.discs.len() < 2 || order.discs.len() != records.len() {
        return None;
    }
    let first = records.first()?;
    let platform = first.platform.clone()?;
    let family = first.family?;
    if records.iter().zip(&order.discs).any(|(record, disc)| {
        record.source.path != disc.path
            || record.source.archive_member.is_some()
            || record.platform.as_deref() != Some(platform.as_str())
            || record.family != Some(family)
    }) {
        return None;
    }
    let unit = match family {
        MediaFamily::Optical => OrdinalUnit::Disc,
        MediaFamily::Floppy => OrdinalUnit::Disk,
        MediaFamily::Tape => OrdinalUnit::Tape,
    };
    let count = u16::try_from(records.len()).ok()?;
    let provenance = Provenance::new(EvidenceKind::Metadata, PLAYER_CONFIRMED_NAMESPACE);
    let identity = MediaSetIdentity {
        key: IdentityKey::new(PLAYER_CONFIRMED_NAMESPACE, order.key()),
        provenance: vec![provenance.clone()],
        verified: false,
    };
    let expected = ExpectedCount { count, unit };
    let members = records
        .iter()
        .zip(1..=count)
        .map(|(record, number)| {
            let ordinal = MediaOrdinal { number, unit };
            let mut evidence = MediaEvidence::new(EvidenceKind::Metadata, PLAYER_CONFIRMED_NAMESPACE);
            evidence.release = Some(identity.key.clone());
            evidence.ordinal = Some(ordinal.clone());
            evidence.role = Some(MediaRole::GameMedia);
            evidence.expected_count = Some(expected.clone());
            evidence.notes.push(format!(
                "The player confirmed this file as {unit:?} {number} of {count} on {}; no catalogue verified it",
                order.confirmed_at
            ));
            MediaSetMember {
                id: format!("{PLAYER_CONFIRMED_NAMESPACE}-{number}"),
                ordinal: Some(ordinal.clone()),
                role: MediaRole::GameMedia,
                sides: Default::default(),
                side_layout: SideLayout::Unknown,
                representations: vec![MediaRepresentation {
                    record: MediaRecord {
                        source: record.source.clone(),
                        platform: Some(platform.clone()),
                        family: Some(family),
                        format: record.format.clone(),
                        availability: MediaAvailability::Observed,
                        evidence: vec![evidence],
                        warnings: Vec::new(),
                    },
                    release_identity: Some(identity.clone()),
                    media_identity: None,
                    ordinal: Some(ordinal),
                    side: None,
                    role: MediaRole::GameMedia,
                    variant: ReleaseVariant::default(),
                    expected_count: Some((expected.clone(), provenance.clone())),
                    side_layout: SideLayout::Unknown,
                    expected_sides: Default::default(),
                    confidence: MediaSetConfidence::Unverified,
                    conflicts: Vec::new(),
                }],
            }
        })
        .collect();
    Some(MediaSet {
        identity,
        platform: Some(platform),
        family: Some(family),
        variant: ReleaseVariant::default(),
        members,
        expected_count: Some((expected, provenance)),
        state: MediaSetState::UnverifiedSet,
        confidence: MediaSetConfidence::Unverified,
        conflicts: Vec::new(),
        warnings: vec![
            "The disc order was confirmed by the player; no catalogue verified it".into(),
        ],
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreFile {
    version: u64,
    orders: Vec<PlayerConfirmedOrder>,
    /// Removed or replaced confirmations, newest last; see [`MAX_RETIRED`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retired: Vec<PlayerConfirmedOrder>,
}

/// The player's confirmations on disk. Every call opens files: use it from a
/// background worker, never from the interface thread.
///
/// A file that is a link, unreadable, damaged or written by a newer EmuWiz is
/// never replaced, renamed or repaired: confirmations are then unavailable,
/// with the reason, until the player acts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerConfirmedStore {
    path: PathBuf,
}

impl PlayerConfirmedStore {
    /// The store that belongs to the library database at `database`.
    pub fn beside_database(database: &Path) -> Self {
        Self {
            path: database.with_file_name(PLAYER_CONFIRMED_STORE_FILE),
        }
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every saved confirmation, whether or not its files are unchanged.
    /// `Err` is the plain reason confirmations are unavailable.
    pub fn load(&self) -> Result<Vec<PlayerConfirmedOrder>, String> {
        self.load_file().map(|file| file.orders)
    }

    fn load_file(&self) -> Result<StoreFile, String> {
        let unavailable = |why: String| {
            format!(
                "Your confirmed disc orders are unavailable: {} {why}. EmuWiz has not changed that file.",
                self.path.display()
            )
        };
        let metadata = match std::fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StoreFile {
                    version: STORE_VERSION,
                    orders: Vec::new(),
                    retired: Vec::new(),
                });
            }
            Err(error) => return Err(unavailable(format!("could not be read ({error})"))),
        };
        if !metadata.file_type().is_file() {
            return Err(unavailable(
                "is a link or not an ordinary file, so it is not read".into(),
            ));
        }
        if metadata.len() > MAX_STORE_BYTES {
            return Err(unavailable("is larger than EmuWiz reads".into()));
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let mut bytes = Vec::new();
        options
            .open(&self.path)
            .and_then(|file| file.take(MAX_STORE_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|error| unavailable(format!("could not be read ({error})")))?;
        if bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(unavailable("is larger than EmuWiz reads".into()));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| unavailable("is damaged and cannot be understood".into()))?;
        match value.get("version").and_then(serde_json::Value::as_u64) {
            Some(STORE_VERSION) => {}
            Some(version) if version > STORE_VERSION => {
                return Err(unavailable(
                    "was written by a newer EmuWiz than this one".into(),
                ));
            }
            _ => return Err(unavailable("is damaged and cannot be understood".into())),
        }
        let file: StoreFile = serde_json::from_value(value)
            .map_err(|_| unavailable("is damaged and cannot be understood".into()))?;
        if file.orders.len() > MAX_ORDERS
            || file.retired.len() > MAX_RETIRED
            || file.orders.iter().chain(&file.retired).any(|order| {
                order.discs.len() < 2
                    || order.discs.len() > MAX_CONFIRMED_DISCS
                    || order
                        .discs
                        .iter()
                        .chain(&order.companions)
                        .any(|file| !file.path.is_absolute())
            })
        {
            return Err(unavailable("is damaged and cannot be understood".into()));
        }
        Ok(file)
    }

    /// Saves `order`, replacing any confirmation that names one of its discs.
    /// Read-modify-write under the store's lock, so two EmuWiz windows cannot
    /// lose each other's confirmation.
    /// A set confirmed again after its discs were renamed, moved or changed
    /// in place, or after Remove confirmation, keeps its earlier id, so its
    /// playlist and save keep their name.
    pub fn confirm(&self, mut order: PlayerConfirmedOrder) -> Result<(), String> {
        self.change_all(|orders, retired| {
            if let Some(earlier) = orders
                .iter()
                .chain(retired.iter().rev())
                .find(|earlier| order.continues(earlier))
            {
                order.set_id = Some(earlier.key());
            }
            let key = order.key();
            // Replaced: a confirmation naming any of these discs, and the
            // one this continues (same id, its discs renamed or moved away).
            let (replaced, kept): (Vec<_>, Vec<_>) =
                std::mem::take(orders).into_iter().partition(|saved| {
                    saved.key() == key || order.discs.iter().any(|disc| saved.names(&disc.path))
                });
            *orders = kept;
            retired.retain(|old| old.key() != key);
            retire(retired, replaced.into_iter().filter(|old| old.key() != key));
            if orders.len() >= MAX_ORDERS {
                return Err("there are too many confirmed disc orders to add another".into());
            }
            orders.push(order);
            Ok(true)
        })
        .map(|_| ())
    }

    /// Removes the confirmation(s) naming any of `discs`: the undo of
    /// [`Self::confirm`]. `Ok(false)` when there was none.
    pub fn remove(&self, discs: &[PathBuf]) -> Result<bool, String> {
        self.change_all(|orders, retired| {
            let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(orders)
                .into_iter()
                .partition(|saved| discs.iter().any(|disc| saved.names(disc)));
            *orders = kept;
            let changed = !removed.is_empty();
            retire(retired, removed);
            Ok(changed)
        })
    }

    fn change(
        &self,
        edit: impl FnOnce(&mut Vec<PlayerConfirmedOrder>) -> Result<bool, String>,
    ) -> Result<bool, String> {
        self.change_all(|orders, _| edit(orders))
    }

    fn change_all(
        &self,
        edit: impl FnOnce(
            &mut Vec<PlayerConfirmedOrder>,
            &mut Vec<PlayerConfirmedOrder>,
        ) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or("the confirmed disc orders have no folder to be saved in")?;
        let _lock = StoreLock::acquire(&self.path.with_extension("lock"), parent, LOCKED)?;
        // Read under the lock. An unavailable file stops here, unchanged.
        let StoreFile {
            mut orders,
            mut retired,
            ..
        } = self.load_file()?;
        if !edit(&mut orders, &mut retired)? {
            return Ok(false);
        }
        let text = serde_json::to_string_pretty(&StoreFile {
            version: STORE_VERSION,
            orders,
            retired,
        })
        .map_err(|error| format!("the confirmed disc orders could not be written ({error})"))?;
        let exists = std::fs::symlink_metadata(&self.path).is_ok();
        let written = if exists {
            // Replaces the regular file `load` just read, keeping its mode.
            crate::atomic_write_text(&self.path, &text)
        } else {
            // First save: created owner-only, never over anything.
            crate::atomic_text::create_new_private(&self.path, text.as_bytes())
        };
        written
            .map_err(|error| format!("the confirmed disc orders could not be saved ({error})"))?;
        Ok(true)
    }
}

/// Keeps `old` for id continuity only, newest last, at most [`MAX_RETIRED`].
fn retire(
    retired: &mut Vec<PlayerConfirmedOrder>,
    old: impl IntoIterator<Item = PlayerConfirmedOrder>,
) {
    retired.extend(old);
    let excess = retired.len().saturating_sub(MAX_RETIRED);
    retired.drain(..excess);
}

/// Appended to a database backup's file name: the confirmations as they were
/// when that backup was made. Never itself a database backup.
pub const BACKUP_SIDECAR_SUFFIX: &str = ".player-confirmed-disc-orders.json";

/// Where the confirmations that go with the database backup `backup` are kept.
pub fn backup_sidecar_of(backup: &Path) -> PathBuf {
    let mut name = backup.as_os_str().to_os_string();
    name.push(BACKUP_SIDECAR_SUFFIX);
    PathBuf::from(name)
}

/// Copies the confirmations belonging to the library database `database`
/// beside its finished backup `backup`, owner-only and never over anything.
/// `Ok(None)` when there are none to copy. An error never concerns the
/// database backup itself, which is complete without this.
pub fn back_up_confirmations(database: &Path, backup: &Path) -> Result<Option<usize>, String> {
    let store = PlayerConfirmedStore::beside_database(database);
    if matches!(
        std::fs::symlink_metadata(store.path()),
        Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
    ) {
        return Ok(None);
    }
    let orders = {
        let parent = store
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or("the confirmed disc orders have no folder")?;
        let _lock = StoreLock::acquire(&store.path.with_extension("lock"), parent, LOCKED)?;
        store.load()?
    };
    if orders.is_empty() {
        return Ok(None);
    }
    let count = orders.len();
    let text = serde_json::to_string_pretty(&StoreFile {
        version: STORE_VERSION,
        orders,
        retired: Vec::new(),
    })
    .map_err(|error| format!("the confirmed disc orders could not be copied ({error})"))?;
    crate::atomic_text::create_new_private(&backup_sidecar_of(backup), text.as_bytes()).map_err(
        |error| {
            format!("the confirmed disc orders could not be copied beside the backup ({error})")
        },
    )?;
    Ok(Some(count))
}

/// What restoring the database backup `backup` did with the confirmations
/// kept beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoredConfirmations {
    /// The backup has no confirmations beside it.
    NoneInBackup,
    /// This many were put back; `kept` of the backup's were left as the
    /// current file already has them (the current file always wins).
    Restored { added: usize, kept: usize },
    /// Nothing was changed, and why. The backup's copy is still at `sidecar`.
    NotApplied { reason: String, sidecar: PathBuf },
}

impl RestoredConfirmations {
    /// One plain sentence for the restore result; empty when there is
    /// nothing to say.
    pub fn sentence(&self) -> String {
        let orders = |count: usize| {
            if count == 1 {
                "1 confirmed disc order".to_string()
            } else {
                format!("{count} confirmed disc orders")
            }
        };
        match self {
            Self::NoneInBackup => String::new(),
            Self::Restored { added: 0, kept } => format!(
                "Your {} from this backup were already in place; none was changed.",
                orders(*kept)
            ),
            Self::Restored { added, kept: 0 } => format!("{} restored.", orders(*added)),
            Self::Restored { added, kept } => format!(
                "{} restored; {kept} more were already in place and left as they are.",
                orders(*added)
            ),
            Self::NotApplied { reason, sidecar } => format!(
                "The backup's confirmed disc orders were not restored: {reason} The backup's copy is still at {}.",
                sidecar.display()
            ),
        }
    }
}

/// The exact content of one saved confirmation, for telling later whether
/// it is still as it was.
fn fingerprint(order: &PlayerConfirmedOrder) -> String {
    let bytes = serde_json::to_vec(order).unwrap_or_default();
    Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// After the database backup `backup` was restored over `database`: puts
/// back the confirmations kept beside that backup. Additive only: a
/// confirmation naming a disc the current file already has an entry for is
/// left as the current file has it, and an unreadable current file is left
/// untouched. Also returns the fingerprint of each entry it added, for the
/// restore's receipt: [`undo_restored_confirmations`] takes them.
pub fn restore_confirmations(
    database: &Path,
    backup: &Path,
) -> (RestoredConfirmations, Vec<String>) {
    let sidecar = backup_sidecar_of(backup);
    if matches!(
        std::fs::symlink_metadata(&sidecar),
        Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
    ) {
        return (RestoredConfirmations::NoneInBackup, Vec::new());
    }
    let not_applied = |reason: String| {
        (
            RestoredConfirmations::NotApplied {
                reason,
                sidecar: sidecar.clone(),
            },
            Vec::new(),
        )
    };
    let from_backup = match PlayerConfirmedStore::at(&sidecar).load() {
        Ok(orders) => orders,
        Err(reason) => return not_applied(reason),
    };
    let total = from_backup.len();
    let mut added = Vec::new();
    let saved = PlayerConfirmedStore::beside_database(database).change(|orders| {
        for order in from_backup {
            if !order
                .discs
                .iter()
                .any(|disc| orders.iter().any(|saved| saved.names(&disc.path)))
                && orders.len() < MAX_ORDERS
            {
                added.push(fingerprint(&order));
                orders.push(order);
            }
        }
        Ok(!added.is_empty())
    });
    match saved {
        Ok(_) => (
            RestoredConfirmations::Restored {
                added: added.len(),
                kept: total - added.len(),
            },
            added,
        ),
        Err(reason) => not_applied(reason),
    }
}

/// What rolling a restore back did with the confirmations that restore had
/// added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoneConfirmations {
    /// The restore had added none.
    NoneAdded,
    /// `removed` were taken out again; `kept` stay because they are no
    /// longer exactly as the restore added them (changed, confirmed again
    /// or already removed by the player).
    Undone { removed: usize, kept: usize },
    /// Nothing was changed, and why.
    NotApplied { reason: String },
}

impl UndoneConfirmations {
    /// One plain sentence for the rollback result; empty when there is
    /// nothing to say.
    pub fn sentence(&self) -> String {
        let orders = |count: usize| {
            if count == 1 {
                "1 confirmed disc order".to_string()
            } else {
                format!("{count} confirmed disc orders")
            }
        };
        match self {
            Self::NoneAdded => String::new(),
            Self::Undone { removed, kept: 0 } => format!(
                "{} that the restore had added {} removed again.",
                orders(*removed),
                if *removed == 1 { "was" } else { "were" }
            ),
            Self::Undone { removed, kept } => format!(
                "{} that the restore had added {} removed again; {kept} {} kept because {} changed since.",
                orders(*removed),
                if *removed == 1 { "was" } else { "were" },
                if *kept == 1 { "was" } else { "were" },
                if *kept == 1 { "it" } else { "they" }
            ),
            Self::NotApplied { reason } => format!(
                "The confirmed disc orders that the restore had added were left in place: {reason}"
            ),
        }
    }
}

/// The undo of [`restore_confirmations`]: removes only the entries whose
/// fingerprint is in `added` and that are therefore still exactly as that
/// restore added them. Every other entry stays: those there before, those
/// added later, and any the player changed or confirmed again since.
pub fn undo_restored_confirmations(database: &Path, added: &[String]) -> UndoneConfirmations {
    if added.is_empty() {
        return UndoneConfirmations::NoneAdded;
    }
    let mut removed = 0;
    let result = PlayerConfirmedStore::beside_database(database).change(|orders| {
        let before = orders.len();
        orders.retain(|order| !added.contains(&fingerprint(order)));
        removed = before - orders.len();
        Ok(removed > 0)
    });
    match result {
        Ok(_) => UndoneConfirmations::Undone {
            removed,
            kept: added.len().saturating_sub(removed),
        },
        Err(reason) => UndoneConfirmations::NotApplied { reason },
    }
}

/// An exclusive advisory lock on the store's own lock file, released when
/// dropped or when the process ends.
pub(crate) struct StoreLock {
    _file: std::fs::File,
}

impl StoreLock {
    /// `what` names the store's content in the refusals.
    pub(crate) fn acquire(path: &Path, parent: &Path, what: &str) -> Result<Self, String> {
        let refused = |error: std::io::Error| format!("{what} could not be locked ({error})");
        if !parent.is_dir() {
            return Err(format!(
                "the folder for {what} is missing: {}",
                parent.display()
            ));
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let file = options.open(path).map_err(refused)?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match try_lock(&file) {
                Ok(true) => return Ok(Self { _file: file }),
                Ok(false) if Instant::now() < deadline => std::thread::sleep(LOCK_RETRY),
                Ok(false) => {
                    return Err(format!("another EmuWiz window is saving {what}; try again"));
                }
                Err(error) => return Err(refused(error)),
            }
        }
    }
}

#[cfg(unix)]
fn try_lock(file: &std::fs::File) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `file` is an open descriptor owned by the caller for the whole
    // call; `flock` neither retains it nor touches memory.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN || code == libc::EINTR => {
            Ok(false)
        }
        _ => Err(error),
    }
}

#[cfg(not(unix))]
fn try_lock(_file: &std::fs::File) -> std::io::Result<bool> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "locking is not supported on this system",
    ))
}

#[cfg(test)]
#[path = "player_confirmed_tests.rs"]
mod tests;
