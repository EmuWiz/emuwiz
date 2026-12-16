//! One-step TOSEC pack import helpers: safe extraction of a downloaded pack
//! ZIP (DAT files only) and the "suggested for your library" selection built
//! from the systems the person actually owns.
//!
//! Suggestion is organisation, never identity: it only pre-ticks groups. The
//! person can untick any of them, and nothing is staged, activated or applied
//! to a game without the existing explicit steps.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use super::{TosecFriendlyCategory, TosecPackDat, TosecPackError, TosecSelectionKey};
use crate::dat::tosec_system_projection::{PlatformForTosecSystem, platform_for_tosec_system};

const MAX_ZIP_ENTRIES: usize = 60_000;
const MAX_DAT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;

fn deferred(dat: &TosecPackDat) -> bool {
    let upper = dat.raw_catalogue_name.to_ascii_uppercase();
    upper.starts_with("TOSEC-ISO") || upper.starts_with("TOSEC-PIX")
}

/// The groups worth enabling for someone who owns `owned_platforms`
/// (canonical platform names): game lists for systems in their library that
/// the reviewed TOSEC projection maps exactly. Groups containing a deferred
/// (TOSEC-ISO / TOSEC-PIX) DAT are never suggested.
pub fn suggest_selection(
    dats: &[TosecPackDat],
    owned_platforms: &BTreeSet<String>,
) -> BTreeSet<TosecSelectionKey> {
    let owned: BTreeSet<String> = owned_platforms
        .iter()
        .flat_map(|platform| {
            let canonical = crate::canonical_platform_for_alias(platform).unwrap_or(platform);
            let mut ids: Vec<String> = crate::platform::equivalent_platform_ids(canonical)
                .into_iter()
                .map(str::to_string)
                .collect();
            ids.push(canonical.to_string());
            ids
        })
        .collect();
    let blocked: BTreeSet<TosecSelectionKey> = dats
        .iter()
        .filter(|dat| deferred(dat))
        .map(TosecPackDat::selection_key)
        .collect();
    dats.iter()
        .filter(|dat| dat.category == TosecFriendlyCategory::Games)
        .filter(|dat| {
            matches!(
                platform_for_tosec_system(&dat.system),
                PlatformForTosecSystem::Platform(platform) if owned.contains(platform)
            )
        })
        .map(TosecPackDat::selection_key)
        .filter(|key| !blocked.contains(key))
        .collect()
}

/// What a refresh found, for a plain-English summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackRefresh {
    pub pack: super::PersistedTosecPack,
    pub before: usize,
    pub after: usize,
    /// Selected groups that no longer exist in the folder (dropped).
    pub dropped_groups: usize,
}

/// Re-reads a saved pack's folder and rebuilds its DAT list, keeping every
/// selection whose group still exists. A saved list taken earlier (before the
/// folder grew or was updated) can no longer drift from the folder. Refuses a
/// partial listing rather than saving it, and never touches any DAT file.
pub fn refresh_pack(pack: &super::PersistedTosecPack) -> Result<PackRefresh, TosecPackError> {
    let inventory = super::inventory_release_pack(&pack.root_path)?;
    if !inventory.scan_complete {
        return Err(TosecPackError::Unreadable(format!(
            "EmuWiz could not list every catalogue in {} (more than {} files, or folders nested too deeply). Nothing was changed.",
            pack.root_path.display(),
            super::MAX_PACK_DATS
        )));
    }
    let groups: BTreeSet<TosecSelectionKey> = inventory
        .dats
        .iter()
        .map(TosecPackDat::selection_key)
        .collect();
    let kept: BTreeSet<TosecSelectionKey> = pack
        .selections
        .iter()
        .filter(|key| groups.contains(*key))
        .cloned()
        .collect();
    let dropped_groups = pack.selections.len() - kept.len();
    let mut refreshed = pack.clone();
    refreshed.dats = inventory.dats;
    refreshed.selections = kept;
    Ok(PackRefresh {
        before: pack.dats.len(),
        after: refreshed.dats.len(),
        dropped_groups,
        pack: refreshed,
    })
}

