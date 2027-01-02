//! Every catalogue in a folder or a ZIP, each as a list of its own.
//!
//! No-Intro's lists go through the No-Intro pack import, which keeps them
//! together. Every other list is named by its own header, kept in the managed
//! store (so an earlier revision stays there) and entered in the catalogue
//! list: a newer revision takes the place of the older one, with a way back.
//! What was chosen is only read, and nothing is written beside it.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::catalogue_overview::catalogue_date;
use super::catalogue_recognition::{CatalogueRecognition, recognise_catalogue, same_platform};
use super::catalogue_selection::{
    CatalogueInventoryInputs, CatalogueRef, list_installed_catalogues,
};
use super::consulted_lists::consulted_lists;
use super::limits::DatLimits;
use super::model::{DatEcosystem, DatSource};
use super::older_entries::{Names, OLDER_ENTRIES, OLDER_ORIGIN, OnlyThere};
use super::sources::{
    DatSourceEntry, DatSourceHealth, DatSourceKind, DatSourceRegistry, MAX_DISPLAY_NAME_BYTES,
    sniff_dat_format, validate_dat_source,
};
use crate::identity_source::managed_snapshot::{
    ManagedSourceDescriptor, ManagedSourceKind, ManagedSourceMetadata, ManagedSourceReference,
    ManagedSourceStore, ManagedSourceTrust, ValidationReport,
};
use crate::identity_source::no_intro::each_list;

/// How the origin of an imported list begins; where it was follows.
pub const IMPORT_ORIGIN: &str = "imported from ";
/// The folder of the managed store the lists are kept in.
pub const STORE_FOLDER: &str = "lists";
const MAX_LIST_BYTES: u64 = 256 * 1024 * 1024;
/// More than any header has.
const HEAD_BYTES: usize = 64 * 1024;

/// What an import did, by the lists' own names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub imported: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    /// With why each one is not used.
    pub not_supported: Vec<(String, String)>,
    /// With what is wrong with each one.
    pub invalid: Vec<(String, String)>,
    /// Lists that stay as they were, with why.
    pub kept: Vec<(String, String)>,
    /// Older revisions that stay beside a newer list, for what it lacks.
    pub older: Vec<(String, String)>,
}

/// One list to enter in the catalogue list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListToEnter {
    /// The entry whose file this newer revision takes over.
    pub replaces: Option<String>,
    pub name: String,
    pub path: PathBuf,
    pub origin: String,
    /// Off when the library has no game of its system.
    pub wanted: bool,
    /// What the check of the kept file found.
    pub health: DatSourceHealth,
    /// What it lacks of the revisions it replaces, each a list of its own.
    pub older: Vec<OlderList>,
    /// Entries of such lists that are not needed, or not like this, any more.
    pub older_gone: Vec<String>,
}

/// The entries of an older revision that the newer list no longer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderList {
    pub name: String,
    pub path: PathBuf,
    pub health: DatSourceHealth,
    /// It is cut from one the person switched off.
    pub off: bool,
}

/// What is left of older revisions beside the entry `id`.
fn beside(id: &str) -> String {
    format!("{OLDER_ORIGIN}{id}: ")
}

/// The origin of what the import `batch` left beside the entry `id`.
pub(crate) fn older_origin(id: &str, batch: &str) -> String {
    format!("{}{batch}", beside(id))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListsRead {
    pub lists: Vec<ListToEnter>,
    pub report: ImportReport,
    /// Lists left to the No-Intro pack import.
    pub no_intro: usize,
    /// The entries of the lists that stay as they are.
    pub there: Vec<String>,
}

/// Which of two revisions is newer, by the dates or version numbers in them.
/// `None` when they cannot be compared.
pub fn compare_revisions(one: &str, other: &str) -> Option<Ordering> {
    let (one, other) = (one.trim(), other.trim());
    if one == other {
        return Some(Ordering::Equal);
    }
    let dated = |text: &str| {
        let text = text.replace(['.', '/'], "-");
        catalogue_date(&text)?;
        Some(
            text.chars()
                .filter(char::is_ascii_digit)
                .collect::<String>(),
        )
    };
    if let (Some(one), Some(other)) = (dated(one), dated(other)) {
        // One may have only the day, the other the time as well.
        let length = one.len().min(other.len());
        return Some(one[..length].cmp(&other[..length]));
    }
    let numbers = |text: &str| {
        text.split('.')
            .map(|part| part.parse::<u32>().ok())
            .collect::<Option<Vec<_>>>()
    };
    let (one, other) = (numbers(one)?, numbers(other)?);
    (one.len() == other.len() && one.len() > 1).then(|| one.cmp(&other))
}

/// Why a list with this header is of no use; `None` when it lists games.
pub fn why_not_supported(name: &str, ecosystem: Option<DatEcosystem>) -> Option<String> {
    if ecosystem == Some(DatEcosystem::FBNeo) {
        return Some("EmuWiz keeps versions of this list itself: add its file alone".into());
    }
    match recognise_catalogue(Some(name), ecosystem) {
        CatalogueRecognition::NotGames { what } => Some(format!("no list of games: {what}")),
        _ => None,
    }
}

/// Which of these entries identification really asks, by its own rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Use {
    pub used: usize,
    /// They fit more than one system: the person chooses.
    pub waiting: Vec<(String, String)>,
    /// The others, with why.
    pub not_used: Vec<(String, String)>,
}

