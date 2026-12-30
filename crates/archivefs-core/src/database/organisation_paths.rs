//! Exact, journal-bound catalogue moves. No scans, registration or migrations.
//! The SQLite writer lock spans the filesystem syscall. Commit failure leaves
//! the sealed entry in flight; reconciliation retries only this bound identity.
use super::library_file::{LibraryFile, LibraryFilesystem, put_there_by_emuwiz};
use super::*;
use crate::catalogue_health::SourceRootBinding;
use crate::dat::rename_apply::model::{RenameTransaction, TransactionEntry, TransactionOperation};
use crate::plain_reason::Refusal;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::rc::Rc;

#[path = "organisation_leftover.rs"]
pub(crate) mod leftover;
#[path = "organisation_paths_relocated.rs"]
mod relocated;
pub(crate) use relocated::Landed;

const KEY: &str = "organisation_catalogue_v1";
/// The entry key carrying a catalogue binding, for the transformation engine,
/// which stores the binding in its own immutable plan.
pub(crate) const CATALOGUE_BINDING_KEY: &str = KEY;
/// Marks a set member (CUE/GDI track, M3U disc) that moves with its lead in
/// the same transaction: `{"lead": "<lead source path>"}`.
pub const COMPANION_KEY: &str = "organisation_companion_v1";
/// Every file of a disc set (bound or not) names its set's lead here, so
/// Apply and Undo can keep the set whole: `{"lead": "<lead source path>"}`.
pub const DISC_SET_KEY: &str = "organisation_disc_set_v1";

/// The disc set `entry` belongs to (its lead's source path), if any.
pub(crate) fn disc_set_of(entry: &TransactionEntry) -> Option<String> {
    entry
        .unknown
        .get(DISC_SET_KEY)?
        .get("lead")?
        .as_str()
        .map(str::to_string)
}
/// Marks a game the person picked that the library has no row for (for
/// example a disc set outside a PlayStation folder): it moves with no
/// catalogue path to change.
pub const UNCATALOGUED_KEY: &str = "organisation_uncatalogued_v1";
/// A RetroArch save or save state renamed with its game (Blue Rename): a
/// plain file outside the library, with no row or catalogue binding.
pub const SAVE_KEY: &str = "organisation_retroarch_save_v1";
/// Optional request, set by the platform-correction workflow before binding:
/// `{"platform": "<canonical id>", "source": "verified_dat" | "header_identity"}`.
/// The new assignment commits in the same SQLite transaction as the path
/// change and Undo restores the assignment that was current at bind time.
pub const PLATFORM_CHANGE_KEY: &str = "organisation_platform_v1";
const PLATFORM_CHANGE_SOURCES: [&str; 2] = [VERIFIED_DAT_PLATFORM_SOURCE, "header_identity"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct PlatformChange {
    platform: String,
    source: String,
    /// The `platform_assignments` row current at bind time, if any.
    previous: Option<i64>,
}

#[derive(Deserialize)]
struct PlatformChangeRequest {
    platform: String,
    source: String,
}

fn current_assignment(
    c: &Connection,
    archive: i64,
) -> std::result::Result<Option<(i64, String, String)>, String> {
    c.query_row(
        "SELECT id,platform,source FROM platform_assignments WHERE archive_id=?1 AND is_current=1",
        [archive],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(|e| e.to_string())
}
// Scan-run discovery rows and immutable import receipts retain observed paths.
// Current MAME member evidence remains at its observed path, so it cannot
// silently acquire authority for a different archive/location.
const PROJECTIONS: [(&str, &str); 1] = [("dat_set_audit_results", "archive_path")];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Association {
    folder: i64,
    root: PathBuf,
    root_identity: SourceRootBinding,
    relative: Vec<u8>,
    absolute: Vec<u8>,
}
impl Association {
    /// Whether the source folder is still the recorded one. A restart may
    /// give its drive another number.
    fn root_unchanged(&self) -> bool {
        self.root_now().is_some()
    }
    /// The source folder as it is now, if it is still the recorded one.
    fn root_now(&self) -> Option<SourceRootBinding> {
        SourceRootBinding::inspect(&self.root).filter(|now| now.same_storage(&self.root_identity))
    }
}

const OTHER_LIBRARY_FILE: &str = "this change was recorded in a different library file (its \
    identity changed), and EmuWiz has no record of putting the present one there, so it does not \
    touch it. If you replaced the library file yourself, put the earlier one back and try again. \
    Your games stay where they are";

fn live_library(path: &Path) -> std::result::Result<LibraryFile, String> {
    LibraryFile::at(path).map_err(|e| {
        Refusal::NotSaved.say(format!(
            "catalogue database unavailable; recovery required: {e}"
        ))
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Binding {
    database: PathBuf,
    device: u64,
    inode: u64,
    /// Absent in older journals and where the filesystem has no identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filesystem: Option<LibraryFilesystem>,
    archive: i64,
    old: Association,
    new: Association,
    projections: Vec<Vec<i64>>,
    fingerprint: bool,
    #[serde(default)]
    platform: Option<PlatformChange>,
    /// Saved catalogue checks of this exact file that move with it. Empty
    /// (and absent from older journals) means none: the check then stays at
    /// the old path and the game must be checked again, as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    proofs: Vec<ProofCarry>,
    /// Saved whole-disc checks of a disc set whose sheet this entry is, and
    /// which moves whole in the same transaction ([`DiscSetCarry`]).
    #[serde(
        default,
        rename = "disc_set_carry_v1",
        skip_serializing_if = "Vec::is_empty"
    )]
    disc_sets: Vec<DiscSetCarry>,
    /// Set when the person chose to keep the library title as it is: the
    /// rename (and its Undo) then leave the title alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep_title: bool,
    /// What a scan had noted of a file that is gone, at the new name, where
    /// the library lists nothing: this move drops it, and its Undo puts it
    /// back. Absent when there was none, and from older journals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left_note: Option<ScanNote>,
}

/// The columns of a `scan_fingerprints` row, without its place.
type ScanNote = serde_json::Map<String, serde_json::Value>;

/// Why a move does not drop a note its preview did not see.
const SCANNED_SINCE: &str =
    "a scan note not in the journal is at the destination path (scan_fingerprints)";

/// One saved whole-disc check (`disc_members` non-empty, the sheet first)
/// of a disc set that moves whole, names unchanged (owner decision
/// 2026-11-23). The chain, each link failing closed (the check then stays
/// where it was, stale, and the game must be checked again):
/// 1. Bind (preview): every member's full-content proof was taken by the
///    preview first; the check is then unchanged for every member (device,
///    inode, size, modification and change time), so the hashed content is
///    the checked content.
/// 2. Just before Apply/Undo: every member is still unchanged at the path
///    being moved ([`current_disc_set_checks`]).
/// 3. After a complete Apply/Undo only ([`carry_disc_set_checks`]): each
///    moved member is the same object, read in full again with the same
///    content and observed stable; then, in one compare-and-swap on the
///    stored facts, every member's fingerprint is re-pointed. Recovery and
///    partial runs carry nothing. The verification state never changes.
/// 4. A sheet whose text the rename itself rewrote with the new names
///    ([`follow_rewritten_sheets`]): the check follows only while the sheet
///    holds exactly the bytes the journal recorded for that rewrite, made
///    from exactly the bytes the preview proved, and every other file of the
///    disc is unchanged. Undo asks the same of the original bytes. The files
///    of the disc itself are never read again for this.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct DiscSetCarry {
    row: i64,
    /// In the check's `disc_members` order: the path recorded at bind time
    /// (the member's source) and its captured proof.
    members: Vec<DiscMemberCarry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct DiscMemberCarry {
    path: PathBuf,
    proof: ProofCarry,
}

/// One saved catalogue check (`library_dat_identities` row) whose recorded
/// file is the very object this move renames (owner decision 2026-11-22: an
/// EmuWiz-controlled rename or Undo keeps a valid check; it never makes one).
///
/// The chain, each link failing closed (the check then stays where it was
/// and the game must be checked again, as under #420):
/// 1. Bind (preview): the check is unchanged for this object - device,
///    inode, size, modification AND change time - after the preview captured
///    the file's full-content proof (`sha256`).
/// 2. Begin (Apply/Undo, catalogue write lock held, just before the rename):
///    the check is still unchanged at the path being renamed. Recovery after
///    an interruption carries nothing.
/// 3. The executor re-reads the whole file before and after the rename and
///    requires the same object and content (`identity_matches`).
/// 4. Commit: the renamed file is observed, read in full again (same object
///    and content), and observed again with identical results; only then is
///    the check re-pointed to the new path and the new change time.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ProofCarry {
    row: i64,
    device: u64,
    inode: u64,
    size_bytes: u64,
    modified_unix_seconds: i64,
    modified_nanoseconds: i64,
    /// The full-content proof the transaction captured (hex SHA-256).
    sha256: String,
}

impl ProofCarry {
    /// The recorded outer-file check in `facts`, if it describes this object
    /// at `path`. A check of one member inside a zip/7z moves with the
    /// archive (owner item 2, 2026-11-23): its freshness is the outer
    /// archive's `audit_file`, and the whole archive is read again and must
    /// be byte-identical, so every member is too. A disc set never moves this
    /// way: it is several files, carried only as a whole set.
    fn recorded(
        &self,
        facts: &serde_json::Value,
        path: &Path,
    ) -> Option<crate::identity_source::hashing::FileFingerprint> {
        let empty = |key: &str| match facts.get(key) {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::Array(items)) => items.is_empty(),
            Some(_) => false,
        };
        if !empty("disc_members") {
            return None;
        }
        let proof: crate::identity_source::hashing::FileFingerprint =
            serde_json::from_value(facts.get("audit_file")?.clone()).ok()?;
        (proof.path == path && self.describes(&proof)).then_some(proof)
    }

    /// Whether `path` holds this object with this content now: observed,
    /// read in full (no leaf link followed), and observed again unchanged.
    /// Returns that observation, bound to the verified content.
    fn verified_at(&self, path: &Path) -> Option<crate::identity_source::hashing::FileFingerprint> {
        use crate::identity_source::hashing::FileFingerprint;
        if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
            return None;
        }
        let before = FileFingerprint::observe(path)?;
        let content = crate::dat::rename_apply::identity::capture_identity(path).ok()?;
        let after = FileFingerprint::observe(path)?;
        let same_content = content.kind == crate::dat::rename_apply::model::ObjectKind::RegularFile
            && content.dev == self.device
            && content.ino == self.inode
            && content.size_bytes == self.size_bytes
            && content
                .freshness
                .as_ref()
                .is_some_and(|f| hex_of(&f.sha256) == self.sha256);
        (before == after && before.path == path && same_content && self.describes(&before))
            .then_some(before)
    }

    fn describes(&self, proof: &crate::identity_source::hashing::FileFingerprint) -> bool {
        proof.size_bytes == self.size_bytes
            && proof.modified_unix_seconds == Some(self.modified_unix_seconds)
            && proof.object.is_some_and(|object| {
                object.device == self.device
                    && object.inode == self.inode
                    && object.modified_nanoseconds == self.modified_nanoseconds
            })
    }
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The saved single-file checks of `archive` that are current for exactly
/// the object `entry` captured (its content proof was taken first, so an
/// unchanged check now means that content is the content that was hashed).
fn carried_proofs(
    c: &Connection,
    archive: i64,
    entry: &TransactionEntry,
) -> std::result::Result<Vec<ProofCarry>, String> {
    use crate::dat::library_identity_summary::DiscFileState;
    let identity = &entry.identity;
    if proof_of(0, identity).is_none() {
        return Ok(Vec::new());
    }
    let mut stmt = c
        .prepare("SELECT id,facts_json FROM library_dat_identities WHERE archive_id=?1 ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([archive], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut carried = Vec::new();
    for (row, bytes) in rows {
        let Some(carry) = proof_of(row, identity) else {
            continue;
        };
        let Ok(facts) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(proof) = carry.recorded(&facts, &entry.source_path)
            && DiscFileState::of(&proof) == DiscFileState::Unchanged
        {
            carried.push(carry);
        }
    }
    Ok(carried)
}

/// The content proof a preview captured for a regular file, for `row`.
fn proof_of(
    row: i64,
    identity: &crate::dat::rename_apply::model::ObjectIdentity,
) -> Option<ProofCarry> {
    let freshness = identity.freshness.as_ref()?;
    if identity.kind != crate::dat::rename_apply::model::ObjectKind::RegularFile {
        return None;
    }
    let modified = freshness
        .modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(ProofCarry {
        row,
        device: identity.dev,
        inode: identity.ino,
        size_bytes: identity.size_bytes,
        modified_unix_seconds: identity.modified_unix,
        modified_nanoseconds: i64::from(modified.subsec_nanos()),
        sha256: hex_of(&freshness.sha256),
    })
}

/// The disc set lead a set file names (`COMPANION_KEY`), if any.
fn lead_of(entry: &TransactionEntry) -> Option<PathBuf> {
    entry
        .unknown
        .get(COMPANION_KEY)?
        .get("lead")?
        .as_str()
        .map(PathBuf::from)
}

/// The recorded `disc_members` of a check, when it has any.
fn disc_members_of(
    facts: &serde_json::Value,
) -> Option<Vec<crate::identity_source::hashing::FileFingerprint>> {
    let members: Vec<crate::identity_source::hashing::FileFingerprint> =
        serde_json::from_value(facts.get("disc_members")?.clone()).ok()?;
    (!members.is_empty()).then_some(members)
}

/// Bind: the saved whole-disc checks of `archive` that `entry` (a disc-set
/// sheet moving as its set's lead) can carry: every member is a file of the
/// same set in this transaction, a regular file whose preview proof matches
/// the check, and the check is unchanged for every member now.
fn disc_set_proofs(
    c: &Connection,
    archive: i64,
    entry: &TransactionEntry,
    all: &[TransactionEntry],
) -> std::result::Result<Vec<DiscSetCarry>, String> {
    use crate::dat::library_identity_summary::DiscFileState;
    // The lead, or a disc of a playlist: its files move with the same lead.
    let Some(lead) = lead_of(entry) else {
        return Ok(Vec::new());
    };
    let mut stmt = c
        .prepare("SELECT id,facts_json FROM library_dat_identities WHERE archive_id=?1 ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([archive], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut carried = Vec::new();
    'rows: for (row, bytes) in rows {
        let Some(recorded) = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .as_ref()
            .and_then(disc_members_of)
        else {
            continue;
        };
        if recorded[0].path != entry.source_path {
            continue;
        }
        let mut members = Vec::new();
        for fingerprint in &recorded {
            let Some(member) = all.iter().find(|e| e.source_path == fingerprint.path) else {
                continue 'rows;
            };
            let Some(proof) = proof_of(row, &member.identity) else {
                continue 'rows;
            };
            if !matches!(member.operation, TransactionOperation::RenameMove)
                || lead_of(member).as_ref() != Some(&lead)
                || !fs::symlink_metadata(&fingerprint.path).is_ok_and(|m| m.is_file())
                || !proof.describes(fingerprint)
                || DiscFileState::of(fingerprint) != DiscFileState::Unchanged
            {
                continue 'rows;
            }
            members.push(DiscMemberCarry {
                path: fingerprint.path.clone(),
                proof,
            });
        }
        carried.push(DiscSetCarry { row, members });
    }
    Ok(carried)
}

/// For each member of `carry`: the path it moves from and to in this
/// transaction (`reverse` for Undo), or `None` if any member is not a
/// rename of this transaction.
fn disc_moves(
    carry: &DiscSetCarry,
    transaction: &RenameTransaction,
    reverse: bool,
) -> Option<
    Vec<(
        PathBuf,
        PathBuf,
        crate::dat::rename_apply::model::EntryState,
    )>,
> {
    carry
        .members
        .iter()
        .map(|member| {
            let entry = transaction
                .entries
                .iter()
                .find(|e| e.source_path == member.path)?;
            if !matches!(entry.operation, TransactionOperation::RenameMove) {
                return None;
            }
            let (from, to) = if reverse {
                (&entry.destination_path, &entry.source_path)
            } else {
                (&entry.source_path, &entry.destination_path)
            };
            Some((from.clone(), to.clone(), entry.state))
        })
        .collect()
}

/// The journal's record of the rewrite of the sheet `member`, when it was
/// made from the very bytes the preview proved.
fn rewrite_of<'a>(
    member: &DiscMemberCarry,
    transaction: &'a RenameTransaction,
) -> Option<(&'a TransactionEntry, SheetHashes<'a>)> {
    let entry = transaction
        .entries
        .iter()
        .find(|entry| entry.source_path == member.path)?;
    let recorded = entry
        .unknown
        .get(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)?;
    let hashes = SheetHashes {
        original: recorded.get("original_sha256")?.as_str()?,
        rewritten: recorded.get("rewritten_sha256")?.as_str()?,
    };
    (hashes.original == member.proof.sha256).then_some((entry, hashes))
}

struct SheetHashes<'a> {
    original: &'a str,
    rewritten: &'a str,
}

