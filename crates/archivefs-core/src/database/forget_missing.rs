//! "Forget confirmed-missing games": removes dead catalogue rows, nothing else.
//!
//! Eligibility is not re-derived here. A row is `ConfirmedMissing` only when
//! the existing catalogue authority agrees on every link of the chain:
//! [`preview_catalogue_health`] says the path is absent with no move candidate,
//! [`Database::source_health`] says the owning source is `Healthy` (bound,
//! reachable, latest scan for this generation complete), the persisted source
//! enablement says it is enabled and not barred since that scan, and the row
//! carries a `missing` observation written by *that* latest scan. At apply time
//! the write-boundary rule [`assert_missing_authority`] is run again inside the
//! transaction.
//!
//! **Proven duplicates.** A row the library flags missing whose file another
//! row now lists is normally `PossiblyMoved` and never forgotten. When the
//! caller supplies proof from `collection reconcile` that the other row is the
//! very same file (EmuWiz's own move record and the inode, or the same file
//! object: same inode, created before the old path was last seen, on the same
//! disk, never in the library at the same time), it is `ProvenDuplicate` and is
//! forgotten exactly like a confirmed-missing row: same source authority, same
//! receipt and Undo. A name and size, or a name, size and date, is never proof.
//! A row that carries anything beyond automatic scan state (a DAT identity,
//! verified facts, metadata, a manual system choice, a collection or favourite,
//! an import record or check history) is kept for review instead.
//!
//! No file, directory, artwork, save or manual is ever opened for writing. Undo
//! uses a receipt file beside the database (the `restore.rs` precedent); no new
//! schema and no second transaction framework.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::catalogue_health::{assert_missing_authority, latest_actual_attempt};
use super::{ArchiveFsError, Database, Result, db_error, now_utc_string};
use crate::catalogue_health::{
    BoundRoot, CatalogueHealth, ScanCoverageState, SourceHealthState, SourceRootBinding,
    observe_owned, preview_catalogue_health_told, source_root_identity,
};
use crate::emulator_environment::FsProbe;
use crate::storage_state::{StorageState, look_for_all};

/// Prefix of every refusal caused by a plan that no longer matches the database.
pub const FORGET_PLAN_STALE: &str = "STALE PLAN";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingClassification {
    /// Accepted by the forget operation.
    ConfirmedMissing,
    /// An old location of a file another row now lists, proven the same file
    /// (see the module docs). Accepted by the forget operation.
    ProvenDuplicate,
    /// A record of a source folder that has been removed from the library,
    /// whose file is gone from its old path and from the same relative path in
    /// every configured source, and which carries no identity, collection or
    /// manual state. Accepted by the forget operation only when removed-source
    /// records were asked for. Removal rests on those facts, never on a name or
    /// size match.
    RemovedSourceAbsent,
    /// Listed twice: a file flagged missing that is present at its own path,
    /// inside a folder that is now one present game of the same source (an
    /// arcade set folder, for example), so the scan no longer lists the file
    /// on its own. Its file is not absent, so this is not a removal of a
    /// missing game: only the second listing goes. Offered only when the
    /// caller asks for it ([`Database::preview_forget_missing_with_set_members`]),
    /// and only for a row that carries no kept state and still has the title
    /// a scan gave it.
    SubsumedBySet,
    PossiblyMoved,
    SourceUnavailable,
    ScanIncomplete,
    ReviewRequired,
    NotMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForgetEvidence {
    pub scan_run_id: i64,
    pub source_generation: i64,
    pub missing_recorded_at: String,
}

/// Rows that would be removed with the entry (all catalogue state, no files).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RelatedRows {
    pub platform_assignments: usize,
    pub scan_observations: usize,
    pub dat_identities: usize,
    pub verified_identity_facts: usize,
    pub screenscraper_enrichments: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForgetMissingEntry {
    pub archive_id: i64,
    pub display_name: String,
    pub platform: Option<String>,
    pub source_folder_id: i64,
    #[serde(serialize_with = "lossy_path")]
    pub source_path: PathBuf,
    #[serde(serialize_with = "lossy_path")]
    pub absolute_path: PathBuf,
    pub classification: MissingClassification,
    /// Source state observed for this preview, not proof of file contents.
    pub source_health: Option<SourceHealthState>,
    /// Historical catalogue evidence. Previewing never refreshes these dates.
    pub last_seen_at: String,
    pub historical_missing_at: Option<String>,
    pub reason: String,
    /// Present exactly for `ConfirmedMissing`.
    pub evidence: Option<ForgetEvidence>,
    /// Rows removed with a confirmed entry. Always empty otherwise.
    pub removes: RelatedRows,
    /// A confirmed entry is journalled in a receipt before removal, so undo can
    /// restore the entry and every row listed in `removes`.
    pub undo_restorable: bool,
    /// For a `ProvenDuplicate`: the row that lists the file now, and the proof.
    pub replaced_by: Option<ReplacedBy>,
    /// A record of a folder taken out of the settings for which no drive was
    /// ever recorded: its file is not there, but only a person can say that no
    /// drive is missing. Offered on its own, never with what is proven.
    pub drive_unrecorded: bool,
    /// A record of a folder taken out of the settings whose storage gave no
    /// clear answer: why. Nobody can say then that its file is gone.
    pub not_judged: Option<StorageState>,
}

/// The row a proven duplicate is an old location of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplacedBy {
    pub archive_id: i64,
    #[serde(serialize_with = "lossy_path")]
    pub absolute_path: PathBuf,
    /// The reconcile evidence tier that proved it (never a name/size match).
    pub proof: String,
}

/// Proof, from `collection reconcile`, that a flagged row's file is listed by
/// another row. Keyed by the flagged row's archive id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateProof {
    pub replaced_by: i64,
    pub proof: String,
}

/// The proofs [`Database::preview_forget_missing_with_proven_duplicates`]
/// accepts: only records the library flags missing, graded confirmed (move
/// record and inode) or same file object, with one current row named as the
/// file. Metadata, name-and-size and weaker grades are left out.
pub fn proven_duplicates(
    report: &crate::collection_intelligence::ReconciliationReport,
) -> BTreeMap<i64, DuplicateProof> {
    use crate::collection_intelligence::{EvidenceTier as T, RecordSet};
    report
        .records
        .iter()
        .filter(|r| r.set == RecordSet::FlaggedMissing)
        .filter(|r| {
            matches!(
                r.tier,
                T::ConfirmedContent | T::ConfirmedObject | T::SameFileObject
            )
        })
        .filter_map(|r| {
            Some((
                r.archive_id,
                DuplicateProof {
                    replaced_by: r.target_archive_id?,
                    proof: r.code.to_string(),
                },
            ))
        })
        .collect()
}

fn lossy_path<S: serde::Serializer>(path: &Path, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&path.to_string_lossy())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ForgetMissingCounts {
    pub total: usize,
    pub confirmed_missing: usize,
    pub proven_duplicate: usize,
    pub removed_source_absent: usize,
    pub subsumed_by_set: usize,
    pub possibly_moved: usize,
    pub source_unavailable: usize,
    pub scan_incomplete: usize,
    pub review_required: usize,
    pub not_missing: usize,
}

/// Read-only, deterministic preview. Carries the catalogue epoch and every
/// piece of evidence it used; apply refuses unless a fresh preview matches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetMissingPlan {
    /// When this read-only preview completed. Display freshness only; excluded
    /// from the selection token and never used to authorize removal.
    pub checked_at: String,
    pub counts: ForgetMissingCounts,
    /// Every non-`NotMissing` row, ordered by archive id.
    pub entries: Vec<ForgetMissingEntry>,
    /// Folders that lost most of their games at once and wait for a person's
    /// word ([`Database::confirm_games_gone`]); their games are not offered.
    pub unconfirmed_losses: Vec<super::SuddenLoss>,
    /// Folder links that lead to other storage than was scanned, with games
    /// that were on it ([`Database::accept_linked_storage`]).
    pub other_storage: Vec<PathBuf>,
    /// Where the records say each old row's game went, graded (see
    /// [`crate::catalogue_supersession::successors`]), and the place of the
    /// first candidate of each: read once here, so the folder clean-up does
    /// not grade the whole library a second time. Display only: never part of
    /// the selection token.
    pub successors: BTreeMap<i64, crate::catalogue_supersession::Successor>,
    pub successor_places: BTreeMap<i64, PathBuf>,
    database_path: PathBuf,
    epoch: i64,
    configured_roots: Vec<PathBuf>,
    proofs: Option<BTreeMap<i64, DuplicateProof>>,
    removed_sources: bool,
    /// Whether rows listed twice inside a game folder were asked for.
    set_members: bool,
    /// Whether chosen records that may have moved (a successor by the
    /// library's records, see [`crate::catalogue_supersession`]) are retired
    /// too: the folder clean-up, after a confirmation naming the match.
    retire_moves: bool,
    /// When set, only these archive ids may be forgotten: the plan is the
    /// ordinary reviewed plan narrowed to the chosen rows. Every eligibility
    /// rule, revalidation, journal and Undo applies unchanged to those rows.
    selection: Option<BTreeSet<i64>>,
}

/// A removable entry's classification (see [`ForgetMissingPlan::removable`]).
fn is_removable(classification: MissingClassification) -> bool {
    matches!(
        classification,
        MissingClassification::ConfirmedMissing
            | MissingClassification::ProvenDuplicate
            | MissingClassification::RemovedSourceAbsent
            | MissingClassification::SubsumedBySet
    )
}

impl ForgetMissingPlan {
    pub fn confirmed(&self) -> impl Iterator<Item = &ForgetMissingEntry> {
        self.entries
            .iter()
            .filter(|e| e.classification == MissingClassification::ConfirmedMissing)
    }