pub fn how_used(inputs: CatalogueInventoryInputs<'_>, ids: &BTreeSet<String>) -> Use {
    let all = consulted_lists(inputs);
    let asked: BTreeSet<&str> = all
        .systems
        .values()
        .flat_map(|lists| &lists.asked)
        .map(|list| &*list.name)
        .collect();
    let left_out: BTreeMap<&str, &str> = all
        .systems
        .values()
        .flat_map(|lists| &lists.left_out)
        .chain(&all.no_system)
        .map(|(why, name)| (&**name, why.words()))
        .collect();
    // Two lists of one name are told apart there by more than their name.
    let shown: BTreeMap<String, String> = list_installed_catalogues(inputs)
        .into_iter()
        .filter_map(|row| match row.reference {
            CatalogueRef::Local { source_id, .. } => Some((source_id, row.display_name)),
            CatalogueRef::ManagedCurrent { .. } => None,
        })
        .collect();
    let mut found = Use::default();
    for entry in ids.iter().filter_map(|id| inputs.local_registry.get(id)) {
        let name = &*entry.display_name;
        let listed = shown.get(&entry.id).map_or(name, |listed| listed);
        let header = entry.health.current_header();
        let recognised =
            header.map(|header| recognise_catalogue(header.name.as_deref(), header.ecosystem));
        let unset = entry.platform.is_none();
        let why = if !entry.enabled {
            "Off: your library has no games of its system yet, or you turned it off."
        } else if asked.contains(listed) {
            found.used += 1;
            continue;
        } else if let Some(
            open @ (CatalogueRecognition::Ambiguous { .. }
            | CatalogueRecognition::NeedsReview { .. }),
        ) = recognised.as_ref().filter(|_| unset)
        {
            found.waiting.push((name.to_string(), open.describe()));
            continue;
        } else if unset && matches!(recognised, Some(CatalogueRecognition::NotRecognised { .. })) {
            "No system known: EmuWiz has none of this name. Files can still be checked against it."
        } else {
            left_out.get(listed).copied().unwrap_or("Not checked yet.")
        };
        found.not_used.push((name.to_string(), why.to_string()));
    }
    found
}

/// Whether the library has games a list could be for. As for a No-Intro pack:
/// only a list known to be for a system the library lacks is left off.
fn wanted(name: &str, ecosystem: DatEcosystem, owned: &BTreeSet<String>) -> bool {
    let held = |platform: &str| {
        owned.iter().any(|id| {
            same_platform(
                platform,
                crate::canonical_platform_for_alias(id).unwrap_or(id),
            )
        })
    };
    let recognised = recognise_catalogue(Some(name), Some(ecosystem));
    owned.is_empty()
        || match &recognised {
            CatalogueRecognition::Ambiguous { platforms } => platforms.iter().any(|one| held(one)),
            other => other.platform().is_none_or(held),
        }
}

/// Whether the entry's own list has come back wanted since it was left off.
pub(crate) fn wanted_by_name(display_name: &str, owned: &BTreeSet<String>) -> bool {
    let of = [DatEcosystem::Redump, DatEcosystem::Tosec];
    let (ecosystem, name) = of
        .into_iter()
        .find_map(|one| Some((one, display_name.strip_prefix(&prefix(one))?)))
        .unwrap_or((DatEcosystem::GenericLogiqx, display_name));
    wanted(name, ecosystem, owned)
}

