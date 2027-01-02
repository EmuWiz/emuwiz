//! What the last complete look at each mounted collection rested on, archive
//! by archive, so that a later scan enters only what changed.
//!
//! Kept in a file of its own beside the library: nothing in the library is
//! changed for it, an earlier EmuWiz ignores it, and without it a mount is
//! simply listed again. It never says that a game exists or is missing; it
//! only says what need not be looked at, and only while the library's own rows
//! and saved scan details are as they were.
use super::*;
use crate::dat::archive_mounts::{Behind, Part};
use crate::ingestion::AreaView;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const STORE_SUFFIX: &str = ".mounted-collections.json";
/// The library's whole set of mounts is far below this; a larger file is not
/// one of ours.
const MAX_STORE_BYTES: u64 = 64 * 1024 * 1024;

/// Raise this by one when a rule changes that decides what a scan lists, or
/// under which system, from names, folders and saved results alone. Mounted
/// collections are then listed once more by the new rule; the saved result of
/// every unchanged file still counts, so no game is opened for it. An update
/// of EmuWiz that leaves this alone leaves mounted collections alone too.
pub(super) const LISTING_RULES: u32 = 1;

pub(crate) fn store_path(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(STORE_SUFFIX);
    PathBuf::from(name)
}

/// By the full path of the mount.
pub(super) type Looks = BTreeMap<String, Look>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Look {
    /// See [`Behind`].
    pub(super) sign: String,
    pub(super) options: String,
    pub(super) instance: String,
    pub(super) started: Option<i64>,
    /// The scanner's versions and the game folder's settings.
    pub(super) how: String,
    /// Each archive, by the path in the mount it shows something at.
    pub(super) parts: BTreeMap<String, Seen>,
    /// Everything else in the mount.
    pub(super) rest: Seen,
}

/// What one archive gave.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Seen {
    pub(super) sign: String,
    /// The library's present rows from it, and what they say.
    pub(super) games: u64,
    pub(super) rows: String,
    /// How many of them have no system.
    pub(super) unknown: u64,
    /// The saved scan details from it.
    pub(super) items: u64,
    /// Wholly looked at, and every row of it was found or called missing.
    pub(super) settled: bool,
}

pub(super) fn load(store: &Path) -> Looks {
    if fs::metadata(store).map_or(true, |found| found.len() > MAX_STORE_BYTES) {
        return Looks::default();
    }
    fs::read_to_string(store)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Best effort: without it the next scan lists the mounts again.
pub(super) fn save(store: &Path, looks: &Looks) {
    let saved = serde_json::to_string(looks)
        .map_err(|error| error.to_string())
        .and_then(|text| crate::atomic_write_text(store, &text).map_err(|error| error.to_string()));
    if let Err(error) = saved {
        log::warn!("what was seen in the mounted collections was not kept: {error}");
    }
}

/// A present library row inside a mount.
pub(super) struct Row {
    pub(super) id: i64,
    /// From the mount point.
    pub(super) at: PathBuf,
    /// A game folder ScummVM named, which the walk does not list itself.
    pub(super) scummvm: bool,
    says: String,
    unknown: bool,
}

/// One saved scan detail inside a mount.
pub(super) struct Detail {
    pub(super) id: i64,
    pub(super) at: PathBuf,
    archive: bool,
    content: Option<crate::ingestion::ContentKind>,
    platform: Option<String>,
    accepted: bool,
    reason: Option<crate::ingestion::SkipReason>,
}

/// The archive in `parts` that shows `at`, or "" for everything else.
pub(super) fn part_of<'a, T>(at: &Path, parts: &'a BTreeMap<String, T>) -> &'a str {
    at.ancestors()
        .filter_map(|above| above.to_str())
        .find_map(|above| parts.get_key_value(above))
        .map_or("", |(key, _)| key.as_str())
}

fn beneath(path: &Path) -> Vec<u8> {
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    bytes.push(b'/');
    bytes
}