    /// Every row the forget removes: confirmed missing, proven duplicates and
    /// (when asked for) absent records of removed sources.
    pub fn removable(&self) -> impl Iterator<Item = &ForgetMissingEntry> {
        self.entries.iter().filter(|e| {
            is_removable(e.classification)
                && self
                    .selection
                    .as_ref()
                    .is_none_or(|chosen| chosen.contains(&e.archive_id))
        })
    }

    /// This plan for `ids` only, all of them chosen in it: the same records,
    /// judged the same, without looking at everything again. Applying it looks
    /// again, and refuses when any of them would now be judged otherwise.
    pub(crate) fn narrowed(mut self, ids: &[i64]) -> Self {
        let ids: BTreeSet<i64> = ids
            .iter()
            .copied()
            .filter(|id| self.selection.as_ref().is_none_or(|all| all.contains(id)))
            .collect();
        self.selection = Some(ids);
        self
    }

    /// The archive ids this plan was narrowed to, when it was.
    pub fn selection(&self) -> Option<&BTreeSet<i64>> {
        self.selection.as_ref()
    }

    /// Chosen ids that this plan will not forget, each with the reason: the
    /// classification the preview gave the row, or `None` when the row is not
    /// a missing entry at all (present in the catalogue, or no such id).
    pub fn selected_but_not_removable(&self) -> Vec<(i64, Option<MissingClassification>)> {
        let Some(chosen) = &self.selection else {
            return Vec::new();
        };
        chosen
            .iter()
            .filter_map(
                |id| match self.entries.iter().find(|e| e.archive_id == *id) {
                    Some(e) if is_removable(e.classification) => None,
                    Some(e) => Some((*id, Some(e.classification))),
                    None => Some((*id, None)),
                },
            )
            .collect()
    }

    /// Identifies exactly this reviewed selection (the removable rows, their
    /// evidence and the catalogue epoch). A CLI can hand it back to apply.
    pub fn token(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.database_path.as_os_str().as_bytes());
        hash.update(self.epoch.to_le_bytes());
        if self.retire_moves {
            hash.update(b"retire-moves");
        }
        for e in self.removable() {
            if let Some(by) = &e.replaced_by {
                hash.update(b"duplicate");
                hash.update(by.archive_id.to_le_bytes());
                hash.update(by.absolute_path.as_os_str().as_bytes());
            }
            hash.update(e.archive_id.to_le_bytes());
            hash.update(e.source_folder_id.to_le_bytes());
            hash.update(e.absolute_path.as_os_str().as_bytes());
            if e.classification == MissingClassification::SubsumedBySet {
                hash.update(b"set-member");
                hash.update(e.historical_missing_at.as_deref().unwrap_or("").as_bytes());
                hash.update(e.display_name.as_bytes());
                continue;
            }
            let Some(ev) = e.evidence.as_ref() else {
                // A removed source's record has no scan evidence; its
                // classification is part of the selection.
                hash.update(b"removed-source");
                continue;
            };
            hash.update(ev.scan_run_id.to_le_bytes());
            hash.update(ev.source_generation.to_le_bytes());
            hash.update(ev.missing_recorded_at.as_bytes());
        }
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetMissingResult {
    pub forgotten: usize,
    pub archive_ids: Vec<i64>,
    pub removed: RelatedRows,
    /// Records left in the library because their storage gave no clear answer
    /// (a timeout, a read error, no permission) at the last look.
    pub not_checked: Vec<i64>,
    /// `None` when nothing was forgotten.
    pub receipt_path: Option<PathBuf>,
}

/// A forget-missing receipt on disk whose forget has not been undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetMissingReceiptSummary {
    pub receipt_path: PathBuf,
    /// When the forget was journalled (UTC, `YYYY-MM-DDTHH:MM:SSZ`).
    pub created_at: String,
    /// Catalogue entries the receipt would put back.
    pub forgotten: usize,
}

/// Receipts beside `db` whose forget has not been undone, newest first. The
/// receipts are what [`Database::apply_forget_confirmed_missing`] journals,
/// so Undo can be offered after a restart. Read-only; a receipt that cannot
/// be read, that belongs to another database, or whose name only resembles
/// a receipt is skipped. Symlinks are not followed.
pub fn list_undoable_forget_missing_receipts(db: &Path) -> Vec<ForgetMissingReceiptSummary> {
    let Some(parent) = db.parent() else {
        return Vec::new();
    };
    let name = db.file_name().unwrap_or_default().to_string_lossy();
    let prefix = format!("{name}.forget-missing-");
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut receipts: Vec<ForgetMissingReceiptSummary> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".json"))
                && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
        })
        .filter_map(|path| {
            let receipt = read_receipt(&path).ok()?;
            if receipt.database_path != db || receipt.state == ReceiptState::Undone {
                return None;
            }
            let forgotten = receipt
                .tables
                .iter()
                .find(|table| table.table == "archives")
                .map_or(0, |table| table.rows.len());
            Some(ForgetMissingReceiptSummary {
                receipt_path: path,
                created_at: receipt.created_at,
                forgotten,
            })
        })
        .collect();
    receipts.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.receipt_path.cmp(&a.receipt_path))
    });
    receipts
}

struct SourceAuthority {
    health: SourceHealthState,
    enabled: bool,
    barred_through: i64,
    latest: Option<(i64, ScanCoverageState, Option<i64>)>,
}

impl Database {
    /// Classifies every catalogue row and selects the confirmed-missing ones.
    /// Performs no writes.
    pub fn preview_forget_confirmed_missing(
        &self,
        configured_roots: &[PathBuf],
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_inner(configured_roots, None, false, None)
    }

    /// The consolidated library clean-up preview: confirmed missing records,
    /// proven duplicates from `proofs` when given, and, when
    /// `removed_sources` is set, absent records of removed source folders
    /// (see [`MissingClassification::RemovedSourceAbsent`]). Read-only.
    pub fn preview_forget_missing_for_cleanup(
        &self,
        configured_roots: &[PathBuf],
        proofs: Option<BTreeMap<i64, DuplicateProof>>,
        removed_sources: bool,
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_inner(configured_roots, proofs, removed_sources, None)
    }

    /// [`Self::preview_forget_missing_for_cleanup`] narrowed to the chosen
    /// `archive_ids`: the same reviewed, undoable plan, but only those rows
    /// can be forgotten. A chosen id that is not eligible (still present,
    /// scan incomplete, review required, unknown) is left alone and listed by
    /// [`ForgetMissingPlan::selected_but_not_removable`]. Read-only.
    pub fn preview_forget_missing_selected(
        &self,
        configured_roots: &[PathBuf],
        proofs: Option<BTreeMap<i64, DuplicateProof>>,
        removed_sources: bool,
        archive_ids: &[i64],
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_inner(
            configured_roots,
            proofs,
            removed_sources,
            Some(archive_ids.iter().copied().collect()),
        )
    }

    /// [`Self::preview_forget_confirmed_missing`] that also selects proven
    /// duplicates (see the module docs) from `proofs`
    /// ([`proven_duplicates`]). Performs no writes.
    pub fn preview_forget_missing_with_proven_duplicates(
        &self,
        configured_roots: &[PathBuf],
        proofs: BTreeMap<i64, DuplicateProof>,
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_inner(configured_roots, Some(proofs), false, None)
    }

    /// [`Self::preview_forget_missing_selected`] (or, with no `archive_ids`,
    /// [`Self::preview_forget_missing_for_cleanup`]) that also offers rows
    /// listed twice inside a game folder
    /// ([`MissingClassification::SubsumedBySet`]). Read-only.
    pub fn preview_forget_missing_with_set_members(
        &self,
        configured_roots: &[PathBuf],
        proofs: Option<BTreeMap<i64, DuplicateProof>>,
        removed_sources: bool,
        archive_ids: Option<&[i64]>,
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_options(
            configured_roots,
            proofs,
            removed_sources,
            true,
            archive_ids.map(|ids| ids.iter().copied().collect()),
            false,
            &mut |_, _, _| Ok(()),
        )
    }

    fn preview_forget_missing_inner(
        &self,
        configured_roots: &[PathBuf],
        proofs: Option<BTreeMap<i64, DuplicateProof>>,
        removed_sources: bool,
        selection: Option<BTreeSet<i64>>,
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_options(
            configured_roots,
            proofs,
            removed_sources,
            false,
            selection,
            false,
            &mut |_, _, _| Ok(()),
        )
    }

    /// The folder clean-up's retirement: [`Self::preview_forget_missing_selected`]
    /// with removed sources, narrowed to `archive_ids`, in which a chosen
    /// record that may have moved is retired as well. The person chose that
    /// after a confirmation naming the match; nothing of the record is copied
    /// to the matching game, and the receipt keeps all of it for Undo. Every
    /// other rule (storage present, file absent, nothing kept on the record,
    /// revalidation in the transaction) applies unchanged. Read-only.
    pub fn preview_retire_chosen_records(
        &self,
        configured_roots: &[PathBuf],
        archive_ids: &[i64],
    ) -> Result<ForgetMissingPlan> {
        self.preview_retire_chosen_records_told(
            configured_roots,
            archive_ids,
            &mut |_, _, _| Ok(()),
        )
    }