fn prefix(ecosystem: DatEcosystem) -> String {
    match ecosystem {
        DatEcosystem::GenericLogiqx | DatEcosystem::GenericClrMamePro => String::new(),
        known => format!("{}: ", known.label()),
    }
}

/// The header and the number of entries.
fn read(path: &Path) -> Result<DatSource, String> {
    let read = super::parsers::visit_dat_file_raw(path, DatLimits::default(), &mut |_| Ok(()))
        .map_err(|error| error.to_string())?;
    // Cut off between two games, it reads without an error.
    if read
        .warnings
        .iter()
        .any(|one| one.code == "document_truncated")
    {
        return Err("it ends in the middle".into());
    }
    Ok(read.source)
}

fn in_a_file(bytes: &[u8]) -> Result<tempfile::NamedTempFile, String> {
    let mut file = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    file.flush().map_err(|error| error.to_string())?;
    Ok(file)
}

/// Whether the header alone, without the entries, is No-Intro's.
fn is_no_intro(bytes: &[u8]) -> bool {
    const END: &[u8] = b"</header>";
    let head = &bytes[..bytes.len().min(HEAD_BYTES)];
    let Some(at) = head.windows(END.len()).position(|part| part == END) else {
        return false;
    };
    let mut alone = head[..at + END.len()].to_vec();
    alone.extend_from_slice(b"</datafile>");
    in_a_file(&alone)
        .and_then(|file| read(file.path()))
        .is_ok_and(|source| source.ecosystem == DatEcosystem::NoIntro)
}

/// The same list in the catalogue list, by the name inside it and who
/// publishes it. The libretro mirror's copies of Redump's lists do not say
/// that they are Redump's, but their entries do.
fn same_list<'a>(
    registry: &'a DatSourceRegistry,
    name: &str,
    ecosystem: DatEcosystem,
) -> Vec<&'a DatSourceEntry> {
    let same = |entry: &&DatSourceEntry| {
        if entry.kind != DatSourceKind::File {
            return false;
        }
        let origin = entry.origin.as_deref().unwrap_or_default();
        if origin.starts_with(OLDER_ORIGIN) {
            return false;
        }
        // A list just entered has not been checked: its name is all there is.
        // One that took a mirror's place keeps that entry's own name.
        if origin.starts_with(IMPORT_ORIGIN)
            && entry
                .display_name
                .strip_prefix(&prefix(ecosystem))
                .unwrap_or(&entry.display_name)
                == name
        {
            return true;
        }
        let health = &entry.health;
        let mirrored = ecosystem == DatEcosystem::Redump
            && origin.starts_with("Redump, from libretro-database");
        health.current_header().is_some_and(|header| {
            header.name.as_deref().map(str::trim) == Some(name)
                && (mirrored || header.ecosystem == Some(ecosystem))
        })
    };
    registry.entries().iter().filter(same).collect()
}

fn store(root: &Path, ecosystem: DatEcosystem, name: &str) -> crate::Result<ManagedSourceStore> {
    let mut digest = Sha256::new();
    digest.update(ecosystem.label().as_bytes());
    digest.update([0]);
    digest.update(name.as_bytes());
    let id: String = digest
        .finalize()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ManagedSourceStore::new(
        root.to_path_buf(),
        ManagedSourceDescriptor {
            provider_id: format!("list-{id}"),
            display_name: "A catalogue the person added".into(),
            source_kind: ManagedSourceKind::Local,
            source: ManagedSourceReference::LocalPath("/emuwiz/added-catalogue".into()),
            expected_media_type: "application/octet-stream".into(),
            maximum_size_bytes: MAX_LIST_BYTES,
            attribution_url: None,
            parser_schema_version: "added-catalogue-v1".into(),
            trust: ManagedSourceTrust::UserProvided,
        },
    )
}