/// A sheet at `path` that holds exactly the bytes with this SHA-256: its
/// fingerprint now, and those bytes' hashes for the saved check.
fn sheet_holding(
    path: &Path,
    sha256: &str,
) -> Option<(
    crate::identity_source::hashing::FileFingerprint,
    crate::dat::library_identity_summary::LibraryItemHashes,
)> {
    use crate::identity_source::hashing::FileFingerprint;
    use md5::Digest;
    /// As the sheet reader's own limit: a sheet is a small text.
    const LIMIT: u64 = 1024 * 1024;
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() <= LIMIT) {
        return None;
    }
    let before = FileFingerprint::observe(path)?;
    let bytes = fs::read(path).ok()?;
    if crate::dat::rename_apply::sheet_text::digest(&bytes) != sha256
        || FileFingerprint::observe(path)? != before
    {
        return None;
    }
    let mut crc = flate2::Crc::new();
    crc.update(&bytes);
    let hashes = crate::dat::library_identity_summary::LibraryItemHashes {
        size_bytes: Some(bytes.len() as u64),
        crc32: Some(format!("{:08x}", crc.sum())),
        md5: Some(hex_of(&md5::Md5::digest(&bytes))),
        sha1: Some(hex_of(&sha1::Sha1::digest(&bytes))),
        sha256: Some(sha256.to_owned()),
    };
    Some((before, hashes))
}

/// Puts the hashes of a sheet's text as it is now where the saved check holds
/// those of its text before: only the kinds of hash it held already. The
/// catalogue match itself, which came from the disc as checked, stays.
fn put_sheet_hashes(
    facts: &mut serde_json::Value,
    member: usize,
    now: &crate::dat::library_identity_summary::LibraryItemHashes,
) -> std::result::Result<(), String> {
    let now = serde_json::to_value(now).map_err(|e| e.to_string())?;
    let put = |held: &mut serde_json::Value| {
        if let (Some(held), Some(now)) = (held.as_object_mut(), now.as_object()) {
            for (kind, value) in held.iter_mut().filter(|(_, value)| !value.is_null()) {
                *value = now.get(kind).cloned().unwrap_or_default();
            }
        }
    };
    if let Some(held) = facts
        .get_mut("disc_member_hashes")
        .and_then(|all| all.get_mut(member))
    {
        put(held);
    }
    // The audited hashes are the sheet's only where the audited file is the
    // sheet: otherwise they are another file's and stay. Asked before the
    // recorded paths are moved.
    let audited = facts.pointer("/audit_file/path");
    if member == 0
        && audited.is_some()
        && audited == facts.pointer("/disc_members/0/path")
        && let Some(held) = facts.get_mut("audited_hashes")
    {
        put(held);
    }
    Ok(())
}

/// After a rename rewrote the sheets of its disc sets: each saved disc check
/// that moved with its files is re-pointed to the rewritten sheet (step 4 of
/// [`DiscSetCarry`]). Anything unexpected leaves the check stale. Returns how
/// many checks follow.
pub(crate) fn follow_rewritten_sheets(transaction: &RenameTransaction) -> usize {
    let mut followed = 0;
    for binding in disc_bindings(transaction) {
        for carry in &binding.disc_sets {
            if follow_rewritten(&binding, carry, transaction) == Ok(true) {
                followed += 1;
            }
        }
    }
    followed
}

fn follow_rewritten(
    binding: &Binding,
    carry: &DiscSetCarry,
    transaction: &RenameTransaction,
) -> std::result::Result<bool, String> {
    use crate::dat::rename_apply::model::EntryState;
    let Some(moves) = disc_moves(carry, transaction, false) else {
        return Ok(false);
    };
    if moves
        .iter()
        .any(|(_, _, state)| *state != EntryState::Applied)
    {
        return Ok(false);
    }
    let mut sheets = Vec::new();
    for (index, (member, (_, to, _))) in carry.members.iter().zip(&moves).enumerate() {
        if let Some((_, hashes)) = rewrite_of(member, transaction) {
            let Some((now, bytes)) = sheet_holding(to, hashes.rewritten) else {
                return Ok(false);
            };
            sheets.push((index, now, bytes));
        }
    }
    if sheets.is_empty() {
        return Ok(false);
    }
    repoint_check(binding, carry, |facts, recorded| {
        // Only the move just made puts the new paths there, after it read
        // every file again.
        let moved_with_us = recorded.iter().zip(&carry.members).zip(&moves).all(
            |((fingerprint, member), (_, to, _))| {
                fingerprint.path == *to && member.proof.describes(fingerprint)
            },
        );
        if !moved_with_us {
            return Ok(None);
        }
        let mut now = recorded.to_vec();
        for (index, sheet, hashes) in &sheets {
            now[*index] = sheet.clone();
            put_sheet_hashes(facts, *index, hashes)?;
        }
        Ok(Some(now))
    })
}

/// Rewrites one saved disc check in a single compare-and-swap on its stored
/// facts. `change` is given the facts and the recorded files, and answers the
/// files to record, or `None` to leave the check as it is.
fn repoint_check(
    binding: &Binding,
    carry: &DiscSetCarry,
    change: impl FnOnce(
        &mut serde_json::Value,
        &[crate::identity_source::hashing::FileFingerprint],
    ) -> std::result::Result<
        Option<Vec<crate::identity_source::hashing::FileFingerprint>>,
        String,
    >,
) -> std::result::Result<bool, String> {
    binding.verify_storage()?;
    let c = open_durable_connection(&binding.database)?;
    c.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| e.to_string())?;
    // Left without COMMIT, the transaction ends with the connection.
    binding.verify_storage()?;
    let stored: Option<Vec<u8>> = c
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE id=?1 AND archive_id=?2",
            params![carry.row, binding.archive],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(stored) = stored else {
        return Ok(false);
    };
    let Ok(mut facts) = serde_json::from_slice::<serde_json::Value>(&stored) else {
        return Ok(false);
    };
    let Some(recorded) = disc_members_of(&facts) else {
        return Ok(false);
    };
    if recorded.len() != carry.members.len() {
        return Ok(false);
    }
    let audit_is_sheet = facts
        .get("audit_file")
        .and_then(|value| {
            serde_json::from_value::<crate::identity_source::hashing::FileFingerprint>(
                value.clone(),
            )
            .ok()
        })
        .is_some_and(|audit| audit.path == recorded[0].path);
    let Some(now) = change(&mut facts, &recorded)? else {
        return Ok(false);
    };
    if !now.iter().all(|now| {
        fs::symlink_metadata(&now.path).is_ok_and(|m| m.is_file()) && now.still_current()
    }) {
        return Ok(false);
    }
    if audit_is_sheet {
        facts["audit_file"] = serde_json::to_value(&now[0]).map_err(|e| e.to_string())?;
    }
    facts["disc_members"] = serde_json::to_value(&now).map_err(|e| e.to_string())?;
    let updated = serde_json::to_vec(&facts).map_err(|e| e.to_string())?;
    let n = c
        .execute(
            "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2 AND facts_json=?3",
            params![updated, carry.row, stored],
        )
        .map_err(|e| e.to_string())?;
    if n != 1 || binding.verify_storage().is_err() {
        return Ok(false);
    }
    c.execute_batch("COMMIT").map_err(|e| e.to_string())?;
    Ok(true)
}

