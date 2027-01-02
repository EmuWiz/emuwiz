//! Nested FUSE mounts inside one source during a scan: whether each one is
//! trusted, what was proven about it this run, and which of its catalogue
//! rows Missing reconciliation may touch.
//!
//! Rules (all fail closed):
//! - A mount is trusted only when its stable identity (see
//!   [`crate::catalogue_health::StableAreaIdentity`]) equals the one recorded
//!   by an earlier complete scan. A normal restart keeps that identity, so it
//!   is re-accepted automatically; the transient kernel mount ID and device
//!   number only prove "same mount instance" within this scan.
//! - A new, changed or unidentifiable mount is still read: its games are
//!   indexed (fresh inspection, no cached observations), its new identity is
//!   recorded, and nothing beneath it is reconciled as missing this run.
//! - A trusted mount is not walked again while the archive files behind it,
//!   the mount instance, the scanner, this source's settings and the library's
//!   rows in it are all as at its last complete look. Its rows stay as they
//!   are. Where any of that cannot be told, it is walked.
//! - A mount that is gone, unsupported, incomplete, or replaced while the
//!   scan runs is excluded: its rows are left exactly as they were.
use super::*;
use crate::catalogue_health::{
    BoundRoot, FullLook, LiveArea, NestedBoundaryRecord, StableAreaIdentity, open_area,
    stable_identity,
};
use crate::dat::archive_mounts::{ArchiveMounts, Behind};
use serde::Serialize;

/// What one scan established about one nested mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NestedMountState {
    /// Same trusted mount as last time; fully reconciled.
    Verified,
    /// Restarted since last time with the same stable identity; fully
    /// reconciled.
    Restarted,
    /// First time seen; games indexed, missing reconciliation from the next
    /// scan.
    New,
    /// Content or mount configuration differs from what was recorded; games
    /// re-read and indexed, missing reconciliation from the next scan.
    Changed,
    /// Some entries could not be read; what was read is indexed, nothing
    /// reconciled.
    Incomplete,
    /// A remembered mount is not mounted now; its entries are kept.
    Unavailable,
    /// Not a FUSE archive mount; not entered, entries kept.
    Unsupported,
    /// Replaced or removed while the scan ran; nothing from it saved.
    Failed,
}