/// Keeps the list in the managed store and returns where.
fn keep(root: &Path, found: &Found) -> crate::Result<PathBuf> {
    let store = store(root, found.ecosystem, &found.name)?;
    let bytes = std::fs::read(found.file.path())?;
    let staged = store.stage_bytes(
        &bytes,
        ManagedSourceMetadata {
            provider_version: found.version.clone(),
            ..ManagedSourceMetadata::default()
        },
    )?;
    let kept = store.validate_candidate(
        staged,
        ValidationReport {
            valid: true,
            summary: format!("{} entries", found.entries),
            record_count: Some(found.entries as u64),
            warnings: Vec::new(),
        },
    )?;
    let active = store.active_snapshot()?.map(|snapshot| snapshot.sha256);
    store.activate_snapshot(&kept, active.as_deref())?;
    Ok(store.object_path(&kept.snapshot.sha256))
}

/// One list that was found, waiting in a file of its own.
struct Found {
    member: String,
    name: String,
    ecosystem: DatEcosystem,
    version: Option<String>,
    entries: usize,
    sha256: String,
    file: tempfile::NamedTempFile,
}

/// Reads every catalogue in `source`, a folder or a ZIP, compares each with
/// `registry` and keeps the new ones below `root`. Waits for the files: for a
/// worker, not the window's thread. [`enter`] puts them in the list.
pub fn read_lists(
    source: &Path,
    root: &Path,
    registry: &DatSourceRegistry,
    owned: &BTreeSet<String>,
) -> Result<ListsRead, String> {
    let mut done = ListsRead::default();
    let mut found: BTreeMap<(&'static str, String), Found> = BTreeMap::new();
    each_list(source, &mut |member, bytes| {
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(why) => {
                done.report.invalid.push((member, why));
                return Ok(());
            }
        };
        let is_dat = member.to_ascii_lowercase().ends_with(".dat");
        if is_dat && is_no_intro(&bytes) {
            done.no_intro += 1;
            return Ok(());
        }
        let file = match in_a_file(&bytes) {
            Ok(file) => file,
            Err(why) => {
                done.report.invalid.push((member, why));
                return Ok(());
            }
        };
        if sniff_dat_format(file.path()).is_none() {
            // Any other .xml is none of our business.
            if is_dat {
                let why = "it is no catalogue".to_string();
                done.report.invalid.push((member, why));
            }
            return Ok(());
        }
        let source = match read(file.path()) {
            Ok(source) => source,
            Err(why) => {
                done.report.invalid.push((member, why));
                return Ok(());
            }
        };
        if is_dat && source.ecosystem == DatEcosystem::NoIntro {
            done.no_intro += 1;
            return Ok(());
        }
        let name = source.name.as_deref().unwrap_or_default().trim();
        if name.is_empty() {
            let why = "it does not say what it is for".to_string();
            done.report.not_supported.push((member, why));
            return Ok(());
        }
        if let Some(why) = why_not_supported(name, Some(source.ecosystem)) {
            done.report.not_supported.push((name.to_string(), why));
            return Ok(());
        }
        if source.entry_count == 0 {
            let why = "it lists no games".to_string();
            done.report.invalid.push((name.to_string(), why));
            return Ok(());
        }
        let one = Found {
            member,
            name: name.to_string(),
            ecosystem: source.ecosystem,
            version: source.version.clone(),
            entries: source.entry_count,
            sha256: crate::identity_source::managed_snapshot::sha256_bytes(&bytes),
            file,
        };
        // The same list twice in what was chosen: the newer one counts.
        let key = (one.ecosystem.label(), one.name.clone());
        let older = match found.get(&key) {
            Some(there) if newer(&one, there.version.as_deref()) != Some(Ordering::Greater) => one,
            _ => match found.insert(key, one) {
                Some(older) => older,
                None => return Ok(()),
            },
        };
        let why = "it is in there twice; the newer one, or else the first, was taken".to_string();
        done.report.kept.push((older.name, why));
        Ok(())
    })
    .map_err(|error| error.to_string())?;
    for one in found.into_values() {
        enter_or_leave(one, source, root, registry, owned, &mut done);
    }
    for at in 0..done.lists.len() {
        if let Err(why) = keep_what_it_lacks(at, root, registry, &mut done) {
            // Then the older one stays as it is, whole.
            let list = &mut done.lists[at];
            list.path = PathBuf::new();
            done.there.extend(list.replaces.take());
            let name = list.name.clone();
            done.report
                .updated
                .retain(|updated| !name.ends_with(updated.as_str()));
            let why = format!("yours stays, because the two could not be compared: {why}");
            done.report.kept.push((name, why));
        }
    }
    done.lists.retain(|list| !list.path.as_os_str().is_empty());
    Ok(done)
}