/// Whether the stored check still records every member at its `from` path,
/// as the object the preview proved, or as the sheet the rename rewrote.
fn records_members_at(
    recorded: &[crate::identity_source::hashing::FileFingerprint],
    carry: &DiscSetCarry,
    transaction: &RenameTransaction,
    moves: &[(
        PathBuf,
        PathBuf,
        crate::dat::rename_apply::model::EntryState,
    )],
) -> bool {
    recorded.len() == carry.members.len()
        && recorded.iter().zip(&carry.members).zip(moves).all(
            |((fingerprint, member), (from, _, _))| {
                fingerprint.path == *from
                    && (member.proof.describes(fingerprint)
                        || is_our_rewrite(fingerprint, member, transaction))
            },
        )
}

/// Whether `recorded` is the sheet as the rename rewrote it and the journal
/// identified it afterwards.
fn is_our_rewrite(
    recorded: &crate::identity_source::hashing::FileFingerprint,
    member: &DiscMemberCarry,
    transaction: &RenameTransaction,
) -> bool {
    rewrite_of(member, transaction).is_some_and(|(entry, hashes)| {
        proof_of(0, &entry.identity)
            .is_some_and(|now| now.sha256 == hashes.rewritten && now.describes(recorded))
    })
}

/// The sealed binding of each entry that carries disc-set checks.
fn disc_bindings(transaction: &RenameTransaction) -> Vec<Binding> {
    transaction
        .entries
        .iter()
        .filter_map(|entry| entry.unknown.get(KEY))
        .filter_map(|value| serde_json::from_value::<Binding>(value.clone()).ok())
        .filter(|binding| !binding.disc_sets.is_empty())
        .filter_map(|binding| binding.adopt().ok())
        .collect()
}

/// Just before Apply (or Undo, `reverse`): the bound disc-set checks still
/// unchanged for every member at the path it is about to move from
/// (metadata only, read-only). Only these may be carried afterwards.
pub(crate) fn current_disc_set_checks(transaction: &RenameTransaction, reverse: bool) -> Vec<i64> {
    use crate::dat::library_identity_summary::DiscFileState;
    let mut current = Vec::new();
    for binding in disc_bindings(transaction) {
        let Ok(c) = open_read_only_connection(&binding.database) else {
            continue;
        };
        for carry in &binding.disc_sets {
            let Some(moves) = disc_moves(carry, transaction, reverse) else {
                continue;
            };
            let stored: Option<Vec<u8>> = c
                .query_row(
                    "SELECT facts_json FROM library_dat_identities WHERE id=?1 AND archive_id=?2",
                    params![carry.row, binding.archive],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten();
            let Some(recorded) = stored
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .as_ref()
                .and_then(disc_members_of)
            else {
                continue;
            };
            if records_members_at(&recorded, carry, transaction, &moves)
                && recorded
                    .iter()
                    .all(|fingerprint| DiscFileState::of(fingerprint) == DiscFileState::Unchanged)
            {
                current.push(carry.row);
            }
        }
    }
    current
}

/// After a complete Apply (or Undo, `reverse`): re-points each disc-set
/// check in `current` to the moved files, when every member is proved to be
/// the same object with the same content. Anything else changes nothing
/// (the check stays stale). Returns how many checks moved.
pub(crate) fn carry_disc_set_checks(
    transaction: &RenameTransaction,
    current: &[i64],
    reverse: bool,
) -> usize {
    let mut carried = 0;
    for binding in disc_bindings(transaction) {
        for carry in binding
            .disc_sets
            .iter()
            .filter(|carry| current.contains(&carry.row))
        {
            if carry_disc_set(&binding, carry, transaction, reverse) == Ok(true) {
                carried += 1;
            }
        }
    }
    carried
}

fn carry_disc_set(
    binding: &Binding,
    carry: &DiscSetCarry,
    transaction: &RenameTransaction,
    reverse: bool,
) -> std::result::Result<bool, String> {
    use crate::dat::rename_apply::model::EntryState;
    let done = if reverse {
        EntryState::RolledBack
    } else {
        EntryState::Applied
    };
    let Some(moves) = disc_moves(carry, transaction, reverse) else {
        return Ok(false);
    };
    if moves.iter().any(|(_, _, state)| *state != done) {
        return Ok(false);
    }
    // Every moved file is read in full first, before the catalogue lock.
    let mut moved = Vec::new();
    let mut sheets = Vec::new();
    for (index, (member, (_, to, _))) in carry.members.iter().zip(&moves).enumerate() {
        let rewritten = if reverse {
            rewrite_of(member, transaction)
        } else {
            None
        };
        // Undo put this sheet's original text back, in a new file.
        let now = match rewritten {
            Some((_, hashes)) => sheet_holding(to, hashes.original).map(|(now, bytes)| {
                sheets.push((index, bytes));
                now
            }),
            None => member.proof.verified_at(to),
        };
        match now {
            Some(now) => moved.push(now),
            None => return Ok(false),
        }
    }
    repoint_check(binding, carry, |facts, recorded| {
        // Still the check this move began from.
        if !records_members_at(recorded, carry, transaction, &moves) {
            return Ok(None);
        }
        for (index, hashes) in &sheets {
            put_sheet_hashes(facts, *index, hashes)?;
        }
        Ok(Some(moved))
    })
}

impl Binding {
    fn library(&self) -> LibraryFile {
        LibraryFile {
            device: self.device,
            inode: self.inode,
            filesystem: self.filesystem.clone(),
        }
    }
    /// A sealed binding, made ready for one operation: the library must be
    /// the file it was sealed in, or one EmuWiz itself put there since. From
    /// here on it means exactly the file that is there now, so that one put
    /// there during the operation is noticed ([`Self::verify_storage`]).
    fn adopt(mut self) -> std::result::Result<Self, String> {
        let live = live_library(&self.database)?;
        let sealed = self.library();
        if !sealed.is(&live) && !put_there_by_emuwiz(&self.database, &sealed, &live) {
            return Err(OTHER_LIBRARY_FILE.into());
        }
        self.device = live.device;
        self.inode = live.inode;
        self.filesystem = live.filesystem;
        self.verify_storage()?;
        Ok(self)
    }
    fn verify_storage(&self) -> std::result::Result<(), String> {
        if !self.library().is(&live_library(&self.database)?) {
            return Err(
                Refusal::OtherLibrary.say("catalogue database identity changed; recovery required")
            );
        }
        for a in [&self.old, &self.new] {
            if !a.root_unchanged() {
                return Err(format!(
                    "the drive or folder at {} is not the one this change was recorded on, or \
                     nothing proves that it is. If another drive is connected there, connect the \
                     right one and try again. Otherwise rename the file again to go back to its \
                     old name.{}catalogue source root identity changed",
                    a.root.display(),
                    crate::plain_reason::DETAILS_MARK
                ));
            }
        }
        Ok(())
    }
}

/// The number now of the drive that `entry`'s file was recorded on: one of its
/// source folders had that number then, and is still on the same filesystem.
pub(crate) fn drive_number_now(entry: &TransactionEntry) -> Option<u64> {
    let binding: Binding = serde_json::from_value(entry.unknown.get(KEY)?.clone()).ok()?;
    [&binding.old, &binding.new]
        .into_iter()
        .filter(|a| a.root_identity.device == entry.identity.dev)
        .find_map(|a| a.root_now())
        .map(|now| now.device)
}

/// Puts the numbers the drives have now into the source folders recorded in
/// `entry`. Everything else in the record stays as it is.
pub(crate) fn take_drive_numbers_now(entry: &mut TransactionEntry) {
    let Some(value) = entry.unknown.get_mut(KEY) else {
        return;
    };
    let Ok(binding) = serde_json::from_value::<Binding>(value.clone()) else {
        return;
    };
    for (side, association) in [("old", &binding.old), ("new", &binding.new)] {
        if let Some(now) = association.root_now() {
            value[side]["root_identity"]["device"] = now.device.into();
        }
    }
}

fn row_ids(
    c: &Connection,
    table: &str,
    column: &str,
    path: &[u8],
) -> std::result::Result<Vec<i64>, String> {
    let mut stmt = c
        .prepare(&format!(
            "SELECT id FROM {table} WHERE {column}=?1 ORDER BY id"
        ))
        .map_err(|e| e.to_string())?;
    stmt.query_map([path], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| e.to_string())
}
/// Every archive row's id by its stored absolute path, read once for one
/// grouped Undo. Same answers as
/// `row_ids(c, "archives", "absolute_path_cached", path)`: only BLOB values
/// can equal the BLOB parameter, and each path's ids are in id order.
struct ArchivePaths {
    ids: std::collections::HashMap<Vec<u8>, Vec<i64>>,
}

impl ArchivePaths {
    fn read(c: &Connection) -> std::result::Result<Self, String> {
        let mut stmt = c
            .prepare(
                "SELECT id, absolute_path_cached FROM archives \
                 WHERE typeof(absolute_path_cached) = 'blob' ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        let mut ids: std::collections::HashMap<Vec<u8>, Vec<i64>> =
            std::collections::HashMap::new();
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let id: i64 = row.get(0).map_err(|e| e.to_string())?;
            let path: Vec<u8> = row.get(1).map_err(|e| e.to_string())?;
            ids.entry(path).or_default().push(id);
        }
        Ok(Self { ids })
    }

    fn row_ids(&self, path: &[u8]) -> Vec<i64> {
        self.ids.get(path).cloned().unwrap_or_default()
    }
}

/// Archive ids at `path`: from the per-bind lookup when one is given,
/// otherwise straight from the table.
fn archive_ids(
    c: &Connection,
    paths: Option<&ArchivePaths>,
    path: &[u8],
) -> std::result::Result<Vec<i64>, String> {
    match paths {
        Some(paths) => Ok(paths.row_ids(path)),
        None => row_ids(c, "archives", "absolute_path_cached", path),
    }
}

fn fingerprint(c: &Connection, a: &Association) -> std::result::Result<bool, String> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM scan_fingerprints WHERE source_folder_id=?1 AND relative_path=?2)", params![a.folder, a.relative], |r| r.get(0)).map_err(|e| e.to_string())
}
/// What a scan noted of the file at `a`.
fn scan_note(c: &Connection, a: &Association) -> std::result::Result<Option<ScanNote>, String> {
    use rusqlite::types::ValueRef;
    let mut stmt = c
        .prepare("SELECT * FROM scan_fingerprints WHERE source_folder_id=?1 AND relative_path=?2")
        .map_err(|e| e.to_string())?;
    let columns: Vec<String> = stmt.column_names().map(str::to_string).collect();
    stmt.query_row(params![a.folder, a.relative], |r| {
        let mut note = ScanNote::new();
        for (i, column) in columns.iter().enumerate() {
            let value = match r.get_ref(i)? {
                ValueRef::Integer(n) => n.into(),
                ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned().into(),
                ValueRef::Null => serde_json::Value::Null,
                // Its place, which the move itself records.
                ValueRef::Blob(_) | ValueRef::Real(_) => continue,
            };
            if column != "source_folder_id" {
                note.insert(column.clone(), value);
            }
        }
        Ok(note)
    })
    .optional()
    .map_err(|e| e.to_string())
}

