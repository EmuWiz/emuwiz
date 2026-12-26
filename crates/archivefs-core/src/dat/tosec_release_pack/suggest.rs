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

use super::progress::{PackProgress, PackStep};
use super::unfinished::UnfinishedCopy;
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
    pub ticks: CarriedTicks,
    /// DAT files that are there but could not be read. One already in the list
    /// stays in it as it was.
    pub unreadable: Vec<String>,
}

/// A pack's on/off choices after its catalogue list was rebuilt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CarriedTicks {
    pub selections: BTreeSet<TosecSelectionKey>,
    pub ticked_dats: BTreeSet<PathBuf>,
    pub away_dats: Vec<super::AwayDat>,
    /// Groups this listing newly mixes: catalogues of a ticked group together
    /// with ones left off, whose names are given. Only the ticked ones are on,
    /// each by itself.
    pub mixed: Vec<(TosecSelectionKey, Vec<String>)>,
    /// Ticked catalogues this listing no longer has, by name.
    pub gone: Vec<String>,
    /// Catalogues left off because the earlier ones of the same name had
    /// different choices, and nothing tells which one they continue.
    pub unclear: Vec<String>,
    /// New catalogues that are on because their group is ticked, by group, and
    /// the number of new ones that are not. Only counted for a pack that had
    /// catalogues before.
    pub new_on: std::collections::BTreeMap<TosecSelectionKey, usize>,
    /// How many of those are in a group that was ticked under another name.
    pub new_on_regrouped: usize,
    /// New ones left off because their group is only partly on, by name.
    pub new_beside: Vec<String>,
    pub new_off: usize,
    /// Groups in which the person already chose about some catalogue, on or
    /// off, so nothing may be suggested for them.
    pub decided: BTreeSet<TosecSelectionKey>,
}

/// Carries a saved pack's choices to a new listing, following the catalogues
/// rather than the group names: EmuWiz can file the same catalogue under
/// another system, category or media group later (`Acorn Archimedes -
/// Compilations` became `Acorn Archimedes`, `[ADF]` became floppy disk). What
/// was on stays on, what was left off stays off, and both are remembered for a
/// catalogue the listing does not have. A catalogue is the same when its path
/// is; else its name without the release marker; else its exact content, when
/// only one has it. A new one follows the group it joins, and never one that
/// is only partly on.
pub fn carry_ticks(pack: &super::PersistedTosecPack, new: &[TosecPackDat]) -> CarriedTicks {
    carry_ticks_from(&[pack], new)
}