/// The system a list has games for, by its header.
fn games_of(health: &DatSourceHealth) -> Option<&'static str> {
    let header = health.current_header()?;
    match recognise_catalogue(header.name.as_deref(), header.ecosystem) {
        CatalogueRecognition::Games { platform } => Some(platform),
        _ => None,
    }
}

/// Keeps, for the newer list at `at`, the entries of the revisions in use that
/// no list of its system has any more: a game verified by one of them stays
/// verified, by that revision's name and date.
fn keep_what_it_lacks(
    at: usize,
    root: &Path,
    registry: &DatSourceRegistry,
    done: &mut ListsRead,
) -> Result<(), String> {
    let list = &done.lists[at];
    let Some(mine) = list.replaces.as_ref().and_then(|id| registry.get(id)) else {
        return Ok(());
    };
    // One that cannot be read verifies nothing.
    if read(&mine.path).is_err() {
        return Ok(());
    }
    let left = beside(&mine.id);
    let is_left = |entry: &&DatSourceEntry| {
        let origin = entry.origin.as_deref().unwrap_or_default();
        origin.starts_with(&left)
    };
    let mut names = Names::default();
    names.add(&list.path)?;
    let mut older = vec![(mine, OnlyThere::of(&mine.path, &mut names)?)];
    for entry in registry.entries().iter().filter(is_left) {
        if let Ok(only) = OnlyThere::of(&entry.path, &mut names) {
            older.push((entry, only));
        }
    }
    if older.iter().any(|(_, only)| only.any())
        && let Some(system) = games_of(&list.health)
    {
        let replaced: BTreeSet<_> = done
            .lists
            .iter()
            .filter_map(|l| l.replaces.as_ref())
            .collect();
        let others = registry
            .entries()
            .iter()
            .filter(|entry| entry.enabled && !replaced.contains(&entry.id) && !is_left(entry))
            .map(|entry| (&entry.health, &entry.path))
            .chain(done.lists.iter().map(|one| (&one.health, &one.path)));
        let mut there = Names::default();
        for (health, path) in others {
            if games_of(health) == Some(system) {
                // One that cannot be read has nothing to offer.
                let _ = there.add(path);
            }
        }
        for (_, only) in &mut older {
            only.leave(&there);
        }
    }

    let (mut kept, mut gone, mut told) = (Vec::new(), Vec::new(), Vec::new());
    for (entry, only) in older {
        let is_mine = entry.id == mine.id;
        if !is_mine {
            if only.all() && only.any() {
                continue;
            }
            gone.push(entry.id.clone());
        }
        if !only.any() {
            continue;
        }
        let bytes = std::fs::read(&entry.path).map_err(|error| error.to_string())?;
        let bytes = only.cut(bytes);
        let file = in_a_file(&bytes)?;
        let header = read(file.path())?;
        let name = header.name.clone().unwrap_or_default().trim().to_string();
        let version = header.version.clone().unwrap_or_else(|| "no date".into());
        let found = Found {
            member: String::new(),
            name: format!("{OLDER_ENTRIES}{name} {version}"),
            ecosystem: header.ecosystem,
            version: header.version.clone(),
            entries: header.entry_count,
            sha256: crate::identity_source::managed_snapshot::sha256_bytes(&bytes),
            file,
        };
        let path = keep(root, &found).map_err(|error| error.to_string())?;
        let end = format!(" (older revision, {version})");
        let room = MAX_DISPLAY_NAME_BYTES.saturating_sub(end.len());
        let mut front = list.name.clone();
        while front.len() > room {
            front.pop();
        }
        let shown = front + &end;
        let off = !entry.enabled;
        let entry = DatSourceEntry::new(
            "older".into(),
            shown.clone(),
            path.clone(),
            DatSourceKind::File,
        );
        let (checked, _) = validate_dat_source(&entry, DatLimits::default());
        told.push((
            name,
            format!(
                "{version}, kept for {} entries the newer list no longer has",
                header.entry_count
            ),
        ));
        kept.push(OlderList {
            name: shown,
            health: checked.to_health(&path, DatSourceKind::File),
            path,
            off,
        });
    }
    let list = &mut done.lists[at];
    list.older = kept;
    list.older_gone = gone;
    done.report.older.extend(told);
    Ok(())
}