impl NestedMountState {
    pub fn reconciled(self) -> bool {
        matches!(self, Self::Verified | Self::Restarted)
    }
    pub fn indexed(self) -> bool {
        matches!(
            self,
            Self::Verified | Self::Restarted | Self::New | Self::Changed | Self::Incomplete
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NestedMountOutcome {
    pub source: PathBuf,
    pub path: PathBuf,
    pub state: NestedMountState,
    /// Games found inside this run (0 when it was not read).
    pub archives: usize,
    pub detail: Option<String>,
}

/// Pre-discovery decision for one remembered mount.
pub(super) enum Trust {
    /// Stable identity matched, observed on this mount instance.
    Trusted {
        identity: StableAreaIdentity,
        mount_id: u64,
    },
    Untrusted(&'static str),
}

pub(super) struct AreaPlan {
    path: PathBuf,
    record: Option<NestedBoundaryRecord>,
    trust: Trust,
    /// What is behind the mount, as it was before this scan.
    behind: Option<Behind>,
    /// Trusted, and everything the last complete look rested on is as it was:
    /// not walked again.
    unchanged: bool,
}

/// What the plan compares a mount with.
pub(super) struct Now<'a> {
    pub(super) mounts: &'a ArchiveMounts,
    /// See [`FullLook::how`].
    pub(super) how: &'a str,
}

/// The present library rows beneath `area` that a walk of it accounts for
/// (ScummVM's own are settled apart): how many, and what they say.
fn rows_beneath(
    database: &Database,
    source: i64,
    root: &BoundRoot,
    area: &Path,
) -> Result<(u64, String)> {
    use sha2::{Digest, Sha256};
    let relative = area
        .strip_prefix(root.root_path())
        .map_err(|_| ArchiveFsError::Database("nested mount outside its source".into()))?;
    let mut beneath = relative.as_os_str().as_bytes().to_vec();
    beneath.push(b'/');
    let mut stmt = database
        .connection
        .prepare(
            "SELECT a.relative_path, a.size_bytes, a.modified_time_unix_seconds, p.platform \
             FROM archives a LEFT JOIN platform_assignments p \
             ON p.archive_id = a.id AND p.is_current = 1 \
             WHERE a.source_folder_id = ?1 AND a.last_verified_missing_at IS NULL \
             AND a.archive_kind <> 'scummvm_directory' \
             AND substr(a.relative_path, 1, length(?2)) = ?2 ORDER BY a.relative_path",
        )
        .map_err(|e| db_error("prepare games inside a mount", e))?;
    let mut rows = stmt
        .query(params![source, beneath])
        .map_err(|e| db_error("read games inside a mount", e))?;
    let (mut games, mut hasher) = (0, Sha256::new());
    while let Some(row) = rows
        .next()
        .map_err(|e| db_error("read games inside a mount", e))?
    {
        let read = || -> rusqlite::Result<(Vec<u8>, Option<i64>, Option<i64>, Option<String>)> {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        };
        let (path, size, modified, platform) =
            read().map_err(|e| db_error("decode games inside a mount", e))?;
        games += 1;
        hasher.update((path.len() as u64).to_le_bytes());
        hasher.update(&path);
        hasher.update(format!("{size:?}|{modified:?}|{platform:?}\n"));
    }
    let rows = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((games, rows))
}

/// Everything persistence and reconciliation need from this module.
#[derive(Default)]
pub(super) struct SettledAreas {
    pub(super) outcomes: Vec<NestedMountOutcome>,
    /// Paths beneath which Missing must not be written this run.
    pub(super) excluded: Vec<PathBuf>,
    /// Areas whose discovered games must not be saved (not this mount).
    pub(super) dropped: Vec<PathBuf>,
    /// Pinned roots every saved game beneath an area must be resolved from.
    pub(super) owners: Vec<AreaOwner>,
    records: Vec<(PathBuf, NestedBoundaryRecord)>,
    /// The mounts not walked because nothing behind them changed.
    pub(super) unchanged: Vec<(PathBuf, FullLook)>,
}

impl SettledAreas {
    /// The pinned area owning `path`, if any (innermost wins).
    pub(super) fn owner_of(&self, path: &Path) -> Option<&AreaOwner> {
        self.owners
            .iter()
            .filter(|owner| path.starts_with(&owner.root))
            .max_by_key(|owner| owner.root.as_os_str().len())
    }

    pub(super) fn is_dropped(&self, path: &Path) -> bool {
        self.dropped.iter().any(|root| path.starts_with(root))
    }

    /// Every owning area is still the exact mount instance it was when
    /// settled.
    pub(super) fn owners_current(&self) -> bool {
        self.owners.iter().all(AreaOwner::is_current)
    }
}

/// One settled area's root. Device and inode alone cannot tell two FUSE
/// mount instances apart (device numbers are reused; the root inode is
/// always the same), so the instance is pinned by its unique mount ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AreaOwner {
    pub(super) root: PathBuf,
    pub(super) identity: (u64, u64),
    pub(super) mount_id: u64,
    /// An archive mount: it gives a file a new number once the kernel has
    /// forgotten it, so there the number says nothing about a change. Every
    /// other mount keeps the check.
    pub(super) archive_mount: bool,
}

impl AreaOwner {
    pub(super) fn is_current(&self) -> bool {
        BoundRoot::open(&self.root).is_some_and(|root| {
            root.identity == self.identity && root.mount_id().ok() == Some(self.mount_id)
        })
    }
}

fn remembered(
    database: &Database,
    source: i64,
    root: &BoundRoot,
) -> Result<Vec<(PathBuf, Option<String>)>> {
    let mut stmt = database
        .connection
        .prepare("SELECT relative_path,binding_json FROM source_nested_boundaries WHERE source_folder_id=?1 ORDER BY relative_path")
        .map_err(|e| db_error("prepare remembered nested mounts", e))?;
    let rows: Vec<(Vec<u8>, Option<String>)> = stmt
        .query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| db_error("read remembered nested mounts", e))?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| db_error("decode remembered nested mounts", e))?;
    Ok(rows
        .into_iter()
        .map(|(relative, json)| {
            (
                root.root_path()
                    .join(PathBuf::from(OsString::from_vec(relative))),
                json,
            )
        })
        .collect())
}

