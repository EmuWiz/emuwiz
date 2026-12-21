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

/// The lower-case file formats a TOSEC catalogue name declares (`[ADF]`,
/// `[DSK, WOZ]`), empty when its name gives none.
pub fn catalogue_formats(raw_catalogue_name: &str) -> BTreeSet<String> {
    catalogue_format(raw_catalogue_name)
        .map(|label| {
            label
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|part| !part.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

/// [`suggest_selection`] with the format dimension: a suggested group is kept
/// only when one of its catalogues can match a kind of file the person has
/// for that system. `owned_formats` gives the lower-case formats of the
/// person's files of a canonical platform (as
/// [`crate::dat::auto_catalogues::owned_formats`] finds them); an empty set
/// means the formats are not known and the system decides alone. A catalogue
/// whose name declares no format may list any kind of file and is kept.
/// Returns the groups to tick and the ones left out for their formats.
pub fn suggest_selection_for_formats(
    dats: &[TosecPackDat],
    owned_platforms: &BTreeSet<String>,
    owned_formats: &dyn Fn(&str) -> BTreeSet<String>,
) -> (BTreeSet<TosecSelectionKey>, BTreeSet<TosecSelectionKey>) {
    let suggested = suggest_selection(dats, owned_platforms);
    let mut kept = BTreeSet::new();
    let mut left_out = BTreeSet::new();
    for key in suggested {
        let platform = match platform_for_tosec_system(&key.system) {
            PlatformForTosecSystem::Platform(platform) => platform,
            _ => {
                kept.insert(key);
                continue;
            }
        };
        let owned = owned_formats(platform);
        let usable = owned.is_empty()
            || dats
                .iter()
                .filter(|dat| dat.selection_key() == key)
                .any(|dat| {
                    let formats = catalogue_formats(&dat.raw_catalogue_name);
                    formats.is_empty() || formats.iter().any(|f| owned.contains(f))
                });
        if usable {
            kept.insert(key);
        } else {
            left_out.insert(key);
        }
    }
    (kept, left_out)
}

/// A game catalogue a TOSEC pack holds for a system the person owns and that
/// the person's saved list of the pack did not know about, so nothing could
/// have been offered for it before the pack was re-read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackOffer {
    pub system: String,
    /// The catalogue's own name, as in the pack.
    pub catalogue: String,
    /// The file format TOSEC names the catalogue for (`DIM`, `D88`...), when
    /// its name gives one. Entries of a format only match files of that format.
    pub format: Option<String>,
    /// The pack's path to the DAT, relative to the pack folder.
    pub relative_path: PathBuf,
    /// Whether the catalogue's group is already ticked, so adding it is the
    /// ordinary next step and nothing new has to be chosen.
    pub already_ticked: bool,
}

/// The `[FORMAT]` in a TOSEC catalogue name such as
/// `Sharp X68000 - Games - [DIM] (TOSEC-v2014-05-13_CM)`.
pub fn catalogue_format(raw_catalogue_name: &str) -> Option<String> {
    let start = raw_catalogue_name.find('[')? + 1;
    let end = start + raw_catalogue_name[start..].find(']')?;
    let label = raw_catalogue_name[start..end].trim();
    (!label.is_empty()).then(|| label.to_string())
}

/// The game catalogues of `fresh` (a new listing of the pack's folder) for the
/// systems in `owned_platforms` that `saved` did not list. Organisation only:
/// nothing is ticked or activated here, and a DAT already in `saved` is never
/// offered again.
pub fn new_offers(
    saved: &super::PersistedTosecPack,
    fresh: &[TosecPackDat],
    owned_platforms: &BTreeSet<String>,
) -> Vec<PackOffer> {
    let known: BTreeSet<&Path> = saved
        .dats
        .iter()
        .map(|dat| dat.relative_path.as_path())
        .collect();
    let owned_keys = suggest_selection(fresh, owned_platforms);
    let mut offers: Vec<PackOffer> = fresh
        .iter()
        .filter(|dat| !known.contains(dat.relative_path.as_path()))
        .filter(|dat| owned_keys.contains(&dat.selection_key()))
        .filter(|dat| dat.category == TosecFriendlyCategory::Games)
        .map(|dat| PackOffer {
            system: dat.system.clone(),
            catalogue: dat.raw_catalogue_name.clone(),
            format: catalogue_format(&dat.raw_catalogue_name),
            relative_path: dat.relative_path.clone(),
            already_ticked: saved.is_ticked(dat),
        })
        .collect();
    offers.sort_by(|a, b| (&a.system, &a.catalogue).cmp(&(&b.system, &b.catalogue)));
    offers
}

/// What one catalogue can verify: how many entries it lists and how many of
/// its files there are of each extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueCoverage {
    pub entries: usize,
    /// Lower-case extension (`dim`, `d88`; `none` for no extension) -> files.
    pub files_by_format: std::collections::BTreeMap<String, usize>,
}

impl CatalogueCoverage {
    /// ".dim x 3026" style text, most common first, at most `limit`.
    pub fn formats_text(&self, limit: usize) -> String {
        let mut formats: Vec<(&String, &usize)> = self.files_by_format.iter().collect();
        formats.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        formats
            .into_iter()
            .take(limit)
            .map(|(format, count)| format!(".{format} x {count}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Reads one DAT of the pack (read-only, bounded) and counts what it lists.
/// `None` when it cannot be read; the caller then simply shows no counts.
pub fn catalogue_coverage(dat_path: &Path) -> Option<CatalogueCoverage> {
    let outcome = crate::dat::parsers::parse_dat_file(dat_path, Default::default()).ok()?;
    let mut files_by_format = std::collections::BTreeMap::new();
    for game in &outcome.dat.games {
        for rom in &game.roms {
            let format = Path::new(&rom.name)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_else(|| "none".to_string());
            *files_by_format.entry(format).or_insert(0usize) += 1;
        }
    }
    Some(CatalogueCoverage {
        entries: outcome.dat.games.len(),
        files_by_format,
    })
}

/// One line for the preview of an offer: what the catalogue lists, in which
/// file formats, and the honest limit that only files of those formats can be
/// verified from it (a hash of a `.dim` disk image never matches a `.hdm`).
pub fn offer_summary(offer: &PackOffer, coverage: Option<&CatalogueCoverage>) -> String {
    let what = match offer.format.as_deref() {
        Some(format) => format!("{} games [{format}]", offer.system),
        None => format!("{} games", offer.system),
    };
    let detail = match coverage {
        Some(coverage) if coverage.entries > 0 => format!(
            "{} entries ({}); only files of those formats can be verified from it",
            coverage.entries,
            coverage.formats_text(4)
        ),
        _ => "entry counts unavailable".to_string(),
    };
    let tick = if offer.already_ticked {
        ""
    } else {
        "; tick its group below to use it"
    };
    format!("{what}: {detail}{tick}")
}

/// What a refresh found, for a plain-English summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackRefresh {
    pub pack: super::PersistedTosecPack,
    pub before: usize,
    pub after: usize,
    /// As in [`CarriedTicks`].
    pub mixed: Vec<(TosecSelectionKey, Vec<String>)>,
    pub gone: Vec<TosecSelectionKey>,
}

/// A pack's ticks after its catalogue list was rebuilt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CarriedTicks {
    pub selections: BTreeSet<TosecSelectionKey>,
    pub ticked_dats: BTreeSet<PathBuf>,
    /// Groups that now hold catalogues the person ticked together with ones
    /// they left off, with the names of those left off. Only the ticked ones
    /// are on, each by itself.
    pub mixed: Vec<(TosecSelectionKey, Vec<String>)>,
    /// Ticked groups whose catalogues are all gone. The tick stays in
    /// `selections` and applies again if they come back.
    pub gone: Vec<TosecSelectionKey>,
}

/// Carries a saved pack's ticks to a new listing, following the catalogues
/// rather than the group names: EmuWiz can file the same catalogue under
/// another system, category or media group later (`Acorn Archimedes -
/// Compilations` became `Acorn Archimedes`, `[ADF]` became floppy disk). What
/// was on stays on, and what was left off stays off. A catalogue is the same
/// when its path is, or else its name without the release marker. One that is
/// new follows the group it joins.
pub fn carry_ticks(pack: &super::PersistedTosecPack, new: &[TosecPackDat]) -> CarriedTicks {
    use std::collections::{BTreeMap, HashMap};
    struct Was {
        group: TosecSelectionKey,
        ticked: bool,
    }
    let was = |dat: &TosecPackDat| Was {
        group: dat.selection_key(),
        ticked: pack.is_ticked(dat),
    };
    let by_path: HashMap<&Path, Was> = pack
        .dats
        .iter()
        .map(|dat| (dat.relative_path.as_path(), was(dat)))
        .collect();
    let mut by_name: HashMap<String, Vec<Was>> = HashMap::new();
    for dat in &pack.dats {
        by_name
            .entry(super::strip_tosec_version_marker(&dat.raw_catalogue_name))
            .or_default()
            .push(was(dat));
    }

    #[derive(Default)]
    struct Group<'a> {
        ticked: Vec<&'a TosecPackDat>,
        left_off: Vec<&'a TosecPackDat>,
    }
    let mut groups: BTreeMap<TosecSelectionKey, Group<'_>> = BTreeMap::new();
    let mut survived: BTreeSet<&TosecSelectionKey> = BTreeSet::new();
    let mut carried = CarriedTicks::default();
    for dat in new {
        let group = groups.entry(dat.selection_key()).or_default();
        let ticked = if let Some(was) = by_path.get(dat.relative_path.as_path()) {
            survived.insert(&was.group);
            was.ticked
        } else if let Some(same) =
            by_name.get(&super::strip_tosec_version_marker(&dat.raw_catalogue_name))
        {
            survived.extend(same.iter().map(|was| &was.group));
            same.iter().any(|was| was.ticked)
        } else if pack.ticked_dats.contains(&dat.relative_path) {
            // Ticked by itself, and back after it was gone.
            true
        } else {
            continue;
        };
        if ticked {
            group.ticked.push(dat);
        } else {
            group.left_off.push(dat);
        }
    }
    for (key, group) in &groups {
        if group.left_off.is_empty() {
            if !group.ticked.is_empty() || pack.selections.contains(key) {
                carried.selections.insert(key.clone());
            }
        } else if !group.ticked.is_empty() {
            let paths = group.ticked.iter().map(|dat| dat.relative_path.clone());
            carried.ticked_dats.extend(paths);
            let names = group
                .left_off
                .iter()
                .map(|dat| dat.raw_catalogue_name.clone());
            carried.mixed.push((key.clone(), names.collect()));
        }
    }
    // A single tick whose catalogue is gone waits too, unless an updated
    // release of that catalogue took it over.
    let paths: BTreeSet<&Path> = new.iter().map(|dat| dat.relative_path.as_path()).collect();
    let names: BTreeSet<String> = new
        .iter()
        .map(|dat| super::strip_tosec_version_marker(&dat.raw_catalogue_name))
        .collect();
    let waiting = pack.ticked_dats.iter().filter(|path| {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        !paths.contains(path.as_path())
            && !names.contains(&super::strip_tosec_version_marker(&name))
    });
    carried.ticked_dats.extend(waiting.cloned());
    let had: BTreeSet<TosecSelectionKey> =
        pack.dats.iter().map(TosecPackDat::selection_key).collect();
    for key in &pack.selections {
        if had.contains(key) && !survived.contains(key) && !groups.contains_key(key) {
            carried.gone.push(key.clone());
        }
        // Waiting since now, or since an earlier listing.
        if !survived.contains(key) && !groups.contains_key(key) {
            carried.selections.insert(key.clone());
        }
    }
    carried
}

/// Names the ticked groups whose catalogues are gone; empty when there are none.
pub fn gone_text(groups: &[TosecSelectionKey]) -> String {
    const NAMED: usize = 10;
    if groups.is_empty() {
        return String::new();
    }
    let names: Vec<String> = groups.iter().take(NAMED).map(|key| key.label()).collect();
    let more = match groups.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!("; and {n} more"),
    };
    format!(
        "{} ticked group(s) have no catalogue in the folder now: {}{more}. The ticks are kept and apply again if the catalogues come back",
        groups.len(),
        names.join("; ")
    )
}

/// Says what a group that is only partly on holds, naming what is off.
pub fn mixed_text(left_off: &[String]) -> String {
    const NAMED: usize = 5;
    let more = match left_off.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!("; and {n} more"),
    };
    format!(
        "this group now also contains catalogues you left off: {}{more}. The ones you ticked stay on",
        left_off
            .iter()
            .take(NAMED)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")
    )
}

