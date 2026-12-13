//! Which of the collection's arcade games can be played, for all of them at
//! once, without running MAME on each.
//!
//! The installed MAME's own `-listxml` says what every game needs; the file
//! index says what the folders hold. No game file is read: a loose file's
//! content is known only where the library's arcade check already read it.
//! So this is a forecast. MAME decides for each game when it is opened.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::ArcadeSetCondition as Condition;
use super::rom_index::{self, Held};
use crate::dat::arcade_member_hashes::MemberHashCache;
use crate::dat::limits::{ABSOLUTE_MAX_FILE_SIZE, DatLimits};
use crate::dat::model::DatGameEntry;

/// MAME writes its whole catalogue in well under this.
const LISTING_TIME: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OverviewRow {
    pub set: String,
    pub title: String,
    pub condition: Condition,
    /// Names of files that are missing, for the conditions that miss some.
    pub missing: Vec<String>,
    /// MAME itself calls the game's emulation preliminary: complete files do
    /// not make it a working game.
    #[serde(default)]
    pub preliminary: bool,
}

impl OverviewRow {
    /// The files are all there and this MAME can run the game.
    pub fn ready(&self) -> bool {
        self.condition == Condition::Ready && !self.preliminary
    }

    /// Every file is there under another name. Only MAME, asked about the
    /// prepared set when the game is opened, can call it corrected.
    pub fn repairable(&self) -> bool {
        self.condition == Condition::Corrected
    }

    pub fn label(&self) -> &'static str {
        label(self.condition)
    }
}

/// As [`Condition::label`], but nothing here was verified by MAME yet.
pub fn label(condition: Condition) -> &'static str {
    match condition {
        Condition::Ready => "Files complete",
        Condition::Corrected => "Should be repairable",
        other => other.label(),
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Overview {
    /// The MAME release this is about.
    pub mame: String,
    pub rows: Vec<OverviewRow>,
}

impl Overview {
    /// How many sets have each label, and how many of them MAME calls
    /// preliminary.
    pub fn counts(&self) -> BTreeMap<&'static str, (usize, usize)> {
        let mut counts = BTreeMap::<_, (usize, usize)>::new();
        for row in &self.rows {
            let count = counts.entry(row.label()).or_default();
            count.0 += 1;
            count.1 += usize::from(row.preliminary);
        }
        counts
    }
}

#[derive(Debug)]
struct Rom {
    name: String,
    size: u64,
    crc32: String,
    merged: bool,
}

#[derive(Debug, Default)]
pub(super) struct Machine {
    title: String,
    clone_of: Option<String>,
    rom_of: Option<String>,
    devices: Vec<String>,
    roms: Vec<Rom>,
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
    if !rom_index::refresh(request.folder, &roots, request.cancel) {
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
        for (container, files) in &mut held {
            for file in files.iter_mut().filter(|file| file.crc32.is_none()) {
                file.crc32 = known.get(&container.join(&file.name)).cloned();
            }
        }
    }
    Ok(Overview {
        mame,
        rows: judge(&machines, &held, request.collections),
    })
}

fn stopped(request: &OverviewRequest<'_>) -> Option<String> {
    request
        .cancel
        .load(Ordering::Relaxed)
        .then(|| "Stopped.".to_string())
}

/// Runs `-listxml` into a private file and reads it one game at a time.
fn machines(request: &OverviewRequest<'_>) -> Result<(String, HashMap<String, Machine>), String> {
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

fn set_name(container: &Path) -> Option<&str> {
    let name = container.file_name()?.to_str()?;
    Some(match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".zip") => {
            &name[..at]
        }
        _ => name,
    })
}