/// Before discovery: which remembered mounts are the same trusted mount.
pub(super) fn plan_areas(
    database: &Database,
    source: i64,
    root: &BoundRoot,
    now: &Now<'_>,
) -> Result<Vec<AreaPlan>> {
    let mut plans = Vec::new();
    for (path, json) in remembered(database, source, root)? {
        let record = json.as_deref().and_then(NestedBoundaryRecord::decode);
        let behind = now.mounts.behind(&path);
        // Everything the last complete look rested on is as it was. A restart
        // alone is settled below by listing the mount once.
        let as_looked = match (&behind, record.as_ref().and_then(|r| r.looked.as_ref())) {
            (Some(behind), Some(looked)) if behind.sign == looked.sign && looked.how == now.how => {
                let (games, rows) = rows_beneath(database, source, root, &path)?;
                games == looked.games && rows == looked.rows
            }
            _ => false,
        };
        let same_instance = as_looked
            && record
                .as_ref()
                .and_then(|record| record.looked.as_ref())
                .zip(behind.as_ref())
                .is_some_and(|(looked, behind)| looked.instance == behind.instance);
        let trust = match record.as_ref().and_then(|record| record.stable.as_ref()) {
            None => Trust::Untrusted("no identity recorded yet"),
            Some(expected) => match open_area(root, &path) {
                Err(reason) => Trust::Untrusted(reason),
                Ok(live)
                    if same_instance
                        && record.as_ref().and_then(|record| record.mount_id)
                            == Some(live.mount_id) =>
                {
                    Trust::Trusted {
                        identity: expected.clone(),
                        mount_id: live.mount_id,
                    }
                }
                Ok(live) => match stable_identity(root, &live) {
                    Ok(identity) if &identity == expected => Trust::Trusted {
                        identity,
                        mount_id: live.mount_id,
                    },
                    Ok(_) => Trust::Untrusted("content or mount configuration changed"),
                    Err(reason) => Trust::Untrusted(reason),
                },
            },
        };
        plans.push(AreaPlan {
            unchanged: as_looked && matches!(trust, Trust::Trusted { .. }),
            path,
            record,
            trust,
            behind,
        });
    }
    Ok(plans)
}

pub(super) fn unchanged_paths(plans: &[AreaPlan]) -> Vec<PathBuf> {
    plans
        .iter()
        .filter(|plan| plan.unchanged)
        .map(|plan| plan.path.clone())
        .collect()
}

pub(super) fn trusted_paths(plans: &[AreaPlan]) -> Vec<PathBuf> {
    plans
        .iter()
        .filter(|plan| matches!(plan.trust, Trust::Trusted { .. }))
        .map(|plan| plan.path.clone())
        .collect()
}

/// After discovery (and after `record_nested_boundaries`): decide each
/// mount's outcome against the live filesystem.
pub(super) fn settle_areas(
    database: &Database,
    source: i64,
    root: &BoundRoot,
    plans: &[AreaPlan],
    discovered: &[crate::DiscoveredNestedArea],
) -> Result<SettledAreas> {
    let mut settled = SettledAreas::default();
    let mut outcome_of = vec![None::<NestedMountState>; discovered.len()];
    for (index, area) in discovered.iter().enumerate() {
        let parent_unsaved = area
            .parent_area
            .and_then(|parent| outcome_of[parent])
            .is_some_and(|state| !state.indexed());
        let plan = plans.iter().find(|plan| plan.path == area.path);
        // Trusted before discovery, but discovery read another instance: the
        // walk may have reused cached observations that belong to the first.
        let restarted_mid_scan = matches!(
            plan.map(|plan| &plan.trust),
            Some(Trust::Trusted { mount_id, .. }) if *mount_id != area.mount_id
        );
        let (state, detail, live) = if restarted_mid_scan {
            (
                NestedMountState::Failed,
                Some("the mount restarted while it was being scanned".to_string()),
                None,
            )
        } else if parent_unsaved {
            (
                NestedMountState::Failed,
                Some("the mount it is inside was not saved".to_string()),
                None,
            )
        } else if !area.supported {
            (
                NestedMountState::Unsupported,
                Some("only FUSE archive mounts are scanned inside a source".into()),
                None,
            )
        } else {
            match open_area(root, &area.path) {
                Err(reason) => (
                    NestedMountState::Failed,
                    Some(format!("{reason} after it was read")),
                    None,
                ),
                Ok(live)
                    if live.mount_id != area.mount_id
                        || live.binding().device != area.device
                        || live.binding().inode != area.inode =>
                {
                    (
                        NestedMountState::Failed,
                        Some("the mount was replaced while it was being scanned".into()),
                        None,
                    )
                }
                Ok(live) => {
                    let (state, detail) = live_outcome(root, area, plan, &live, &mut settled);
                    (state, detail, Some(live))
                }
            }
        };
        outcome_of[index] = Some(state);
        if let Some(live) = &live {
            settled.owners.push(AreaOwner {
                root: area.path.clone(),
                identity: (live.binding().device, live.binding().inode),
                mount_id: live.mount_id,
                archive_mount: live.is_archive_mount(),
            });
        }
        if !state.indexed() {
            settled.dropped.push(area.path.clone());
        }
        let kept = plan
            .filter(|_| area.unchanged && state.reconciled())
            .and_then(|plan| plan.record.as_ref()?.looked.clone());
        // Not walked is not missing: its games stay as they are.
        if !state.reconciled() || area.unchanged {
            settled.excluded.push(area.path.clone());
        }
        settled.outcomes.push(NestedMountOutcome {
            source: root.root_path().to_path_buf(),
            path: area.path.clone(),
            state,
            archives: match &kept {
                Some(looked) => looked.games as usize,
                None if state.indexed() => area.archives,
                None => 0,
            },
            detail: detail.or_else(|| {
                kept.as_ref()
                    .map(|_| "nothing in its archives changed; not read again".into())
            }),
        });
        settled
            .unchanged
            .extend(kept.map(|looked| (area.path.clone(), looked)));
    }
    // Remembered mounts this walk never met (unmounted, so the walk saw an
    // ordinary folder or nothing there) and quarantined records.
    for (path, _) in remembered(database, source, root)? {
        if discovered.iter().any(|area| area.path == path) {
            continue;
        }
        settled.excluded.push(path.clone());
        settled.outcomes.push(NestedMountOutcome {
            source: root.root_path().to_path_buf(),
            path,
            state: NestedMountState::Unavailable,
            archives: 0,
            detail: Some("not mounted now; its games were kept as they were".into()),
        });
    }
    settled.excluded.sort();
    settled.excluded.dedup();
    Ok(settled)
}