fn newer(one: &Found, than: Option<&str>) -> Option<Ordering> {
    compare_revisions(one.version.as_deref()?, than?)
}

/// What a list names: every file by its strongest checksum and size.
pub(crate) fn contents(path: &Path) -> Result<BTreeSet<[u8; 32]>, String> {
    let mut all = BTreeSet::new();
    super::parsers::visit_dat_file_raw(path, DatLimits::default(), &mut |game| {
        for rom in &game.roms {
            let sum = rom.strongest_checksum().map(|sum| sum.value);
            let mut digest = Sha256::new();
            digest.update(sum.as_deref().unwrap_or(&rom.name));
            digest.update(rom.size_bytes.unwrap_or_default().to_le_bytes());
            digest.update(&game.name);
            all.insert(digest.finalize().into());
        }
        for disk in &game.disks {
            let mut digest = Sha256::new();
            digest.update(format!("{}\n{disk:?}", game.name));
            all.insert(digest.finalize().into());
        }
        Ok(())
    })
    .map_err(|error| error.to_string())?;
    Ok(all)
}

fn enter_or_leave(
    one: Found,
    source: &Path,
    root: &Path,
    registry: &DatSourceRegistry,
    owned: &BTreeSet<String>,
    done: &mut ListsRead,
) {
    use crate::identity_source::managed_snapshot::sha256_file;
    let report = &mut done.report;
    let mut replaces = None;
    for there in same_list(registry, &one.name, one.ecosystem) {
        let Ok(header) = read(&there.path) else {
            // Gone or damaged, it is of no use. A drive that is away, or a
            // file that cannot be opened just now, proves neither.
            let whole = std::fs::File::open(&there.path)
                .and_then(|mut file| std::io::copy(&mut file, &mut std::io::sink()));
            let of_no_use = match whole {
                Ok(_) => true,
                Err(error) => {
                    error.kind() == std::io::ErrorKind::NotFound
                        && there.path.parent().is_some_and(Path::is_dir)
                }
            };
            if of_no_use {
                replaces = Some(there);
                continue;
            }
            let why = "yours cannot be read just now, so the two could not be compared";
            report.kept.push((one.name, why.to_string()));
            done.there.push(there.id.clone());
            return;
        };
        if sha256_file(&there.path).is_ok_and(|sha| sha == one.sha256) {
            report.unchanged.push(one.name);
            done.there.push(there.id.clone());
            return;
        }
        let why = match newer(&one, header.version.as_deref()) {
            Some(Ordering::Greater) => {
                replaces = Some(there);
                continue;
            }
            Some(Ordering::Less) => "yours is newer",
            // The date does not say which one is newer. What they list does,
            // when one of them has everything the other has.
            Some(Ordering::Equal) | None => {
                match (contents(one.file.path()), contents(&there.path)) {
                    (Ok(new), Ok(mine)) if new.is_subset(&mine) => {
                        report.unchanged.push(one.name);
                        done.there.push(there.id.clone());
                        return;
                    }
                    (Ok(new), Ok(mine)) if mine.is_subset(&new) => {
                        replaces = Some(there);
                        continue;
                    }
                    _ => "it cannot be said which one is newer, so yours stays",
                }
            }
        };
        report.kept.push((one.name, why.to_string()));
        done.there.push(there.id.clone());
        return;
    }
    // A TOSEC release is replaced as a whole; a newer list stands beside it.
    let replaces = replaces
        .filter(|there| there.is_user_local())
        .map(|there| there.id.clone());
    let path = match keep(root, &one) {
        Ok(path) => path,
        Err(error) => {
            let why = format!("it could not be saved: {error}");
            report.invalid.push((one.name, why));
            return;
        }
    };
    let from = source.file_name().unwrap_or_default().to_string_lossy();
    let name = format!("{}{}", prefix(one.ecosystem), one.name);
    let entry = DatSourceEntry::new(
        "new".into(),
        name.clone(),
        path.clone(),
        DatSourceKind::File,
    );
    let (checked, _) = validate_dat_source(&entry, DatLimits::default());
    done.lists.push(ListToEnter {
        name,
        health: checked.to_health(&path, DatSourceKind::File),
        path,
        origin: format!("{IMPORT_ORIGIN}{from}: {}", one.member),
        wanted: wanted(&one.name, one.ecosystem, owned),
        replaces: replaces.clone(),
        older: Vec::new(),
        older_gone: Vec::new(),
    });
    match replaces {
        Some(_) => report.updated.push(one.name),
        None => report.imported.push(one.name),
    }
}