/// The pure decision, from what MAME needs and what the folders hold.
pub(super) fn judge(
    machines: &HashMap<String, Machine>,
    held: &HashMap<PathBuf, Vec<Held>>,
    collections: &[PathBuf],
) -> Vec<OverviewRow> {
    let mut sets: HashMap<&str, Vec<&Held>> = HashMap::new();
    let mut content: HashSet<(u64, &str)> = HashSet::new();
    let mut games: Vec<&str> = Vec::new();
    for (container, files) in held {
        let Some(name) = set_name(container) else {
            continue;
        };
        sets.entry(name).or_default().extend(files);
        content.extend(
            files
                .iter()
                .filter_map(|file| Some((file.size, file.crc32.as_deref()?))),
        );
        let in_collection = container
            .parent()
            .is_some_and(|parent| collections.iter().any(|root| root == parent));
        if in_collection && !files.is_empty() {
            games.push(name);
        }
    }
    games.sort_unstable();
    games.dedup();
    games
        .into_iter()
        .filter_map(|set| match machines.get(set) {
            Some(machine) if !machine.game => None,
            Some(machine) => Some(one(set, machine, machines, &sets, &content)),
            None => Some(OverviewRow {
                set: set.to_string(),
                title: set.to_string(),
                condition: Condition::NeedsOtherMame,
                missing: Vec::new(),
                preliminary: false,
            }),
        })
        .collect()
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

fn one(
    set: &str,
    machine: &Machine,
    machines: &HashMap<String, Machine>,
    sets: &HashMap<&str, Vec<&Held>>,
    content: &HashSet<(u64, &str)>,
) -> OverviewRow {
    let chain = chain(set, machines);
    let mut renamed = false;
    let mut unread = false;
    let mut missing: BTreeMap<u8, (Condition, Vec<String>)> = BTreeMap::new();
    let mut lacks = |rank: u8, condition: Condition, name: &str| {
        missing
            .entry(rank)
            .or_insert_with(|| (condition, Vec::new()))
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
            if content.contains(&(rom.size, rom.crc32.as_str())) {
                renamed = true;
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
            let (rank, condition) = if from_bios {
                (0, Condition::SharedBiosMissing)
            } else if device || rom.merged {
                (1, Condition::ParentOrDeviceMissing)
            } else if other_version {
                (4, Condition::WrongRevision)
            } else {
                (3, Condition::Incomplete)
            };
            lacks(rank, condition, &rom.name);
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
            lacks(2, Condition::ChdMissing, disk);
        }
    }
    let (condition, files) = match missing.into_values().next() {
        Some(first) => first,
        None if unread => (Condition::NotChecked, Vec::new()),
        None if renamed => (Condition::Corrected, Vec::new()),
        None => (Condition::Ready, Vec::new()),
    };
    OverviewRow {
        set: set.to_string(),
        title: machine.title.clone(),
        condition,
        missing: files,
        preliminary: machine.preliminary,
    }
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
                machine(r#"name="other""#, &rom("o", b"version-1", "")),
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
                machine(r#"name="unread""#, &rom("u", b"unread-u-data-data", "")),
            ]
            .concat()
        );
        loose("good", &[("a", b"good-a")]);
        zip(&games.join("older.zip"), &[("old.a", b"older-a")]);
        loose("holes", &[("readme", b"nothing of use in here at all")]);
        loose("short", &[("s", b"short-s")]);
        zip(&games.join("other.zip"), &[("o", b"version-2")]);
        loose("cart", &[("c", b"cart-c-data")]);
        loose("disc", &[("d", b"disc-d-data-")]);
        loose("early", &[("e", b"early-e-data--")]);
        loose("unread", &[("older.u", b"unread-u-data-data")]);
        loose("renamed", &[("x", b"a set this MAME does not know")]);
        std::fs::write(root.path().join("list.xml"), &xml).unwrap();
        let mame = root.path().join("mame");
        std::fs::write(&mame, "#!/bin/sh\nexec cat \"${0%/*}/list.xml\"\n").unwrap();
        std::fs::set_permissions(&mame, std::fs::Permissions::from_mode(0o755)).unwrap();

        let result = overview(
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
        .unwrap();
        assert_eq!(result.mame, "0.264");
        let said: BTreeMap<&str, (Condition, Vec<&str>)> = result
            .rows
            .iter()
            .map(|row| {
                let missing = row.missing.iter().map(String::as_str).collect();
                (row.set.as_str(), (row.condition, missing))
            })
            .collect();
        let expected = BTreeMap::from([
            ("good", (Condition::Ready, vec![])),
            // A ZIP under the right name needs no help with its members' names.
            ("older", (Condition::Ready, vec![])),
            // Its only file is `good`'s, by name and size but never read.
            ("holes", (Condition::Incomplete, vec!["a"])),
            ("short", (Condition::Incomplete, vec!["gone"])),
            ("other", (Condition::WrongRevision, vec!["o"])),
            ("cart", (Condition::SharedBiosMissing, vec!["bios.1"])),
            ("disc", (Condition::ChdMissing, vec!["big"])),
            ("early", (Condition::Ready, vec![])),
            ("unread", (Condition::NotChecked, vec![])),
            ("renamed", (Condition::NeedsOtherMame, vec![])),
        ]);
        assert_eq!(said, expected);
        let early = result.rows.iter().find(|row| row.set == "early").unwrap();
        assert!(early.preliminary && !early.ready(), "complete, not working");
        assert_eq!(result.rows.iter().filter(|row| row.ready()).count(), 2);
        assert_eq!(result.counts()["Files complete"], (3, 1));
    }
}