/// [`carry_ticks`] from several releases of the same pack, newest first. For
/// each catalogue the newest one that knows it decides, so a small newer pack
/// does not hide what was chosen in a complete older one.
pub fn carry_ticks_from(
    packs: &[&super::PersistedTosecPack],
    new: &[TosecPackDat],
) -> CarriedTicks {
    use std::collections::{BTreeMap, HashMap, HashSet};
    struct Known<'a> {
        dat: &'a TosecPackDat,
        on: bool,
        by_group: bool,
        /// In the saved list, not remembered from before it.
        listed: bool,
        still_here: bool,
    }
    let new_paths: HashSet<&Path> = new.iter().map(|dat| dat.relative_path.as_path()).collect();
    let mut known: Vec<Known<'_>> = Vec::new();
    for pack in packs {
        let paths: HashSet<&Path> = known
            .iter()
            .map(|was| was.dat.relative_path.as_path())
            .collect();
        let names: HashSet<String> = known.iter().map(|was| was.dat.plain_name()).collect();
        let listed: HashSet<&Path> = pack
            .dats
            .iter()
            .map(|dat| dat.relative_path.as_path())
            .collect();
        let away = pack
            .away_dats
            .iter()
            .filter(|away| !listed.contains(away.dat.relative_path.as_path()))
            .map(|away| (&away.dat, away.on, false));
        let older: Vec<Known<'_>> = pack
            .dats
            .iter()
            .map(|dat| (dat, pack.is_ticked(dat), true))
            .chain(away)
            .filter(|(dat, _, _)| {
                !paths.contains(dat.relative_path.as_path()) && !names.contains(&dat.plain_name())
            })
            .map(|(dat, on, listed)| Known {
                dat,
                on,
                by_group: on && pack.selections.contains(&dat.selection_key()),
                listed,
                still_here: new_paths.contains(dat.relative_path.as_path()),
            })
            .collect();
        known.extend(older);
    }
    // Whether a group is ticked, as the newest pack that has it says.
    let group_is_on = |key: &TosecSelectionKey| -> bool {
        packs
            .iter()
            .find(|pack| {
                pack.selections.contains(key)
                    || pack.dats.iter().any(|dat| dat.selection_key() == *key)
            })
            .is_some_and(|pack| pack.selections.contains(key))
    };
    let mut by_path: HashMap<&Path, usize> = HashMap::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_content: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, was) in known.iter().enumerate() {
        by_path.insert(was.dat.relative_path.as_path(), index);
        by_name.entry(was.dat.plain_name()).or_default().push(index);
        if let Some(digest) = was.dat.content_sha256.as_deref() {
            by_content.entry(digest).or_default().push(index);
        }
    }
    let mut new_content: HashMap<&str, usize> = HashMap::new();
    for digest in new.iter().filter_map(|dat| dat.content_sha256.as_deref()) {
        *new_content.entry(digest).or_default() += 1;
    }
    // The saved catalogues of the same name, narrowed step by step to the ones
    // `dat` most likely continues.
    let same_name = |dat: &TosecPackDat| -> Vec<usize> {
        let mut found = by_name.get(&dat.plain_name()).cloned().unwrap_or_default();
        let steps: [&dyn Fn(&Known<'_>) -> bool; 3] = [
            &|was| was.dat.relative_path.parent() == dat.relative_path.parent(),
            &|was| was.listed,
            &|was| !was.still_here,
        ];
        for step in steps {
            let narrowed: Vec<usize> = found.iter().copied().filter(|i| step(&known[*i])).collect();
            if !narrowed.is_empty() {
                found = narrowed;
            }
        }
        found
    };

    #[derive(Default)]
    struct Group<'a> {
        on: Vec<&'a TosecPackDat>,
        by_group: bool,
        left_off: Vec<&'a TosecPackDat>,
        new: Vec<&'a TosecPackDat>,
    }
    let mut carried = CarriedTicks::default();
    let mut groups: BTreeMap<TosecSelectionKey, Group<'_>> = BTreeMap::new();
    // Saved catalogues that are in the new listing, as themselves or renamed.
    let mut followed: HashSet<usize> = HashSet::new();
    for dat in new {
        let group = groups.entry(dat.selection_key()).or_default();
        let mut same = match by_path.get(dat.relative_path.as_path()) {
            Some(index) => vec![*index],
            None => same_name(dat),
        };
        if same.is_empty()
            && let Some(digest) = dat.content_sha256.as_deref()
            && new_content.get(digest) == Some(&1)
            && let Some([only]) = by_content.get(digest).map(Vec::as_slice)
            && !known[*only].still_here
        {
            same = vec![*only];
        }
        let Some(first) = same.first().map(|index| &known[*index]) else {
            group.new.push(dat);
            continue;
        };
        if same.iter().any(|index| known[*index].on != first.on) {
            carried.unclear.push(dat.raw_catalogue_name.clone());
            group.left_off.push(dat);
            continue;
        }
        if first.on {
            group.on.push(dat);
            group.by_group |= same.iter().any(|index| known[*index].by_group);
        } else {
            group.left_off.push(dat);
        }
        followed.extend(same);
    }

    for (key, group) in &groups {
        if !group.on.is_empty() || !group.left_off.is_empty() {
            carried.decided.insert(key.clone());
        }
        if group.left_off.is_empty()
            && (group.by_group || (group.on.is_empty() && group_is_on(key)))
        {
            carried.selections.insert(key.clone());
            if !group.new.is_empty() && !known.is_empty() {
                carried.new_on.insert(key.clone(), group.new.len());
                if !group_is_on(key) {
                    carried.new_on_regrouped += group.new.len();
                }
            }
            continue;
        }
        if !known.is_empty() && !group.on.is_empty() {
            let names = group.new.iter().map(|dat| dat.raw_catalogue_name.clone());
            carried.new_beside.extend(names);
        } else if !known.is_empty() {
            carried.new_off += group.new.len();
        }
        // Single ticks stay single: turning them into a group tick would turn
        // on whatever else joins or comes back to the group.
        let paths = group.on.iter().map(|dat| dat.relative_path.clone());
        carried.ticked_dats.extend(paths);
        if group.by_group {
            let names = group
                .left_off
                .iter()
                .map(|dat| dat.raw_catalogue_name.clone());
            carried.mixed.push((key.clone(), names.collect()));
        }
    }

    let is_here = |index: usize| known[index].still_here || followed.contains(&index);
    let mut present_groups: BTreeSet<TosecSelectionKey> = groups.keys().cloned().collect();
    for (index, was) in known.iter().enumerate() {
        if is_here(index) {
            present_groups.insert(was.dat.selection_key());
            continue;
        }
        let away = super::AwayDat {
            dat: was.dat.clone(),
            on: was.on,
        };
        carried.decided.extend(away.groups());
        carried.away_dats.push(away);
        if was.on && was.listed {
            carried.gone.push(was.dat.raw_catalogue_name.clone());
        }
    }
    // A single tick for a path no list has named yet is kept as it is. One that
    // any of the packs has named was decided above, maybe by a newer pack.
    let named: HashSet<&Path> = packs
        .iter()
        .flat_map(|pack| {
            let away = pack.away_dats.iter().map(|away| &away.dat);
            pack.dats.iter().chain(away)
        })
        .map(|dat| dat.relative_path.as_path())
        .collect();
    let unnamed = packs
        .iter()
        .flat_map(|pack| &pack.ticked_dats)
        .filter(|path| !named.contains(path.as_path()));
    carried.ticked_dats.extend(unnamed.cloned());
    // A ticked group with nothing in this listing waits as a group too.
    let waiting = packs
        .iter()
        .flat_map(|pack| &pack.selections)
        .filter(|key| !present_groups.contains(*key) && group_is_on(key));
    carried.selections.extend(waiting.cloned());
    carried
}

pub(super) fn named(names: &[String], limit: usize) -> String {
    let more = match names.len().saturating_sub(limit) {
        0 => String::new(),
        n => format!("; and {n} more"),
    };
    let shown: Vec<&str> = names.iter().take(limit).map(String::as_str).collect();
    format!("{}{more}", shown.join("; "))
}

/// Names DAT files that are there but could not be read; empty for none.
pub fn unreadable_text(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    format!(
        "{} catalogue file(s) could not be read and are left as they were; the rest of the pack is not affected: {}",
        files.len(),
        named(files, 10)
    )
}

/// Names the ticked catalogues that are gone; empty when there are none.
pub fn gone_text(gone: &[String]) -> String {
    if gone.is_empty() {
        return String::new();
    }
    format!(
        "{} ticked catalogue(s) are not available, because the folder no longer has them: {}. The ticks are kept and apply again if they come back",
        gone.len(),
        named(gone, 10)
    )
}