/// Puts a note a move dropped back at `at`. It only saves a later scan some
/// reading, so one that no longer fits is left out and never stops an Undo.
fn put_scan_note_back(c: &Connection, note: &ScanNote, at: &Association) {
    let put = || -> rusqlite::Result<usize> {
        let known: Vec<String> = c
            .prepare("SELECT * FROM scan_fingerprints LIMIT 0")?
            .column_names()
            .filter(|column| note.contains_key(*column))
            .map(str::to_string)
            .collect();
        let mut values: Vec<rusqlite::types::Value> =
            vec![at.folder.into(), at.relative.clone().into()];
        values.extend(known.iter().map(|column| {
            match &note[column] {
                serde_json::Value::String(text) => text.clone().into(),
                other => other
                    .as_i64()
                    .map_or(rusqlite::types::Value::Null, Into::into),
            }
        }));
        c.execute(
            &format!(
                "INSERT OR IGNORE INTO scan_fingerprints(source_folder_id,relative_path{}) VALUES(?,?{})",
                known.iter().map(|column| format!(",{column}")).collect::<String>(),
                ",?".repeat(known.len())
            ),
            rusqlite::params_from_iter(values),
        )
    };
    let _ = put();
}

/// Moves what a scan remembers of a file (its size, date and title) with the
/// file, once the library entry is at `to`. A note already there belongs to a
/// file that is gone: every caller proved that no library entry held the place
/// and that the move filled it, and the next scan reads whatever is there. It
/// goes even when the moved file has no note of its own, because it would
/// describe the wrong file.
fn move_scan_note(
    c: &Connection,
    from: &Association,
    to: &Association,
) -> std::result::Result<(), String> {
    if (from.folder, &from.relative) == (to.folder, &to.relative) {
        return Ok(());
    }
    c.execute(
        "DELETE FROM scan_fingerprints WHERE source_folder_id=?1 AND relative_path=?2",
        params![to.folder, to.relative],
    )
    .map_err(|e| e.to_string())?;
    c.execute(
        "UPDATE scan_fingerprints SET source_folder_id=?1,relative_path=?2 WHERE source_folder_id=?3 AND relative_path=?4",
        params![to.folder, to.relative, from.folder, from.relative],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
fn association(c: &Connection, path: &Path) -> std::result::Result<Association, String> {
    if !path.is_absolute()
        || path.components().any(|p| {
            matches!(
                p,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(Refusal::NotSaved.say("catalogue move requires an absolute, normalized path"));
    }
    let mut stmt = c.prepare("SELECT id,path FROM source_folders WHERE removed_from_config_at IS NULL AND NOT EXISTS(SELECT 1 FROM source_enablement e WHERE e.source_folder_id=source_folders.id AND e.enabled=0)").map_err(|e| e.to_string())?;
    let roots = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                PathBuf::from(OsString::from_vec(r.get(1)?)),
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut selected = None;
    for root in roots {
        let (folder, root) = root.map_err(|e| e.to_string())?;
        if let Ok(relative) = path.strip_prefix(&root) {
            if selected.as_ref().is_some_and(|a: &Association| {
                a.root.components().count() >= root.components().count()
            }) {
                continue;
            }
            let root_identity = SourceRootBinding::inspect(&root)
                .ok_or_else(|| Refusal::FolderAway.say("catalogue source root is unavailable"))?;
            selected = Some(Association {
                folder,
                relative: relative.as_os_str().as_bytes().to_vec(),
                absolute: path.as_os_str().as_bytes().to_vec(),
                root,
                root_identity,
            });
        }
    }
    selected.ok_or_else(|| {
        Refusal::OutsideFolders
            .say("destination must be inside an enabled, registered catalogue source folder")
    })
}

/// The enabled, registered catalogue source folder containing `path`
/// (longest prefix), with its root, live root identity and stored source
/// role. Read-only.
pub(crate) fn catalogue_root(
    database: &Database,
    path: &Path,
) -> std::result::Result<(i64, PathBuf, SourceRootBinding, String), String> {
    let a = association(&database.connection, path)?;
    let role: String = database
        .connection
        .query_row(
            "SELECT source_role FROM source_folders WHERE id=?1",
            [a.folder],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok((a.folder, a.root, a.root_identity, role))
}

/// DAT-declared set dependencies (parent, BIOS, device, merged ROM, CHD)
/// recorded for the audit results at `path`, as (kind, outcome). Read-only.
/// A non-empty result means the file is part of a dependency web that a
/// single-file relocation cannot preserve.
pub(crate) fn audited_set_dependencies(
    database: &Database,
    path: &Path,
) -> std::result::Result<Vec<(String, String)>, String> {
    let mut stmt = database
        .connection
        .prepare(
            "SELECT d.dependency_kind, d.dependency_outcome FROM dat_set_audit_dependencies d \
             JOIN dat_set_audit_results r ON r.id = d.result_id WHERE r.archive_path = ?1 \
             ORDER BY d.id",
        )
        .map_err(|e| e.to_string())?;
    stmt.query_map([path.as_os_str().as_bytes()], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .map_err(|e| e.to_string())?
    .collect::<std::result::Result<_, _>>()
    .map_err(|e| e.to_string())
}

/// Attach before the first journal publication. Already-bound transactions are
/// refused: rebuilding trust from a changed live catalogue is never recovery.
pub(crate) fn bind(
    transaction: &mut RenameTransaction,
    database: &Database,
) -> std::result::Result<(), String> {
    let path = fs::canonicalize(database.path()).map_err(|e| e.to_string())?;
    let library = live_library(&path)?;
    let c = &database.connection;
    let mut bindings = Vec::new();
    for entry in &transaction.entries {
        if entry.unknown.contains_key(KEY) {
            return Err(Refusal::NotSaved.say("catalogue binding already exists"));
        }
        if !matches!(entry.operation, TransactionOperation::RenameMove) {
            bindings.push(None);
            continue;
        }
        // Reorganise existing links: a link object with no library row at
        // either path (the game's row is its target, which never moves) has
        // no catalogue path to change, and need not sit in a library folder.
        if entry.unknown.contains_key(UNCATALOGUED_KEY)
            && entry.identity.kind == crate::dat::rename_apply::model::ObjectKind::Symlink
            && row_ids(
                c,
                "archives",
                "absolute_path_cached",
                entry.source_path.as_os_str().as_bytes(),
            )?
            .is_empty()
            && row_ids(
                c,
                "archives",
                "absolute_path_cached",
                entry.destination_path.as_os_str().as_bytes(),
            )?
            .is_empty()
        {
            bindings.push(None);
            continue;
        }
        let old = association(c, &entry.source_path)?;
        let new = association(c, &entry.destination_path)?;
        // Indexed lookups (schema 32). Reading every path here cost a full
        // table pass for each file a preview bound.
        let ids = archive_ids(c, None, &old.absolute)?;
        // A set's track or disc file with no library row of its own moves
        // with its set and has no catalogue path to change.
        let companion = entry.unknown.contains_key(COMPANION_KEY)
            || entry.unknown.contains_key(UNCATALOGUED_KEY);
        if companion && ids.is_empty() {
            if let Some(taken) = archive_ids(c, None, &new.absolute)?.first() {
                return Err(leftover::occupied(c, *taken, &new));
            }
            bindings.push(None);
            continue;
        }
        if companion && entry.unknown.contains_key(PLATFORM_CHANGE_KEY) {
            return Err("a set member cannot carry its own platform change".into());
        }
        if ids.len() != 1 {
            let refusal = if ids.is_empty() {
                Refusal::NotListed
            } else {
                Refusal::ListedTwice
            };
            return Err(refusal.say(format!(
                "source must have exactly one catalogue identity, has {}; regenerate the plan",
                ids.len()
            )));
        }
        let projections = PROJECTIONS
            .iter()
            .map(|(t, p)| row_ids(c, t, p, &old.absolute))
            .collect::<std::result::Result<_, _>>()?;
        let platform = match entry.unknown.get(PLATFORM_CHANGE_KEY) {
            None => None,
            Some(value) => {
                let request: PlatformChangeRequest = serde_json::from_value(value.clone())
                    .map_err(|e| format!("invalid platform change: {e}"))?;
                if !PLATFORM_CHANGE_SOURCES.contains(&request.source.as_str())
                    || crate::platform::platform_by_id(&request.platform).is_none()
                {
                    return Err(
                        "platform change must name a registry platform and evidence source".into(),
                    );
                }
                let current = current_assignment(c, ids[0])?;
                if current.as_ref().is_some_and(|(_, platform, source)| {
                    source == MANUAL_PLATFORM_SOURCE && *platform != request.platform
                }) {
                    return Err(
                        "this game has a manual system choice that the new evidence contradicts; \
                         review it before moving"
                            .into(),
                    );
                }
                Some(PlatformChange {
                    platform: request.platform,
                    source: request.source,
                    previous: current.map(|(id, _, _)| id),
                })
            }
        };
        let binding = Binding {
            database: path.clone(),
            device: library.device,
            inode: library.inode,
            filesystem: library.filesystem.clone(),
            archive: ids[0],
            fingerprint: fingerprint(c, &old)?,
            proofs: carried_proofs(c, ids[0], entry)?,
            disc_sets: disc_set_proofs(c, ids[0], entry, &transaction.entries)?,
            keep_title: false,
            left_note: scan_note(c, &new)?,
            old,
            new,
            projections,
            platform,
        };
        let guard = CatalogueMove::validate(binding.clone(), entry)?;
        drop(guard);
        bindings.push(Some(
            serde_json::to_value(binding).map_err(|e| e.to_string())?,
        ));
    }
    for (entry, binding) in transaction.entries.iter_mut().zip(bindings) {
        if let Some(binding) = binding {
            entry.unknown.insert(KEY.into(), binding);
        }
    }
    Ok(())
}

/// Binds every entry again, now that its file was read, so the binding holds
/// the content proofs a preview that read nothing could not have. Everything
/// else must be exactly what the preview bound; the title choice is kept.
pub(crate) fn bind_again_with_content(
    transaction: &mut RenameTransaction,
    database: &Database,
) -> std::result::Result<(), String> {
    const CHANGED: &str =
        "the library's entry for this game changed since the preview; regenerate the plan";
    let mut fresh = transaction.clone();
    for entry in &mut fresh.entries {
        entry.unknown.remove(KEY);
        // As at the preview: a set's files are bound as that set's.
        if let Some(lead) = entry.unknown.get(DISC_SET_KEY).cloned() {
            entry.unknown.insert(COMPANION_KEY.into(), lead);
        }
    }
    bind(&mut fresh, database)?;
    let mut bound = Vec::with_capacity(fresh.entries.len());
    for (entry, now) in transaction.entries.iter().zip(&fresh.entries) {
        let read = |value: &serde_json::Value| {
            serde_json::from_value::<Binding>(value.clone()).map_err(|e| e.to_string())
        };
        let (shown, now) = match (entry.unknown.get(KEY), now.unknown.get(KEY)) {
            (None, None) => {
                bound.push(None);
                continue;
            }
            (Some(shown), Some(now)) => (read(shown)?, read(now)?),
            _ => return Err(Refusal::ChangedSincePreview.say(CHANGED)),
        };
        let mut now = now;
        now.keep_title = shown.keep_title;
        let without_proofs = |binding: &Binding| {
            let mut binding = binding.clone();
            binding.proofs.clear();
            binding.disc_sets.clear();
            // A scan since the preview may have noted the file.
            binding.fingerprint = false;
            binding.left_note = None;
            serde_json::to_value(binding).map_err(|e| e.to_string())
        };
        if without_proofs(&shown)? != without_proofs(&now)? {
            return Err(Refusal::ChangedSincePreview.say(CHANGED));
        }
        bound.push(Some(serde_json::to_value(now).map_err(|e| e.to_string())?));
    }
    for (entry, binding) in transaction.entries.iter_mut().zip(bound) {
        if let Some(binding) = binding {
            entry.unknown.insert(KEY.into(), binding);
        }
    }
    Ok(())
}

pub(crate) struct CatalogueMove {
    connection: Rc<Connection>,
    /// Part of an [`UndoHold`]: `commit` records the move in the hold's
    /// transaction, which alone decides whether it is kept.
    held: bool,
    /// Recovery found that a scan already listed the file where it now is.
    scanned: bool,
    binding: Binding,
    reverse: bool,
    already: bool,
    /// The bound checks still unchanged at the path being renamed when this
    /// move began (never in recovery): the only ones commit may carry.
    carry: Vec<ProofCarry>,
    /// The leftover missing entry that exchanges places with the game in this
    /// commit ([`leftover::find`]).
    leftover: Option<leftover::Exchange>,
}
impl Drop for CatalogueMove {
    fn drop(&mut self) {
        if !self.held {
            let _ = self.connection.execute_batch("ROLLBACK");
        }
    }
}
impl CatalogueMove {
    fn open(
        b: Binding,
        entry: &TransactionEntry,
        reverse: bool,
        recovery: bool,
    ) -> std::result::Result<Self, String> {
        Self::open_with(b, entry, reverse, recovery, true, None, None)
    }

    /// The same checks as [`Self::open`], on a read-only connection in a
    /// deferred (read) transaction: preview validation takes no write lock
    /// on the catalogue. The result cannot commit.
    fn validate(b: Binding, entry: &TransactionEntry) -> std::result::Result<Self, String> {
        Self::open_with(b, entry, false, false, false, None, None)
    }

    fn open_with(
        b: Binding,
        entry: &TransactionEntry,
        reverse: bool,
        recovery: bool,
        write: bool,
        paths: Option<&ArchivePaths>,
        hold: Option<&UndoHold>,
    ) -> std::result::Result<Self, String> {
        if b.old.absolute != entry.source_path.as_os_str().as_bytes()
            || b.new.absolute != entry.destination_path.as_os_str().as_bytes()
            || b.projections.len() != PROJECTIONS.len()
            || !matches!(entry.operation, TransactionOperation::RenameMove)
        {
            return Err(Refusal::NotSaved.say("catalogue binding does not match the sealed move"));
        }
        let b = b.adopt()?;
        let c = if let Some(hold) = hold {
            hold.connection_for(&b)?
        } else {
            let c = if write {
                open_durable_connection(&b.database)?
            } else {
                open_read_only_connection(&b.database)?
            };
            c.execute_batch(if write { "BEGIN IMMEDIATE" } else { "BEGIN" })
                .map_err(|e| e.to_string())?;
            Rc::new(c)
        };
        b.verify_storage()?;
        for a in [&b.old, &b.new] {
            let path: Vec<u8> = c.query_row("SELECT path FROM source_folders WHERE id=?1 AND removed_from_config_at IS NULL AND NOT EXISTS(SELECT 1 FROM source_enablement e WHERE e.source_folder_id=source_folders.id AND e.enabled=0)",[a.folder],|r|r.get(0)).optional().map_err(|e|e.to_string())?.ok_or_else(||Refusal::FolderOff.say("catalogue source folder is removed or not enabled"))?;
            if path != a.root.as_os_str().as_bytes()
                || a.root
                    .join(OsString::from_vec(a.relative.clone()))
                    .as_os_str()
                    .as_bytes()
                    != a.absolute
            {
                return Err(Refusal::ChangedSincePreview.say("catalogue source folder changed"));
            }
            if !a.root_unchanged() {
                return Err(Refusal::FolderAway.say(format!(
                    "catalogue source folder changed or is unavailable: {}",
                    a.root.display()
                )));
            }
        }
        let (from, to) = if reverse {
            (&b.new, &b.old)
        } else {
            (&b.old, &b.new)
        };
        let scanned = if reverse && recovery {
            leftover::scanned_since(&c, entry, b.archive, from, to)?
        } else {
            None
        };
        let current: (i64,Vec<u8>,Vec<u8>) = c.query_row("SELECT source_folder_id,relative_path,absolute_path_cached FROM archives WHERE id=?1 AND last_verified_missing_at IS NULL",[b.archive],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?.ok_or_else(|| leftover::not_present(entry, reverse, recovery))?;
        let observed: (Option<i64>, Option<i64>) = c
            .query_row(
                "SELECT size_bytes,modified_time_unix_seconds FROM archives WHERE id=?1",
                [b.archive],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        // A disc sheet whose text was rewritten is judged by its recorded
        // content hashes (original or rewritten), not by size and time: a
        // crash may leave the library and the journal one step apart.
        let sheet = entry
            .unknown
            .contains_key(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY);
        if !sheet
            && observed
                != (
                    Some(i64::try_from(entry.identity.size_bytes).map_err(|e| e.to_string())?),
                    Some(entry.identity.modified_unix),
                )
        {
            return Err(Refusal::FileChanged
                .say("catalogue file metadata is stale; regenerate after reviewing the source"));
        }
        let contradictory: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM dat_set_audit_results WHERE (archive_path=?1 OR archive_path=?2) AND archive_id IS NOT ?3)",
            params![b.old.absolute,b.new.absolute,b.archive],|r|r.get(0)).map_err(|e|e.to_string())?;
        if contradictory {
            return Err(Refusal::CheckOfAnotherGame
                .say("audit path belongs to another or unassociated catalogue game"));
        }
        let matches = |a: &Association| {
            current.0 == a.folder && current.1 == a.relative && current.2 == a.absolute
        };
        let already = recovery && matches(to);
        if !matches(from) && !already {
            return Err(Refusal::ChangedSincePreview
                .say("catalogue association changed; manual review required"));
        }
        let (at, free) = if already { (to, from) } else { (from, to) };
        if archive_ids(&c, paths, &at.absolute)? != vec![b.archive] {
            return Err(Refusal::ListedTwice.say("catalogue absolute path collision at the source"));
        }
        // A scan while the file was back at its original place by hand leaves
        // a missing entry there. A fresh Undo may exchange places with it;
        // recovery and a roll-forward only with the one this Undo recorded.
        // Anything else at the free path is still a collision.
        let occupants = archive_ids(&c, paths, &free.absolute)?;
        let leftover = match occupants.as_slice() {
            _ if scanned.is_some() => scanned.clone(),
            [id] if reverse && !recovery => Some(leftover::find(&c, *id, entry, free, b.archive)?),
            [id] if leftover::recorded(entry).is_some() => {
                let known = leftover::is_recorded(&c, *id, entry, free, already)?;
                Some(known.ok_or_else(|| leftover::occupied(&c, *id, free))?)
            }
            [] => None,
            [taken, ..] => return Err(leftover::occupied(&c, *taken, free)),
        };
        let conflict: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM archives WHERE source_folder_id=?1 AND relative_path=?2 AND id<>?3 AND id IS NOT ?4)",params![free.folder,free.relative,b.archive,occupants.first()],|r|r.get(0)).map_err(|e|e.to_string())?;
        if conflict {
            return Err(Refusal::NameInLibrary.say("catalogue relative path collision"));
        }
        if let Some(change) = &b.platform {
            let current = current_assignment(&c, b.archive)?;
            let applied = current.as_ref().is_some_and(|(_, platform, source)| {
                *platform == change.platform && *source == change.source
            });
            // Forward and not yet committed: the bind-time row is still current.
            // Reverse, or recovery after commit: the new row is current.
            let expect_applied = reverse != already;
            let ok = if expect_applied {
                applied
            } else {
                current.map(|(id, _, _)| id) == change.previous
            };
            if !ok {
                return Err(Refusal::ChangedSincePreview
                    .say("platform assignment changed since preview; regenerate it"));
            }
        }
        for (i, (t, p)) in PROJECTIONS.iter().enumerate() {
            if row_ids(&c, t, p, &at.absolute)? != b.projections[i]
                || !row_ids(&c, t, p, &free.absolute)?.is_empty()
            {
                return Err(Refusal::ChangedSincePreview
                    .say(format!("catalogue {t} path associations changed")));
            }
        }
        // Whether the game has a scan note of its own decides nothing: it may
        // get one with any scan. One at the free path has no library entry
        // (checked above): a file that is gone left it. [`move_scan_note`]
        // settles both in the commit. A new move drops only the note its
        // journal holds. The note of an entry this move exchanges places with is
        // that entry's, which was just recognised. A file on disk at the free
        // path is still refused by the move itself.
        if !reverse && !recovery && leftover.is_none() {
            let there = scan_note(&c, free)?;
            if there.is_some() && there != b.left_note {
                return Err(Refusal::ChangedSincePreview.say(SCANNED_SINCE));
            }
        }
        if already {
            // Recovery found the move's catalogue change already visible.
            // Visible is not durable: a process that died after SQLite
            // unlinked the rollback journal (the commit point) but before
            // the directory fsync leaves a commit that a power loss can
            // still roll back. Make it durable before anyone records it.
            persist_visible_state(&b.database)?;
        }
        // Catalogue checks move only with a move that starts now, from a
        // check that is still unchanged for this object at its path.
        let carry = if write && !recovery {
            current_checks(&c, &b, from)?
        } else {
            Vec::new()
        };
        Ok(Self {
            connection: c,
            held: hold.is_some(),
            scanned: scanned.is_some(),
            binding: b,
            reverse,
            already,
            carry,
            leftover,
        })
    }
    /// What the journal must record before this move's file moves.
    pub(crate) fn exchange(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self.leftover.as_ref()?).ok()
    }
    /// The exchange recovery is about to start, which its journal must record
    /// before [`Self::commit`].
    pub(crate) fn unrecorded_exchange(
        &self,
        entry: &TransactionEntry,
    ) -> Option<serde_json::Value> {
        let new = self.scanned && leftover::recorded(entry) != self.leftover;
        new.then(|| self.exchange()).flatten()
    }
    /// Whether recovery found the row already at the move's target.
    pub(crate) fn already(&self) -> bool {
        self.already
    }
    #[cfg(test)]
    pub(crate) fn synchronous_level(&self) -> i64 {
        self.connection
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap()
    }
    pub(crate) fn commit(self) -> std::result::Result<(), String> {
        if self.held {
            let run = |sql: &str| {
                self.connection
                    .execute_batch(sql)
                    .map_err(|e| e.to_string())
            };
            run("SAVEPOINT one_move")?;
            let recorded = self.record();
            if recorded.is_err() {
                // The cause is what is reported, even if SQLite has already
                // ended the transaction, which keeps nothing.
                let _ = run("ROLLBACK TO one_move; RELEASE one_move");
                return recorded;
            }
            return run("RELEASE one_move");
        }
        self.record()?;
        commit_waiting(&self.connection)?;
        self.binding.verify_storage()
    }
    fn record(&self) -> std::result::Result<(), String> {
        // SQLite serializes database writers, not namespace replacements.
        self.binding.verify_storage()?;
        if !self.already {
            let b = &self.binding;
            let (from, to) = if self.reverse {
                (&b.new, &b.old)
            } else {
                (&b.old, &b.new)
            };
            let file = Path::new(OsStr::from_bytes(&to.absolute))
                .file_name()
                .ok_or("destination has no file name")?;
            if let Some(exchange) = &self.leftover {
                leftover::step_aside(&self.connection, exchange, to, self.scanned)?;
            }
            let changed = self.connection.execute("UPDATE archives SET source_folder_id=?1,relative_path=?2,absolute_path_cached=?3,file_name_cached=?4 WHERE id=?5 AND source_folder_id=?6 AND relative_path=?7 AND absolute_path_cached=?8",params![to.folder,to.relative,to.absolute,file.as_bytes(),b.archive,from.folder,from.relative,from.absolute]).map_err(|e|e.to_string())?;
            if changed != 1 {
                return Err(Refusal::NotSaved.say("catalogue compare-and-swap failed"));
            }
            move_scan_note(&self.connection, from, to)?;
            // The shown title follows the file name only while it was the
            // title the scan derived from the old name: a title the person
            // chose, or one set by anything else, is never overwritten. The
            // same rule runs backwards on Undo, so it restores the old title.
            let (old_title, _) =
                crate::file_name_titles(Path::new(OsStr::from_bytes(&from.absolute)));
            let (new_title, new_search) =
                crate::file_name_titles(Path::new(OsStr::from_bytes(&to.absolute)));
            if old_title != new_title && !b.keep_title {
                self.connection.execute("UPDATE archives SET display_name=?1,normalized_name=?2 WHERE id=?3 AND display_name=?4",params![new_title,new_search,b.archive,old_title]).map_err(|e|e.to_string())?;
                self.connection.execute("UPDATE scan_fingerprints SET display_name=?1,normalized_name=?2 WHERE source_folder_id=?3 AND relative_path=?4 AND display_name=?5",params![new_title,new_search,to.folder,to.relative,old_title]).map_err(|e|e.to_string())?;
            }
            if let Some(exchange) = &self.leftover {
                leftover::take_place(&self.connection, exchange, to, from)?;
            }
            if let (true, Some(note)) = (self.reverse, &b.left_note) {
                put_scan_note_back(&self.connection, note, from);
            }
            if let Some(change) = &b.platform {
                self.commit_platform(change, to)?;
            }
            for carry in &self.carry {
                self.carry_proof(carry, from, to)?;
            }
            for (i, (t, p)) in PROJECTIONS.iter().enumerate() {
                for id in &b.projections[i] {
                    let n = self
                        .connection
                        .execute(
                            &format!("UPDATE {t} SET {p}=?1 WHERE id=?2 AND {p}=?3"),
                            params![to.absolute, id, from.absolute],
                        )
                        .map_err(|e| e.to_string())?;
                    if n != 1 {
                        return Err(
                            Refusal::NotSaved.say("catalogue projection compare-and-swap failed")
                        );
                    }
                }
            }
        }
        self.binding.verify_storage()
    }
}

/// The bound checks whose row still records this object at `from` and is
/// unchanged there now (device, inode, size, modification and change time).
fn current_checks(
    c: &Connection,
    b: &Binding,
    from: &Association,
) -> std::result::Result<Vec<ProofCarry>, String> {
    use crate::dat::library_identity_summary::DiscFileState;
    let from_path = Path::new(OsStr::from_bytes(&from.absolute));
    let mut current = Vec::new();
    for carry in &b.proofs {
        let stored: Option<Vec<u8>> = c
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE id=?1 AND archive_id=?2",
                params![carry.row, b.archive],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(facts) = stored.and_then(|s| serde_json::from_slice(&s).ok()) else {
            continue;
        };
        if carry
            .recorded(&facts, from_path)
            .is_some_and(|proof| DiscFileState::of(&proof) == DiscFileState::Unchanged)
        {
            current.push(carry.clone());
        }
    }
    Ok(current)
}

impl CatalogueMove {
    /// Re-points one bound catalogue check from `from` to `to`, in this
    /// commit. Skipped (the check stays where it was and the game is checked
    /// again later) unless the row still records this object at `from` and
    /// the renamed file at `to` is that same object with the same content
    /// (read in full again), unchanged apart from the change time a rename
    /// sets. Compare-and-swap on the stored facts.
    fn carry_proof(
        &self,
        carry: &ProofCarry,
        from: &Association,
        to: &Association,
    ) -> std::result::Result<(), String> {
        let c = &self.connection;
        let stored: Option<Vec<u8>> = c
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE id=?1 AND archive_id=?2",
                params![carry.row, self.binding.archive],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(stored) = stored else {
            return Ok(());
        };
        let Ok(mut facts) = serde_json::from_slice::<serde_json::Value>(&stored) else {
            return Ok(());
        };
        let from_path = Path::new(OsStr::from_bytes(&from.absolute));
        let to_path = Path::new(OsStr::from_bytes(&to.absolute));
        if carry.recorded(&facts, from_path).is_none() {
            return Ok(());
        }
        let Some(now) = carry.verified_at(to_path) else {
            return Ok(());
        };
        facts["audit_file"] = serde_json::to_value(&now).map_err(|e| e.to_string())?;
        let updated = serde_json::to_vec(&facts).map_err(|e| e.to_string())?;
        let n = c
            .execute(
                "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2 AND facts_json=?3",
                params![updated, carry.row, stored],
            )
            .map_err(|e| e.to_string())?;
        if n != 1 {
            return Err(Refusal::NotSaved.say("catalogue check compare-and-swap failed"));
        }
        Ok(())
    }

    fn commit_platform(
        &self,
        change: &PlatformChange,
        at: &Association,
    ) -> std::result::Result<(), String> {
        let c = &self.connection;
        let archive = self.binding.archive;
        let e = |e: rusqlite::Error| e.to_string();
        let platform: Option<String> = if self.reverse {
            let removed = c
                .execute(
                    "DELETE FROM platform_assignments WHERE archive_id=?1 AND is_current=1 \
                     AND platform=?2 AND source=?3",
                    params![archive, change.platform, change.source],
                )
                .map_err(e)?;
            if removed != 1 {
                return Err(Refusal::NotSaved.say("platform assignment compare-and-swap failed"));
            }
            match change.previous {
                Some(id) => {
                    c.execute(
                        "UPDATE platform_assignments SET is_current=1 WHERE id=?1 AND archive_id=?2",
                        params![id, archive],
                    )
                    .map_err(e)?;
                    c.query_row(
                        "SELECT platform FROM platform_assignments WHERE id=?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(e)?
                }
                None => None,
            }
        } else {
            if let Some(id) = change.previous {
                let n = c
                    .execute(
                        "UPDATE platform_assignments SET is_current=0 WHERE id=?1 AND is_current=1",
                        [id],
                    )
                    .map_err(e)?;
                if n != 1 {
                    return Err(
                        Refusal::NotSaved.say("platform assignment compare-and-swap failed")
                    );
                }
            }
            c.execute(
                "INSERT INTO platform_assignments(archive_id,platform,source,confidence,is_current,assigned_at) \
                 VALUES (?1,?2,?3,NULL,1,?4)",
                params![archive, change.platform, change.source, now_utc_string()],
            )
            .map_err(e)?;
            Some(change.platform.clone())
        };
        c.execute(
            "UPDATE scan_fingerprints SET platform=?1 WHERE source_folder_id=?2 AND relative_path=?3",
            params![platform, at.folder, at.relative],
        )
        .map_err(e)?;
        Ok(())
    }
}

pub(crate) fn begin(
    entry: &TransactionEntry,
    reverse: bool,
    recovery: bool,
) -> std::result::Result<Option<CatalogueMove>, String> {
    let Some(value) = entry.unknown.get(KEY) else {
        return Ok(None);
    };
    let binding = serde_json::from_value(value.clone())
        .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
    let opened = CatalogueMove::open(binding, entry, reverse, recovery)?;
    // Only a caller that journals the exchange may start one ([`begin_undo`]).
    // Recovery also starts one, and journals it, for a file a scan listed.
    if opened.leftover.is_some() && !opened.scanned && leftover::recorded(entry).is_none() {
        return Err(Refusal::NameKept
            .say("catalogue absolute path collision; this caller journals no exchange"));
    }
    Ok(Some(opened))
}

/// The library an entry's catalogue binding names, if it has one.
pub(crate) fn entry_database(entry: &TransactionEntry) -> Option<PathBuf> {
    bound_database(entry.unknown.get(KEY)?).ok()
}

/// [`begin`] for an Undo whose caller seals [`CatalogueMove::exchange`] into
/// its journal before the file moves.
pub(crate) fn begin_undo(
    entry: &TransactionEntry,
) -> std::result::Result<Option<CatalogueMove>, String> {
    let Some(value) = entry.unknown.get(KEY) else {
        return Ok(None);
    };
    let binding = serde_json::from_value(value.clone())
        .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
    CatalogueMove::open(binding, entry, true, false).map(Some)
}

/// The library, reserved for every file of one Undo group: taken before the
/// group's first file moves and committed once, after its last. No other
/// program can take the library part-way through, and until the commit the
/// library still says what it said before the group started.
pub(crate) struct UndoHold {
    connection: Rc<Connection>,
    database: PathBuf,
    /// The very file `connection` has open.
    library: LibraryFile,
}
impl Drop for UndoHold {
    fn drop(&mut self) {
        let _ = self.connection.execute_batch("ROLLBACK");
    }
}
impl UndoHold {
    /// `None` when the library follows none of `entries`.
    pub(crate) fn take<'a>(
        entries: impl Iterator<Item = &'a TransactionEntry>,
    ) -> std::result::Result<Option<Self>, String> {
        let mut hold: Option<Self> = None;
        for entry in entries {
            let Some(value) = entry.unknown.get(KEY) else {
                continue;
            };
            let binding: Binding = serde_json::from_value(value.clone())
                .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
            if let Some(hold) = &hold {
                hold.connection_to(&binding.database)?;
                continue;
            }
            let binding = binding.adopt()?;
            let connection = open_durable_connection(&binding.database)?;
            connection
                .execute_batch("BEGIN IMMEDIATE; SAVEPOINT undo_group")
                .map_err(|e| e.to_string())?;
            // Not a file that was replaced while it was being opened.
            binding.verify_storage()?;
            hold = Some(Self {
                connection: Rc::new(connection),
                library: binding.library(),
                database: binding.database,
            });
        }
        Ok(hold)
    }
    fn connection_for(&self, binding: &Binding) -> std::result::Result<Rc<Connection>, String> {
        if !binding.library().is(&self.library) {
            return Err(
                Refusal::OtherLibrary.say("catalogue database identity changed; recovery required")
            );
        }
        self.connection_to(&binding.database)
    }
    fn connection_to(&self, database: &Path) -> std::result::Result<Rc<Connection>, String> {
        if database != self.database {
            return Err(
                Refusal::OtherLibrary.say("the files of one group are in different libraries")
            );
        }
        // SQLite ends a transaction by itself after some failures.
        if self.connection.is_autocommit() {
            return Err(Refusal::NotSaved.say("the library reservation was lost"));
        }
        Ok(self.connection.clone())
    }
    /// [`begin_undo`] inside this reservation.
    pub(crate) fn begin_undo(
        &self,
        entry: &TransactionEntry,
    ) -> std::result::Result<Option<CatalogueMove>, String> {
        let Some(value) = entry.unknown.get(KEY) else {
            return Ok(None);
        };
        let binding = serde_json::from_value(value.clone())
            .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
        CatalogueMove::open_with(binding, entry, true, false, true, None, Some(self)).map(Some)
    }
    /// Forgets every move recorded so far; the library stays reserved.
    pub(crate) fn forget(&self) -> std::result::Result<(), String> {
        self.connection
            .execute_batch("ROLLBACK TO undo_group")
            .map_err(|e| e.to_string())
    }
    /// Keeps every recorded move. After a refusal the library is still
    /// reserved and nothing is kept.
    pub(crate) fn commit(&self) -> std::result::Result<(), String> {
        commit_waiting(&self.connection)
    }
}

/// How long a commit waits for readers (such as the library load that follows
/// a rename) to finish. In the library's rollback-journal mode a commit needs
/// every reader gone, and a load of a large library reads for far longer than
/// the 5 seconds one attempt waits. Waiting is safe: the transaction stays
/// open and, once the commit is pending, no new reader can start.
const COMMIT_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

#[cfg(test)]
thread_local! {
    pub(crate) static COMMIT_WAIT_OVERRIDE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

fn commit_wait() -> std::time::Duration {
    #[cfg(test)]
    if let Some(wait) = COMMIT_WAIT_OVERRIDE.with(|w| w.get()) {
        return wait;
    }
    COMMIT_WAIT
}

/// `COMMIT`, retried while only a reader holds the library, for a bounded
/// time. Any other failure, or a library still held after the wait, is
/// reported as before and the caller's recovery applies unchanged.
fn commit_waiting(connection: &Connection) -> std::result::Result<(), String> {
    let deadline = std::time::Instant::now() + commit_wait();
    loop {
        match connection.execute_batch("COMMIT") {
            Ok(()) => return Ok(()),
            Err(error) => {
                let reason = error.to_string();
                if is_busy(&reason)
                    && !connection.is_autocommit()
                    && std::time::Instant::now() < deadline
                {
                    continue;
                }
                return Err(Refusal::NotSaved.say(format!(
                    "catalogue commit failed; recovery required: {reason}"
                )));
            }
        }
    }
}

/// Whether a refusal only says another program holds the library just now.
pub(crate) fn is_busy(reason: &str) -> bool {
    reason.contains("database is locked")
}

/// Why the catalogue would refuse to follow an Undo of each move of
/// `transaction` still in its new place, by entry index. Read-only.
pub(crate) fn undo_problems(
    transaction: &RenameTransaction,
) -> std::collections::BTreeMap<usize, String> {
    use crate::dat::rename_apply::model::EntryState;
    let mut problems = std::collections::BTreeMap::new();
    // The path lookup is read once per database, as a preview does.
    let mut paths: Option<(PathBuf, ArchivePaths)> = None;
    // A library another program holds is waited for once, not per entry.
    let mut busy: Option<String> = None;
    for (index, entry) in transaction.entries.iter().enumerate() {
        let Some(value) = entry.unknown.get(KEY).filter(|_| {
            matches!(
                entry.state,
                EntryState::Applied | EntryState::RollbackFailed
            )
        }) else {
            continue;
        };
        if let Some(problem) = &busy {
            problems.insert(index, problem.clone());
            continue;
        }
        let checked = serde_json::from_value::<Binding>(value.clone())
            .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))
            .and_then(|binding| {
                if paths.as_ref().is_none_or(|(db, _)| *db != binding.database) {
                    let c = open_read_only_connection(&binding.database)?;
                    paths = Some((binding.database.clone(), ArchivePaths::read(&c)?));
                }
                let lookup = paths.as_ref().map(|(_, lookup)| lookup);
                CatalogueMove::open_with(binding, entry, true, false, false, lookup, None).map(drop)
            });
        if let Err(problem) = checked {
            if is_busy(&problem) {
                busy = Some(problem.clone());
            }
            problems.insert(index, problem);
        }
    }
    problems
}

/// Advanced Protection: the saved checks of `entry` still current for the
/// file at the path it is about to leave (read-only), taken under the
/// catalogue hold just before its engine moves the file. Only these may
/// follow it ([`begin_protected`]).
pub(crate) fn current_protected_checks(entry: &TransactionEntry, reverse: bool) -> Vec<i64> {
    let Some(value) = entry.unknown.get(KEY) else {
        return Vec::new();
    };
    let Ok(binding) = serde_json::from_value::<Binding>(value.clone()) else {
        return Vec::new();
    };
    let Ok(binding) = binding.adopt() else {
        return Vec::new();
    };
    let Ok(c) = open_read_only_connection(&binding.database) else {
        return Vec::new();
    };
    let from = if reverse { &binding.new } else { &binding.old };
    current_checks(&c, &binding, from)
        .map(|checks| checks.iter().map(|carry| carry.row).collect())
        .unwrap_or_default()
}

/// [`begin`] after Advanced Protection's engine has moved the file: the same
/// sealed checks, carrying only the checks that were current just before the
/// move (`checked`); each is still read in full again at its new place.
pub(crate) fn begin_protected(
    entry: &TransactionEntry,
    reverse: bool,
    checked: &[i64],
) -> std::result::Result<Option<CatalogueMove>, String> {
    let Some(mut change) = begin(entry, reverse, false)? else {
        return Ok(None);
    };
    change.carry = change
        .binding
        .proofs
        .iter()
        .filter(|carry| checked.contains(&carry.row))
        .cloned()
        .collect();
    Ok(Some(change))
}

/// A read-only catalogue connection for validation (no write lock, no
/// journal).
fn open_read_only_connection(path: &Path) -> std::result::Result<Connection, String> {
    super::open_read_only_connection(path).map_err(|e| e.to_string())
}

#[cfg(test)]
thread_local! {
    /// Test-only record of which catalogues this thread made durable.
    pub(crate) static PERSISTED: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Makes the catalogue state this process can see durable: its write-ahead
/// log or rollback journal if one exists, and its folder. The folder fsync
/// makes the deletion of a committed transaction's rollback journal
/// durable. Any failure is returned, so callers record nothing.
///
/// The database file itself is deliberately never opened here. Closing any
/// descriptor of it would drop every POSIX lock this process holds on it,
/// including SQLite's (a documented way to corrupt a database). It needs no
/// sync: SQLite syncs it before the commit point (deleting, truncating or
/// zeroing the journal) of every commit, and before deleting a hot journal
/// it has played back, and both callers read through SQLite first.
fn persist_visible_state(database: &Path) -> std::result::Result<(), String> {
    let done = persist_visible_state_inner(database);
    #[cfg(test)]
    if done.is_ok() {
        PERSISTED.with(|p| p.borrow_mut().push(database.to_path_buf()));
    }
    done
}

fn persist_visible_state_inner(database: &Path) -> std::result::Result<(), String> {
    let sync = |p: &Path| {
        std::fs::File::open(p)
            .and_then(|f| f.sync_all())
            .map_err(|e| {
                Refusal::NotSaved.say(format!(
                    "cannot make the catalogue durable ({}): {e}",
                    p.display()
                ))
            })
    };
    // The write-ahead log, and the rollback journal (TRUNCATE and PERSIST
    // modes commit by truncating or zeroing it instead of deleting it). A
    // concurrent writer can create and remove either at any moment. One that
    // is gone was removed; the folder fsync below makes that durable, so
    // "not found" is not an error. Any other error is.
    for suffix in ["-wal", "-journal"] {
        let mut side = database.as_os_str().to_owned();
        side.push(suffix);
        let side = PathBuf::from(side);
        match std::fs::File::open(&side) {
            Ok(f) => f.sync_all().map_err(|e| {
                Refusal::NotSaved.say(format!(
                    "cannot make the catalogue durable ({}): {e}",
                    side.display()
                ))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(Refusal::NotSaved.say(format!(
                    "cannot make the catalogue durable ({}): {e}",
                    side.display()
                )));
            }
        }
    }
    sync(database.parent().ok_or("the catalogue has no folder")?)
}

/// A write connection whose commits survive power loss, or a refusal when
/// the database's journal mode cannot give that. Every organisation path
/// move (Organise, its recovery and Undo, and transformations) commits on
/// one: the journal mode must be a persistent one, and `synchronous=EXTRA`.
/// In rollback-journal mode (the library's mode) a commit takes effect when
/// the journal file is unlinked; only EXTRA fsyncs the directory after that
/// unlink, so with FULL a power loss shortly after a commit can resurrect
/// the journal and roll the commit back, after the caller has already
/// recorded it as done. The journal mode itself is never changed.
pub(crate) fn open_durable_connection(path: &Path) -> std::result::Result<Connection, String> {
    let c = open_connection_with(path, false).map_err(|e| e.to_string())?;
    let mode: String = c
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !matches!(
        mode.to_ascii_lowercase().as_str(),
        "delete" | "truncate" | "persist" | "wal"
    ) {
        return Err(Refusal::NotSaved.say(format!(
            "the catalogue's journal mode ({mode}) cannot commit durably"
        )));
    }
    c.pragma_update(None, "synchronous", "EXTRA")
        .map_err(|e| e.to_string())?;
    let level: i64 = c
        .query_row("PRAGMA synchronous", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if level != 3 {
        return Err(Refusal::NotSaved.say("the catalogue connection refused synchronous=EXTRA"));
    }
    Ok(c)
}

/// The catalogue database a transaction's binding writes, as bound at
/// planning (canonical). Callers that check the catalogue's drive check
/// this database's folder, not some other path.
pub(crate) fn bound_database(value: &serde_json::Value) -> std::result::Result<PathBuf, String> {
    let b: Binding = serde_json::from_value(value.clone())
        .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
    Ok(b.database)
}

/// Where the library row a transformation bound (by its id, which survives
/// every move and rename EmuWiz makes) says its file is now. `None` when the
/// row is gone or recorded as missing. Read-only.
pub(crate) fn bound_row_place(
    value: &serde_json::Value,
) -> std::result::Result<Option<PathBuf>, String> {
    use std::os::unix::ffi::OsStringExt;
    let b: Binding = serde_json::from_value(value.clone())
        .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
    let b = b.adopt()?;
    let c = open_connection_with(&b.database, false).map_err(|e| e.to_string())?;
    let path: Option<Vec<u8>> = c
        .query_row(
            "SELECT absolute_path_cached FROM archives \
             WHERE id=?1 AND last_verified_missing_at IS NULL",
            [b.archive],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(path.map(|p| PathBuf::from(std::ffi::OsString::from_vec(p))))
}

/// Probe used by transformation compensation (it reads the catalogue and,
/// when the answer is yes, makes that state durable; it never writes a row):
/// whether the bound
/// library row (by id) currently names the move's original location
/// (`at_old`) or its target. Unlike [`begin`], another row occupying the
/// other path is not an error here: it is a separate catalogue entry (for
/// example one a concurrent scan inserted) and is left untouched.
pub(crate) fn bound_row_at(
    entry: &TransactionEntry,
    at_old: bool,
) -> std::result::Result<bool, String> {
    let value = entry
        .unknown
        .get(KEY)
        .ok_or_else(|| Refusal::NotSaved.say("the move has no catalogue binding"))?;
    let b: Binding = serde_json::from_value(value.clone())
        .map_err(|e| Refusal::NotSaved.say(format!("invalid catalogue binding: {e}")))?;
    if b.old.absolute != entry.source_path.as_os_str().as_bytes()
        || b.new.absolute != entry.destination_path.as_os_str().as_bytes()
    {
        return Err(Refusal::NotSaved.say("catalogue binding does not match the sealed move"));
    }
    let b = b.adopt()?;
    let c = open_connection_with(&b.database, false).map_err(|e| e.to_string())?;
    let current: (i64, Vec<u8>, Vec<u8>) = c
        .query_row(
            "SELECT source_folder_id,relative_path,absolute_path_cached FROM archives \
             WHERE id=?1 AND last_verified_missing_at IS NULL",
            [b.archive],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| e.to_string())?;
    let a = if at_old { &b.old } else { &b.new };
    let found = current.0 == a.folder && current.1 == a.relative && current.2 == a.absolute;
    if found {
        // The caller records "already done" on this answer. What this
        // process sees may be a commit that is visible but not yet durable
        // (a process died between SQLite's commit point and its directory
        // fsync); make it durable before anyone records it.
        drop(c);
        persist_visible_state(&b.database)?;
    }
    Ok(found)
}

/// Apply may only use a binding carried from preview, never the current row
/// occupying its pathname. Opening here also checks the supplied DB identity.
pub(crate) fn validate_bound(
    transaction: &RenameTransaction,
    database: &Database,
) -> std::result::Result<(), String> {
    let path = fs::canonicalize(database.path()).map_err(|e| e.to_string())?;
    for entry in &transaction.entries {
        if !matches!(entry.operation, TransactionOperation::RenameMove) {
            continue;
        }
        // Reorganise existing links only (a link object): other workflows'
        // uncatalogued moves keep their previous handling below.
        if entry.unknown.contains_key(UNCATALOGUED_KEY)
            && !entry.unknown.contains_key(KEY)
            && entry.identity.kind == crate::dat::rename_apply::model::ObjectKind::Symlink
        {
            // Uncatalogued means no library row at either path; one that
            // appeared since the preview must not be left pointing at a path
            // this move empties or fills.
            let c = &database.connection;
            for path in [&entry.source_path, &entry.destination_path] {
                let absolute = path.as_os_str().as_bytes();
                if !row_ids(c, "archives", "absolute_path_cached", absolute)?.is_empty() {
                    return Err(Refusal::ChangedSincePreview.say(format!(
                        "{} now has a library entry, so it is no longer an uncatalogued move; regenerate the preview",
                        path.display()
                    )));
                }
            }
            continue;
        }
        if (entry.unknown.contains_key(COMPANION_KEY)
            || entry.unknown.contains_key(UNCATALOGUED_KEY)
            || entry.unknown.contains_key(SAVE_KEY))
            && !entry.unknown.contains_key(KEY)
        {
            continue;
        }
        let value = entry.unknown.get(KEY).ok_or_else(|| {
            Refusal::ChangedSincePreview
                .say("organisation preview has no catalogue binding; regenerate it")
        })?;
        let binding: Binding = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if binding.database != path {
            return Err(
                Refusal::OtherLibrary.say("organisation preview names a different database")
            );
        }
        drop(CatalogueMove::open(binding, entry, false, false)?);
    }
    Ok(())
}

/// A library row whose path is a game folder moved as one unit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderRow {
    archive: i64,
    old: Association,
    new: Association,
    fingerprint: bool,
    /// As a file's move: dropped by the move, put back by its Undo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left_note: Option<ScanNote>,
}

/// The library rows for a game folder move: rows *at* `source` move with it;
/// the count of present rows *inside* `source` is returned so the caller can
/// refuse a folder that holds other games.
pub(crate) fn folder_rows(
    database: &Database,
    source: &Path,
    destination: &Path,
) -> std::result::Result<(Vec<FolderRow>, usize), String> {
    let c = &database.connection;
    let old_absolute = source.as_os_str().as_bytes().to_vec();
    let mut prefix = old_absolute.clone();
    prefix.push(b'/');
    let inside: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM archives WHERE last_verified_missing_at IS NULL \
             AND length(absolute_path_cached) > ?2 AND substr(absolute_path_cached,1,?2)=?1",
            params![prefix, prefix.len() as i64],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let mut stmt = c
        .prepare(
            "SELECT id FROM archives WHERE absolute_path_cached=?1 \
             AND last_verified_missing_at IS NULL ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let ids: Vec<i64> = stmt
        .query_map([&old_absolute], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for archive in ids {
        let old = association(c, source)?;
        let new = association(c, destination)?;
        rows.push(FolderRow {
            archive,
            fingerprint: fingerprint(c, &old)?,
            left_note: scan_note(c, &new)?,
            old,
            new,
        });
    }
    Ok((rows, usize::try_from(inside).unwrap_or(usize::MAX)))
}

/// An open SQLite write transaction holding a folder move's path changes.
/// Dropped without [`FolderCatalogueMove::commit`] it rolls back.
pub(crate) struct FolderCatalogueMove {
    connection: Connection,
}

impl Drop for FolderCatalogueMove {
    fn drop(&mut self) {
        let _ = self.connection.execute_batch("ROLLBACK");
    }
}

impl FolderCatalogueMove {
    /// Stages the compare-and-swap path changes (forward, or back for Undo).
    pub(crate) fn begin(
        database_path: &Path,
        rows: &[FolderRow],
        reverse: bool,
    ) -> std::result::Result<Self, String> {
        let connection = open_durable_connection(database_path)?;
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| e.to_string())?;
        let guard = Self { connection };
        for row in rows {
            let (from, to) = if reverse {
                (&row.new, &row.old)
            } else {
                (&row.old, &row.new)
            };
            let c = &guard.connection;
            let taken: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM archives WHERE absolute_path_cached=?1 OR (source_folder_id=?2 AND relative_path=?3))",
                    params![to.absolute, to.folder, to.relative],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if taken {
                return Err(Refusal::NameInLibrary
                    .say("another library row already uses the destination path"));
            }
            if !reverse {
                let there = scan_note(c, to)?;
                if there.is_some() && there != row.left_note {
                    return Err(Refusal::ChangedSincePreview.say(SCANNED_SINCE));
                }
            }
            let file = Path::new(OsStr::from_bytes(&to.absolute))
                .file_name()
                .ok_or("destination has no name")?;
            let changed = c
                .execute(
                    "UPDATE archives SET source_folder_id=?1,relative_path=?2,absolute_path_cached=?3,file_name_cached=?4 \
                     WHERE id=?5 AND source_folder_id=?6 AND relative_path=?7 AND absolute_path_cached=?8",
                    params![to.folder, to.relative, to.absolute, file.as_bytes(), row.archive, from.folder, from.relative, from.absolute],
                )
                .map_err(|e| e.to_string())?;
            if changed != 1 {
                return Err(Refusal::ChangedSincePreview
                    .say("the library record for this folder changed; nothing was moved"));
            }
            move_scan_note(c, from, to)?;
            if let (true, Some(note)) = (reverse, &row.left_note) {
                put_scan_note_back(c, note, from);
            }
            for (table, column) in PROJECTIONS {
                c.execute(
                    &format!("UPDATE {table} SET {column}=?1 WHERE {column}=?2"),
                    params![to.absolute, from.absolute],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(guard)
    }

    pub(crate) fn commit(self) -> std::result::Result<(), String> {
        self.connection
            .execute_batch("COMMIT")
            .map_err(|e| format!("library update failed: {e}"))
    }
}

/// Whether the rows sit at their moved (`true`) or original (`false`) path,
/// or neither (`None`). Used by recovery after an interruption.
pub(crate) fn folder_rows_moved(
    database_path: &Path,
    rows: &[FolderRow],
) -> std::result::Result<Option<bool>, String> {
    let c = open_connection_with(database_path, false).map_err(|e| e.to_string())?;
    let mut moved = 0;
    let mut original = 0;
    for row in rows {
        let at: Vec<u8> = c
            .query_row(
                "SELECT absolute_path_cached FROM archives WHERE id=?1",
                [row.archive],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if at == row.new.absolute {
            moved += 1;
        } else if at == row.old.absolute {
            original += 1;
        }
    }
    // Recovery settles the move from this answer and records it. Visible is
    // not durable: make the state read here durable first, whichever it is.
    drop(c);
    persist_visible_state(database_path)?;
    Ok(if moved == rows.len() {
        Some(true)
    } else if original == rows.len() {
        Some(false)
    } else {
        None
    })
}

/// The enabled, registered source folders, as stored (read-only). Used as
/// the approved folders an existing link's game file must be inside.
pub(crate) fn enabled_source_roots(
    database: &Database,
) -> std::result::Result<Vec<PathBuf>, String> {
    let mut stmt = database
        .connection
        .prepare("SELECT path FROM source_folders WHERE removed_from_config_at IS NULL AND NOT EXISTS(SELECT 1 FROM source_enablement e WHERE e.source_folder_id=source_folders.id AND e.enabled=0)")
        .map_err(|e| e.to_string())?;
    let roots = stmt
        .query_map([], |r| Ok(PathBuf::from(OsString::from_vec(r.get(0)?))))
        .map_err(|e| e.to_string())?;
    roots.map(|root| root.map_err(|e| e.to_string())).collect()
}

/// W5 cheat export: every folder the library database has recorded as a
/// game source, whether enabled, disabled or removed from the
/// configuration since (games may still be there). Read only.
pub(crate) fn recorded_source_roots(
    database: &Database,
) -> std::result::Result<Vec<PathBuf>, String> {
    let mut stmt = database
        .connection
        .prepare("SELECT path FROM source_folders")
        .map_err(|e| e.to_string())?;
    let roots = stmt
        .query_map([], |r| Ok(PathBuf::from(OsString::from_vec(r.get(0)?))))
        .map_err(|e| e.to_string())?;
    roots.map(|root| root.map_err(|e| e.to_string())).collect()
}

#[cfg(test)]
mod carried_check_tests {
    use super::*;

    fn carry_for(path: &Path) -> ProofCarry {
        let identity = crate::dat::rename_apply::identity::capture_identity(path).unwrap();
        let freshness = identity.freshness.unwrap();
        let modified = freshness
            .modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        ProofCarry {
            row: 1,
            device: identity.dev,
            inode: identity.ino,
            size_bytes: identity.size_bytes,
            modified_unix_seconds: identity.modified_unix,
            modified_nanoseconds: i64::from(modified.subsec_nanos()),
            sha256: hex_of(&freshness.sha256),
        }
    }

    #[test]
    fn only_the_same_object_with_the_same_content_is_verified() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game.bin");
        std::fs::write(&game, b"verified contents").unwrap();
        let carry = carry_for(&game);
        let seen = carry.verified_at(&game).expect("the same file verifies");
        assert_eq!(seen.path, game);

        // A link in its place (even to the very file) is never followed.
        let link = temp.path().join("link.bin");
        std::os::unix::fs::symlink(&game, &link).unwrap();
        assert!(carry.verified_at(&link).is_none());

        // A copy with identical content is another object.
        let copy = temp.path().join("copy.bin");
        std::fs::copy(&game, &copy).unwrap();
        assert!(carry.verified_at(&copy).is_none());

        // Same object, same size and modification time, other content.
        let modified = std::fs::metadata(&game).unwrap().modified().unwrap();
        std::fs::write(&game, b"VERIFIED contents").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&game)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(carry.verified_at(&game).is_none());

        // Missing.
        assert!(carry.verified_at(&temp.path().join("gone.bin")).is_none());
    }
}

#[path = "organisation_paths_reattest.rs"]
pub(crate) mod reattest;

#[cfg(test)]
mod archive_paths_tests {
    use super::{ArchivePaths, archive_ids, row_ids};
    use rusqlite::{Connection, params};

    #[test]
    fn the_one_pass_lookup_answers_exactly_as_the_path_query() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE archives (id INTEGER PRIMARY KEY, absolute_path_cached BLOB)",
        )
        .unwrap();
        let blob = |id: i64, path: &str| {
            c.execute(
                "INSERT INTO archives (id, absolute_path_cached) VALUES (?1, ?2)",
                params![id, path.as_bytes()],
            )
            .unwrap();
        };
        blob(5, "/games/a.nes");
        blob(9, "/games/shared.nes"); // two rows, inserted out of id order
        blob(3, "/games/shared.nes");
        blob(7, "/games/caf\u{e9}.nes");
        // Stored as TEXT or NULL: a BLOB parameter never equals these.
        c.execute(
            "INSERT INTO archives (id, absolute_path_cached) VALUES (11, '/games/text.nes')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO archives (id, absolute_path_cached) VALUES (12, NULL)",
            [],
        )
        .unwrap();
        let mut odd = b"/games/".to_vec();
        odd.extend_from_slice(&[0xff, 0xfe, b'.', b'n']);
        c.execute(
            "INSERT INTO archives (id, absolute_path_cached) VALUES (13, ?1)",
            params![odd],
        )
        .unwrap();

        let paths = ArchivePaths::read(&c).unwrap();
        let probes: Vec<Vec<u8>> = vec![
            b"/games/a.nes".to_vec(),
            b"/games/shared.nes".to_vec(),
            "/games/caf\u{e9}.nes".as_bytes().to_vec(),
            b"/games/text.nes".to_vec(),
            b"/games/missing.nes".to_vec(),
            b"/games/A.nes".to_vec(),
            b"".to_vec(),
            odd,
        ];
        for probe in &probes {
            let queried = row_ids(&c, "archives", "absolute_path_cached", probe).unwrap();
            assert_eq!(
                paths.row_ids(probe),
                queried,
                "{}",
                String::from_utf8_lossy(probe)
            );
            assert_eq!(archive_ids(&c, Some(&paths), probe).unwrap(), queried);
            assert_eq!(archive_ids(&c, None, probe).unwrap(), queried);
        }
        assert_eq!(paths.row_ids(b"/games/shared.nes"), vec![3, 9]);
        assert!(paths.row_ids(b"/games/text.nes").is_empty());
    }
}