/// The present rows of `source` beneath `area` (from its root), by path.
pub(super) fn rows(database: &Database, source: i64, area: &Path) -> Result<Vec<Row>> {
    let above = beneath(area);
    let mut stmt = database
        .connection
        .prepare(
            "SELECT a.id, a.relative_path, a.archive_kind, a.size_bytes, \
             a.modified_time_unix_seconds, EXISTS (SELECT 1 FROM platform_assignments p \
              WHERE p.archive_id = a.id AND p.is_current = 1) \
             FROM archives a WHERE a.source_folder_id = ?1 \
             AND a.last_verified_missing_at IS NULL \
             AND substr(a.relative_path, 1, length(?2)) = ?2 ORDER BY a.relative_path",
        )
        .map_err(|e| db_error("prepare games inside a mount", e))?;
    stmt.query_map(params![source, above], |row| {
        let path: Vec<u8> = row.get(1)?;
        let kind: String = row.get(2)?;
        let (size, modified): (Option<i64>, Option<i64>) = (row.get(3)?, row.get(4)?);
        Ok(Row {
            id: row.get(0)?,
            at: PathBuf::from(OsString::from_vec(path[above.len()..].to_vec())),
            scummvm: kind == "scummvm_directory",
            says: format!("{kind}|{size:?}|{modified:?}"),
            unknown: !row.get::<_, bool>(5)?,
        })
    })
    .map_err(|e| db_error("read games inside a mount", e))?
    .collect::<rusqlite::Result<_>>()
    .map_err(|e| db_error("decode games inside a mount", e))
}

/// The saved scan details of `area` (its full path) and beneath it, of `run` or
/// else of the latest scan before `this_run` that has any. A folder that holds
/// game files is one detail of its own, and the mount may be such a folder.
pub(super) fn details(
    database: &Database,
    area: &Path,
    run: Option<i64>,
    this_run: i64,
) -> Result<Vec<Detail>> {
    let above = beneath(area);
    let itself = area.as_os_str().as_bytes();
    let run = match run {
        Some(run) => Some(run),
        None => database
            .connection
            .query_row(
                "SELECT max(scan_run_id) FROM discovery_details \
                 WHERE scan_run_id <> ?1 \
                 AND (path = ?3 OR substr(path, 1, length(?2)) = ?2)",
                params![this_run, above, itself],
                |row| row.get(0),
            )
            .map_err(|e| db_error("find scan details inside a mount", e))?,
    };
    let mut stmt = database
        .connection
        .prepare(
            "SELECT id, path, container, content, platform_hint, validation_state, \
             skip_reason, skip_reason_detail FROM discovery_details \
             WHERE scan_run_id = ?1 \
             AND (path = ?3 OR substr(path, 1, length(?2)) = ?2) ORDER BY id",
        )
        .map_err(|e| db_error("prepare scan details inside a mount", e))?;
    stmt.query_map(params![run, above, itself], |row| {
        let path: Vec<u8> = row.get(1)?;
        let (content, state): (Option<String>, String) = (row.get(3)?, row.get(5)?);
        let (reason, detail): (Option<String>, Option<String>) = (row.get(6)?, row.get(7)?);
        Ok(Detail {
            id: row.get(0)?,
            at: PathBuf::from(OsString::from_vec(
                path.get(above.len()..).unwrap_or_default().to_vec(),
            )),
            archive: row.get::<_, String>(2)? == "archive",
            content: content.as_deref().and_then(content_from_db_str),
            platform: row.get(4)?,
            accepted: validation_state_from_db_str(&state)
                == crate::ingestion::ValidationState::Accepted,
            reason: skip_reason_from_db_parts(reason.as_deref(), detail.as_deref()),
        })
    })
    .map_err(|e| db_error("read scan details inside a mount", e))?
    .collect::<rusqlite::Result<_>>()
    .map_err(|e| db_error("decode scan details inside a mount", e))
}

/// What the collection view counts for `details`.
pub(super) fn view<'a>(details: impl Iterator<Item = &'a Detail>) -> AreaView {
    let mut view = AreaView::default();
    for detail in details {
        view.add(
            detail.archive,
            detail.content,
            detail.accepted,
            detail.reason.as_ref(),
            detail.platform.as_deref(),
        );
    }
    view
}