/// Says what a group that is only partly on holds, naming what is off.
pub fn mixed_text(left_off: &[String]) -> String {
    format!(
        "this group now also contains catalogues you left off: {}. The ones you ticked stay on",
        named(left_off, 5)
    )
}

impl CarriedTicks {
    /// What the new listing changed about the person's choices, in plain words.
    pub fn notes(&self) -> Vec<String> {
        const GROUPS: usize = 10;
        let mut notes: Vec<String> = self
            .mixed
            .iter()
            .take(GROUPS)
            .map(|(key, left_off)| format!("{}: {}", key.label(), mixed_text(left_off)))
            .collect();
        if self.mixed.len() > GROUPS {
            notes.push(format!(
                "{} more groups are partly on in the same way",
                self.mixed.len() - GROUPS
            ));
        }
        if !self.gone.is_empty() {
            notes.push(gone_text(&self.gone));
        }
        if !self.unclear.is_empty() {
            notes.push(format!(
                "Left off, because earlier catalogues of the same name were partly on and partly off: {}",
                named(&self.unclear, 10)
            ));
        }
        if !self.new_on.is_empty() {
            let groups: Vec<String> = self
                .new_on
                .iter()
                .map(|(key, count)| format!("{} ({count})", key.label()))
                .collect();
            notes.push(format!(
                "{} new catalogue(s) are ticked, because you had ticked their groups: {}{}. They are not in use yet: press Add selected catalogues, then start using the result",
                self.new_on.values().sum::<usize>(),
                named(&groups, 10),
                match self.new_on_regrouped {
                    0 => String::new(),
                    n => format!(" ({n} of them are in groups you had ticked under another name)"),
                }
            ));
        }
        if !self.new_beside.is_empty() {
            notes.push(format!(
                "{} new catalogue(s) are not ticked, because only some of their group is: {}",
                self.new_beside.len(),
                named(&self.new_beside, 10)
            ));
        }
        if self.new_off > 0 {
            notes.push(format!(
                "{} new catalogue(s) are not ticked, because their groups are not. You can tick them under DATs & Verification",
                self.new_off
            ));
        }
        notes
    }
}

impl PackRefresh {
    /// Adopts this re-read list into `pack`, unless its list changed since the
    /// re-read began. Ticks are carried from what `pack` holds now, so one
    /// changed while the folder was being read is not undone.
    pub fn apply_to(&self, pack: &mut super::PersistedTosecPack) -> bool {
        if pack.pack_id != self.pack.pack_id || pack.dats.len() != self.before {
            return false;
        }
        pack.adopt(self.pack.dats.clone(), carry_ticks(pack, &self.pack.dats));
        true
    }
}

/// Re-reads a saved pack's folder and rebuilds its DAT list, keeping every
/// choice (see [`carry_ticks`]). A saved list taken earlier (before the
/// folder grew or was updated) can no longer drift from the folder. Refuses a
/// partial listing, and an empty one of a pack that had catalogues (a drive
/// that is not connected leaves an empty folder), rather than saving it. Never
/// touches any DAT file.
pub fn refresh_pack(pack: &super::PersistedTosecPack) -> Result<PackRefresh, TosecPackError> {
    let inventory = super::inventory_release_pack(&pack.root_path)
        .map_err(|error| TosecPackError::Unreadable(format!("{error}. {WHAT_TO_DO}")))?;
    refresh_from(pack, inventory)
}

const WHAT_TO_DO: &str = "Nothing was changed. Check that the drive is connected and that you may read those files, then press \u{201c}Read my pack folders again\u{201d} under Details in DAT Catalogues";