/// Extracts only the `.dat` files of a downloaded TOSEC pack ZIP into a new
/// folder under `destination_parent` and returns it. Unsafe entry paths
/// (absolute, `..`), non-DAT entries, oversize entries and zip bombs are
/// skipped or refused; the ZIP itself is never modified. Refuses when the
/// target folder already exists.
pub fn extract_pack_zip(
    zip_path: &Path,
    destination_parent: &Path,
) -> Result<PathBuf, TosecPackError> {
    extract_pack_zip_capped(zip_path, destination_parent, MAX_TOTAL_BYTES)
}

/// [`extract_pack_zip`] with an explicit cap on the bytes actually written.
/// The cap counts what is really copied out, never the sizes a ZIP header
/// declares, so a header that understates its entry cannot defeat it.
fn extract_pack_zip_capped(
    zip_path: &Path,
    destination_parent: &Path,
    max_total_bytes: u64,
) -> Result<PathBuf, TosecPackError> {
    let unreadable = |detail: String| TosecPackError::Unreadable(detail);
    let stem = zip_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tosec-pack".into());
    let safe: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let target = destination_parent.join(format!("tosec-{safe}"));
    if target.exists() {
        return Err(unreadable(format!(
            "This pack was already imported ({}). Remove it first to import it again.",
            target.display()
        )));
    }
    let file = std::fs::File::open(zip_path)
        .map_err(|e| unreadable(format!("{}: {e}", zip_path.display())))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| unreadable(format!("This is not a readable ZIP file: {e}")))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(unreadable(format!(
            "This ZIP has {} entries, more than EmuWiz will unpack ({MAX_ZIP_ENTRIES}).",
            archive.len()
        )));
    }
    std::fs::create_dir_all(&target)
        .map_err(|e| unreadable(format!("{}: {e}", target.display())))?;
    let result = (|| -> Result<usize, String> {
        let mut total = 0_u64;
        let mut written = 0_usize;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(|e| e.to_string())?;
            if entry.is_dir() || entry.is_symlink() {
                continue;
            }
            let Some(relative) = entry.enclosed_name() else {
                continue;
            };
            let is_dat = relative
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("dat"));
            if !is_dat
                || !relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                || entry.size() > MAX_DAT_BYTES
            {
                continue;
            }
            let out_path = target.join(&relative);
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
            let remaining = max_total_bytes.saturating_sub(total);
            // One byte beyond what is allowed proves the cap was exceeded.
            let copied = std::io::copy(
                &mut (&mut entry).take(MAX_DAT_BYTES.min(remaining.saturating_add(1))),
                &mut out,
            )
            .map_err(|e| e.to_string())?;
            total = total.saturating_add(copied);
            if total > max_total_bytes {
                return Err("The DATs in this ZIP are larger than EmuWiz will unpack.".into());
            }
            written += 1;
        }
        Ok(written)
    })();
    match result {
        Ok(0) => {
            let _ = std::fs::remove_dir_all(&target);
            Err(unreadable(
                "This ZIP contains no DAT files. Choose the TOSEC release pack ZIP.".into(),
            ))
        }
        Ok(_) => Ok(target),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&target);
            Err(unreadable(format!("Could not unpack the pack: {error}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::tosec_release_pack::inventory_release_pack;
    use std::io::Write;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, body) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
    }

    const DAT: &[u8] =
        b"<?xml version=\"1.0\"?><datafile><header><name>x</name></header></datafile>";

    #[test]
    fn a_pack_zip_imports_in_one_step_and_suggests_only_owned_systems() {
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("TOSEC-v2025.zip");
        write_zip(
            &zip_path,
            &[
                (
                    "TOSEC/Acorn Archimedes/Acorn Archimedes - Games - [ADF] (TOSEC-v2025-01-01_CM).dat",
                    DAT,
                ),
                (
                    "TOSEC/Commodore C64/Commodore C64 - Games - [D64] (TOSEC-v2025-01-01_CM).dat",
                    DAT,
                ),
                (
                    "TOSEC/Acorn Archimedes/Acorn Archimedes - Applications - [ADF] (TOSEC-v2025-01-01_CM).dat",
                    DAT,
                ),
                ("../evil.dat", DAT),
                ("TOSEC/readme.txt", b"hello"),
            ],
        );
        let parent = temp.path().join("packs");
        std::fs::create_dir_all(&parent).unwrap();
        let root = extract_pack_zip(&zip_path, &parent).unwrap();
        assert!(!temp.path().join("evil.dat").exists());
        assert!(!parent.join("evil.dat").exists());
        let inventory = inventory_release_pack(&root).unwrap();
        assert_eq!(inventory.dats.len(), 3);

        let owned: BTreeSet<String> = ["Acorn Archimedes".to_string()].into();
        let suggested = suggest_selection(&inventory.dats, &owned);
        assert_eq!(suggested.len(), 1, "{suggested:?}");
        let key = suggested.iter().next().unwrap();
        assert_eq!(key.system, "Acorn Archimedes");
        assert_eq!(key.category, TosecFriendlyCategory::Games);
        // Nothing owned -> nothing suggested.
        assert!(suggest_selection(&inventory.dats, &BTreeSet::new()).is_empty());
        // Importing the same ZIP twice is refused, not merged.
        assert!(extract_pack_zip(&zip_path, &parent).is_err());
    }

    #[test]
    fn the_total_cap_counts_bytes_actually_written() {
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("big.zip");
        let body = vec![b'x'; 4096];
        write_zip(&zip_path, &[("a/one.dat", &body), ("a/two.dat", &body)]);
        let parent = temp.path().join("packs");
        std::fs::create_dir_all(&parent).unwrap();
        let error = extract_pack_zip_capped(&zip_path, &parent, 5000)
            .unwrap_err()
            .to_string();
        assert!(error.contains("larger than EmuWiz will unpack"), "{error}");
        assert!(!parent.join("tosec-big").exists(), "cleaned up");
        // Within the cap it still works.
        assert!(extract_pack_zip_capped(&zip_path, &parent, 10_000).is_ok());
    }

    #[test]
    fn refresh_picks_up_dats_added_since_the_import_and_keeps_selections() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("pack/TOSEC/Acorn Archimedes");
        std::fs::create_dir_all(&root).unwrap();
        let name = |n: &str| format!("Acorn Archimedes - {n} - [ADF] (TOSEC-v2025-01-01_CM).dat");
        std::fs::write(root.join(name("Games")), DAT).unwrap();
        let inventory = inventory_release_pack(&temp.path().join("pack")).unwrap();
        assert_eq!(inventory.dats.len(), 1);
        let key = inventory.dats[0].selection_key();
        let pack = crate::dat::tosec_release_pack::PersistedTosecPack {
            pack_id: inventory.pack_id.clone(),
            root_path: inventory.pack_root.clone(),
            imported_unix_seconds: 1,
            selections: [key.clone()].into(),
            dats: inventory.dats,
        };
        // The folder grows after the import.
        std::fs::write(root.join(name("Applications")), DAT).unwrap();
        let refreshed = refresh_pack(&pack).unwrap();
        assert_eq!((refreshed.before, refreshed.after), (1, 2));
        assert!(refreshed.pack.selections.contains(&key), "selection kept");
        assert_eq!(refreshed.dropped_groups, 0);
        assert_eq!(refreshed.pack.imported_unix_seconds, 1);
        // A selected group that disappeared is reported, not silently kept.
        std::fs::remove_file(root.join(name("Games"))).unwrap();
        let shrunk = refresh_pack(&pack).unwrap();
        assert_eq!(shrunk.dropped_groups, 1);
        assert!(shrunk.pack.selections.is_empty());
    }

    #[test]
    fn a_zip_without_dats_is_refused_with_plain_words() {
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("other.zip");
        write_zip(&zip_path, &[("a.txt", b"x")]);
        let error = extract_pack_zip(&zip_path, temp.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains("no DAT files"), "{error}");
        assert!(!temp.path().join("tosec-other").exists());
    }
}