/// What each archive in `parts` (and "" for the rest) has in the library now;
/// signs and "settled" are the caller's.
pub(super) fn tally(
    rows: &[Row],
    details: &[Detail],
    parts: &BTreeMap<String, Part>,
) -> BTreeMap<String, Seen> {
    use sha2::{Digest, Sha256};
    let mut all: BTreeMap<String, (Seen, Sha256)> = parts
        .keys()
        .map(String::as_str)
        .chain([""])
        .map(|key| (key.to_string(), Default::default()))
        .collect();
    for row in rows {
        if let Some((seen, says)) = all.get_mut(part_of(&row.at, parts)) {
            seen.games += u64::from(!row.scummvm);
            seen.unknown += u64::from(row.unknown);
            let at = row.at.as_os_str().as_bytes();
            says.update((at.len() as u64).to_le_bytes());
            says.update(at);
            says.update(row.says.as_bytes());
            says.update(b"\n");
        }
    }
    for detail in details {
        if let Some((seen, _)) = all.get_mut(part_of(&detail.at, parts)) {
            seen.items += 1;
        }
    }
    all.into_iter()
        .map(|(key, (seen, says))| {
            let rows = says
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            (key, Seen { rows, ..seen })
        })
        .collect()
}

impl Seen {
    /// Whether the library still has of it what it had then. A game that got
    /// its system since is no change; one that lost it is looked at again.
    fn still(&self, now: &Seen) -> bool {
        self.rows == now.rows && self.items == now.items && now.unknown <= self.unknown
    }
}

/// What a scan does in one mount whose archives can be told.
#[derive(Default)]
pub(super) struct Plan {
    /// Nothing in the mount is entered.
    pub(super) all_kept: bool,
    /// Archives that are not entered.
    pub(super) kept: BTreeSet<String>,
    /// Archives that changed: nothing saved about their files counts.
    pub(super) changed: BTreeSet<String>,
    /// Archives that may show something else since a restart: what is missing
    /// in them is settled by the next scan.
    doubtful: BTreeSet<String>,
    /// The other files are as they were.
    pub(super) rest_same: bool,
    rest_doubtful: bool,
    /// Archives that are gone: their games are settled by the next scan.
    gone: BTreeMap<String, ()>,
}

impl Plan {
    /// `None` when the mount was set up differently then: everything in it is
    /// looked at as if for the first time.
    pub(super) fn new(
        look: &Look,
        now: &Behind,
        how: &str,
        library: &BTreeMap<String, Seen>,
        read_again: &dyn Fn(&str) -> bool,
    ) -> Option<Self> {
        if look.options != now.options {
            return None;
        }
        let restarted = look.instance != now.instance;
        let doubtful = |changed: i64| {
            restarted
                && crate::dat::archive_mounts::may_show_more_after_restart(changed, look.started)
        };
        let still = |key: &str, then: &Seen| {
            look.how == how
                && then.settled
                && library.get(key).is_some_and(|now| then.still(now))
                && !read_again(key)
        };
        let mut plan = Self {
            rest_same: look.rest.sign == now.rest.sign,
            rest_doubtful: doubtful(now.changed),
            gone: look
                .parts
                .keys()
                .filter(|key| !now.parts.contains_key(*key))
                .map(|key| (key.clone(), ()))
                .collect(),
            ..Self::default()
        };
        for (key, part) in &now.parts {
            match look.parts.get(key) {
                Some(then) if then.sign == part.sign => {
                    if doubtful(part.changed) {
                        plan.doubtful.insert(key.clone());
                    } else if still(key, then) {
                        plan.kept.insert(key.clone());
                    }
                }
                _ => {
                    plan.changed.insert(key.clone());
                }
            }
        }
        plan.all_kept = look.sign == now.sign
            && plan.kept.len() == now.parts.len()
            && !plan.rest_doubtful
            && still("", &look.rest);
        Some(plan)
    }

    /// Whether a row at `at` that this scan does not find stays as it is.
    pub(super) fn keeps_unfound(&self, at: &Path, parts: &BTreeMap<String, Part>) -> bool {
        match part_of(at, parts) {
            "" => !self.rest_same || self.rest_doubtful || !part_of(at, &self.gone).is_empty(),
            key => {
                self.kept.contains(key) || self.changed.contains(key) || self.doubtful.contains(key)
            }
        }
    }

    /// Whether nothing saved about a file at `at` counts any more.
    pub(super) fn is_fresh(&self, at: &Path, parts: &BTreeMap<String, Part>) -> bool {
        match part_of(at, parts) {
            "" => !self.rest_same,
            key => self.changed.contains(key),
        }
    }

    pub(super) fn is_kept(&self, at: &Path, parts: &BTreeMap<String, Part>) -> bool {
        self.all_kept || self.kept.contains(part_of(at, parts))
    }
}
