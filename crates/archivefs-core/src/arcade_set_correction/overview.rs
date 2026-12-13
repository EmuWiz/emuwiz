//! Which of the collection's arcade games can be played, for all of them at
//! once, without running MAME on each.
//!
//! The installed MAME's own `-listxml` says what every game needs; the file
//! index says what the folders hold. A loose file's content is known where the
//! library's arcade check already read it; beyond that only a few files are
//! read, those that may be a missing one under another name.
//! So this is a forecast. MAME decides for each game when it is opened.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::ArcadeSetCondition as Condition;
use super::alike::{self, Budget};
use super::rom_index::{self, Held};
use crate::dat::arcade_member_hashes::MemberHashCache;
use crate::dat::limits::{ABSOLUTE_MAX_FILE_SIZE, DatLimits};
use crate::dat::model::DatGameEntry;

/// MAME writes its whole catalogue in well under this.
const LISTING_TIME: Duration = Duration::from_secs(600);

/// What the files of a set amount to, from names, sizes and checksums.
#[derive(
    Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SetFiles {
    Complete,
    /// Older names; every file is in the set or the sets it belongs with.
    Repairable,
    /// Files of it are only in other sets of the collection.
    Recoverable,
    BiosOrDeviceMissing,
    ParentMissing,
    DiskMissing,
    RomsMissing,
    WrongVersion,
    /// Files under other names that were never read.
    Unread,
    /// This MAME has no such game.
    OtherMame,
}