impl PackRefresh {
    /// What the re-read changed about the person's ticks, in plain words.
    pub fn tick_notes(&self) -> Vec<String> {
        let mut notes: Vec<String> = self
            .mixed
            .iter()
            .map(|(key, left_off)| format!("{}: {}", key.label(), mixed_text(left_off)))
            .collect();
        if !self.gone.is_empty() {
            notes.push(gone_text(&self.gone));
        }
        notes
    }

    /// Adopts this re-read list into `pack`, unless its list changed since the
    /// re-read began. Ticks are carried from what `pack` holds now, so one
    /// changed while the folder was being read is not undone.
    pub fn apply_to(&self, pack: &mut super::PersistedTosecPack) -> bool {
        if pack.pack_id != self.pack.pack_id || pack.dats.len() != self.before {
            return false;
        }
        let carried = carry_ticks(pack, &self.pack.dats);
        pack.selections = carried.selections;
        pack.ticked_dats = carried.ticked_dats;
        pack.dats = self.pack.dats.clone();
        true
    }
}

/// Re-reads a saved pack's folder and rebuilds its DAT list, keeping every
/// tick (see [`carry_ticks`]). A saved list taken earlier (before the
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
    let carried = carry_ticks(pack, &inventory.dats);
    let mut refreshed = pack.clone();
    refreshed.dats = inventory.dats;
    refreshed.selections = carried.selections;
    refreshed.ticked_dats = carried.ticked_dats;
    Ok(PackRefresh {
        before: pack.dats.len(),
        after: refreshed.dats.len(),
        mixed: carried.mixed,
        gone: carried.gone,
        pack: refreshed,
    })
}