/// The entries an import made or renewed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entered {
    pub ids: Vec<String>,
    /// New ones that are left off: the library does not have their system.
    pub left_off: Vec<String>,
}

/// Enters the lists that were read, checked and with the system that is
/// certain, so that one save makes them ready. An entry that gets a newer file
/// keeps its system, its place and whether it is on; what it was is recorded
/// under `batch`.
pub fn enter(
    registry: &mut DatSourceRegistry,
    lists: &[ListToEnter],
    batch: &str,
    unix_seconds: u64,
    source: &Path,
) -> Result<Entered, String> {
    let replaced: Vec<_> = lists
        .iter()
        .filter_map(|list| Some((list.replaces.clone()?, list.path.clone(), &*list.origin)))
        .collect();
    let before: BTreeMap<String, DatSourceEntry> = replaced
        .iter()
        .filter_map(|(id, ..)| Some((id.clone(), registry.get(id)?.clone())))
        .collect();
    registry.replace_recorded(&replaced, batch, unix_seconds, source);
    let mut entered = Entered::default();
    for list in lists {
        if let Some(id) = &list.replaces {
            if let Some(entry) = registry.get_mut(id) {
                entry.set_health(list.health.clone());
                entered.ids.push(id.clone());
            }
            registry.take_with_replacement(&list.older_gone, batch, unix_seconds, source);
            for older in &list.older {
                // On or off, and for the same system, as the list it is from.
                let Some(was) = before.get(id).cloned() else {
                    continue;
                };
                let mut entry = DatSourceEntry {
                    id: registry.suggest_id(Path::new(&format!("{}.dat", older.name))),
                    display_name: older.name.clone(),
                    path: older.path.clone(),
                    origin: Some(older_origin(id, batch)),
                    ..was
                };
                entry.enabled &= !older.off;
                entry.set_health(older.health.clone());
                registry.add(entry).map_err(|error| error.to_string())?;
            }
            continue;
        }
        let id = registry.suggest_id(Path::new(&format!("{}.dat", list.name)));
        let mut entry = DatSourceEntry {
            origin: Some(list.origin.clone()),
            ..DatSourceEntry::new(
                id.clone(),
                list.name.clone(),
                list.path.clone(),
                DatSourceKind::File,
            )
        };
        entry.enabled = list.wanted;
        entry.set_health(list.health.clone());
        registry.add(entry).map_err(|error| error.to_string())?;
        if !list.wanted {
            entered.left_off.push(id.clone());
        }
        entered.ids.push(id);
    }
    super::sources::recognition::set_certain_systems(registry, &entered.ids, batch);
    Ok(entered)
}

/// Switches off the entries that stand for the whole folder `source`: its
/// lists are entries of their own now, and a folder is never used as one.
pub fn folder_taken_in(registry: &mut DatSourceRegistry, source: &Path) -> usize {
    let ids: Vec<String> = registry
        .entries()
        .iter()
        .filter(|entry| entry.kind == DatSourceKind::Folder && entry.enabled)
        .filter(|entry| entry.path == source)
        .map(|entry| entry.id.clone())
        .collect();
    for id in &ids {
        if let Some(entry) = registry.get_mut(id) {
            entry.enabled = false;
        }
    }
    ids.len()
}

/// Whether the person's own copy of the list at `path`, one of the mirror's,
/// is in `registry` and not older.
pub(crate) fn has_it_as_new(registry: &DatSourceRegistry, path: &Path) -> bool {
    let Ok(mirrored) = read(path) else {
        return false;
    };
    let name = mirrored.name.as_deref().unwrap_or_default().trim();
    same_list(registry, name, DatEcosystem::Redump)
        .into_iter()
        .filter(|entry| {
            let origin = entry.origin.as_deref().unwrap_or_default();
            origin.starts_with(IMPORT_ORIGIN)
        })
        .filter_map(|entry| read(&entry.path).ok())
        .any(|mine| {
            let newer = mirrored
                .version
                .as_deref()
                .zip(mine.version.as_deref())
                .and_then(|(mirrored, mine)| compare_revisions(mirrored, mine));
            newer != Some(Ordering::Greater)
        })
}

#[cfg(test)]
mod tests;