impl SetFiles {
    pub const ALL: [Self; 10] = [
        Self::Complete,
        Self::Repairable,
        Self::Recoverable,
        Self::BiosOrDeviceMissing,
        Self::ParentMissing,
        Self::DiskMissing,
        Self::RomsMissing,
        Self::WrongVersion,
        Self::Unread,
        Self::OtherMame,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Complete => "Complete set",
            Self::Repairable => "Should be repairable",
            Self::Recoverable => "Recoverable from your other sets",
            Self::BiosOrDeviceMissing => "Missing BIOS or device files",
            Self::ParentMissing => "Missing parent set files",
            Self::DiskMissing => "Missing disk image (CHD)",
            Self::RomsMissing => "Missing ROMs",
            Self::WrongVersion => "Wrong version of a file",
            Self::Unread => "Files not read yet",
            Self::OtherMame => "Needs a different MAME",
        }
    }

    /// Every file is there, as far as can be told without MAME.
    pub fn all_there(self) -> bool {
        matches!(self, Self::Complete | Self::Repairable | Self::Recoverable)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OverviewRow {
    pub set: String,
    pub title: String,
    pub path: PathBuf,
    /// Every folder and ZIP an answer of MAME rests on, as it was when this
    /// was judged: the set's, its parent's, BIOS and devices', and those that
    /// lend it files.
    rests_on: String,
    pub files: SetFiles,
    /// Names of files that are missing, for the states that miss some.
    pub missing: Vec<String>,
    /// MAME itself calls the game's emulation preliminary: complete files do
    /// not make it a working game.
    pub preliminary: bool,
    /// What MAME answered when it was asked about this very set, and its
    /// reason when that was no.
    pub verified: Option<(Condition, String)>,
}

impl OverviewRow {
    /// A row with nothing known about it yet.
    pub fn named(set: &str, title: &str) -> Self {
        Self {
            set: set.to_string(),
            title: title.to_string(),
            path: PathBuf::new(),
            rests_on: String::new(),
            files: SetFiles::Unread,
            missing: Vec::new(),
            preliminary: false,
            verified: None,
        }
    }

    /// MAME said it can be started.
    pub fn verified_playable(&self) -> bool {
        self.verified
            .as_ref()
            .is_some_and(|(condition, _)| condition.playable())
    }

    /// Started by MAME or expected to be, and a working game by its word.
    pub fn ready(&self) -> bool {
        !self.preliminary
            && match &self.verified {
                Some((condition, _)) => condition.playable(),
                None => self.files == SetFiles::Complete,
            }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Overview {
    /// The MAME release this is about.
    pub mame: String,
    pub rows: Vec<OverviewRow>,
    /// Missing files that alone keep working games from starting, the one
    /// that holds back most games first.
    #[serde(default)]
    pub wanted: Vec<WantedFile>,
    /// Folders left alone because they are on network or mounted storage.
    #[serde(default)]
    pub not_searched: Vec<PathBuf>,
}

/// One missing file and the sets that lack nothing else. Games whose emulation
/// MAME calls unfinished are left out: the file would not make them work.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WantedFile {
    pub name: String,
    pub size: u64,
    pub crc32: String,
    pub sets: Vec<String>,
}

impl Overview {
    /// Keeps MAME's answers of an earlier list for the sets that are as they
    /// were then.
    pub fn keep_answers_of(&mut self, earlier: &Overview) {
        if self.mame != earlier.mame {
            return;
        }
        let answers: HashMap<&Path, &OverviewRow> = earlier
            .rows
            .iter()
            .filter(|row| row.verified.is_some())
            .map(|row| (row.path.as_path(), row))
            .collect();
        for row in &mut self.rows {
            if let Some(then) = answers.get(row.path.as_path())
                && (&then.rests_on, then.files, &then.missing)
                    == (&row.rests_on, row.files, &row.missing)
            {
                row.verified = then.verified.clone();
            }
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Rom {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) crc32: String,
    merged: bool,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Machine {
    title: String,
    clone_of: Option<String>,
    rom_of: Option<String>,
    pub(super) devices: Vec<String>,
    pub(super) roms: Vec<Rom>,
    disks: Vec<String>,
    bios: bool,
    game: bool,
    preliminary: bool,
}

impl Machine {
    pub(super) fn of(game: DatGameEntry) -> (String, Self) {
        let first_bios = game
            .bios_sets
            .iter()
            .find(|set| set.default.as_deref() == Some("yes"))
            .or_else(|| game.bios_sets.first())
            .and_then(|set| set.name.clone());
        let yes = |value: &Option<String>| value.as_deref() == Some("yes");
        let field = |name: &str| game.original_metadata.fields.get(name).cloned();
        let machine = Self {
            title: game
                .description
                .clone()
                .unwrap_or_else(|| game.name.clone()),
            clone_of: game.clone_of.clone(),
            rom_of: game.rom_of.clone(),
            devices: game
                .device_refs
                .iter()
                .filter_map(|device| device.name.clone())
                .collect(),
            bios: yes(&game.is_bios),
            game: !yes(&game.is_bios)
                && !yes(&game.is_device)
                && game.runnable.as_deref() != Some("no"),
            preliminary: field("driver.status").as_deref() == Some("preliminary"),
            roms: game
                .roms
                .iter()
                .filter(|rom| !yes(&rom.optional) && (rom.bios.is_none() || rom.bios == first_bios))
                .filter_map(|rom| {
                    Some(Rom {
                        name: rom.name.clone(),
                        size: rom.size_bytes?,
                        crc32: rom.crc32.as_ref()?.to_ascii_lowercase(),
                        merged: rom.merge.is_some(),
                    })
                })
                .collect(),
            disks: game
                .disks
                .iter()
                .filter(|disk| !yes(&disk.optional) && disk.sha1.is_some())
                .filter_map(|disk| disk.name.clone())
                .collect(),
        };
        (game.name, machine)
    }
}

/// What to look at and where results are kept.
pub struct OverviewRequest<'a> {
    pub executable: &'a Path,
    /// The folder [`super::play_folder`] gives.
    pub folder: &'a Path,
    pub library: Option<&'a Path>,
    /// Folders holding arcade sets, then the extra folders.
    pub collections: &'a [PathBuf],
    pub extra_rompaths: &'a [PathBuf],
    pub cancel: &'a AtomicBool,
}

/// Judges every set in the collections. Slow: never on the GUI thread.
pub fn overview(
    request: &OverviewRequest<'_>,
    progress: &mut dyn FnMut(&str),
) -> Result<Overview, String> {
    let mut roots = request.collections.to_vec();
    roots.extend(request.extra_rompaths.iter().cloned());
    progress("Listing your arcade folders");
    let storage = crate::repair::duplicate_storage::StorageMap::load();
    let mut tell = |done: usize, sets: usize| {
        progress(&format!(
            "Listing your arcade folders: {done} of {sets} sets"
        ));
    };
    let (folder, look) = (request.folder, rom_index::Look::Again);
    if !rom_index::refresh_on(&storage, folder, &roots, request.cancel, look, &mut tell) {
        return Err(stopped(request).unwrap_or("Your arcade folders could not be listed.".into()));
    }
    progress("Reading what your MAME needs for each game");
    let (mame, machines) = machines(request)?;
    if let Some(stopped) = stopped(request) {
        return Err(stopped);
    }
    progress("Comparing");
    let mut held = rom_index::held(request.folder, &roots);
    if let Some(library) = request.library {
        let known = MemberHashCache::open_beside(library).known_crc32();
        for (container, (_, files)) in &mut held {
            for file in files.iter_mut().filter(|file| file.crc32.is_none()) {
                file.crc32 = known.get(&container.join(&file.name)).cloned();
            }
        }
    }
    let (mut rows, mut wanted, mut gaps) = judge(&machines, &held, request.collections);
    // A file that was read may turn out not to be the one it stood for, and
    // leave another gap: so a few rounds.
    let mut budget = Budget::default();
    let place = (request.library, request.cancel);
    for _ in 0..3 {
        if !alike::read(&gaps, &machines, &mut held, &mut budget, place, progress) {
            break;
        }
        (rows, wanted, gaps) = judge(&machines, &held, request.collections);
    }
    if let Some(stopped) = stopped(request) {
        return Err(stopped);
    }
    Ok(Overview {
        mame,
        rows,
        wanted,
        not_searched: rom_index::not_searched(&rom_index::file(request.folder)),
    })
}

fn stopped(request: &OverviewRequest<'_>) -> Option<String> {
    request
        .cancel
        .load(Ordering::Relaxed)
        .then(|| "Stopped.".to_string())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct KeptNeeds {
    program: PathBuf,
    version: String,
    mame: String,
    machines: HashMap<String, Machine>,
}

/// What each game needs. MAME is asked once per version; `-version` costs
/// next to nothing and also sees a new MAME behind a launcher script.
fn machines(request: &OverviewRequest<'_>) -> Result<(String, HashMap<String, Machine>), String> {
    let version = crate::arcade_mame_routing::mame_query(
        request.executable,
        &["-noreadconfig".into(), "-version".into()],
        Duration::from_secs(20),
        request.cancel,
    )
    .map(|text| text.trim().to_string())
    .filter(|text| !text.is_empty());
    let file = request.folder.join("mame-needs.json");
    if let Some(kept) = std::fs::File::open(&file)
        .ok()
        .and_then(|file| {
            serde_json::from_reader::<_, KeptNeeds>(std::io::BufReader::new(file)).ok()
        })
        .filter(|kept| {
            kept.program == request.executable && Some(&kept.version) == version.as_ref()
        })
    {
        return Ok((kept.mame, kept.machines));
    }
    let (mame, machines) = listed(request)?;
    let Some(version) = version else {
        return Ok((mame, machines));
    };
    let kept = KeptNeeds {
        program: request.executable.to_path_buf(),
        version,
        mame,
        machines,
    };
    // A cache: when it cannot be written MAME is asked again next time.
    if let Ok(new) = tempfile::NamedTempFile::new_in(request.folder)
        && serde_json::to_writer(std::io::BufWriter::new(&new), &kept).is_ok()
    {
        let _ = new.persist(&file);
    }
    Ok((kept.mame, kept.machines))
}

/// Runs `-listxml` into a private file and reads it one game at a time.
fn listed(request: &OverviewRequest<'_>) -> Result<(String, HashMap<String, Machine>), String> {
    let failed = |what: &str| format!("Your MAME could not be asked what its games need: {what}");
    let file =
        tempfile::NamedTempFile::new_in(request.folder).map_err(|e| failed(&e.to_string()))?;
    let out = file.reopen().map_err(|e| failed(&e.to_string()))?;
    let mut child = Command::new(request.executable)
        .args(["-noreadconfig", "-nowriteconfig", "-listxml"])
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(&e.to_string()))?;
    let deadline = Instant::now() + LISTING_TIME;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(failed("it gave no list")),
            Ok(None) => {}
            Err(error) => return Err(failed(&error.to_string())),
        }
        let late = Instant::now() >= deadline;
        if late || request.cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(stopped(request).unwrap_or_else(|| failed("it took too long")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut machines = HashMap::new();
    let limits = DatLimits {
        max_file_size: ABSOLUTE_MAX_FILE_SIZE,
        ..DatLimits::default()
    };
    let summary = crate::dat::parsers::visit_dat_file_raw(file.path(), limits, &mut |game| {
        let (name, machine) = Machine::of(game);
        machines.insert(name, machine);
        Ok(())
    })
    .map_err(|error| failed(&error.to_string()))?;
    let version = summary
        .source
        .version
        .as_deref()
        .and_then(|build| build.split_whitespace().next())
        .unwrap_or("")
        .to_string();
    Ok((version, machines))
}

pub(super) fn set_name(container: &Path) -> Option<&str> {
    let name = container.file_name()?.to_str()?;
    Some(match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".zip") => {
            &name[..at]
        }
        _ => name,
    })
}

/// The pure decision, from what MAME needs and what the folders hold; and
/// every file found nowhere, as far as the files were read.
pub(super) fn judge<'m>(
    machines: &'m HashMap<String, Machine>,
    held: &HashMap<PathBuf, (String, Vec<Held>)>,
    collections: &[PathBuf],
) -> (Vec<OverviewRow>, Vec<WantedFile>, Vec<&'m Rom>) {
    let mut sets: HashMap<&str, Vec<&Held>> = HashMap::new();
    let mut homes: HashMap<&str, Vec<Home<'_>>> = HashMap::new();
    let mut content: Content<'_> = HashMap::new();
    let mut games: BTreeMap<&str, &Path> = BTreeMap::new();
    for (container, (stamp, files)) in held {
        let Some(name) = set_name(container) else {
            continue;
        };
        sets.entry(name).or_default().extend(files);
        homes
            .entry(name)
            .or_default()
            .push((container.as_path(), stamp.as_str()));
        for file in files {
            if let Some(crc32) = file.crc32.as_deref() {
                let lenders = content.entry((file.size, crc32)).or_default();
                lenders.push((container.as_path(), stamp.as_str()));
            }
        }
        let in_collection = container
            .parent()
            .is_some_and(|parent| collections.iter().any(|root| root == parent));
        if in_collection && !files.is_empty() {
            // A set may be there as a folder and as a ZIP: one row.
            let own = container.as_path();
            games
                .entry(name)
                .and_modify(|kept| *kept = (*kept).min(own))
                .or_insert(own);
        }
    }
    let mut wanted: BTreeMap<(u64, &str), WantedFile> = BTreeMap::new();
    let mut gaps: BTreeMap<(u64, &str, &str), &Rom> = BTreeMap::new();
    let rows = games
        .into_iter()
        .filter_map(|(set, path)| {
            let machine = machines.get(set);
            if machine.is_some_and(|machine| !machine.game) {
                return None;
            }
            let (files, missing) = machine
                .map(|machine| {
                    let (files, missing, lacking, only) =
                        one(set, machine, machines, &sets, &content);
                    for &rom in &lacking {
                        gaps.insert((rom.size, rom.crc32.as_str(), rom.name.as_str()), rom);
                    }
                    let only_gap = lacking.first().copied().filter(|_| only);
                    if let (Some(rom), false) = (only_gap, machine.preliminary) {
                        wanted
                            .entry((rom.size, rom.crc32.as_str()))
                            .or_insert_with(|| WantedFile {
                                name: rom.name.clone(),
                                size: rom.size,
                                crc32: rom.crc32.clone(),
                                sets: Vec::new(),
                            })
                            .sets
                            .push(set.to_string());
                    }
                    (files, missing)
                })
                .unwrap_or((SetFiles::OtherMame, Vec::new()));
            let rests_on = rests_on(set, files, machines, &homes, &content);
            Some(OverviewRow {
                path: path.to_path_buf(),
                rests_on,
                files,
                missing,
                preliminary: machine.is_some_and(|machine| machine.preliminary),
                ..OverviewRow::named(set, machine.map_or(set, |machine| &machine.title))
            })
        })
        .collect();
    let mut wanted: Vec<_> = wanted.into_values().collect();
    wanted.sort_by_key(|file| std::cmp::Reverse(file.sets.len()));
    (rows, wanted, gaps.into_values().collect())
}

/// The sets MAME looks in: the set, its parent, what they take ROMs from.
fn chain<'a>(set: &'a str, machines: &'a HashMap<String, Machine>) -> Vec<&'a str> {
    let mut names = vec![set];
    let mut at = 0;
    while let Some(name) = names.get(at).copied() {
        at += 1;
        let Some(machine) = machines.get(name) else {
            continue;
        };
        for next in machine.clone_of.iter().chain(&machine.rom_of) {
            if !names.contains(&next.as_str()) && names.len() < 8 {
                names.push(next);
            }
        }
    }
    names
}

/// A folder or ZIP and how it looked.
type Home<'a> = (&'a Path, &'a str);
/// Where each file that was read is, by size and CRC32.
type Content<'a> = HashMap<(u64, &'a str), Vec<Home<'a>>>;

/// What MAME's answer about this set depends on, as one checksum.
fn rests_on(
    set: &str,
    files: SetFiles,
    machines: &HashMap<String, Machine>,
    homes: &HashMap<&str, Vec<Home<'_>>>,
    content: &Content<'_>,
) -> String {
    use sha2::{Digest as _, Sha256};
    let machine = machines.get(set);
    let devices = || machine.iter().flat_map(|machine| &machine.devices);
    let mut places: std::collections::BTreeSet<Home<'_>> = chain(set, machines)
        .into_iter()
        .chain(devices().map(String::as_str))
        .filter_map(|name| homes.get(name))
        .flatten()
        .copied()
        .collect();
    if files == SetFiles::Recoverable {
        let needs = devices().filter_map(|device| machines.get(device));
        for rom in machine
            .into_iter()
            .chain(needs)
            .flat_map(|needs| &needs.roms)
        {
            places.extend(
                content
                    .get(&(rom.size, rom.crc32.as_str()))
                    .into_iter()
                    .flatten(),
            );
        }
    }
    let mut sum = Sha256::new();
    for (path, stamp) in places {
        sum.update(path.as_os_str().as_encoded_bytes());
        sum.update([0]);
        sum.update(stamp);
        sum.update([0]);
    }
    sum.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The state, the missing names that go with it, every missing file, and
/// whether there is one and nothing else is lacking.
fn one<'a>(
    set: &str,
    machine: &'a Machine,
    machines: &'a HashMap<String, Machine>,
    sets: &HashMap<&str, Vec<&Held>>,
    content: &Content<'_>,
) -> (SetFiles, Vec<String>, Vec<&'a Rom>, bool) {
    let chain = chain(set, machines);
    let mut renamed = false;
    let mut elsewhere = false;
    let mut unread = false;
    let mut gaps: BTreeMap<(u64, &str), &Rom> = BTreeMap::new();
    let mut missing: BTreeMap<u8, (SetFiles, Vec<String>)> = BTreeMap::new();
    let mut lacks = |rank: u8, files: SetFiles, name: &str| {
        missing
            .entry(rank)
            .or_insert_with(|| (files, Vec::new()))
            .1
            .push(name.to_string());
    };
    let own: Vec<&&Held> = sets.get(set).into_iter().flatten().collect();
    let needed: HashSet<(u64, &str)> = machine
        .roms
        .iter()
        .map(|rom| (rom.size, rom.crc32.as_str()))
        .collect();
    let owners = std::iter::once((set, machine)).chain(
        machine
            .devices
            .iter()
            .filter_map(|device| Some((device.as_str(), machines.get(device)?))),
    );
    for (owner, needs) in owners {
        let device = owner != set;
        let places: Vec<&Held> = chain
            .iter()
            .copied()
            .chain(device.then_some(owner))
            .filter_map(|name| sets.get(name))
            .flatten()
            .copied()
            .collect();
        for rom in &needs.roms {
            let right = |file: &&&Held| {
                file.size == rom.size
                    && match &file.crc32 {
                        Some(crc32) => *crc32 == rom.crc32,
                        None => file.name == rom.name,
                    }
            };
            // MAME finds a ZIP member by its CRC32, a loose file by name.
            if let Some(found) = places
                .iter()
                .filter(right)
                .min_by_key(|file| !(file.zipped || file.name == rom.name))
            {
                renamed |= !(found.zipped || found.name == rom.name);
                continue;
            }
            if content.contains_key(&(rom.size, rom.crc32.as_str())) {
                elsewhere = true;
                continue;
            }
            if places
                .iter()
                .any(|file| file.size == rom.size && file.crc32.is_none())
            {
                unread = true;
                continue;
            }
            let other_version = !device
                && own.iter().any(|file| {
                    file.size == rom.size
                        && file
                            .crc32
                            .as_deref()
                            .is_some_and(|crc32| !needed.contains(&(file.size, crc32)))
                });
            let from_bios = rom.merged
                && chain
                    .iter()
                    .filter_map(|name| machines.get(*name))
                    .any(|machine| {
                        machine.bios && machine.roms.iter().any(|r| r.crc32 == rom.crc32)
                    });
            let (rank, files) = if from_bios || device {
                (0, SetFiles::BiosOrDeviceMissing)
            } else if rom.merged {
                (1, SetFiles::ParentMissing)
            } else if other_version {
                (4, SetFiles::WrongVersion)
            } else {
                (3, SetFiles::RomsMissing)
            };
            lacks(rank, files, &rom.name);
            gaps.insert((rom.size, &rom.crc32), rom);
        }
    }
    for disk in &machine.disks {
        let there = chain
            .iter()
            .filter_map(|name| sets.get(name))
            .flatten()
            .any(|file| {
                file.name
                    .strip_suffix(".chd")
                    .is_some_and(|name| name == disk)
            });
        if !there {
            lacks(2, SetFiles::DiskMissing, disk);
        }
    }
    let no_disk_missing = !missing.contains_key(&2);
    if let Some((files, names)) = missing.into_values().next() {
        let only = gaps.len() == 1 && !unread && no_disk_missing;
        return (files, names, gaps.into_values().collect(), only);
    }
    let files = if unread {
        SetFiles::Unread
    } else if elsewhere {
        SetFiles::Recoverable
    } else if renamed {
        SetFiles::Repairable
    } else {
        SetFiles::Complete
    };
    (files, Vec::new(), Vec::new(), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    fn crc(bytes: &[u8]) -> String {
        crate::identity_source::hashing::Crc32::of(bytes)
    }

    fn rom(name: &str, bytes: &[u8], more: &str) -> String {
        let (size, crc) = (bytes.len(), crc(bytes));
        format!(r#"<rom name="{name}" size="{size}" crc="{crc}" {more}/>"#)
    }

    fn zip(path: &Path, members: &[(&str, &[u8])]) {
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in members {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap();
    }

    #[test]
    fn every_set_in_the_collection_gets_one_plain_answer() {
        let root = tempfile::tempdir().unwrap();
        let games = root.path().join("arcade");
        let folder = root.path().join("play");
        std::fs::create_dir_all(&folder).unwrap();
        let loose = |set: &str, files: &[(&str, &[u8])]| {
            std::fs::create_dir_all(games.join(set)).unwrap();
            for (name, bytes) in files {
                std::fs::write(games.join(set).join(name), bytes).unwrap();
            }
        };
        let machine = |head: &str, body: &str| {
            format!("<machine {head}><description>A game</description>{body}</machine>")
        };
        let merged = rom("bios.1", b"bios-data", r#"merge="bios.1""#);
        let xml =
            format!(
            "<?xml version=\"1.0\"?>\n<mame build=\"0.264 (mame0264)\">{}</mame>",
            [
                machine(r#"name="good""#, &rom("a", b"good-a", "")),
                machine(r#"name="older""#, &rom("new.a", b"older-a", "")),
                machine(r#"name="holes""#, &rom("a", b"good-a", "")),
                machine(
                    r#"name="short""#,
                    &(rom("s", b"short-s", "") + &rom("gone", b"not-anywhere-at-all", "")),
                ),
                machine(r#"name="other""#, &rom("o", b"version-01", "")),
                machine(r#"name="nobios" isbios="yes""#, &rom("bios.1", b"bios-data", "")),
                machine(
                    r#"name="cart" romof="nobios""#,
                    &(rom("c", b"cart-c-data", "") + &merged),
                ),
                machine(
                    r#"name="disc""#,
                    &(rom("d", b"disc-d-data-", "")
                        + r#"<disk name="big" sha1="0000000000000000000000000000000000000001"/>"#),
                ),
                machine(
                    r#"name="early""#,
                    &(rom("e", b"early-e-data--", "") + r#"<driver status="preliminary"/>"#),
                ),
                machine(
                    r#"name="lent""#,
                    &(rom("l", b"lent-l-data-data-data", "") + &rom("x", b"older-a", "")),
                ),
                machine(r#"name="short2""#, &rom("gone.2", b"not-anywhere-at-all", "")),
                machine(
                    r#"name="short3""#,
                    &(rom("gone.3", b"not-anywhere-at-all", "")
                        + r#"<driver status="preliminary"/>"#),
                ),
                machine(r#"name="unread""#, &rom("u", b"unread-u-data-data", "")),
            ]
            .concat()
        );
        loose("good", &[("a", b"good-a")]);
        zip(&games.join("older.zip"), &[("old.a", b"older-a")]);
        loose("holes", &[("readme", b"nothing of use in here at all")]);
        loose("short", &[("s", b"short-s")]);
        loose("short2", &[("text", b"a readme")]);
        loose("short3", &[("text", b"a readme")]);
        zip(&games.join("other.zip"), &[("o", b"version-02")]);
        loose("cart", &[("c", b"cart-c-data")]);
        loose("disc", &[("d", b"disc-d-data-")]);
        loose("early", &[("e", b"early-e-data--")]);
        loose("unread", &[("older.u", b"unread-u-data-data")]);
        loose("lent", &[("l", b"lent-l-data-data-data")]);
        loose("renamed", &[("x", b"a set this MAME does not know")]);
        std::fs::write(root.path().join("list.xml"), &xml).unwrap();
        let mame = root.path().join("mame");
        std::fs::write(
            &mame,
            "#!/bin/sh\ncase \"$*\" in *-version*) echo 0.264 ; exit ;; esac\n\
             echo x >> \"${0%/*}/lists\"\nexec cat \"${0%/*}/list.xml\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&mame, std::fs::Permissions::from_mode(0o755)).unwrap();

        let look = || {
            overview(
                &OverviewRequest {
                    executable: &mame,
                    folder: &folder,
                    library: None,
                    collections: std::slice::from_ref(&games),
                    extra_rompaths: &[],
                    cancel: &AtomicBool::new(false),
                },
                &mut |_| {},
            )
            .unwrap()
        };
        let mut result = look();
        assert_eq!(result.mame, "0.264");
        let said: BTreeMap<&str, (SetFiles, Vec<&str>)> = result
            .rows
            .iter()
            .map(|row| {
                let missing = row.missing.iter().map(String::as_str).collect();
                (row.set.as_str(), (row.files, missing))
            })
            .collect();
        let expected = BTreeMap::from([
            ("good", (SetFiles::Complete, vec![])),
            // A ZIP under the right name needs no help with its members' names.
            ("older", (SetFiles::Complete, vec![])),
            // Its only file is `good`'s, which is read to find out.
            ("holes", (SetFiles::Recoverable, vec![])),
            ("short", (SetFiles::RomsMissing, vec!["gone"])),
            ("short2", (SetFiles::RomsMissing, vec!["gone.2"])),
            ("short3", (SetFiles::RomsMissing, vec!["gone.3"])),
            ("other", (SetFiles::WrongVersion, vec!["o"])),
            ("cart", (SetFiles::BiosOrDeviceMissing, vec!["bios.1"])),
            ("disc", (SetFiles::DiskMissing, vec!["big"])),
            ("early", (SetFiles::Complete, vec![])),
            // `x` is in older.zip, by its checksum.
            ("lent", (SetFiles::Recoverable, vec![])),
            ("unread", (SetFiles::Unread, vec![])),
            ("renamed", (SetFiles::OtherMame, vec![])),
        ]);
        assert_eq!(said, expected);
        // One file would complete two games; the unfinished one is not counted.
        let wanted = &result.wanted[0];
        assert_eq!((wanted.name.as_str(), wanted.size), ("gone", 19));
        assert_eq!(wanted.sets, ["short", "short2"]);
        assert!(result.wanted[1..].iter().all(|file| file.sets.len() == 1));
        let early = result.rows.iter().find(|row| row.set == "early").unwrap();
        assert!(early.preliminary && !early.ready(), "complete, not working");
        assert_eq!(result.rows.iter().filter(|row| row.ready()).count(), 2);

        // MAME's answer is kept while the set is as it was, and its list of
        // games is not asked for again.
        let at = |result: &Overview, set: &str| {
            result.rows.iter().position(|row| row.set == set).unwrap()
        };
        for set in ["good", "cart"] {
            let row = at(&result, set);
            result.rows[row].verified = Some((Condition::Ready, String::new()));
        }
        loose("cart", &[("bios.1", b"bios-data")]);
        let mut again = look();
        again.keep_answers_of(&result);
        let row = &again.rows[at(&again, "good")];
        assert!(row.verified_playable());
        let row = &again.rows[at(&again, "cart")];
        assert_eq!((row.files, &row.verified), (SetFiles::Complete, &None));

        // A shared BIOS overwritten in place by a file of the same size: the
        // list looks the same, what MAME said about the cartridge is void.
        loose("nobios", &[("bios.1", b"bios-data")]);
        let mut result = look();
        for set in ["good", "cart"] {
            let row = at(&result, set);
            result.rows[row].verified = Some((Condition::Ready, String::new()));
        }
        let answered = |list: &Overview, set: &str| list.rows[at(list, set)].verified.is_some();
        let mut again = look();
        again.keep_answers_of(&result);
        assert!(answered(&again, "good") && answered(&again, "cart"));
        std::thread::sleep(Duration::from_millis(50));
        loose("nobios", &[("bios.1", b"BIOS-DATA")]);
        let mut again = look();
        again.keep_answers_of(&result);
        assert_eq!(again.rows[at(&again, "cart")].files, SetFiles::Complete);
        assert!(answered(&again, "good") && !answered(&again, "cart"));

        let lists = std::fs::read_to_string(root.path().join("lists")).unwrap();
        assert_eq!(lists.lines().count(), 1);
    }

    /// 315-5298.b9 is what MAME calls it now; the collection has it as
    /// pls153.bin, the older name, in another game's folder.
    #[test]
    fn a_missing_file_that_another_set_has_under_an_older_name_is_not_called_missing() {
        let root = tempfile::tempdir().unwrap();
        let games = root.path().join("arcade");
        let folder = root.path().join("play");
        std::fs::create_dir_all(&folder).unwrap();
        let loose = |set: &str, name: &str, bytes: &[u8]| {
            std::fs::create_dir_all(games.join(set)).unwrap();
            std::fs::write(games.join(set).join(name), bytes).unwrap();
        };
        let logic = [0x53; 235];
        // Many other files share this size, so only likely ones are read.
        let common = |at: u32| format!("{at:064}").into_bytes();
        let machine = |name: &str, body: &str| {
            format!("<machine name=\"{name}\"><description>A game</description>{body}</machine>")
        };
        let own = |name: &str| rom("own", format!("{name}'s own program").as_bytes(), "");
        let xml = format!(
            "<?xml version=\"1.0\"?>\n<mame build=\"0.264 (mame0264)\">{}</mame>",
            [
                machine("hwchamp", &rom("315-5298.b9", &logic, "")),
                machine("beast", &(own("beast") + &rom("315-5298.b9", &logic, ""))),
                machine("lender", &rom("sound.1", &common(1), "")),
                machine("named", &(own("named") + &rom("u20", &common(1), ""))),
                machine(
                    "swap",
                    &(own("swap") + &rom("2v02s502.u190", &common(2), ""))
                ),
                machine("lost", &(own("lost") + &rom("gone", &common(9_999), ""))),
            ]
            .concat()
        );
        loose("hwchamp", "pls153.bin", &logic);
        for set in ["beast", "named", "swap", "lost"] {
            loose(set, "own", format!("{set}'s own program").as_bytes());
        }
        loose("lender", "sound.1", &common(1));
        loose("unknown", "2V02S502.bin", &common(2));
        for at in 10..1_100 {
            loose("crowd", &format!("part{at}"), &common(at));
        }
        std::fs::write(root.path().join("list.xml"), &xml).unwrap();
        let mame = root.path().join("mame");
        std::fs::write(
            &mame,
            "#!/bin/sh\ncase \"$*\" in *-version*) echo 0.264 ; exit ;; esac\n\
             exec cat \"${0%/*}/list.xml\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&mame, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut told = Vec::new();
        let result = overview(
            &OverviewRequest {
                executable: &mame,
                folder: &folder,
                library: None,
                collections: std::slice::from_ref(&games),
                extra_rompaths: &[],
                cancel: &AtomicBool::new(false),
            },
            &mut |text| told.push(text.to_string()),
        )
        .unwrap();
        let files = |set: &str| {
            let row = result.rows.iter().find(|row| row.set == set).unwrap();
            row.files
        };
        for set in ["beast", "named", "swap"] {
            assert_eq!(files(set), SetFiles::Recoverable, "{set}");
        }
        assert_eq!(files("hwchamp"), SetFiles::Repairable);
        assert_eq!(files("lost"), SetFiles::RomsMissing);
        let wanted: Vec<&str> = result.wanted.iter().map(|file| &*file.name).collect();
        assert_eq!(wanted, ["gone"]);
        // Three candidates, not the thousand others of that size.
        assert!(told.iter().any(|text| text.ends_with("0 of 3 read")));
    }
}