fn refresh_from(
    pack: &super::PersistedTosecPack,
    mut inventory: super::TosecPackInventory,
) -> Result<PackRefresh, TosecPackError> {
    if let Some(problem) = inventory.incomplete_reason() {
        return Err(TosecPackError::Unreadable(format!(
            "The pack's folder is not fully available: {problem}. {WHAT_TO_DO}"
        )));
    }
    // A file that is there but unreadable keeps its place and its choice.
    let unreadable: Vec<String> = inventory
        .unreadable_dats
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let kept = pack
        .dats
        .iter()
        .filter(|dat| inventory.unreadable_dats.contains(&dat.relative_path));
    inventory.dats.extend(kept.cloned());
    inventory
        .dats
        .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    if inventory.dats.is_empty() && !pack.dats.is_empty() {
        return Err(TosecPackError::Unreadable(format!(
            "The pack's folder is unavailable: {} has no catalogues in it now. Nothing was changed. Connect the drive the pack is on, then press \u{201c}Read my pack folders again\u{201d} under Details in DAT Catalogues",
            pack.root_path.display()
        )));
    }
    let ticks = carry_ticks(pack, &inventory.dats);
    let mut refreshed = pack.clone();
    refreshed.adopt(inventory.dats, ticks.clone());
    Ok(PackRefresh {
        before: pack.dats.len(),
        after: refreshed.dats.len(),
        ticks,
        unreadable,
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

/// Whether both hold exactly the same catalogue files, wherever the pack puts
/// them: an unpacked ZIP and a folder chosen by hand can differ by a leading
/// folder. A digest that was not computed is never "the same".
pub fn same_catalogues(candidate: &[TosecPackDat], installed: &[TosecPackDat]) -> bool {
    fn files(dats: &[TosecPackDat]) -> Option<Vec<(Option<&std::ffi::OsStr>, &str)>> {
        let mut files = dats
            .iter()
            .map(|dat| {
                Some((
                    dat.relative_path.file_name(),
                    dat.content_sha256.as_deref()?,
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        files.sort_unstable();
        Some(files)
    }
    !candidate.is_empty()
        && candidate.len() == installed.len()
        && files(candidate).is_some_and(|candidate| files(installed) == Some(candidate))
}

/// Compares a candidate pack's catalogues with an installed pack's. The same
/// catalogue has the same path, or the same name without the release marker
/// (most of an updated release has new dates in its names); whether it changed
/// is decided by its exact content digest only. A digest that was not computed
/// counts as changed, so an unknown never reads as "the same".
pub fn compare_pack_dats(candidate: &[TosecPackDat], installed: &[TosecPackDat]) -> PackRelation {
    use std::collections::{HashMap, HashSet};
    if candidate.is_empty() || installed.is_empty() {
        return PackRelation::Unrelated;
    }
    if same_catalogues(candidate, installed) {
        return PackRelation::Identical;
    }
    let paths: HashMap<&Path, usize> = installed
        .iter()
        .enumerate()
        .map(|(index, dat)| (dat.relative_path.as_path(), index))
        .collect();
    let same_path: Vec<Option<usize>> = candidate
        .iter()
        .map(|dat| paths.get(dat.relative_path.as_path()).copied())
        .collect();
    // Each installed catalogue stands for at most one candidate.
    let taken: HashSet<usize> = same_path.iter().flatten().copied().collect();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for (index, dat) in installed.iter().enumerate() {
        if !taken.contains(&index) {
            *by_name.entry(dat.plain_name()).or_default() += 1;
        }
    }
    let (mut unchanged, mut changed, mut added) = (0_usize, 0_usize, 0_usize);
    for (dat, same_path) in candidate.iter().zip(same_path) {
        let digest = &dat.content_sha256;
        if let Some(index) = same_path {
            if digest.is_some() && installed[index].content_sha256 == *digest {
                unchanged += 1;
            } else {
                changed += 1;
            }
        } else if let Some(left) = by_name.get_mut(&dat.plain_name()).filter(|left| **left > 0) {
            *left -= 1;
            changed += 1;
        } else {
            added += 1;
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
/// skipped or refused; the ZIP itself is never modified. An existing folder is
/// never written into: the new one gets a number, and whether the pack is one
/// the person already has is decided by its contents, not by its name.
pub fn extract_pack_zip(
    zip_path: &Path,
    destination_parent: &Path,
) -> Result<PathBuf, TosecPackError> {
    unpack_pack_zip(zip_path, destination_parent, &PackProgress::default())
        .map(|(copy, _)| copy.finish())
}

/// [`extract_pack_zip`] for an import that is not finished with it: the folder
/// stays marked until the caller says that the pack is registered.
/// Also returns how many catalogues it unpacked. Ends early, and keeps
/// nothing, when `progress` is cancelled.
pub fn unpack_pack_zip(
    zip_path: &Path,
    destination_parent: &Path,
    progress: &PackProgress,
) -> Result<(UnfinishedCopy, usize), TosecPackError> {
    extract_pack_zip_capped(zip_path, destination_parent, MAX_TOTAL_BYTES, progress)
}

pub(super) const CANCELLED: &str = "Cancelled.";

fn unpacking(error: &dyn std::fmt::Display) -> String {
    format!("Could not unpack the pack: {error}")
}

/// Whether reading a ZIP failed because of what is in it, or because of the
/// disk it is on or is unpacked to.
fn io_fault(error: &std::io::Error, detail: String) -> TosecPackError {
    use std::io::ErrorKind::{InvalidData, InvalidInput, UnexpectedEof};
    match error.kind() {
        InvalidData | InvalidInput | UnexpectedEof => TosecPackError::Damaged(detail),
        _ => TosecPackError::Unreadable(detail),
    }
}

fn zip_fault(error: &zip::result::ZipError, detail: String) -> TosecPackError {
    match error {
        zip::result::ZipError::Io(error) => io_fault(error, detail),
        _ => TosecPackError::Damaged(detail),
    }
}

/// [`extract_pack_zip`] with an explicit cap on the bytes actually written.
/// The cap counts what is really copied out, never the sizes a ZIP header
/// declares, so a header that understates its entry cannot defeat it.
fn extract_pack_zip_capped(
    zip_path: &Path,
    destination_parent: &Path,
    max_total_bytes: u64,
    progress: &PackProgress,
) -> Result<(UnfinishedCopy, usize), TosecPackError> {
    let unreadable = |detail: String| TosecPackError::Unreadable(detail);
    let damaged = |detail: String| TosecPackError::Damaged(detail);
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
    let target = (1..1000)
        .map(|number| match number {
            1 => destination_parent.join(format!("tosec-{safe}")),
            _ => destination_parent.join(format!("tosec-{safe}-{number}")),
        })
        .find(|target| std::fs::symlink_metadata(target).is_err())
        .ok_or_else(|| {
            unreadable(format!(
                "Too many unpacked copies of this pack are in {}.",
                destination_parent.display()
            ))
        })?;
    let file = std::fs::File::open(zip_path)
        .map_err(|e| unreadable(format!("{}: {e}", zip_path.display())))?;
    let mut archive = crate::zip_open::open_zip_for_use(file).map_err(|e| {
        let detail = format!("This is not a readable ZIP file: {e}");
        if crate::zip_open::is_unsearched(&e) {
            unreadable(detail)
        } else {
            zip_fault(&e, detail)
        }
    })?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(damaged(format!(
            "This ZIP has {} entries, more than EmuWiz will unpack ({MAX_ZIP_ENTRIES}).",
            archive.len()
        )));
    }
    let copy = UnfinishedCopy::create(&target)
        .map_err(|e| unreadable(format!("{}: {e}", target.display())))?;
    let result = (|| -> Result<usize, TosecPackError> {
        let mut total = 0_u64;
        let mut written = 0_usize;
        progress.begin(PackStep::Unpacking, Some(archive.len()));
        for index in 0..archive.len() {
            if index > 0 && !progress.one_done() || progress.cancelled() {
                return Err(unreadable(CANCELLED.into()));
            }
            let mut entry = archive
                .by_index(index)
                .map_err(|e| zip_fault(&e, unpacking(&e)))?;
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
                std::fs::create_dir_all(parent).map_err(|e| unreadable(unpacking(&e)))?;
            }
            let mut out =
                std::fs::File::create(&out_path).map_err(|e| unreadable(unpacking(&e)))?;
            let remaining = max_total_bytes.saturating_sub(total);
            // One byte beyond what is allowed proves the cap was exceeded.
            let copied = std::io::copy(
                &mut (&mut entry).take(MAX_DAT_BYTES.min(remaining.saturating_add(1))),
                &mut out,
            )
            .map_err(|e| io_fault(&e, unpacking(&e)))?;
            total = total.saturating_add(copied);
            if total > max_total_bytes {
                return Err(damaged(unpacking(
                    &"The DATs in this ZIP are larger than EmuWiz will unpack.",
                )));
            }
            written += 1;
        }
        Ok(written)
    })();
    match result {
        Ok(0) => {
            copy.discard();
            Err(damaged(
                "This ZIP contains no DAT files. Choose the TOSEC release pack ZIP.".into(),
            ))
        }
        Ok(written) => Ok((copy, written)),
        Err(error) => {
            copy.discard();
            Err(error)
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
    fn unpacking_and_reading_count_and_end_at_once_when_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("pack.zip");
        let names: Vec<String> = (0..20).map(|n| format!("{n}.dat")).collect();
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), DAT)).collect();
        write_zip(&zip_path, &entries);
        let parent = temp.path().join("unpacked");
        std::fs::create_dir_all(&parent).unwrap();
        let progress = PackProgress::default();
        let (copy, written) = unpack_pack_zip(&zip_path, &parent, &progress).unwrap();
        assert_eq!(written, 20);
        assert_eq!(progress.now(), (PackStep::Unpacking, 19, Some(20)));
        let read = |progress: &PackProgress| {
            super::super::inventory_with_progress(copy.folder(), Some(written), progress)
        };
        assert_eq!(read(&progress).unwrap().dats.len(), 20);
        assert_eq!(progress.now(), (PackStep::ReadingCatalogues, 20, Some(20)));

        progress
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(read(&progress).is_err());
        assert_eq!(progress.now().1, 1, "ends after the one it was reading");
        copy.discard();
        assert!(unpack_pack_zip(&zip_path, &parent, &progress).is_err());
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
    }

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
        // A folder more or less in front does not make it another pack.
        let moved = vec![dat("TOSEC/b.dat", Some("2")), dat("TOSEC/a.dat", Some("1"))];
        assert_eq!(
            compare_pack_dats(&moved, &installed),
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
        // A new release of the pack: nearly every name has a new date.
        let dated = |date: &str| -> Vec<TosecPackDat> {
            ["A", "B", "C"]
                .iter()
                .map(|name| dat(&format!("{name} (TOSEC-v{date}_CM)"), Some(date)))
                .collect()
        };
        assert_eq!(
            compare_pack_dats(&dated("2026-01-01"), &dated("2025-01-01")),
            PackRelation::Update {
                unchanged: 0,
                changed: 3,
                added: 0,
                removed: 0
            }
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
        // The same ZIP again never goes into the first one's folder; its
        // contents say that it is the same pack.
        let again = extract_pack_zip(&zip_path, &parent).unwrap();
        assert_ne!(again, root);
        let again = inventory_release_pack(&again).unwrap();
        assert_eq!(
            compare_pack_dats(&again.dats, &inventory.dats),
            PackRelation::Identical
        );
    }

    #[test]
    fn the_total_cap_counts_bytes_actually_written() {
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("big.zip");
        let body = vec![b'x'; 4096];
        write_zip(&zip_path, &[("a/one.dat", &body), ("a/two.dat", &body)]);
        let parent = temp.path().join("packs");
        std::fs::create_dir_all(&parent).unwrap();
        let error = extract_pack_zip_capped(&zip_path, &parent, 5000, &PackProgress::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains("larger than EmuWiz will unpack"), "{error}");
        assert!(!parent.join("tosec-big").exists(), "cleaned up");
        // Within the cap it still works.
        assert!(
            extract_pack_zip_capped(&zip_path, &parent, 10_000, &PackProgress::default()).is_ok()
        );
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
            away_dats: Default::default(),
            news: Vec::new(),
            dats: inventory.dats,
        };
        // The folder grows after the import.
        let other = [DAT, b" "].concat();
        std::fs::write(root.join(name("Applications")), other).unwrap();
        let refreshed = refresh_pack(&pack).unwrap();
        assert_eq!((refreshed.before, refreshed.after), (1, 2));
        assert!(refreshed.pack.selections.contains(&key), "selection kept");
        // Applications is a group of its own, which is not ticked.
        assert_eq!(
            (refreshed.ticks.new_on.len(), refreshed.ticks.new_off),
            (0, 1)
        );
        assert_eq!(refreshed.pack.imported_unix_seconds, 1);
        // A selected group that disappeared is reported and its tick waits.
        std::fs::remove_file(root.join(name("Games"))).unwrap();
        let shrunk = refresh_pack(&pack).unwrap();
        assert_eq!(
            shrunk.ticks.gone,
            vec![name("Games").trim_end_matches(".dat").to_string()]
        );
        assert_eq!(shrunk.pack.waiting_ticks(), shrunk.ticks.gone);
        // Said once, and applied again when the catalogue is back.
        let again = refresh_pack(&shrunk.pack).unwrap();
        assert!(again.ticks.gone.is_empty() && again.pack.waiting_ticks().len() == 1);
        std::fs::write(root.join(name("Games")), DAT).unwrap();
        let back = refresh_pack(&again.pack).unwrap().pack;
        assert_eq!(back.selected_dats().count(), 1);
        assert!(back.selections.contains(&key) && back.away_dats.is_empty());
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
            away_dats: Default::default(),
            news: Vec::new(),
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
            assert!(done.ticks.gone.is_empty());
            // And again after the next start.
            assert_eq!(on(&refresh_pack(&done.pack).unwrap().pack), names(ticked));
        }

        // Both of the merged pair: the group itself is on, nothing to explain.
        let both = refresh_pack(&saved(&[ADF, COMPILATION])).unwrap();
        assert!(both.pack.selections.contains(&merged));
        assert!(both.pack.ticked_dats.is_empty() && both.ticks.notes().is_empty());

        // One of them: it stays on by itself and the other one is named.
        let mut one = refresh_pack(&saved(&[ADF])).unwrap();
        assert_eq!(
            one.ticks.mixed,
            vec![(merged.clone(), vec![COMPILATION.to_string()])]
        );
        assert!(one.ticks.notes()[0].contains(COMPILATION));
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

    /// A pack folder with catalogues of one group (`A`, `B`, ...), each with
    /// its own content, and the saved pack of it with some of them on.
    struct Choices {
        temp: tempfile::TempDir,
        pack: crate::dat::tosec_release_pack::PersistedTosecPack,
    }

    impl Choices {
        /// `on` holds single ticks; the group itself is off.
        fn new(all: &[&str], on: &[&str]) -> Self {
            let temp = tempfile::tempdir().unwrap();
            for name in all {
                Self::put(temp.path(), name, "2021-01-01");
            }
            let inventory = inventory_release_pack(temp.path()).unwrap();
            let pack = crate::dat::tosec_release_pack::PersistedTosecPack {
                pack_id: inventory.pack_id,
                root_path: inventory.pack_root,
                imported_unix_seconds: 1,
                selections: Default::default(),
                ticked_dats: on
                    .iter()
                    .map(|name| PathBuf::from(Self::file(name, "2021-01-01")))
                    .collect(),
                away_dats: Default::default(),
                news: Vec::new(),
                dats: inventory.dats,
            };
            Self { temp, pack }
        }
        fn file(name: &str, version: &str) -> String {
            format!("Commodore C64 - Games - {name} (TOSEC-v{version}_CM).dat")
        }
        fn put(folder: &Path, name: &str, version: &str) {
            std::fs::create_dir_all(folder).unwrap();
            let content = [DAT, format!("<!-- {name} -->").as_bytes()].concat();
            std::fs::write(folder.join(Self::file(name, version)), content).unwrap();
        }
        fn remove(&self, name: &str) {
            let file = self.temp.path().join(Self::file(name, "2021-01-01"));
            std::fs::remove_file(file).unwrap();
        }
        fn refresh(&mut self) -> CarriedTicks {
            let done = refresh_pack(&self.pack).unwrap();
            self.pack = done.pack;
            done.ticks
        }
        /// (on, off) as `A`, `B`, ... in the order listed.
        fn now(&self) -> (String, String) {
            let names = |on: bool| {
                self.pack
                    .dats
                    .iter()
                    .filter(|dat| self.pack.is_ticked(dat) == on)
                    .map(|dat| {
                        let name = dat.raw_catalogue_name.split(" - Games - ").nth(1);
                        name.unwrap().split(" (").next().unwrap().to_string()
                    })
                    .collect::<Vec<_>>()
                    .concat()
            };
            (names(true), names(false))
        }
    }

    #[test]
    fn a_catalogue_that_is_away_for_a_while_comes_back_as_it_was_left() {
        for (away, meanwhile) in [("A", ("", "BC")), ("B", ("A", "C")), ("C", ("A", "B"))] {
            let mut c = Choices::new(&["A", "B", "C"], &["A"]);
            c.remove(away);
            let ticks = c.refresh();
            assert_eq!(c.now(), (meanwhile.0.into(), meanwhile.1.into()), "{away}");
            assert_eq!(ticks.gone.len(), usize::from(away == "A"));
            c.refresh();
            Choices::put(c.temp.path(), away, "2021-01-01");
            c.refresh();
            assert_eq!(c.now(), ("A".into(), "BC".into()), "{away} is back");
            assert!(c.pack.away_dats.is_empty());
        }
        // Every one left off is away at once: the single tick stays single.
        let mut c = Choices::new(&["A", "B", "C"], &["A"]);
        c.remove("B");
        c.remove("C");
        c.refresh();
        assert!(c.pack.selections.is_empty(), "never a whole-group tick");
        Choices::put(c.temp.path(), "B", "2021-01-01");
        Choices::put(c.temp.path(), "D", "2021-01-01");
        c.refresh();
        assert_eq!(c.now(), ("A".into(), "BD".into()));
        // One left off comes back into a group turned on meanwhile: still off,
        // and said.
        let key = c.pack.dats[0].selection_key();
        c.pack.set_group(&key, true);
        Choices::put(c.temp.path(), "C", "2021-01-01");
        let ticks = c.refresh();
        assert_eq!(c.now(), ("ABD".into(), "C".into()));
        assert!(ticks.notes()[0].contains("Games - C"), "{ticks:?}");
    }

    #[test]
    fn a_returning_catalogue_is_known_by_name_or_by_content() {
        // As a newer release, for one that was on and one that was off.
        let mut c = Choices::new(&["A", "B", "C"], &["A"]);
        c.remove("A");
        c.remove("B");
        c.refresh();
        c.refresh();
        for name in ["A", "B"] {
            Choices::put(c.temp.path(), name, "2026-01-01");
        }
        let ticks = c.refresh();
        assert_eq!(c.now(), ("A".into(), "BC".into()));
        assert!(ticks.notes().is_empty() && c.pack.away_dats.is_empty());
        // Renamed outright: the same content, which nothing else has.
        let from = c.temp.path().join(Choices::file("A", "2026-01-01"));
        let to = c.temp.path().join(Choices::file("Z", "2026-01-01"));
        std::fs::rename(from, to).unwrap();
        assert!(c.refresh().notes().is_empty());
        assert_eq!(c.now(), ("Z".into(), "BC".into()));
        // The same content twice says nothing: named as gone, not guessed.
        let z = c.temp.path().join(Choices::file("Z", "2026-01-01"));
        for name in ["X", "Y"] {
            std::fs::copy(&z, c.temp.path().join(Choices::file(name, "2026-01-01"))).unwrap();
        }
        std::fs::remove_file(z).unwrap();
        assert_eq!(c.refresh().gone.len(), 1);
        assert_eq!(c.now(), ("".into(), "BCXY".into()));
    }

    #[test]
    fn one_name_in_two_folders_keeps_two_choices() {
        let mut c = Choices::new(&[], &[]);
        let folder = |name: &str| c.temp.path().join(name);
        let (one, two, three) = (folder("one"), folder("two"), folder("three"));
        Choices::put(&one, "A", "2021-01-01");
        Choices::put(&two, "A", "2021-01-01");
        c.refresh();
        let ticked = Path::new("one").join(Choices::file("A", "2021-01-01"));
        c.pack.ticked_dats = [ticked].into();
        // Updated in their own folders: each keeps its own choice.
        for folder in [&one, &two] {
            Choices::put(folder, "A", "2026-01-01");
            std::fs::remove_file(folder.join(Choices::file("A", "2021-01-01"))).unwrap();
        }
        c.refresh();
        let on: Vec<_> = c
            .pack
            .selected_dats()
            .map(|d| d.relative_path.clone())
            .collect();
        assert_eq!(
            on,
            [Path::new("one").join(Choices::file("A", "2026-01-01"))]
        );
        // Both replaced by one elsewhere: off, said, and the tick is kept.
        Choices::put(&three, "A", "2027-01-01");
        std::fs::remove_dir_all(&one).unwrap();
        std::fs::remove_dir_all(&two).unwrap();
        let ticks = c.refresh();
        assert_eq!(ticks.unclear.len(), 1);
        assert!(ticks.notes().iter().any(|note| note.contains("Left off")));
        assert_eq!(c.now(), ("".into(), "A".into()));
        assert_eq!(c.pack.waiting_ticks().len(), 1);
    }

    #[test]
    fn a_folder_that_is_empty_or_unreadable_changes_nothing() {
        let c = Choices::new(&["A", "B"], &["A"]);
        // The drive is not connected: its folder is there, and empty.
        c.remove("A");
        c.remove("B");
        let error = refresh_pack(&c.pack).unwrap_err().to_string();
        assert!(error.contains("unavailable") && error.contains("Nothing was changed"));
        // Connected again: every choice as before.
        let mut c = c;
        Choices::put(c.temp.path(), "A", "2021-01-01");
        Choices::put(c.temp.path(), "B", "2021-01-01");
        let before = c.pack.clone();
        c.refresh();
        assert_eq!(c.pack, before);
        // One folder entry that failed: what it was is not known.
        let mut partial = inventory_release_pack(c.temp.path()).unwrap();
        partial.dats.pop();
        partial.scan_complete = false;
        partial.unreadable.push("X could not be read".into());
        let error = refresh_from(&c.pack, partial).unwrap_err().to_string();
        assert!(
            error.contains("X could not be read. Nothing was changed"),
            "{error}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file = c.temp.path().join(Choices::file("B", "2021-01-01"));
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            // The system administrator can read it all the same.
            if std::fs::File::open(&file).is_err() {
                let done = refresh_pack(&c.pack).unwrap();
                assert_eq!(done.pack, before, "it keeps its place and its choice");
                assert!(unreadable_text(&done.unreadable).contains("Games - B"));
                let whole = crate::dat::tosec_release_pack::verify_persisted_pack_is_complete;
                assert_eq!(whole(&c.pack), Ok(()), "it does not block the pack");
                // A folder in it that cannot be listed is different: what it
                // holds is not known, so the whole re-read is refused.
                let inner = c.temp.path().join("inner");
                std::fs::create_dir(&inner).unwrap();
                std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o000)).unwrap();
                let error = refresh_pack(&c.pack).unwrap_err().to_string();
                std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
                assert!(
                    error.contains("inner") && error.contains("Nothing was changed"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn turning_a_group_off_covers_its_catalogues_that_are_away() {
        let mut c = Choices::new(&["A", "B"], &["A"]);
        let key = c.pack.dats[0].selection_key();
        c.remove("A");
        c.refresh();
        assert_eq!(c.pack.waiting_ticks().len(), 1);
        assert_eq!(c.pack.groups_with_ticks(), [key.clone()].into());
        c.pack.set_group(&key, false);
        assert!(c.pack.waiting_ticks().is_empty() && c.pack.groups_with_ticks().is_empty());
        Choices::put(c.temp.path(), "A", "2021-01-01");
        c.refresh();
        assert_eq!(c.now(), ("".into(), "AB".into()));
    }

    #[test]
    fn each_catalogue_takes_the_choice_of_the_newest_pack_that_knows_it() {
        // Complete and older: A, B and C on, D off. Small and newer: A off.
        let complete = Choices::new(&["A", "B", "C", "D"], &["A", "B", "C"]);
        let small = Choices::new(&["A"], &[]);
        let mut update = Choices::new(&[], &[]);
        for name in ["A", "B", "C", "D"] {
            Choices::put(update.temp.path(), name, "2026-01-01");
        }
        let new = inventory_release_pack(update.temp.path()).unwrap().dats;
        let ticks = carry_ticks_from(&[&small.pack, &complete.pack], &new);
        update.pack.adopt(new, ticks);
        assert_eq!(update.now(), ("BC".into(), "AD".into()));

        // A was ticked by itself, then turned off in a newer pack that was
        // imported from another folder level. The next one, from the first
        // level again, has the very path of the old tick.
        let first = Choices::new(&["A"], &["A"]);
        let mut second = Choices::new(&[], &[]);
        Choices::put(&second.temp.path().join("TOSEC"), "A", "2021-01-01");
        second.pack.dats = inventory_release_pack(second.temp.path()).unwrap().dats;
        let mut third = Choices::new(&["A"], &[]);
        let new = third.pack.dats.clone();
        let ticks = carry_ticks_from(&[&second.pack, &first.pack], &new);
        third.pack.adopt(new, ticks);
        assert_eq!(third.now(), ("".into(), "A".into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_made_readable_again_is_found_at_the_next_start() {
        use crate::dat::tosec_release_pack::background::check_registered_packs;
        use std::os::unix::fs::PermissionsExt as _;
        let mut c = Choices::new(&["A"], &[]);
        Choices::put(c.temp.path(), "B", "2021-01-01");
        let file = c.temp.path().join(Choices::file("B", "2021-01-01"));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // The system administrator can read it all the same.
        if std::fs::File::open(&file).is_ok() {
            return;
        }
        let elsewhere = tempfile::tempdir().unwrap();
        let stamps = elsewhere.path().join("stamps.json");
        let start = |c: &Choices| {
            check_registered_packs(std::slice::from_ref(&c.pack), &stamps, &Default::default())
        };
        assert_eq!(start(&c).problems.len(), 1);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut found = start(&c);
        assert!(found.problems.is_empty() && found.refreshes.len() == 1);
        c.pack = found.refreshes.remove(0).pack;
        assert_eq!(c.now(), ("".into(), "AB".into()));
        assert_eq!(start(&c).unchanged, 1, "and then it is left alone");
    }

    #[test]
    fn new_catalogues_are_counted_and_their_groups_named() {
        let mut c = Choices::new(&["A"], &[]);
        let key = c.pack.dats[0].selection_key();
        c.pack.set_group(&key, true);
        Choices::put(c.temp.path(), "B", "2021-01-01");
        std::fs::write(
            c.temp
                .path()
                .join("Atari 800 - Demos (TOSEC-v2021-01-01_CM).dat"),
            DAT,
        )
        .unwrap();
        let ticks = c.refresh();
        assert_eq!((ticks.new_on.get(&key), ticks.new_off), (Some(&1), 1));
        let notes = ticks.notes().join(" ");
        assert!(notes.contains(&format!("{} (1)", key.label())), "{notes}");
        assert!(
            notes.contains("1 new catalogue(s) are not ticked"),
            "{notes}"
        );
        assert!(c.refresh().notes().is_empty(), "said once");
        assert!(c.pack.news[0].contains("are ticked"), "still on the page");
        // Later news is added to what has not been acted on yet.
        let before = c.pack.news.len();
        Choices::put(c.temp.path(), "Later", "2021-01-01");
        Choices::put(c.temp.path(), "Latest", "2021-01-01");
        c.refresh();
        assert!(c.pack.news.len() > before && c.pack.news[0].contains("are ticked"));
        // A group that is only partly on takes no new ones, and names them.
        let mut c = Choices::new(&["A", "B"], &["A"]);
        Choices::put(c.temp.path(), "C", "2021-01-01");
        let ticks = c.refresh();
        assert_eq!((ticks.new_on.len(), ticks.new_off), (0, 0));
        assert!(ticks.notes()[0].contains("Games - C"), "{ticks:?}");
    }

    /// A ticked group's own catalogue goes, and its name is now used by one
    /// the person left off.
    #[test]
    fn a_reused_group_name_turns_nothing_on_and_the_tick_waits() {
        let mut c = Choices::new(&["A", "B"], &[]);
        let key = c.pack.dats[0].selection_key();
        c.pack.dats[1].system = "Commodore C64 - Elsewhere".into();
        c.pack.set_group(&key, true);
        assert_eq!(c.now(), ("A".into(), "B".into()));
        c.remove("A");
        let ticks = c.refresh();
        assert_eq!(c.now(), ("".into(), "B".into()));
        assert!(ticks.notes()[0].contains("Games - A"), "{ticks:?}");
        c.refresh();
        assert_eq!(c.pack.waiting_ticks().len(), 1);
        Choices::put(c.temp.path(), "A", "2026-01-01");
        c.refresh();
        assert_eq!(c.now(), ("A".into(), "B".into()));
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
