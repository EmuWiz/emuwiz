//! The background check of the person's registered TOSEC packs: run from the
//! automatic catalogue update's worker, never from the window thread. A pack
//! whose saved DAT list no longer matches its folder (it was saved by an
//! older EmuWiz that stopped at a cap, or the folder grew) is re-read, and
//! the catalogues it holds for the systems the person owns, which the saved
//! list did not know, are reported as offers. Nothing is ticked, added or
//! activated here, no DAT file is changed, and every verification result
//! stays as it was.
//!
//! A cheap folder stamp (how many `.dat` files, the newest modification time)
//! remembers the last answer, so an unchanged pack costs one directory walk
//! and no DAT is read.

use super::suggest::{PackOffer, PackRefresh, new_offers, refresh_pack};
use super::{PackAvailability, PersistedTosecPack};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Entries the stamp walk looks at before giving up and re-reading the pack.
const STAMP_WALK_LIMIT: usize = 200_000;
const STAMP_DEPTH_LIMIT: usize = 16;

/// What the folder looked like when the pack was last checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderStamp {
    pub dat_files: usize,
    pub newest_mtime: i64,
    /// How many DATs the saved list held once that check was done.
    pub saved_len: usize,
}

type Stamps = BTreeMap<String, FolderStamp>;

/// The `.dat` files under `root` and the newest modification time seen
/// (files and folders). `None` when the walk could not finish, which always
/// means "read the pack again".
pub fn folder_stamp(root: &Path) -> Option<(usize, i64)> {
    let (mut dats, mut newest, mut seen) = (0_usize, 0_i64, 0_usize);
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > STAMP_DEPTH_LIMIT {
            return None;
        }
        for entry in std::fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            seen += 1;
            if seen > STAMP_WALK_LIMIT {
                return None;
            }
            let meta = std::fs::symlink_metadata(entry.path()).ok()?;
            if let Ok(modified) = meta.modified()
                && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                newest = newest.max(since.as_secs() as i64);
            }
            if meta.is_dir() {
                stack.push((entry.path(), depth + 1));
            } else if meta.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dat"))
            {
                dats += 1;
            }
        }
    }
    Some((dats, newest))
}

fn load_stamps(path: &Path) -> Stamps {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_stamps(path: &Path, stamps: &Stamps) {
    if let Ok(text) = serde_json::to_string_pretty(stamps) {
        let _ = crate::atomic_write_text(path, &text);
    }
}

/// What the check found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PackCheckReport {
    /// Packs whose saved list differed from the folder, re-read; selections
    /// kept. Not yet written anywhere.
    pub refreshes: Vec<PackRefresh>,
    /// New catalogues for owned systems, per pack id.
    pub offers: Vec<(String, Vec<PackOffer>)>,
    /// Packs left alone because nothing changed since the last check.
    pub unchanged: usize,
    pub problems: Vec<String>,
}

impl PackCheckReport {
    pub fn is_quiet(&self) -> bool {
        self.refreshes.is_empty() && self.offers.is_empty() && self.problems.is_empty()
    }
}

/// Checks every available registered pack. Reads at most the folder listing
/// of a pack whose stamp is unchanged; otherwise re-reads that pack once.
pub fn check_registered_packs(
    packs: &[PersistedTosecPack],
    stamps_path: &Path,
    owned_platforms: &BTreeSet<String>,
) -> PackCheckReport {
    let mut stamps = load_stamps(stamps_path);
    let mut report = PackCheckReport::default();
    for pack in packs {
        if pack.availability() != PackAvailability::Available {
            continue;
        }
        let current = folder_stamp(&pack.root_path);
        if let (Some((dat_files, newest)), Some(old)) = (current, stamps.get(&pack.pack_id))
            && old.dat_files == dat_files
            && old.newest_mtime == newest
            && old.saved_len == pack.dats.len()
        {
            report.unchanged += 1;
            continue;
        }
        match refresh_pack(pack) {
            Ok(done) => {
                if !done.unreadable.is_empty() {
                    // Making a file readable again changes neither its time
                    // nor the count, so look again at the next start.
                    stamps.remove(&pack.pack_id);
                } else if let Some((dat_files, newest)) = current {
                    stamps.insert(
                        pack.pack_id.clone(),
                        FolderStamp {
                            dat_files,
                            newest_mtime: newest,
                            saved_len: done.after,
                        },
                    );
                }
                let offers = new_offers(pack, &done.pack.dats, owned_platforms);
                if !offers.is_empty() {
                    report.offers.push((pack.pack_id.clone(), offers));
                }
                if !done.unreadable.is_empty() {
                    let text = super::suggest::unreadable_text(&done.unreadable);
                    report.problems.push(format!("{}: {text}.", pack.pack_id));
                }
                if done.pack != *pack {
                    report.refreshes.push(done);
                }
            }
            Err(error) => report.problems.push(format!("{}: {error}", pack.pack_id)),
        }
    }
    save_stamps(stamps_path, &stamps);
    report
}

/// Writes the refreshed DAT lists into the packs file, pack by pack, only
/// where the file still holds the list the check started from, so a change
/// made meanwhile is never overwritten. Returns how many packs were updated.
pub fn apply_refreshes_to_file(
    packs_path: &Path,
    refreshes: &[PackRefresh],
) -> Result<usize, super::ArchiveFsError> {
    let mut packs = super::load_tosec_packs(packs_path)?;
    let mut updated = 0;
    for done in refreshes {
        updated += usize::from(packs.iter_mut().any(|pack| done.apply_to(pack)));
    }
    if updated > 0 {
        super::save_tosec_packs(packs_path, &packs)?;
    }
    Ok(updated)
}