    /// [`Self::preview_retire_chosen_records`] that says what it is doing and
    /// how far it is. An error from `tell` ends it.
    pub(crate) fn preview_retire_chosen_records_told(
        &self,
        configured_roots: &[PathBuf],
        archive_ids: &[i64],
        tell: &mut dyn FnMut(&'static str, usize, usize) -> Result<()>,
    ) -> Result<ForgetMissingPlan> {
        self.preview_forget_missing_options(
            configured_roots,
            None,
            true,
            false,
            Some(archive_ids.iter().copied().collect()),
            true,
            tell,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn preview_forget_missing_options(
        &self,
        configured_roots: &[PathBuf],
        proofs: Option<BTreeMap<i64, DuplicateProof>>,
        removed_sources: bool,
        set_members: bool,
        selection: Option<BTreeSet<i64>>,
        retire_moves: bool,
        tell: &mut dyn FnMut(&'static str, usize, usize) -> Result<()>,
    ) -> Result<ForgetMissingPlan> {
        let report = preview_catalogue_health_told(self, configured_roots, &mut |done, total| {
            tell("Looking whether each game is still there", done, total)
        })?;
        let epoch = report.epoch.ok_or_else(|| {
            ArchiveFsError::Database(
                "catalogue authority is unavailable on this schema; nothing can be forgotten"
                    .into(),
            )
        })?;
        let health: HashMap<_, _> = self
            .source_health(configured_roots)?
            .into_iter()
            .map(|h| (h.source_id, h))
            .collect();
        let mut authority = HashMap::new();
        for source in &report.sources {
            let id = source.source_id;
            let enablement: Option<(bool, i64)> = self
                .connection
                .query_row(
                    "SELECT enabled,barred_through_run FROM source_enablement WHERE source_folder_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| db_error("read source enablement", e))?;
            let latest = latest_actual_attempt(&self.connection, id)?;
            let (enabled, barred_through) = enablement.unwrap_or((true, 0));
            authority.insert(
                id,
                SourceAuthority {
                    health: health
                        .get(&id)
                        .map_or(SourceHealthState::SourceUnavailable, |h| h.state),
                    enabled,
                    barred_through,
                    latest,
                },
            );
        }
        let audited: HashSet<i64> = {
            let mut stmt = self
                .connection
                .prepare("SELECT DISTINCT archive_id FROM dat_set_audit_results WHERE archive_id IS NOT NULL")
                .map_err(|e| db_error("read audit references", e))?;
            stmt.query_map([], |r| r.get(0))
                .and_then(|rows| rows.collect::<std::result::Result<_, _>>())
                .map_err(|e| db_error("read audit references", e))?
        };

        let present: HashMap<i64, &crate::PersistedArchive> = report
            .rows
            .iter()
            .filter(|row| {
                matches!(
                    row.health,
                    CatalogueHealth::PresentVerified | CatalogueHealth::PresentNotVerified
                )
            })
            .map(|row| (row.archive.id, &row.archive))
            .collect();
        let present_by_path: HashMap<&Path, &crate::PersistedArchive> = present
            .values()
            .map(|archive| (archive.absolute_path.as_path(), *archive))
            .collect();
        // Where the records say each old row's game went (the library's rows
        // and EmuWiz's own rename history; no file is read). A row with any
        // successor, proven or not, is a possible move and is never removed.
        let all_paths: HashMap<i64, PathBuf> = report
            .rows
            .iter()
            .map(|row| (row.archive.id, row.archive.absolute_path.clone()))
            .collect();
        tell("Comparing old records with the games you have", 0, 0)?;
        let successors = {
            let archives: Vec<crate::PersistedArchive> =
                report.rows.iter().map(|row| row.archive.clone()).collect();
            let configured: HashSet<i64> = self
                .list_source_folders()?
                .into_iter()
                .map(|source| source.id)
                .collect();
            crate::catalogue_supersession::successors(
                &archives,
                &crate::catalogue_supersession::rename_history(&self.path),
                Some(&configured),
                &self.reconciliation_row_hashes()?,
            )
        };
        let mut counts = ForgetMissingCounts::default();
        let mut entries = Vec::new();
        let mut unconfirmed =
            super::storage_away::unconfirmed_losses(&self.connection, &self.path, None)?;
        // Said with what is at each folder now: a folder gone from a
        // connected drive is not "storage that is not connected".
        self.look_at_loss_places(&mut unconfirmed.losses)?;
        let mut linked = super::storage_away::LinkedFolders::new(&self.path);
        let old_places = if removed_sources {
            tell("Looking at the folders taken out of your settings", 0, 0)?;
            self.look_at_removed_sources(
                report
                    .rows
                    .iter()
                    .filter(|row| row.health == CatalogueHealth::OrphanedSource)
                    .map(|row| &row.archive)
                    .map(|a| (a.id, a.source_folder_id, a.absolute_path.as_path())),
            )?
        } else {
            HashMap::new()
        };
        let roots: HashMap<i64, _> = report
            .sources
            .iter()
            .map(|s| {
                (
                    s.source_id,
                    (s.root.as_path(), source_root_identity(&s.root)),
                )
            })
            .collect();
        // What each record holds, read once for all of them.
        let held = std::cell::OnceCell::new();
        let held = || -> Result<&Held> {
            if held.get().is_none() {
                let _ = held.set(Held::read(&self.connection)?);
            }
            Ok(held.get().expect("just set"))
        };
        for (at, row) in report.rows.iter().enumerate() {
            if at % 1024 == 0 {
                tell("Sorting the old records", at, report.rows.len())?;
            }
            let a = &row.archive;
            let auth = authority.get(&a.source_folder_id);
            let mut replaced_by = None;
            let mut drive_unrecorded = false;
            let mut not_judged = None;
            let proof = proofs.as_ref().and_then(|p| p.get(&a.id));
            let (classification, reason, evidence) = match row.health {
                CatalogueHealth::PossiblyMoved if proof.is_some() => {
                    let proof = proof.expect("checked");
                    match present.get(&proof.replaced_by) {
                        Some(by) if by.last_verified_missing_at.is_none() && by.id != a.id => {
                            let kept = held()?.kept(a.id);
                            match classify_absent(
                                a.last_verified_missing_at.as_deref(),
                                true,
                                auth,
                                audited.contains(&a.id),
                            ) {
                                (MissingClassification::ConfirmedMissing, _, evidence)
                                    if kept.is_empty() =>
                                {
                                    replaced_by = Some(ReplacedBy {
                                        archive_id: by.id,
                                        absolute_path: by.absolute_path.clone(),
                                        proof: proof.proof.clone(),
                                    });
                                    (
                                        MissingClassification::ProvenDuplicate,
                                        format!(
                                            "an old location of {}: proven the same file ({}); \
                                             source healthy and enabled",
                                            by.absolute_path.display(),
                                            proof.proof
                                        ),
                                        evidence,
                                    )
                                }
                                (MissingClassification::ConfirmedMissing, _, _) => (
                                    MissingClassification::ReviewRequired,
                                    format!(
                                        "proven to be an old location of {}, but it carries {}; \
                                         kept for review",
                                        by.absolute_path.display(),
                                        kept.join(", ")
                                    ),
                                    None,
                                ),
                                other => other,
                            }
                        }
                        _ => (
                            MissingClassification::PossiblyMoved,
                            "the proven replacement is no longer listed as present; \
                             review as a move, not a removal"
                                .to_string(),
                            None,
                        ),
                    }
                }
                CatalogueHealth::PresentVerified | CatalogueHealth::PresentNotVerified
                    if set_members && a.last_verified_missing_at.is_some() =>
                {
                    match self.game_folder_holding(a, &present_by_path, &held)? {
                        Some((set, kept)) if !kept.is_empty() => (
                            MissingClassification::ReviewRequired,
                            format!(
                                "listed twice: also inside the game \"{}\" ({}), but this entry keeps {}; it is kept for review",
                                set.display_name,
                                set.absolute_path.display(),
                                kept.join(", ")
                            ),
                            None,
                        ),
                        Some((set, _)) => {
                            replaced_by = Some(ReplacedBy {
                                archive_id: set.id,
                                absolute_path: set.absolute_path.clone(),
                                proof: "set member".into(),
                            });
                            (
                                MissingClassification::SubsumedBySet,
                                format!(
                                    "listed twice: the file is still here, and it is also inside the game \"{}\" ({}), which the library lists as one game",
                                    set.display_name,
                                    set.absolute_path.display()
                                ),
                                None,
                            )
                        }
                        None => (
                            MissingClassification::NotMissing,
                            "the file is present".to_string(),
                            None,
                        ),
                    }
                }
                CatalogueHealth::PresentVerified | CatalogueHealth::PresentNotVerified => (
                    MissingClassification::NotMissing,
                    "the file is present".to_string(),
                    None,
                ),
                // A freshly checked checksum is evidence of a move. A file name,
                // with or without the same size, is not on its own: the row is
                // judged as missing, and the graded successors below say what
                // the library's records show (a likely or unclear move is still
                // kept for review; a name alone is only mentioned).
                CatalogueHealth::PossiblyMoved
                    if row.move_candidates.iter().any(|c| {
                        c.evidence == crate::catalogue_health::MoveEvidence::VerifiedSha256
                    }) =>
                {
                    (
                        MissingClassification::PossiblyMoved,
                        format!(
                            "{} possible new location(s) found, one with the same checksum; review as a move, not a removal",
                            row.move_candidates.len()
                        ),
                        None,
                    )
                }
                CatalogueHealth::PossiblyMoved => classify_absent(
                    a.last_verified_missing_at.as_deref(),
                    true,
                    auth,
                    audited.contains(&a.id),
                ),
                CatalogueHealth::OrphanedSource if removed_sources => {
                    let chosen =
                        retire_moves && selection.as_ref().is_some_and(|ids| ids.contains(&a.id));
                    let old_place = old_places.get(&a.id).copied();
                    let (classification, reason, by) = self.classify_removed_source_row(
                        a,
                        configured_roots,
                        &present_by_path,
                        old_place,
                        chosen,
                        held()?,
                    )?;
                    replaced_by = by;
                    drive_unrecorded = classification == MissingClassification::RemovedSourceAbsent
                        && old_place.is_some_and(|place| !place.drive_proven);
                    let state = old_place.map_or(StorageState::TimedOut, |place| place.state);
                    not_judged = (classification == MissingClassification::SourceUnavailable
                        && state != StorageState::Missing)
                        .then_some(state);
                    (classification, reason, None)
                }
                CatalogueHealth::OrphanedSource => (
                    MissingClassification::SourceUnavailable,
                    "the owning source is no longer configured".into(),
                    None,
                ),
                // A game behind a library link: present through the link, or
                // behind a link whose storage is not connected.
                CatalogueHealth::NotChecked
                    if roots
                        .get(&a.source_folder_id)
                        .is_some_and(|(root, identity)| {
                            crate::catalogue_health::owned_link_row(
                                root,
                                *identity,
                                &a.absolute_path,
                                crate::archive_kind_is_directory_item(&a.archive_kind),
                                false,
                            )
                        }) =>
                {
                    (
                        MissingClassification::NotMissing,
                        "the file is present through its link".to_string(),
                        None,
                    )
                }
                CatalogueHealth::NotChecked
                    if roots.get(&a.source_folder_id).is_some_and(|(root, _)| {
                        linked.storage_is_away(root, &a.absolute_path)
                    }) =>
                {
                    (
                        MissingClassification::SourceUnavailable,
                        "the folder link above it leads to storage that is not connected, or \
                         not to the storage that was scanned"
                            .to_string(),
                        None,
                    )
                }
                CatalogueHealth::NotChecked | CatalogueHealth::Missing => {
                    let confirmed_row = row.health == CatalogueHealth::Missing;
                    classify_absent(
                        a.last_verified_missing_at.as_deref(),
                        confirmed_row,
                        auth,
                        audited.contains(&a.id),
                    )
                }
            };
            // Chosen in the folder clean-up, where the person sees that many
            // games left this folder at once: when the drive is connected and
            // readable and the folder is gone or the games are not in it, that
            // choice confirms they are gone. A drive away or unproven, or an
            // empty folder where a drive may be connected, still holds them.
            let chosen_here = retire_moves
                && selection
                    .as_ref()
                    .is_some_and(|chosen| chosen.contains(&a.id));
            let loss = unconfirmed.of(a.id).filter(|loss| {
                !(chosen_here
                    && matches!(
                        loss.place,
                        super::storage_away::LossPlace::FolderGone
                            | super::storage_away::LossPlace::GamesGone
                    ))
            });
            let reason = match (unconfirmed.of(a.id), loss) {
                (Some(held), None) => format!(
                    "{reason}. {}. You chose to clean up this folder, which confirms these games \
                     are gone; Undo puts them back",
                    held.describe()
                ),
                _ => reason,
            };
            let (classification, reason, evidence) = match (classification, loss) {
                // A file that is present is not part of a loss.
                (class, Some(loss))
                    if is_removable(class) && class != MissingClassification::SubsumedBySet =>
                {
                    (
                        MissingClassification::SourceUnavailable,
                        loss.describe_held(),
                        None,
                    )
                }
                (
                    MissingClassification::ConfirmedMissing
                    | MissingClassification::RemovedSourceAbsent,
                    None,
                ) if retire_moves
                    && selection
                        .as_ref()
                        .is_some_and(|chosen| chosen.contains(&a.id))
                    && successors
                        .get(&a.id)
                        .is_some_and(|found| found.grade.protects()) =>
                {
                    // Chosen for retirement in the folder clean-up: removable
                    // as its own scan evidence says, with the match named.
                    (
                        classification,
                        format!(
                            "{reason}; it may have moved ({}), and you chose to retire it: \
                             nothing of it is copied to that game, and Undo puts it back",
                            successors[&a.id].reason()
                        ),
                        evidence,
                    )
                }
                (
                    MissingClassification::ConfirmedMissing
                    | MissingClassification::RemovedSourceAbsent,
                    None,
                ) if successors
                    .get(&a.id)
                    .is_some_and(|found| found.grade.protects()) =>
                {
                    let found = &successors[&a.id];
                    let class = if found.grade
                        == crate::catalogue_supersession::SuccessorGrade::Ambiguous
                    {
                        MissingClassification::ReviewRequired
                    } else {
                        MissingClassification::PossiblyMoved
                    };
                    (
                        class,
                        format!("{}; review it as a move, not a removal", found.reason()),
                        None,
                    )
                }
                (class, None) if successors.contains_key(&a.id) => {
                    // Weak or contradicted: said beside the reason, nothing more.
                    // The note only: the classification and its scan
                    // evidence stay exactly as they were.
                    (
                        class,
                        format!("{reason} ({})", successors[&a.id].reason()),
                        evidence,
                    )
                }
                other => (other.0, reason, evidence),
            };
            counts.total += 1;
            match classification {
                MissingClassification::ConfirmedMissing => counts.confirmed_missing += 1,
                MissingClassification::ProvenDuplicate => counts.proven_duplicate += 1,
                MissingClassification::RemovedSourceAbsent => counts.removed_source_absent += 1,
                MissingClassification::SubsumedBySet => counts.subsumed_by_set += 1,
                MissingClassification::PossiblyMoved => counts.possibly_moved += 1,
                MissingClassification::SourceUnavailable => counts.source_unavailable += 1,
                MissingClassification::ScanIncomplete => counts.scan_incomplete += 1,
                MissingClassification::ReviewRequired => counts.review_required += 1,
                MissingClassification::NotMissing => {
                    counts.not_missing += 1;
                    continue;
                }
            }
            let confirmed = is_removable(classification);
            let removes = if confirmed {
                held()?.related(a.id)
            } else {
                RelatedRows::default()
            };
            let source_path = report
                .sources
                .iter()
                .find(|s| s.source_id == a.source_folder_id)
                .map(|s| s.root.clone())
                .unwrap_or_default();
            entries.push(ForgetMissingEntry {
                archive_id: a.id,
                display_name: a.display_name.clone(),
                platform: a.platform.clone(),
                source_folder_id: a.source_folder_id,
                source_path,
                absolute_path: a.absolute_path.clone(),
                classification,
                source_health: health.get(&a.source_folder_id).map(|h| h.state),
                last_seen_at: a.last_seen_at.clone(),
                historical_missing_at: a.last_verified_missing_at.clone(),
                reason,
                evidence,
                removes,
                undo_restorable: confirmed,
                replaced_by,
                drive_unrecorded,
                not_judged,
            });
        }
        if self.catalogue_health_epoch()? != Some(epoch) {
            return Err(ArchiveFsError::Database(
                "the catalogue changed while previewing; preview again".into(),
            ));
        }
        entries.sort_by_key(|e| e.archive_id);
        Ok(ForgetMissingPlan {
            checked_at: now_utc_string(),
            counts,
            entries,
            unconfirmed_losses: unconfirmed.losses,
            other_storage: linked.on_other_storage(),
            successor_places: successors
                .values()
                .filter_map(|found| found.candidates.first())
                .filter_map(|id| Some((*id, all_paths.get(id)?.clone())))
                .collect(),
            successors,
            database_path: self.path.clone(),
            epoch,
            configured_roots: configured_roots.to_vec(),
            proofs,
            removed_sources,
            set_members,
            selection,
            retire_moves,
        })
    }

    /// The present game folder of the same source that holds `a`'s file, when
    /// `a` is a file row listed twice: its file is a regular file at its own
    /// path (not reached through a link) and the folder directly above it is
    /// a present, unflagged game of the same source. With it, what `a` keeps
    /// that would be lost with it (kept state, or a title the person set);
    /// only a row that keeps nothing may go.
    fn game_folder_holding<'p, 'h>(
        &self,
        a: &crate::PersistedArchive,
        present_by_path: &HashMap<&Path, &'p crate::PersistedArchive>,
        held: &dyn Fn() -> Result<&'h Held>,
    ) -> Result<Option<(&'p crate::PersistedArchive, Vec<&'static str>)>> {
        if crate::archive_kind_is_directory_item(&a.archive_kind) {
            return Ok(None);
        }
        let Some(set) = a
            .absolute_path
            .parent()
            .and_then(|parent| present_by_path.get(parent).copied())
        else {
            return Ok(None);
        };
        let holds = set.id != a.id
            && set.source_folder_id == a.source_folder_id
            && set.last_verified_missing_at.is_none()
            && crate::archive_kind_is_directory_item(&set.archive_kind)
            && fs::symlink_metadata(&a.absolute_path).is_ok_and(|m| m.is_file())
            && fs::symlink_metadata(&set.absolute_path).is_ok_and(|m| m.is_dir());
        if !holds {
            return Ok(None);
        }
        let mut kept = held()?.kept(a.id);
        if !title_from_scan(&a.display_name, &a.absolute_path) {
            kept.push("a title you set");
        }
        Ok(Some((set, kept)))
    }

    /// Where the files of folders taken out of the settings stand, by record
    /// (id, source, path). One bounded look for each folder; a folder that
    /// does not answer says nothing about any of its files.
    fn look_at_removed_sources<'p>(
        &self,
        files: impl Iterator<Item = (i64, i64, &'p Path)>,
    ) -> Result<HashMap<i64, OldPlace>> {
        let mut by_source: BTreeMap<i64, (Vec<i64>, Vec<PathBuf>)> = BTreeMap::new();
        for (id, source, path) in files {
            let (ids, paths) = by_source.entry(source).or_default();
            ids.push(id);
            paths.push(path.to_path_buf());
        }
        let mut out = HashMap::new();
        if by_source.is_empty() {
            return Ok(out);
        }
        let places = self.source_folder_places()?;
        let gate = crate::bounded_paths::PathGate::new();
        for (source, (ids, paths)) in by_source {
            let Some((root, true)) = places.get(&source).cloned() else {
                continue;
            };
            let recorded = self
                .catalogue_source_binding(source)?
                .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
            let folder = root.clone();
            let looked = gate.ask_while_progressing(&root, move |progress| {
                look_for_all(&folder, recorded.as_ref(), false, &paths, &mut || {
                    progress.tick()
                })
            });
            let Some(looked) = looked else {
                continue;
            };
            out.extend(ids.into_iter().zip(looked.states).map(|(id, state)| {
                let drive_proven = looked.drive_proven;
                (
                    id,
                    OldPlace {
                        state,
                        drive_proven,
                    },
                )
            }));
        }
        Ok(out)
    }

    /// The last look before `selected` are removed, for the records of folders
    /// taken out of the settings. Returns those that gave no clear answer.
    /// Done just before the write transaction, so a drive that hangs never
    /// keeps the library locked; the transaction checks that the library is
    /// still the one looked at.
    fn unclear_removed_rows(
        &self,
        plan: &ForgetMissingPlan,
        selected: &[&ForgetMissingEntry],
        mut came_back: Option<&mut BTreeSet<i64>>,
    ) -> Result<BTreeSet<i64>> {
        let rows: Vec<&ForgetMissingEntry> = selected
            .iter()
            .copied()
            .filter(|e| e.classification == MissingClassification::RemovedSourceAbsent)
            .collect();
        let mut unclear = BTreeSet::new();
        if rows.is_empty() {
            return Ok(unclear);
        }
        let now = self.look_at_removed_sources(
            rows.iter()
                .map(|e| (e.archive_id, e.source_folder_id, e.absolute_path.as_path())),
        )?;
        let mut relatives = Vec::with_capacity(rows.len());
        for e in &rows {
            match now.get(&e.archive_id) {
                Some(place) if place.state == StorageState::Available => {
                    match came_back.as_deref_mut() {
                        Some(back) => back.insert(e.archive_id),
                        None => return Err(stale("a file reappeared since the preview")),
                    };
                }
                Some(place) if place.gone(e.drive_unrecorded) => {}
                _ => {
                    unclear.insert(e.archive_id);
                }
            }
            let relative: Vec<u8> = self
                .connection
                .query_row(
                    "SELECT CAST(relative_path AS BLOB) FROM archives WHERE id=?1",
                    [e.archive_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| db_error("read a removed record's path", e))?
                .ok_or_else(|| stale("an entry no longer exists"))?;
            relatives.push(PathBuf::from(std::ffi::OsString::from_vec(relative)));
        }
        let gate = crate::bounded_paths::PathGate::new();
        for root in &plan.configured_roots {
            let mapped: Vec<PathBuf> = relatives.iter().map(|path| root.join(path)).collect();
            let asked = mapped.clone();
            let there = gate
                .ask_while_progressing(root, move |progress| {
                    asked
                        .iter()
                        .map(|path| {
                            progress.tick();
                            is_there(path)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| vec![None; mapped.len()]);
            for ((e, mapped), there) in rows.iter().zip(&mapped).zip(there) {
                let listed = e
                    .replaced_by
                    .as_ref()
                    .is_some_and(|by| by.absolute_path == *mapped);
                match there {
                    Some(there) if there == listed => {}
                    Some(_) => {
                        match came_back.as_deref_mut() {
                            Some(back) => back.insert(e.archive_id),
                            None => {
                                return Err(stale(
                                    "a file at a mapped path changed since the preview",
                                ));
                            }
                        };
                    }
                    None => {
                        unclear.insert(e.archive_id);
                    }
                }
            }
        }
        Ok(unclear)
    }

    /// Classifies one record of a source that is no longer configured. Only a
    /// source removed from the library (not one merely unavailable) qualifies;
    /// the record must be absent at its old path and at the same relative path
    /// in every configured source, and carry no kept state. A listed file at
    /// the same relative path with the same size is reported as the likely
    /// new location, for information only.
    fn classify_removed_source_row(
        &self,
        a: &crate::PersistedArchive,
        configured_roots: &[PathBuf],
        present_by_path: &HashMap<&Path, &crate::PersistedArchive>,
        old_place: Option<OldPlace>,
        chosen: bool,
        held: &Held,
    ) -> Result<(MissingClassification, String, Option<ReplacedBy>)> {
        use MissingClassification::{RemovedSourceAbsent, ReviewRequired, SourceUnavailable};
        if !held.removed_sources.contains(&a.source_folder_id) {
            return Ok((
                SourceUnavailable,
                "the owning source is no longer configured".into(),
                None,
            ));
        }
        match old_place {
            Some(place) if place.state == StorageState::Available => {
                return Ok((
                    ReviewRequired,
                    "the source was removed, but something is still at the old path; kept".into(),
                    None,
                ));
            }
            Some(place) if place.gone(chosen) => {}
            Some(place) if place.state == StorageState::Missing => {
                return Ok((
                    SourceUnavailable,
                    "no drive was recorded for the removed source, so a file that is gone cannot \
                     be told from a drive that is not connected; kept"
                        .into(),
                    None,
                ));
            }
            other => {
                let state = other.map_or(StorageState::TimedOut, |place| place.state);
                return Ok((
                    SourceUnavailable,
                    format!(
                        "the old path could not be checked ({}); kept",
                        state.label()
                    ),
                    None,
                ));
            }
        }
        let kept = held.kept(a.id);
        if !kept.is_empty() {
            return Ok((
                ReviewRequired,
                format!(
                    "a record of a removed source that carries {}; kept for review",
                    kept.join(", ")
                ),
                None,
            ));
        }
        let mut likely = None;
        for root in configured_roots {
            let mapped = root.join(&a.relative_path);
            match fs::symlink_metadata(&mapped) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Ok((
                        SourceUnavailable,
                        format!("{} could not be checked ({error}); kept", mapped.display()),
                        None,
                    ));
                }
                Ok(_) => match present_by_path.get(mapped.as_path()) {
                    Some(by) if a.size_bytes.is_some() && by.size_bytes == a.size_bytes => {
                        likely = Some(ReplacedBy {
                            archive_id: by.id,
                            absolute_path: by.absolute_path.clone(),
                            proof: "likely new location: same relative path in a configured \
                                    source, same size (information only, not proof)"
                                .into(),
                        });
                        break;
                    }
                    Some(by) => {
                        return Ok((
                            ReviewRequired,
                            format!(
                                "{} is listed at the same relative path but differs in size; \
                                 kept for review",
                                by.absolute_path.display()
                            ),
                            None,
                        ));
                    }
                    None => {
                        return Ok((
                            ReviewRequired,
                            format!(
                                "{} exists at the same relative path but is not listed as a \
                                 game; kept for review",
                                mapped.display()
                            ),
                            None,
                        ));
                    }
                },
            }
        }
        let reason = match &likely {
            Some(by) => format!(
                "the source was removed and the file is gone from its old path; it carries no \
                 kept state; {} is listed now",
                by.absolute_path.display()
            ),
            None => "the source was removed and the file is gone from its old path and from \
                     the same relative path in every configured source; it carries no kept \
                     state"
                .into(),
        };
        Ok((RemovedSourceAbsent, reason, likely))
    }

    /// The records with something of their own: what [`KEPT_STATE`] names, a
    /// checksum, an identity report, a check result, an installation.
    pub(crate) fn records_with_marks(&self) -> Result<HashSet<i64>> {
        marked_records(&self.connection)
    }

    /// Applies exactly the reviewed `plan`: all confirmed rows or nothing,
    /// except that a record of a removed folder whose storage gives no clear
    /// answer at the last look is left and named in the result.
    /// Any difference from a fresh preview is refused as a stale plan, then the
    /// authority is checked again inside the write transaction.
    pub fn apply_forget_confirmed_missing(
        &mut self,
        plan: &ForgetMissingPlan,
    ) -> Result<ForgetMissingResult> {
        if plan.database_path != self.path {
            return Err(ArchiveFsError::Database(
                "plan belongs to another database".into(),
            ));
        }
        if plan.removable().next().is_none() {
            return Ok(ForgetMissingResult {
                forgotten: 0,
                archive_ids: Vec::new(),
                removed: RelatedRows::default(),
                not_checked: Vec::new(),
                receipt_path: None,
            });
        }
        let fresh = self.preview_forget_missing_options(
            &plan.configured_roots,
            plan.proofs.clone(),
            plan.removed_sources,
            plan.set_members,
            plan.selection.clone(),
            plan.retire_moves,
            &mut |_, _, _| Ok(()),
        )?;
        if fresh.epoch != plan.epoch || fresh.token() != plan.token() {
            return Err(stale(
                "the library changed since the preview; preview again",
            ));
        }
        self.forget_reviewed(plan)
    }

    /// Retires the records of `plan`, all of them old records with nothing on
    /// them. Every one is looked at again inside the transaction that removes
    /// it: what is on it now, its title, whether a present file still has its
    /// name and size, its place and its file. One that changed is left as it
    /// is; how many were is the second value.
    pub(crate) fn retire_still_empty(
        &mut self,
        plan: &ForgetMissingPlan,
    ) -> Result<(ForgetMissingResult, usize)> {
        self.forget_rows(plan, true)
    }

    /// Removes the rows of a plan just found to be current. A record whose
    /// drive gives no clear answer at the last look is left out before
    /// anything is written, so Undo's receipt names exactly what is removed.
    pub(crate) fn forget_reviewed(
        &mut self,
        plan: &ForgetMissingPlan,
    ) -> Result<ForgetMissingResult> {
        self.forget_rows(plan, false).map(|(result, _)| result)
    }

    /// `only_empty`: see [`Self::retire_still_empty`]; else a record that
    /// changed refuses the whole plan.
    fn forget_rows(
        &mut self,
        plan: &ForgetMissingPlan,
        only_empty: bool,
    ) -> Result<(ForgetMissingResult, usize)> {
        let mut selected: Vec<&ForgetMissingEntry> = plan.removable().collect();
        let shown = selected.len();
        let mut came_back = BTreeSet::new();
        let unclear =
            self.unclear_removed_rows(plan, &selected, only_empty.then_some(&mut came_back))?;
        selected.retain(|e| !unclear.contains(&e.archive_id) && !came_back.contains(&e.archive_id));
        let not_checked: Vec<i64> = unclear.difference(&came_back).copied().collect();
        let mut receipt_path = None;
        if !selected.is_empty()
            && let Err(error) =
                self.forget_in_transaction(plan, &mut selected, only_empty, &mut receipt_path)
        {
            // Rolled back: nothing was removed, so the journal is void.
            if let Some(path) = &receipt_path {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        // A failure to mark the receipt is harmless: undo accepts an
        // unmarked receipt whose rows are all absent.
        if let Some(path) = &receipt_path {
            let _ = set_receipt_state(path, ReceiptState::Applied);
        }
        let mut removed = RelatedRows::default();
        for e in &selected {
            removed.platform_assignments += e.removes.platform_assignments;
            removed.scan_observations += e.removes.scan_observations;
            removed.dat_identities += e.removes.dat_identities;
            removed.verified_identity_facts += e.removes.verified_identity_facts;
            removed.screenscraper_enrichments += e.removes.screenscraper_enrichments;
        }
        let changed = shown - selected.len() - not_checked.len();
        let result = ForgetMissingResult {
            forgotten: selected.len(),
            archive_ids: selected.iter().map(|e| e.archive_id).collect(),
            removed,
            not_checked,
            receipt_path,
        };
        Ok((result, changed))
    }

    /// Removes `selected`, less what `only_empty` leaves out, and names the
    /// receipt it wrote before the first removal in `receipt`.
    fn forget_in_transaction(
        &mut self,
        plan: &ForgetMissingPlan,
        selected: &mut Vec<&ForgetMissingEntry>,
        only_empty: bool,
        receipt: &mut Option<PathBuf>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| db_error("begin forget missing", e))?;
        let epoch: i64 = tx
            .query_row(
                "SELECT revision FROM catalogue_health_epoch WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(|e| db_error("revalidate plan epoch", e))?;
        if !only_empty && epoch != plan.epoch {
            return Err(stale("the catalogue changed since the preview"));
        }
        if only_empty {
            let asked: Vec<(i64, &Path)> = selected
                .iter()
                .map(|e| (e.archive_id, e.absolute_path.as_path()))
                .collect();
            let empty =
                crate::library_cleanup::empty_records::still_empty(&tx, &self.path, &asked)?;
            selected.retain(|e| empty.contains(&e.archive_id));
        }
        let mut checked = HashSet::new();
        let mut held = Vec::with_capacity(selected.len());
        for e in selected.iter().copied() {
            match recheck_row(&tx, e, &mut checked) {
                Ok(()) => held.push(e),
                Err(error) if only_empty => {
                    log::info!("retire: record {} is left: {error}", e.archive_id);
                }
                Err(error) => return Err(error),
            }
        }
        *selected = held;
        if selected.is_empty() {
            return Ok(());
        }
        // The old rows go to the receipt before they are touched.
        let ids: Vec<i64> = selected.iter().map(|e| e.archive_id).collect();
        let snapshot = snapshot_of(&tx, &ids)?;
        *receipt = Some(write_new_receipt(&self.path, &plan.token(), &snapshot)?);
        for id in &ids {
            for table in CHILD_TABLES {
                tx.execute(&format!("DELETE FROM {table} WHERE archive_id=?1"), [id])
                    .map_err(|e| db_error("remove related catalogue rows", e))?;
            }
            let removed = tx
                .execute("DELETE FROM archives WHERE id=?1", [id])
                .map_err(|e| db_error("remove catalogue entry", e))?;
            if removed != 1 {
                return Err(stale("an entry changed during removal"));
            }
        }
        // Last look before commit: sources must still be what the plan used.
        for e in selected.iter() {
            if e.classification == MissingClassification::RemovedSourceAbsent {
                continue;
            }
            if BoundRoot::open(&e.source_path).map(|r| r.identity)
                != source_root_identity(&e.source_path)
            {
                return Err(stale("a source changed before commit"));
            }
        }
        tx.commit()
            .map_err(|e| db_error("commit forget missing", e))
    }

    pub(super) fn snapshot_rows(&self, ids: &[i64]) -> Result<Vec<TableSnapshot>> {
        snapshot_of(&self.connection, ids)
    }

    /// Restores a forgotten batch from its receipt, all or nothing. Refuses if
    /// already restored, if any id or path is occupied again, or if its source
    /// folder is gone.
    pub fn undo_forget_missing(&mut self, receipt_path: &Path) -> Result<usize> {
        let mut receipt = read_receipt(receipt_path)?;
        if receipt.database_path != self.path {
            return Err(ArchiveFsError::Database(
                "receipt belongs to another database".into(),
            ));
        }
        if receipt.state == ReceiptState::Undone {
            return Err(ArchiveFsError::Database(
                "this forget operation was already undone".into(),
            ));
        }
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| db_error("begin undo forget", e))?;
        let archives = receipt
            .tables
            .iter()
            .find(|t| t.table == "archives")
            .ok_or_else(|| ArchiveFsError::Database("receipt has no catalogue rows".into()))?;
        let col = |name: &str| archives.columns.iter().position(|c| c == name);
        let (id_i, src_i, rel_i, abs_i) = (
            col("id"),
            col("source_folder_id"),
            col("relative_path"),
            col("absolute_path_cached"),
        );
        let (Some(id_i), Some(src_i), Some(rel_i), Some(abs_i)) = (id_i, src_i, rel_i, abs_i)
        else {
            return Err(ArchiveFsError::Database("receipt is malformed".into()));
        };
        for row in &archives.rows {
            let id = row[id_i].as_i64().unwrap_or(-1);
            let exists = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> Result<bool> {
                tx.query_row(sql, p, |r| r.get(0))
                    .map_err(|e| db_error("check undo collision", e))
            };
            if exists("SELECT EXISTS(SELECT 1 FROM archives WHERE id=?1)", &[&id])? {
                return Err(ArchiveFsError::Database(format!(
                    "catalogue id {id} is occupied again; nothing was restored"
                )));
            }
            let source = row[src_i].as_i64().unwrap_or(-1);
            if !exists(
                // A record of a removed source is restored to that (still
                // removed) source exactly as it was.
                "SELECT EXISTS(SELECT 1 FROM source_folders WHERE id=?1)",
                &[&source],
            )? {
                return Err(ArchiveFsError::Database(format!(
                    "source folder {source} is gone; nothing was restored"
                )));
            }
            let (rel, abs) = (decode_blob(&row[rel_i]), decode_blob(&row[abs_i]));
            if exists(
                "SELECT EXISTS(SELECT 1 FROM archives WHERE (source_folder_id=?1 AND relative_path=?2) OR absolute_path_cached=?3)",
                &[&source, &rel, &abs],
            )? {
                return Err(ArchiveFsError::Database(
                    "the path is occupied by another catalogue entry; nothing was restored".into(),
                ));
            }
        }
        for table in &receipt.tables {
            let names = table.columns.join(",");
            let marks = vec!["?"; table.columns.len()].join(",");
            let sql = format!("INSERT INTO {} ({names}) VALUES ({marks})", table.table);
            for row in &table.rows {
                let values: Vec<rusqlite::types::Value> = row.iter().map(to_sql).collect();
                tx.execute(&sql, rusqlite::params_from_iter(values))
                    .map_err(|e| db_error("restore catalogue rows", e))?;
            }
        }
        let restored = archives.rows.len();
        tx.commit().map_err(|e| db_error("commit undo forget", e))?;
        receipt.state = ReceiptState::Undone;
        // If this fails the rows exist again, so a repeat undo collides and refuses.
        let _ = write_receipt_state(receipt_path, &receipt);
        Ok(restored)
    }
}

fn snapshot_of(connection: &rusqlite::Connection, ids: &[i64]) -> Result<Vec<TableSnapshot>> {
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let mut out = vec![dump(connection, "archives", "id", &list)?];
    for table in CHILD_TABLES {
        out.push(dump(connection, table, "archive_id", &list)?);
    }
    Ok(out)
}

/// Inside the forget transaction: a record is still what the preview saw, and
/// its file is still not there. `checked`: sources found to be as they were.
fn recheck_row(
    tx: &rusqlite::Transaction<'_>,
    e: &ForgetMissingEntry,
    checked: &mut HashSet<i64>,
) -> Result<()> {
    if e.classification == MissingClassification::RemovedSourceAbsent {
        return recheck_removed_source_row(tx, e);
    }
    if e.classification == MissingClassification::SubsumedBySet {
        return recheck_set_member_row(tx, e);
    }
    let ev = e.evidence.as_ref().expect("confirmed rows carry evidence");
    if !checked.contains(&e.source_folder_id) {
        let binding = SourceRootBinding::inspect(&e.source_path)
            .ok_or_else(|| stale("a source can no longer be inspected"))?;
        assert_missing_authority(
            tx,
            e.source_folder_id,
            ev.scan_run_id,
            e.source_path.as_os_str().as_bytes(),
            &binding,
        )
        .map_err(|error| stale(&error.to_string()))?;
        checked.insert(e.source_folder_id);
    }
    let current: Option<(Vec<u8>, i64, Option<String>, String)> = tx
                .query_row(
                    "SELECT absolute_path_cached,source_folder_id,last_verified_missing_at,archive_kind FROM archives WHERE id=?1",
                    [e.archive_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| db_error("revalidate forget row", e))?;
    let Some((path, source, flag, kind)) = current else {
        return Err(stale("an entry no longer exists"));
    };
    if path != e.absolute_path.as_os_str().as_bytes()
        || source != e.source_folder_id
        || flag.as_deref() != Some(ev.missing_recorded_at.as_str())
    {
        return Err(stale("an entry changed since the preview"));
    }
    let still_absent = observe_owned(
        &e.source_path,
        source_root_identity(&e.source_path),
        &e.absolute_path,
        crate::archive_kind_is_directory_item(&kind),
    )
    .probe
        == FsProbe::Missing;
    if !still_absent {
        return Err(stale("a file reappeared since the preview"));
    }
    if let Some(by) = &e.replaced_by {
        // The file must still be listed, present, at the same path.
        let replacement: Option<(Vec<u8>, Option<String>, String)> = tx
                    .query_row(
                        "SELECT absolute_path_cached,last_verified_missing_at,archive_kind FROM archives WHERE id=?1",
                        [by.archive_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .map_err(|e| db_error("revalidate replacement row", e))?;
        let Some((path, flag, kind)) = replacement else {
            return Err(stale("a replacement row no longer exists"));
        };
        if path != by.absolute_path.as_os_str().as_bytes() || flag.is_some() {
            return Err(stale("a replacement row changed since the preview"));
        }
        let probe = std::fs::symlink_metadata(&by.absolute_path);
        let present = probe.is_ok_and(|m| {
            if crate::archive_kind_is_directory_item(&kind) {
                m.is_dir()
            } else {
                m.is_file()
            }
        });
        if !present {
            return Err(stale("a replacement file is no longer present"));
        }
        for (what, sql) in KEPT_STATE {
            let n: i64 = tx
                .query_row(sql, [e.archive_id], |r| r.get(0))
                .map_err(|e| db_error("revalidate kept state", e))?;
            if n > 0 {
                return Err(stale(&format!("an entry now carries {what}")));
            }
        }
    }
    Ok(())
}

/// See [`Database::records_with_marks`].
pub(crate) fn marked_records(connection: &rusqlite::Connection) -> Result<HashSet<i64>> {
    let mut statement = connection
        .prepare(
            "SELECT id FROM archives WHERE coalesce(content_hash,'')<>'' \
                 OR coalesce(archive_hash,'')<>'' OR identity_report_json IS NOT NULL \
                 OR archive_kind='installed_game' \
                 UNION SELECT archive_id FROM dat_set_audit_results WHERE archive_id IS NOT NULL \
                 UNION SELECT archive_id FROM installed_games WHERE archive_id IS NOT NULL",
        )
        .map_err(|e| db_error("read what records hold", e))?;
    let mut marked: HashSet<i64> = statement
        .query_map([], |r| r.get(0))
        .and_then(Iterator::collect)
        .map_err(|e| db_error("read what records hold", e))?;
    for (_, sql) in KEPT_STATE {
        marked.extend(ids_with(connection, sql)?);
    }
    Ok(marked)
}

/// The records a [`KEPT_STATE`] question finds something for.
fn ids_with(connection: &rusqlite::Connection, sql: &str) -> Result<HashSet<i64>> {
    let all = sql
        .replace("count(*)", "DISTINCT archive_id")
        .replace("archive_id=?1", "archive_id IS NOT NULL");
    connection
        .prepare(&all)
        .and_then(|mut statement| {
            statement
                .query_map([], |r| r.get(0))
                .and_then(Iterator::collect)
        })
        .map_err(|e| db_error("read kept state", e))
}

/// What every record holds, read in one go instead of a dozen questions for
/// each of them: a large library has tens of thousands of old records.
struct Held {
    /// Beside each name of [`KEPT_STATE`], the records that have it. A record
    /// carrying any of it beyond automatic scan state is kept for review.
    kept: Vec<(&'static str, HashSet<i64>)>,
    related: HashMap<i64, RelatedRows>,
    removed_sources: HashSet<i64>,
}

impl Held {
    fn read(connection: &rusqlite::Connection) -> Result<Self> {
        let mut kept = Vec::new();
        for (what, sql) in KEPT_STATE {
            kept.push((what, ids_with(connection, sql)?));
        }
        type Field = fn(&mut RelatedRows) -> &mut usize;
        let tables: [(&str, Field); 5] = [
            ("platform_assignments", |r| &mut r.platform_assignments),
            ("archive_scan_observations", |r| &mut r.scan_observations),
            ("library_dat_identities", |r| &mut r.dat_identities),
            ("verified_identity_facts", |r| {
                &mut r.verified_identity_facts
            }),
            ("screenscraper_enrichments", |r| {
                &mut r.screenscraper_enrichments
            }),
        ];
        let mut related: HashMap<i64, RelatedRows> = HashMap::new();
        for (table, field) in tables {
            let count = |e| db_error("count related rows", e);
            let mut statement = connection
                .prepare(&format!(
                    "SELECT archive_id, COUNT(*) FROM {table} \
                     WHERE archive_id IS NOT NULL GROUP BY archive_id"
                ))
                .map_err(count)?;
            let mut rows = statement.query([]).map_err(count)?;
            while let Some(row) = rows.next().map_err(count)? {
                let id = row.get(0).map_err(count)?;
                let found: i64 = row.get(1).map_err(count)?;
                *field(related.entry(id).or_default()) = found as usize;
            }
        }
        let removed_sources = connection
            .prepare("SELECT id FROM source_folders WHERE removed_from_config_at IS NOT NULL")
            .and_then(|mut statement| {
                statement
                    .query_map([], |r| r.get(0))
                    .and_then(Iterator::collect)
            })
            .map_err(|e| db_error("read source removal", e))?;
        Ok(Self {
            kept,
            related,
            removed_sources,
        })
    }

    fn kept(&self, id: i64) -> Vec<&'static str> {
        self.kept
            .iter()
            .filter(|(_, ids)| ids.contains(&id))
            .map(|(what, _)| *what)
            .collect()
    }

    fn related(&self, id: i64) -> RelatedRows {
        self.related.get(&id).cloned().unwrap_or_default()
    }
}

/// Tables owned by an archive row; removed with it and restored with it. DAT set
/// audit verdicts also reference archives but are a separate dataset: an entry
/// they reference is `ReviewRequired`, never silently stripped.
/// State a proven duplicate must not carry (see [`Held`]).
const KEPT_STATE: [(&str, &str); 9] = [
    (
        "a DAT identity",
        "SELECT count(*) FROM library_dat_identities WHERE archive_id=?1",
    ),
    (
        "DAT identity history",
        "SELECT count(*) FROM library_dat_identity_history WHERE archive_id=?1",
    ),
    (
        "verified identity facts",
        "SELECT count(*) FROM verified_identity_facts WHERE archive_id=?1",
    ),
    (
        "metadata",
        "SELECT count(*) FROM screenscraper_enrichments WHERE archive_id=?1",
    ),
    (
        "a manual system choice",
        "SELECT count(*) FROM platform_assignments WHERE archive_id=?1 AND source='manual'",
    ),
    (
        "a collection or favourite",
        "SELECT count(*) FROM game_collection_items WHERE archive_id=?1",
    ),
    (
        "an import record",
        "SELECT count(*) FROM discovery_import_records WHERE archive_id=?1",
    ),
    (
        "DAT check history",
        "SELECT count(*) FROM dat_recheck_attempts WHERE archive_id=?1",
    ),
    (
        "a catalogue-set result",
        "SELECT count(*) FROM dat_catalogue_set_no_matches WHERE archive_id=?1",
    ),
];

const CHILD_TABLES: [&str; 5] = [
    "screenscraper_enrichments",
    "library_dat_identities",
    "verified_identity_facts",
    "platform_assignments",
    "archive_scan_observations",
];

/// Where the file of a record of a folder taken out of the settings stands.
#[derive(Debug, Clone, Copy)]
struct OldPlace {
    state: StorageState,
    /// The drive recorded for that folder is there now.
    drive_proven: bool,
}

impl OldPlace {
    /// The file is gone. Without a recorded drive only a person can say so:
    /// `by_choice`, for records chosen in the clean-up.
    fn gone(self, by_choice: bool) -> bool {
        self.state
            .on_recorded_drive(self.drive_proven || by_choice)
            .confirmed_gone()
    }
}

/// Whether something is at `path`. Only "not found" says there is not; a
/// timeout, a read error or a refusal says nothing (`None`).
fn is_there(path: &Path) -> Option<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// In-transaction re-check of a removed source's record: unchanged, its
/// source still removed, the likely new location still listed as present, no
/// kept state. Its files were looked at just before
/// ([`Database::unclear_removed_rows`]).
fn recheck_removed_source_row(
    tx: &rusqlite::Transaction<'_>,
    e: &ForgetMissingEntry,
) -> Result<()> {
    let current: Option<(Vec<u8>, i64, bool)> = tx
        .query_row(
            "SELECT a.absolute_path_cached, a.source_folder_id, \
             s.removed_from_config_at IS NOT NULL \
             FROM archives a JOIN source_folders s ON s.id=a.source_folder_id WHERE a.id=?1",
            [e.archive_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| db_error("revalidate removed-source row", e))?;
    let Some((path, source, removed)) = current else {
        return Err(stale("an entry no longer exists"));
    };
    if path != e.absolute_path.as_os_str().as_bytes() || source != e.source_folder_id || !removed {
        return Err(stale("an entry changed since the preview"));
    }
    if let Some(by) = &e.replaced_by {
        let flag: Option<Option<String>> = tx
            .query_row(
                "SELECT last_verified_missing_at FROM archives WHERE id=?1 AND absolute_path_cached=?2",
                rusqlite::params![by.archive_id, by.absolute_path.as_os_str().as_bytes()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| db_error("revalidate likely location", e))?;
        if !matches!(flag, Some(None)) {
            return Err(stale("the listed new location changed since the preview"));
        }
    }
    for (what, sql) in KEPT_STATE {
        let n: i64 = tx
            .query_row(sql, [e.archive_id], |r| r.get(0))
            .map_err(|e| db_error("revalidate kept state", e))?;
        if n > 0 {
            return Err(stale(&format!("an entry now carries {what}")));
        }
    }
    Ok(())
}

fn classify_absent(
    flag: Option<&str>,
    path_missing: bool,
    auth: Option<&SourceAuthority>,
    audited: bool,
) -> (MissingClassification, String, Option<ForgetEvidence>) {
    use MissingClassification::*;
    let no = |c, why: &str| (c, why.to_string(), None);
    let Some(auth) = auth else {
        return no(SourceUnavailable, "the owning source is not known");
    };
    match auth.health {
        SourceHealthState::SourceUnavailable => {
            return no(
                SourceUnavailable,
                "the source folder cannot be reached right now",
            );
        }
        SourceHealthState::RebindRequired => {
            return no(
                ReviewRequired,
                "the source's storage must be reviewed before it is trusted",
            );
        }
        SourceHealthState::NeedsScan => {
            return no(ScanIncomplete, "no scan has covered this source yet");
        }
        SourceHealthState::PartialScan | SourceHealthState::CoverageIncomplete => {
            return no(
                ScanIncomplete,
                "the latest scan did not fully cover this source",
            );
        }
        SourceHealthState::NotGameScanned => {
            return no(ScanIncomplete, "this source is not scanned for games");
        }
        SourceHealthState::Healthy => {}
    }
    if !auth.enabled {
        return no(SourceUnavailable, "the source is disabled");
    }
    let Some((run, ScanCoverageState::Complete, Some(generation))) = auth.latest else {
        return no(ScanIncomplete, "the latest scan attempt was not complete");
    };
    if run <= auth.barred_through {
        return no(
            ScanIncomplete,
            "the source was disabled after its latest scan; a fresh scan is required",
        );
    }
    if !path_missing {
        return no(
            ScanIncomplete,
            "absence cannot be proven for this entry right now",
        );
    }
    // A later complete scan clears the flag of any file it sees, so a flag that
    // survives the latest complete scan means that scan did not see the entry.
    let Some(recorded) = flag else {
        return no(
            ScanIncomplete,
            "no complete scan has recorded this entry as absent",
        );
    };
    if audited {
        return no(
            ReviewRequired,
            "a DAT set audit result references this entry; review it before removal",
        );
    }
    (
        ConfirmedMissing,
        format!(
            "absent from source folder at the latest complete scan (run {run}); \
             no moved copy found; source healthy and enabled"
        ),
        Some(ForgetEvidence {
            scan_run_id: run,
            source_generation: generation,
            missing_recorded_at: recorded.to_string(),
        }),
    )
}

fn stale(why: &str) -> ArchiveFsError {
    ArchiveFsError::Database(format!("{FORGET_PLAN_STALE}: {why}; nothing was removed"))
}

// --- receipt journal -------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReceiptState {
    Pending,
    Applied,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TableSnapshot {
    pub(super) table: String,
    pub(super) columns: Vec<String>,
    pub(super) rows: Vec<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ForgetReceipt {
    version: u32,
    state: ReceiptState,
    database_path: PathBuf,
    created_at: String,
    tables: Vec<TableSnapshot>,
}

pub(super) fn dump(
    connection: &Connection,
    table: &str,
    column: &str,
    ids: &str,
) -> Result<TableSnapshot> {
    let mut stmt = connection
        .prepare(&format!(
            "SELECT * FROM {table} WHERE {column} IN ({ids}) ORDER BY 1"
        ))
        .map_err(|e| db_error("snapshot rows", e))?;
    let columns: Vec<String> = stmt.column_names().map(|c| c.to_string()).collect();
    let rows = stmt
        .query_map([], |r| {
            (0..columns.len())
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => Value::Null,
                        rusqlite::types::ValueRef::Integer(n) => Value::from(n),
                        rusqlite::types::ValueRef::Real(f) => Value::from(f),
                        rusqlite::types::ValueRef::Text(t) => {
                            Value::String(String::from_utf8_lossy(t).into_owned())
                        }
                        rusqlite::types::ValueRef::Blob(b) => serde_json::json!({
                            "blob": b.iter().map(|x| format!("{x:02x}")).collect::<String>()
                        }),
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(|e| db_error("snapshot rows", e))?;
    Ok(TableSnapshot {
        table: table.into(),
        columns,
        rows,
    })
}

pub(super) fn decode_blob(value: &Value) -> Vec<u8> {
    let hex = value.get("blob").and_then(Value::as_str).unwrap_or("");
    (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

pub(super) fn to_sql(value: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match value {
        Value::Null => Sql::Null,
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0)), Sql::Integer),
        Value::String(s) => Sql::Text(s.clone()),
        Value::Object(_) => Sql::Blob(decode_blob(value)),
        other => Sql::Text(other.to_string()),
    }
}

fn receipt_error(what: &str, error: impl std::fmt::Display) -> ArchiveFsError {
    ArchiveFsError::Database(format!("forget receipt: could not {what}: {error}"))
}

pub(super) fn write_new_receipt(
    db: &Path,
    token: &str,
    tables: &[TableSnapshot],
) -> Result<PathBuf> {
    let name = db.file_name().unwrap_or_default().to_string_lossy();
    let unix = now_utc_string().replace([':', '-'], "");
    let path = db.with_file_name(format!(
        "{name}.forget-missing-{unix}-{}.json",
        &token[..12]
    ));
    let receipt = ForgetReceipt {
        version: 1,
        state: ReceiptState::Pending,
        database_path: db.to_path_buf(),
        created_at: now_utc_string(),
        tables: tables.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(|e| receipt_error("encode", e))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| receipt_error("create", e))?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| receipt_error("write", e))?;
    Ok(path)
}

/// Whether the Forget receipt at `path` has been undone. An error when it
/// cannot be read: then nobody can say, and the caller must not assume.
pub(crate) fn forget_receipt_undone(path: &Path) -> Result<bool> {
    Ok(read_receipt(path)?.state == ReceiptState::Undone)
}

fn read_receipt(path: &Path) -> Result<ForgetReceipt> {
    let bytes = fs::read(path).map_err(|e| receipt_error("read", e))?;
    serde_json::from_slice(&bytes).map_err(|e| receipt_error("parse", e))
}

fn write_receipt_state(path: &Path, receipt: &ForgetReceipt) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(receipt).map_err(|e| receipt_error("encode", e))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| receipt_error("update", e))
}

pub(super) fn set_receipt_state(path: &Path, state: ReceiptState) -> Result<()> {
    let mut receipt = read_receipt(path)?;
    receipt.state = state;
    write_receipt_state(path, &receipt)
}

/// Whether `title` is what a scan names the game at `path`: its file name, or
/// the file name without its extension. A title the person set is kept.
pub(crate) fn title_from_scan(title: &str, path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy());
    let stem = path.file_stem().map(|n| n.to_string_lossy());
    name.as_deref() == Some(title) || stem.as_deref() == Some(title)
}

/// Inside the forget transaction: a row listed twice is still exactly what the
/// preview saw. Its file is still a regular file at its path, the game folder
/// holding it is still listed, present and unflagged at the same path, the
/// row is unchanged and carries no kept state. Its file being there is the
/// point, so the absence check of a missing row does not apply.
fn recheck_set_member_row(tx: &rusqlite::Transaction<'_>, e: &ForgetMissingEntry) -> Result<()> {
    let by = e
        .replaced_by
        .as_ref()
        .ok_or_else(|| stale("a row listed twice has no game folder"))?;
    let current: Option<(Vec<u8>, i64, Option<String>, String)> = tx
        .query_row(
            "SELECT absolute_path_cached,source_folder_id,last_verified_missing_at,display_name FROM archives WHERE id=?1",
            [e.archive_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| db_error("revalidate row listed twice", e))?;
    let Some((path, source, flag, title)) = current else {
        return Err(stale("an entry no longer exists"));
    };
    if path != e.absolute_path.as_os_str().as_bytes()
        || source != e.source_folder_id
        || flag != e.historical_missing_at
        || title != e.display_name
        || !title_from_scan(&title, &e.absolute_path)
    {
        return Err(stale("an entry changed since the preview"));
    }
    let set: Option<(Vec<u8>, i64, Option<String>, String)> = tx
        .query_row(
            "SELECT absolute_path_cached,source_folder_id,last_verified_missing_at,archive_kind FROM archives WHERE id=?1",
            [by.archive_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| db_error("revalidate game folder row", e))?;
    let Some((set_path, set_source, set_flag, set_kind)) = set else {
        return Err(stale("the game folder is no longer listed"));
    };
    if set_path != by.absolute_path.as_os_str().as_bytes()
        || set_source != e.source_folder_id
        || set_flag.is_some()
        || !crate::archive_kind_is_directory_item(&set_kind)
        || e.absolute_path.parent() != Some(by.absolute_path.as_path())
    {
        return Err(stale("the game folder changed since the preview"));
    }
    if !fs::symlink_metadata(&e.absolute_path).is_ok_and(|m| m.is_file())
        || !fs::symlink_metadata(&by.absolute_path).is_ok_and(|m| m.is_dir())
    {
        return Err(stale("a file or game folder changed since the preview"));
    }
    for (what, sql) in KEPT_STATE {
        let n: i64 = tx
            .query_row(sql, [e.archive_id], |r| r.get(0))
            .map_err(|e| db_error("revalidate kept state", e))?;
        if n > 0 {
            return Err(stale(&format!("an entry now carries {what}")));
        }
    }
    Ok(())
}