fn live_outcome(
    root: &BoundRoot,
    area: &crate::DiscoveredNestedArea,
    plan: Option<&AreaPlan>,
    live: &LiveArea,
    settled: &mut SettledAreas,
) -> (NestedMountState, Option<String>) {
    if !area.is_complete() {
        let first = area
            .scan_errors
            .first()
            .map(|error| format!("{}: {}", error.path.display(), error.message))
            .unwrap_or_default();
        return (
            NestedMountState::Incomplete,
            Some(format!(
                "{} entr{} could not be read ({first})",
                area.scan_errors_total,
                if area.scan_errors_total == 1 {
                    "y"
                } else {
                    "ies"
                }
            )),
        );
    }
    if let Some(AreaPlan {
        trust: Trust::Trusted { identity, mount_id },
        record,
        ..
    }) = plan
        && *mount_id == live.mount_id
    {
        // Same stable identity on this very instance. A different recorded
        // instance means the mount restarted since the last scan.
        let restarted = record
            .as_ref()
            .is_none_or(|record| record.mount_id != Some(live.mount_id));
        settled.records.push((
            area.path.clone(),
            NestedBoundaryRecord {
                binding: live.binding().clone(),
                stable: Some(identity.clone()),
                mount_id: Some(live.mount_id),
                looked: record
                    .as_ref()
                    .and_then(|record| record.looked.clone())
                    .zip(plan.and_then(|plan| plan.behind.as_ref()))
                    .filter(|_| area.unchanged)
                    .map(|(looked, behind)| FullLook {
                        instance: behind.instance.clone(),
                        ..looked
                    }),
            },
        ));
        return (
            if restarted {
                NestedMountState::Restarted
            } else {
                NestedMountState::Verified
            },
            None,
        );
    }
    let had_identity = plan
        .and_then(|plan| plan.record.as_ref())
        .is_some_and(|record| record.stable.is_some());
    let why = match plan.map(|plan| &plan.trust) {
        Some(Trust::Untrusted(reason)) => Some(*reason),
        Some(Trust::Trusted { .. }) => Some("the mount restarted since it was identified"),
        None => None,
    };
    match stable_identity(root, live) {
        Ok(identity) => {
            settled.records.push((
                area.path.clone(),
                NestedBoundaryRecord {
                    binding: live.binding().clone(),
                    stable: Some(identity),
                    mount_id: Some(live.mount_id),
                    looked: None,
                },
            ));
            if had_identity {
                (
                    NestedMountState::Changed,
                    Some(format!(
                        "{}; games were re-read, and missing games are checked from the next scan",
                        why.unwrap_or("identity changed")
                    )),
                )
            } else {
                (
                    NestedMountState::New,
                    Some("missing games are checked from the next scan".into()),
                )
            }
        }
        Err(reason) => (
            NestedMountState::Incomplete,
            Some(format!("its identity could not be proven ({reason})")),
        ),
    }
}