/// How a newly imported pack relates to one already installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackRelation {
    /// Every catalogue has the same name and the same exact content: the same
    /// release. Importing it again would only register the same data twice.
    Identical,
    /// Mostly the same catalogues under the same names, but not byte-identical:
    /// an updated release of the installed pack.
    Update {
        unchanged: usize,
        changed: usize,
        added: usize,
        removed: usize,
    },
    /// Too little in common to call it the same pack.
    Unrelated,
}

/// Compares a candidate pack's catalogues with an installed pack's, by
/// relative path and exact content digest only (never a file name as
/// authority). A digest that was not computed counts as changed, so an
/// unknown never reads as "the same".
pub fn compare_pack_dats(candidate: &[TosecPackDat], installed: &[TosecPackDat]) -> PackRelation {
    use std::collections::BTreeMap;
    if candidate.is_empty() || installed.is_empty() {
        return PackRelation::Unrelated;
    }
    let installed_by_path: BTreeMap<&Path, &Option<String>> = installed
        .iter()
        .map(|dat| (dat.relative_path.as_path(), &dat.content_sha256))
        .collect();
    let (mut unchanged, mut changed, mut added) = (0_usize, 0_usize, 0_usize);
    for dat in candidate {
        match installed_by_path.get(dat.relative_path.as_path()) {
            Some(old) if old.is_some() && **old == dat.content_sha256 => unchanged += 1,
            Some(_) => changed += 1,
            None => added += 1,
        }
    }
    let removed = installed.len().saturating_sub(unchanged + changed);
    if changed == 0 && added == 0 && removed == 0 {
        return PackRelation::Identical;
    }
    // "Same pack" needs most catalogue names in common; a pack of different
    // systems merely sharing one folder name is unrelated.
    let shared = unchanged + changed;
    if shared * 2 >= candidate.len().min(installed.len()) {
        PackRelation::Update {
            unchanged,
            changed,
            added,
            removed,
        }
    } else {
        PackRelation::Unrelated
    }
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
    fn pack_comparison_tells_same_release_from_update_from_unrelated() {
        let dat = |path: &str, hash: Option<&str>| TosecPackDat {
            relative_path: PathBuf::from(path),
            raw_catalogue_name: path.to_string(),
            system: "S".into(),
            category: TosecFriendlyCategory::Games,
            media: crate::dat::tosec_release_pack::TosecMediaType::FloppyDisk,
            raw_category_label: String::new(),
            classification_confident: true,
            content_sha256: hash.map(str::to_string),
        };
        let installed = vec![dat("a.dat", Some("1")), dat("b.dat", Some("2"))];
        assert_eq!(
            compare_pack_dats(&installed.clone(), &installed),
            PackRelation::Identical
        );
        let updated = vec![
            dat("a.dat", Some("1")),
            dat("b.dat", Some("9")),
            dat("c.dat", Some("3")),
        ];
        assert_eq!(
            compare_pack_dats(&updated, &installed),
            PackRelation::Update {
                unchanged: 1,
                changed: 1,
                added: 1,
                removed: 0
            }
        );
        let other = vec![dat("x.dat", Some("1")), dat("y.dat", Some("2"))];
        assert_eq!(
            compare_pack_dats(&other, &installed),
            PackRelation::Unrelated
        );
        // An unknown digest never reads as the same release.
        let unknown = vec![dat("a.dat", None), dat("b.dat", None)];
        assert!(matches!(
            compare_pack_dats(&unknown, &unknown),
            PackRelation::Update { changed: 2, .. }
        ));
    }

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
        // Formats: Archimedes floppies are kept for someone with .adf files,
        // left out for someone whose Archimedes files are all hard-disk images.
        let adf = |_: &str| -> BTreeSet<String> { ["adf".to_string()].into() };
        let hdf = |_: &str| -> BTreeSet<String> { ["hdf".to_string()].into() };
        let unknown = |_: &str| -> BTreeSet<String> { BTreeSet::new() };
        let (kept, left) = suggest_selection_for_formats(&inventory.dats, &owned, &adf);
        assert_eq!((kept.len(), left.len()), (1, 0));
        let (kept, left) = suggest_selection_for_formats(&inventory.dats, &owned, &hdf);
        assert_eq!(
            (kept.len(), left.len()),
            (0, 1),
            "no owned format: not ticked"
        );
        let (kept, _) = suggest_selection_for_formats(&inventory.dats, &owned, &unknown);
        assert_eq!(kept, suggested, "unknown formats: the system decides");
        assert_eq!(
            catalogue_formats("Apple II - Games - [DSK, WOZ] (TOSEC)"),
            ["dsk".to_string(), "woz".to_string()].into()
        );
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
            ticked_dats: Default::default(),
            dats: inventory.dats,
        };
        // The folder grows after the import.
        std::fs::write(root.join(name("Applications")), DAT).unwrap();
        let refreshed = refresh_pack(&pack).unwrap();
        assert_eq!((refreshed.before, refreshed.after), (1, 2));
        assert!(refreshed.pack.selections.contains(&key), "selection kept");
        assert!(refreshed.gone.is_empty() && refreshed.mixed.is_empty());
        assert_eq!(refreshed.pack.imported_unix_seconds, 1);
        // A selected group that disappeared is reported and its tick waits.
        std::fs::remove_file(root.join(name("Games"))).unwrap();
        let shrunk = refresh_pack(&pack).unwrap();
        assert_eq!(shrunk.gone, vec![key.clone()]);
        assert!(shrunk.pack.selections.contains(&key));
        // Said once, and applied again when the catalogue is back.
        let again = refresh_pack(&shrunk.pack).unwrap();
        assert!(again.gone.is_empty() && again.pack.selections.contains(&key));
        std::fs::write(root.join(name("Games")), DAT).unwrap();
        let back = refresh_pack(&again.pack).unwrap().pack;
        assert_eq!(back.selected_dats().count(), 1);
    }

    /// The owner's case (87 of 888 ticked groups were unticked at startup),
    /// with names from that list as dev.10.3 and older had grouped them.
    #[test]
    fn a_refresh_keeps_every_choice_when_catalogues_are_grouped_differently() {
        use crate::dat::tosec_release_pack::{PersistedTosecPack, TosecMediaType};
        const ADF: &str = "Acorn Archimedes - Games - [ADF] (TOSEC-v2024-07-03_CM)";
        const COMPILATION: &str =
            "Acorn Archimedes - Compilations - Games - [ADF] (TOSEC-v2021-12-11_CM)";
        const APPLICATIONS: &str =
            "Acorn Archimedes - Compilations - Applications (TOSEC-v2021-12-11_CM)";
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("pack/TOSEC");
        std::fs::create_dir_all(&root).unwrap();
        for name in [ADF, COMPILATION, APPLICATIONS] {
            std::fs::write(root.join(format!("{name}.dat")), DAT).unwrap();
        }
        let inventory = inventory_release_pack(&temp.path().join("pack")).unwrap();
        let group = |dats: &[TosecPackDat], name: &str| {
            let dat = dats.iter().find(|d| d.raw_catalogue_name == name).unwrap();
            dat.selection_key()
        };
        // Now: one system, and floppy disks.
        let merged = group(&inventory.dats, ADF);
        assert_eq!(merged, group(&inventory.dats, COMPILATION));
        assert_eq!(merged.system, "Acorn Archimedes");
        assert_eq!(merged.media, TosecMediaType::FloppyDisk);
        // As saved: "- Compilations" was a system, and [ADF] was "other".
        let mut old = inventory.dats.clone();
        for dat in &mut old {
            dat.media = TosecMediaType::Other;
            if dat.raw_catalogue_name.contains("Compilations") {
                dat.system = "Acorn Archimedes - Compilations".into();
            }
        }
        let saved = |ticked: &[&str]| PersistedTosecPack {
            pack_id: inventory.pack_id.clone(),
            root_path: inventory.pack_root.clone(),
            imported_unix_seconds: 1,
            selections: ticked.iter().map(|name| group(&old, name)).collect(),
            ticked_dats: Default::default(),
            dats: old.clone(),
        };
        let on = |pack: &PersistedTosecPack| -> BTreeSet<String> {
            pack.selected_dats()
                .map(|d| d.raw_catalogue_name.clone())
                .collect()
        };
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();

        // Every combination: exactly what was on is on, whatever was grouped.
        for ticked in [
            &[][..],
            &[ADF],
            &[COMPILATION],
            &[APPLICATIONS],
            &[ADF, COMPILATION],
            &[ADF, APPLICATIONS],
            &[COMPILATION, APPLICATIONS],
            &[ADF, COMPILATION, APPLICATIONS],
        ] {
            let done = refresh_pack(&saved(ticked)).unwrap();
            assert_eq!(on(&done.pack), names(ticked));
            assert!(done.gone.is_empty());
            // And again after the next start.
            assert_eq!(on(&refresh_pack(&done.pack).unwrap().pack), names(ticked));
        }

        // Both of the merged pair: the group itself is on, nothing to explain.
        let both = refresh_pack(&saved(&[ADF, COMPILATION])).unwrap();
        assert!(both.pack.selections.contains(&merged));
        assert!(both.pack.ticked_dats.is_empty() && both.tick_notes().is_empty());

        // One of them: it stays on by itself and the other one is named.
        let mut one = refresh_pack(&saved(&[ADF])).unwrap();
        assert_eq!(
            one.mixed,
            vec![(merged.clone(), vec![COMPILATION.to_string()])]
        );
        assert!(one.tick_notes()[0].contains(COMPILATION));
        // One click turns the whole group on, and off.
        one.pack.set_group(&merged, true);
        assert_eq!(on(&one.pack), names(&[ADF, COMPILATION]));
        one.pack.set_group(&merged, false);
        assert!(on(&one.pack).is_empty());

        // A group that keeps its name but takes in one left off.
        let mut kept_name = saved(&[]);
        for dat in &mut kept_name.dats {
            if dat.raw_catalogue_name == ADF {
                dat.media = TosecMediaType::FloppyDisk;
            }
        }
        kept_name.selections = [merged.clone()].into();
        let done = refresh_pack(&kept_name).unwrap();
        assert_eq!(on(&done.pack), names(&[ADF]));

        // A single tick waits while its file is away, and nothing else moves.
        let file = root.join(format!("{ADF}.dat"));
        std::fs::remove_file(&file).unwrap();
        let away = refresh_pack(&done.pack).unwrap().pack;
        assert!(on(&away).is_empty());
        std::fs::write(&file, DAT).unwrap();
        assert_eq!(on(&refresh_pack(&away).unwrap().pack), names(&[ADF]));

        // Choices changed while the folder was being read win.
        let done = refresh_pack(&saved(&[ADF])).unwrap();
        let mut meanwhile = saved(&[APPLICATIONS]);
        assert!(done.apply_to(&mut meanwhile));
        assert_eq!(on(&meanwhile), names(&[APPLICATIONS]));

        // An updated release, with new file names, follows the names.
        let mut newer = inventory.dats.clone();
        for dat in &mut newer {
            dat.raw_catalogue_name = dat.raw_catalogue_name.replace("TOSEC-v20", "TOSEC-v30");
            dat.relative_path = PathBuf::from(format!("{}.dat", dat.raw_catalogue_name));
        }
        let carried = carry_ticks(&saved(&[ADF, COMPILATION]), &newer);
        assert_eq!(carried.selections, [merged].into());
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