/// Writes the identities settled this run, each only while the live mount is
/// still the one it describes. Runs inside the folder's refresh savepoint.
pub(super) fn record_identities(
    database: &Database,
    source: i64,
    root: &BoundRoot,
    settled: &SettledAreas,
) -> Result<()> {
    for (path, record) in &settled.records {
        let live = open_area(root, path).map_err(|reason| {
            ArchiveFsError::Database(format!(
                "nested mount {} {reason} before its identity was saved",
                path.display()
            ))
        })?;
        if live.binding() != &record.binding || Some(live.mount_id) != record.mount_id {
            return Err(ArchiveFsError::Database(format!(
                "nested mount {} changed before its identity was saved",
                path.display()
            )));
        }
        save_record(database, source, root, path, record)?;
    }
    Ok(())
}

fn save_record(
    database: &Database,
    source: i64,
    root: &BoundRoot,
    path: &Path,
    record: &NestedBoundaryRecord,
) -> Result<()> {
    let relative = path
        .strip_prefix(root.root_path())
        .map_err(|_| ArchiveFsError::Database("nested mount outside its source".into()))?;
    let json =
        serde_json::to_string(record).map_err(|e| ArchiveFsError::Database(e.to_string()))?;
    database
        .connection
        .execute(
            "INSERT INTO source_nested_boundaries(source_folder_id,relative_path,binding_json) VALUES(?1,?2,?3) \
             ON CONFLICT(source_folder_id,relative_path) DO UPDATE SET binding_json=excluded.binding_json",
            params![source, relative.as_os_str().as_bytes(), json],
        )
        .map_err(|e| db_error("record nested mount identity", e))?;
    Ok(())
}

/// After the games are saved: what each mount that was wholly walked and
/// reconciled looked like, so that the next scan need not walk it again.
/// `unsettled` are games the next scan must look at again in any case;
/// `views` what the collection view counted in each mount, where it was made.
pub(super) fn record_full_looks(
    database: &Database,
    source: i64,
    root: &BoundRoot,
    (plans, settled): (&[AreaPlan], &SettledAreas),
    how: &str,
    unsettled: &dyn Fn(&Path) -> bool,
    views: &[(PathBuf, crate::ingestion::AreaView)],
) -> Result<()> {
    for (path, record) in &settled.records {
        let reconciled = settled
            .outcomes
            .iter()
            .any(|outcome| outcome.path == *path && outcome.state.reconciled());
        let Some(behind) = plans
            .iter()
            .find(|plan| plan.path == *path && !plan.unchanged)
            .and_then(|plan| plan.behind.as_ref())
        else {
            continue;
        };
        let Some((_, view)) = views.iter().find(|(area, _)| area == path) else {
            continue;
        };
        if !reconciled || unsettled(path) {
            continue;
        }
        let (games, rows) = rows_beneath(database, source, root, path)?;
        let record = NestedBoundaryRecord {
            looked: Some(FullLook {
                sign: behind.sign.clone(),
                instance: behind.instance.clone(),
                how: how.to_string(),
                games,
                rows,
                view: view.clone(),
            }),
            ..record.clone()
        };
        save_record(database, source, root, path, &record)?;
    }
    Ok(())
}

/// Lets a test act on the filesystem between discovery and settlement, the
/// window in which a mount can be replaced or removed mid-scan.
/// Lets a test act on the filesystem in the windows where a mount can be
/// replaced or removed mid-scan: after discovery, and after identities are
/// recorded but before games are saved.
#[cfg(test)]
pub(crate) mod test_hook {
    use std::cell::RefCell;
    type Action = RefCell<Option<Box<dyn FnOnce()>>>;
    thread_local! {
        static AFTER_DISCOVERY: Action = RefCell::new(None);
        static BEFORE_PERSIST: Action = RefCell::new(None);
    }
    pub(crate) fn after_discovery(action: impl FnOnce() + 'static) {
        AFTER_DISCOVERY.with(|slot| *slot.borrow_mut() = Some(Box::new(action)));
    }
    pub(crate) fn before_persist(action: impl FnOnce() + 'static) {
        BEFORE_PERSIST.with(|slot| *slot.borrow_mut() = Some(Box::new(action)));
    }
    fn take(slot: &'static std::thread::LocalKey<Action>) {
        if let Some(action) = slot.with(|slot| slot.borrow_mut().take()) {
            action();
        }
    }
    pub(crate) fn run() {
        take(&AFTER_DISCOVERY);
    }
    pub(crate) fn run_before_persist() {
        take(&BEFORE_PERSIST);
    }
}

#[cfg(test)]
mod tests;
