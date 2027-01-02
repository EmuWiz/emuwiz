//! Pictures a collection already keeps in folders beside its games.
//!
//! Skraper, ES-DE's older layout and many hand-made collections keep
//! `covers/<game>.png`, `screenshots/<game>.jpg` and so on in the system's
//! folder, named after the game's file. Those pictures are used where they
//! are: nothing is copied, moved, renamed or written beside the games.
//!
//! A picture is found by the game's file name only. That is a likely match,
//! good enough to show it; it is never evidence about which game a file is.
//!
//! Only directory listings are read, one system folder at a time, when a game
//! of that folder is asked about. A listing is kept between starts with the
//! folder's own change time, so a folder that did not change is not listed
//! again. Network, FUSE and archive-mounted folders are not listed here.
//!
//! A game inside an archive collection that is mounted below a system folder
//! (`<system>/<mount>/...`) belongs to that system folder: its pictures are
//! looked for there, and the mount itself is not touched. Where collections
//! were mounted is remembered, so one that is not there now keeps its
//! pictures.

use crate::dat::archive_mounts::{ArchiveMounts, StorageKind};
use crate::metadata_aggregation::AssetKind;
use crate::scan_links::LinkResolver;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Names kept from one media folder, at most. A larger folder is read only up
/// to it, and says so.
const MAX_NAMES: usize = 400_000;

/// In the detail of every picture found here.
pub const BY_NAME: &str = "matched by the file name";

/// One picture found beside a game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BesidePicture {
    pub kind: AssetKind,
    pub path: PathBuf,
    /// Where it was found and how it was matched, for "Why this picture".
    pub detail: String,
}

/// One media folder: which kind its pictures are, and the files by their stem.
struct Listing {
    folder: PathBuf,
    kind: AssetKind,
    label: String,
    files: HashMap<String, String>,
    /// Left out of `files`: see [`pictures_of_other_games`].
    of_other_games: HashMap<String, String>,
}

/// The pictures beside the games, listed folder by folder as they are asked for.
pub struct BesideGames {
    store: Option<PathBuf>,
    /// Whether network, FUSE and archive-mounted folders are left unlisted.
    local_only: bool,
    /// Whether a folder with no kept listing that is still right is listed
    /// now. Otherwise it is left for a later pass and counted in `waiting`.
    list_now: bool,
    /// Ends a listing under way.
    stop: Option<Arc<AtomicBool>>,
    known: BTreeMap<PathBuf, Vec<PathBuf>>,
    own: HashMap<PathBuf, Vec<OwnRename>>,
    /// Mounted archive collections, now or when last seen.
    mounts: BTreeSet<PathBuf>,
    /// What storage a path is on.
    storage: ArchiveMounts,
    /// Follows a link without ever entering a mount that may not answer.
    links: LinkResolver,
    /// Folders with a picture folder that could not be looked into.
    unlooked: BTreeSet<PathBuf>,
    /// What [`Self::looked_beside`] found, by folder.
    there: HashMap<PathBuf, bool>,
    /// Folders that hold several different games, see [`Self::among`].
    shelves: BTreeSet<PathBuf>,
    systems: HashMap<PathBuf, Vec<Listing>>,
    /// Media folders left unlisted because listing was not asked for.
    pub waiting: usize,
    /// Media folders listed from the disk in this run.
    pub listed: usize,
    /// Media folders whose kept listing was still right.
    pub reused: usize,
    /// Whether a folder held more names than were read.
    pub truncated: bool,
    /// The cover named after the game last asked about that was not offered,
    /// because the same picture is there for games with unrelated titles.
    pub set_aside: Option<PathBuf>,
    /// The same for that game's screenshot.
    pub screenshot_set_aside: Option<PathBuf>,
}

fn stem_of(game: &Path) -> Option<&str> {
    game.file_stem()?.to_str()
}

/// The words of a title, without what follows in brackets.
fn title_words(name: &str) -> Vec<String> {
    let title = name
        .split(['(', '['])
        .find(|part| !part.trim().is_empty())
        .unwrap_or(name);
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// What kind of picture a media folder holds. Folders of other things
/// (manuals, videos, mixed images) are not pictures of one kind and are left.
fn kind_of(folder: &Path) -> Option<AssetKind> {
    let name = folder.file_name()?.to_str()?.to_ascii_lowercase();
    Some(match name.as_str() {
        "covers" | "boxart" | "boxfront" | "images" | "thumbnails" => AssetKind::CoverFront,
        "backcovers" | "boxback" => AssetKind::CoverBack,
        "screenshots" | "snap" => AssetKind::Screenshot,
        "titles" | "titlescreens" => AssetKind::TitleScreen,
        "marquees" | "wheel" | "wheels" => AssetKind::Logo,
        "fanart" => AssetKind::HeroBackground,
        _ => return None,
    })
}

/// The folders `kind_of` knows, in the order they are asked for.
const PICTURE_FOLDERS: [&str; 15] = [
    "covers",
    "boxart",
    "boxfront",
    "images",
    "thumbnails",
    "backcovers",
    "boxback",
    "screenshots",
    "snap",
    "titles",
    "titlescreens",
    "marquees",
    "wheel",
    "wheels",
    "fanart",
];

/// The picture folders beside the games in `folder`, or one level down under
/// `assets` or `media`. Asked for by name: the folder of the games itself,
/// which can hold tens of thousands of files, is never listed.
fn picture_folders(folder: &Path, mounts: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let is_dir =
        |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir());
    let mut found = Vec::new();
    for base in [
        folder.to_path_buf(),
        folder.join("assets"),
        folder.join("media"),
    ] {
        if base != folder && (mounts.contains(&base) || !is_dir(&base)) {
            continue;
        }
        for name in PICTURE_FOLDERS {
            let capital = format!("{}{}", name[..1].to_ascii_uppercase(), &name[1..]);
            for spelled in [name, capital.as_str()] {
                let path = base.join(spelled);
                if is_dir(&path) {
                    found.push(path);
                    break;
                }
            }
        }
    }
    found
}

/// Which folders of games have which picture folders, as the last full pass
/// found them: the quick pass asks this instead of the drive.
const KNOWN_FOLDERS: &str = "folders.json";

fn without_archive_ending(name: &str) -> Option<&str> {
    let (bare, ending) = name.rsplit_once('.')?;
    ["zip", "7z", "rar"]
        .iter()
        .any(|known| ending.eq_ignore_ascii_case(known))
        .then_some(bare)
}

/// Where archive collections were mounted when the last full pass ran.
const KNOWN_MOUNTS: &str = "mounts.json";

fn read_mounts(store: &Path) -> BTreeSet<PathBuf> {
    std::fs::read_to_string(store.join(KNOWN_MOUNTS))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn read_known(store: &Path) -> BTreeMap<PathBuf, Vec<PathBuf>> {
    std::fs::read_to_string(store.join(KNOWN_FOLDERS))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn is_picture_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["png", "jpg", "jpeg", "webp"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// The folder's own change time: it moves when a file is added, removed or
/// renamed in it, which is all a listing depends on.
fn changed_at(folder: &Path) -> Option<(u64, u32)> {
    let modified = std::fs::symlink_metadata(folder).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((since.as_secs(), since.subsec_nanos()))
}

fn kept_file(store: &Path, folder: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(folder.as_os_str().as_bytes());
    let name: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    store.join(format!("{name}.json"))
}

/// Renames EmuWiz made itself in picture folders, one line per folder and
/// call, so that a kept listing follows them instead of being made again.
const OWN_RENAMES: &str = "own-renames.jsonl";

/// A record larger than this is not added to: the folders are listed again.
const MAX_OWN_RENAMES: u64 = 16 * 1024 * 1024;

/// What EmuWiz's own renames did to one folder in one call: its change time
/// before and after, the names that left and the names that came.
#[derive(serde::Serialize, serde::Deserialize)]
struct OwnRename {
    folder: PathBuf,
    before: (u64, u32),
    after: (u64, u32),
    left: Vec<String>,
    came: Vec<String>,
}

/// The folders of renames about to be made, with their change times.
pub(crate) struct BeforeRenames {
    store: PathBuf,
    times: BTreeMap<PathBuf, (u64, u32)>,
}

fn default_store() -> Option<PathBuf> {
    let database = crate::default_database_path().ok()?;
    Some(database.parent()?.join("cache/artwork-beside-games"))
}

impl BeforeRenames {
    /// Called before EmuWiz renames pictures. `None` when no listing is kept,
    /// so there is nothing to follow. Tests never touch the real data folder.
    pub(crate) fn note(renames: &[(PathBuf, PathBuf)]) -> Option<Self> {
        if cfg!(test) || renames.is_empty() {
            return None;
        }
        Self::note_in(default_store()?, renames)
    }

    fn note_in(store: PathBuf, renames: &[(PathBuf, PathBuf)]) -> Option<Self> {
        if !store.is_dir() {
            return None;
        }
        let mut times = BTreeMap::new();
        for folder in renames
            .iter()
            .flat_map(|(from, to)| [from.parent(), to.parent()])
            .flatten()
        {
            if !times.contains_key(folder)
                && let Some(changed) = changed_at(folder)
            {
                times.insert(folder.to_path_buf(), changed);
            }
        }
        Some(Self { store, times })
    }

    /// Called with the renames that were really made. Failing to write this
    /// record only means the folder is listed again.
    pub(crate) fn made(self, renames: &[(PathBuf, PathBuf)]) {
        use std::io::Write;
        let name = |path: &Path| Some(path.file_name()?.to_str()?.to_owned());
        let mut changes: BTreeMap<&Path, (Vec<String>, Vec<String>)> = BTreeMap::new();
        for (from, to) in renames {
            if let (Some(folder), Some(name)) = (from.parent(), name(from)) {
                changes.entry(folder).or_default().0.push(name);
            }
            if let (Some(folder), Some(name)) = (to.parent(), name(to)) {
                changes.entry(folder).or_default().1.push(name);
            }
        }
        let mut lines = String::new();
        for (folder, (left, came)) in changes {
            let (Some(before), Some(after)) = (self.times.get(folder), changed_at(folder)) else {
                continue;
            };
            let change = OwnRename {
                folder: folder.to_path_buf(),
                before: *before,
                after,
                left,
                came,
            };
            if let Ok(line) = serde_json::to_string(&change) {
                lines.push_str(&line);
                lines.push('\n');
            }
        }
        let record = self.store.join(OWN_RENAMES);
        if std::fs::metadata(&record).is_ok_and(|meta| meta.len() > MAX_OWN_RENAMES) {
            return;
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&record)
        {
            let _ = file.write_all(lines.as_bytes());
        }
    }
}

fn read_own_renames(store: &Path) -> HashMap<PathBuf, Vec<OwnRename>> {
    let mut out: HashMap<PathBuf, Vec<OwnRename>> = HashMap::new();
    let text = std::fs::read_to_string(store.join(OWN_RENAMES)).unwrap_or_default();
    for change in text
        .lines()
        .filter_map(|line| serde_json::from_str::<OwnRename>(line).ok())
    {
        out.entry(change.folder.clone()).or_default().push(change);
    }
    out
}

/// The kept names of `folder`, brought up to `changed` by EmuWiz's own
/// renames. `None` unless the renames lead, without a gap, from the time the
/// listing was made to the folder's time now: anything else changed it too.
fn read_kept(store: &Path, folder: &Path, changed: (u64, u32), own: &[OwnRename]) -> Option<Kept> {
    let text = std::fs::read_to_string(kept_file(store, folder)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let same_folder = value.get("folder")?.as_str()? == folder.to_str()?;
    let mut at = (
        value.get("seconds")?.as_u64()?,
        u32::try_from(value.get("nanos")?.as_u64()?).ok()?,
    );
    if !same_folder {
        return None;
    }
    let names = value.get("names")?.as_array()?;
    let mut names: BTreeSet<String> = names
        .iter()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    let mut followed = false;
    for change in own {
        if at == changed {
            break;
        }
        if change.before != at {
            continue;
        }
        for name in &change.left {
            names.remove(name);
        }
        names.extend(
            change
                .came
                .iter()
                .filter(|name| is_picture_name(name) && !says_no_picture(&folder.join(name)))
                .cloned(),
        );
        at = change.after;
        followed = true;
    }
    let looked = value.get("no_pictures_left_out").is_some();
    // After a rename the names no longer fit: looked for again.
    let of_other_games = (value.get(OF_OTHER_GAMES).and_then(|kept| kept.as_array()))
        .filter(|_| !followed)
        .map(|kept| {
            kept.iter()
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect()
        });
    (at == changed).then(|| Kept {
        names: names.into_iter().collect(),
        looked,
        of_other_games,
    })
}

/// What was kept of a picture folder.
struct Kept {
    names: Vec<String>,
    /// Whether the files that only say there is no picture are left out.
    looked: bool,
    /// See [`pictures_of_other_games`]; `None` when that was not looked for.
    of_other_games: Option<BTreeSet<String>>,
}

/// In a kept listing: the names found by [`pictures_of_other_games`].
const OF_OTHER_GAMES: &str = "of_other_games";

/// A picture that stands for this many games with nothing in common in their
/// titles says nothing about any of them. Three is too few: a game can be
/// known under three names.
const UNRELATED_TITLES: usize = 4;

/// Words that say nothing about which game a title is.
const PLAIN_WORDS: &[&str] = &[
    "the",
    "an",
    "of",
    "and",
    "in",
    "to",
    "for",
    "at",
    "on",
    "vs",
    "de",
    "la",
    "le",
    "demo",
    "disk",
    "side",
    "part",
    "vol",
    "volume",
    "game",
    "games",
    "world",
    "collection",
    "edition",
    "version",
    "no",
    "ii",
    "iii",
    "iv",
    "vi",
];

/// The beginnings of the words in the title of the picture file `name`, and
/// of the other titles its "(AKA ...)" gives. Empty for a short name such as
/// an arcade set's, which is no title.
fn title_beginnings(name: &str) -> BTreeSet<String> {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let written_out =
        stem.contains(' ') || (stem.contains('_') && stem.chars().any(char::is_uppercase));
    if !written_out {
        return BTreeSet::new();
    }
    let mut title = stem.split(['(', '[']).next().unwrap_or("").to_owned();
    for other in stem.split("(AKA ").skip(1) {
        title.push(' ');
        title.push_str(other.split(')').next().unwrap_or(""));
    }
    // "GameOfHarmony" is three words.
    let mut spaced = String::with_capacity(title.len() + 8);
    let mut small = false;
    for letter in title.chars() {
        if small && (letter.is_uppercase() || letter.is_ascii_digit()) {
            spaced.push(' ');
        }
        small = letter.is_lowercase();
        spaced.push(letter);
    }
    spaced
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 1 && !PLAIN_WORDS.contains(word))
        // "Disk 10" and "Disk 11" are not told apart by what they are called.
        .filter(|word| !word.chars().all(|c| c.is_ascii_digit()))
        .map(|word| word.chars().take(4).collect())
        .collect()
}

/// Whether the picture files `names` belong to [`UNRELATED_TITLES`] or more
/// games. Titles are related when a word of one begins like a word of the
/// other, also by way of a third title.
fn titles_are_unrelated(names: &[&str]) -> bool {
    let mut groups: Vec<BTreeSet<String>> = Vec::new();
    for name in names {
        let mut title = title_beginnings(name);
        if title.is_empty() {
            continue;
        }
        groups.retain(|group| {
            let related = !group.is_disjoint(&title);
            if related {
                title.extend(group.iter().cloned());
            }
            !related
        });
        groups.push(title);
    }
    groups.len() >= UNRELATED_TITLES
}

/// The files of `names` that are one and the same picture under the titles of
/// unrelated games, as scrapers leave behind when they guess. At most one of
/// those games can be the right one, and nothing here says which. Only files
/// of equal length with unrelated titles are read. `None` when told to stop.
fn pictures_of_other_games(
    folder: &Path,
    names: &[String],
    stop: Option<&AtomicBool>,
) -> Option<BTreeSet<String>> {
    use sha2::{Digest, Sha256};
    let stopped = || stop.is_some_and(|stop| stop.load(Ordering::Relaxed));
    let mut by_length: HashMap<u64, Vec<&str>> = HashMap::new();
    for name in names {
        if stopped() {
            return None;
        }
        if let Ok(data) = std::fs::symlink_metadata(folder.join(name)) {
            by_length.entry(data.len()).or_default().push(name);
        }
    }
    let mut found = BTreeSet::new();
    for alike in by_length.into_values() {
        if alike.len() < UNRELATED_TITLES || !titles_are_unrelated(&alike) {
            continue;
        }
        let mut by_content: HashMap<[u8; 32], Vec<&str>> = HashMap::new();
        for name in alike {
            if stopped() {
                return None;
            }
            if let Ok(bytes) = std::fs::read(folder.join(name)) {
                let digest: [u8; 32] = Sha256::digest(&bytes).into();
                by_content.entry(digest).or_default().push(name);
            }
        }
        for same in by_content.into_values() {
            if titles_are_unrelated(&same) {
                found.extend(same.into_iter().map(str::to_owned));
            }
        }
    }
    Some(found)
}

/// Pictures that only say there is no picture, which scrapers save under the
/// games' names: length and SHA-256.
const NO_PICTURES: &[(u64, &str)] = &[
    // ScreenScraper's "No Screenshot Found".
    (
        15_041,
        "9472fd768d7482054b692e1199ee9d176d677a66bd976a8930cb5f37aef5cec4",
    ),
    // The tests' own: "none".
    #[cfg(test)]
    (
        4,
        "140bedbf9c3f6d56a9846d2ba7088798683f4da0c248231336e6a05679e4fdfe",
    ),
];

/// Whether the file is one of [`NO_PICTURES`]. Only a file of exactly that
/// length is read.
pub(super) fn says_no_picture(file: &Path) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(length) = std::fs::symlink_metadata(file).map(|data| data.len()) else {
        return false;
    };
    NO_PICTURES.iter().any(|(size, sha256)| {
        *size == length
            && std::fs::read(file).is_ok_and(|bytes| {
                let digest = Sha256::digest(&bytes);
                digest
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
                    == *sha256
            })
    })
}

/// Takes the files that only say there is no picture out of `names`. Those in
/// `pictures` are known to be real ones and are not looked at again: a folder
/// can hold tens of thousands. False when told to stop before the end.
fn leave_out_no_pictures(
    folder: &Path,
    names: &mut Vec<String>,
    pictures: &BTreeSet<String>,
    stop: Option<&AtomicBool>,
) -> bool {
    let stopped = || stop.is_some_and(|stop| stop.load(Ordering::Relaxed));
    names.retain(|name| {
        pictures.contains(name) || stopped() || !says_no_picture(&folder.join(name))
    });
    !stopped()
}

/// The names kept for `folder` when they were looked through, also when the
/// folder changed since.
fn looked_through(store: &Path, folder: &Path) -> BTreeSet<String> {
    let read = || -> Option<BTreeSet<String>> {
        let text = std::fs::read_to_string(kept_file(store, folder)).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        if value.get("folder")?.as_str()? != folder.to_str()? {
            return None;
        }
        value.get("no_pictures_left_out")?;
        let names = value.get("names")?.as_array()?.iter();
        Some(
            names
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect(),
        )
    };
    read().unwrap_or_default()
}

fn keep(store: &Path, folder: &Path, changed: (u64, u32), kept: &Kept) {
    let Some(folder_text) = folder.to_str() else {
        return;
    };
    let mut value = serde_json::json!({
        "folder": folder_text,
        "seconds": changed.0,
        "nanos": changed.1,
        "names": kept.names,
    });
    if kept.looked {
        value["no_pictures_left_out"] = true.into();
    }
    if let Some(names) = &kept.of_other_games {
        value[OF_OTHER_GAMES] = serde_json::json!(names);
    }
    if std::fs::create_dir_all(store).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&value)
    {
        // A listing that cannot be kept is only listed again next time.
        let _ = crate::homebrew_library::write_atomic(&kept_file(store, folder), &bytes);
    }
}

/// The picture files directly in `folder`, by name. Links and folders are not
/// followed or offered. The flag says the folder held more than were read.
fn list(folder: &Path, stop: Option<&AtomicBool>) -> (Vec<String>, bool) {
    let Ok(read) = std::fs::read_dir(folder) else {
        return (Vec::new(), false);
    };
    let mut names = Vec::new();
    for entry in read.flatten() {
        // Given up halfway: said to be incomplete, so it is never kept.
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return (names, true);
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_picture_name(&name) {
            continue;
        }
        if names.len() >= MAX_NAMES {
            return (names, true);
        }
        names.push(name);
    }
    names.sort();
    (names, false)
}

impl BesideGames {
    /// Listings are kept in EmuWiz's own data folder.
    #[must_use]
    pub fn open() -> Self {
        let mut beside = Self {
            local_only: true,
            ..Self::with_store(default_store())
        };
        // Read from the kernel's mount table: no mount is opened for this.
        beside.mounts.extend(
            crate::external_collections::external_collections(&[])
                .into_iter()
                .map(|collection| collection.mount_point),
        );
        beside
    }

    /// Like [`Self::open`], but a folder is never listed: only listings kept
    /// from before that are still right are used. For the pass that must not
    /// wait for a slow drive.
    #[must_use]
    pub fn open_kept_only() -> Self {
        Self::open().kept_only()
    }

    fn kept_only(mut self) -> Self {
        self.list_now = false;
        self.known = self.store.as_deref().map(read_known).unwrap_or_default();
        self
    }

    /// Ends a listing under way when `stop` is set.
    #[must_use]
    pub fn stopped_by(mut self, stop: Arc<AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Remembers which folders have pictures, for the next quick pass. Called
    /// at the end of a full pass over the library.
    pub fn remember_folders(&self) {
        let Some(store) = self.store.as_deref().filter(|_| self.list_now) else {
            return;
        };
        let known: BTreeMap<&Path, Vec<&Path>> = self
            .systems
            .iter()
            .filter(|(_, listings)| !listings.is_empty())
            .map(|(folder, listings)| {
                let folders = listings.iter().map(|one| one.folder.as_path()).collect();
                (folder.as_path(), folders)
            })
            .collect();
        if std::fs::create_dir_all(store).is_ok()
            && let Ok(bytes) = serde_json::to_vec(&known)
        {
            let _ = crate::homebrew_library::write_atomic(&store.join(KNOWN_FOLDERS), &bytes);
            // A place that is an ordinary folder with files in it now is no
            // mount any more. An empty one may only be waiting for its mount.
            let mounts: BTreeSet<&PathBuf> = self
                .mounts
                .iter()
                .filter(|place| {
                    self.storage.kind(place) != StorageKind::LocalDisk
                        || !std::fs::read_dir(place)
                            .is_ok_and(|mut entries| entries.next().is_some())
                })
                .collect();
            if let Ok(bytes) = serde_json::to_vec(&mounts) {
                let _ = crate::homebrew_library::write_atomic(&store.join(KNOWN_MOUNTS), &bytes);
            }
            // A rename recorded while this pass ran is lost with it: its
            // folder is then listed again, nothing worse.
            if !self.own.is_empty() {
                let _ = std::fs::remove_file(store.join(OWN_RENAMES));
            }
        }
    }

    /// With `None`, nothing is kept between starts. Every folder is listed,
    /// wherever it is.
    #[must_use]
    pub fn with_store(store: Option<PathBuf>) -> Self {
        Self {
            own: store.as_deref().map(read_own_renames).unwrap_or_default(),
            mounts: store.as_deref().map(read_mounts).unwrap_or_default(),
            storage: ArchiveMounts::load(),
            links: LinkResolver::live(None),
            unlooked: BTreeSet::new(),
            there: HashMap::new(),
            shelves: BTreeSet::new(),
            store,
            local_only: false,
            list_now: true,
            stop: None,
            known: BTreeMap::new(),
            systems: HashMap::new(),
            waiting: 0,
            listed: 0,
            reused: 0,
            truncated: false,
            set_aside: None,
            screenshot_set_aside: None,
        }
    }

    /// Tells which games there are, by their paths. A game is also looked for
    /// under the name of its folder, which is right for a folder of its own
    /// and wrong for a shelf such as `packages`: one picture of that name
    /// would be shown for every game in it.
    #[must_use]
    pub fn among<'a>(mut self, games: impl Iterator<Item = &'a Path>) -> Self {
        let mut first: HashMap<&Path, Vec<String>> = HashMap::new();
        for game in games {
            let (Some(folder), Some(stem)) = (game.parent(), stem_of(game)) else {
                continue;
            };
            let title = title_words(stem);
            match first.get(folder) {
                None => {
                    first.insert(folder, title);
                }
                Some(other) if *other != title => {
                    self.shelves.insert(folder.to_path_buf());
                }
                Some(_) => {}
            }
        }
        self
    }

    /// The name of the game's folder, when it can be taken for the game's.
    fn folder_name<'a>(&self, folder: &'a Path, stem: &str) -> Option<&'a str> {
        let name = folder.file_name()?.to_str()?;
        let words = title_words(stem);
        let folder_words = title_words(name);
        let telling = |word: &&String| word.chars().count() > 2 && *word != "the" && *word != "and";
        let shared = || {
            let mut telling = folder_words.iter().filter(telling);
            // "Ys II" has no such word, and "M.U.L.E." is also written "MULE":
            // the one title then begins with the other.
            let (one, other) = (folder_words.concat(), words.concat());
            telling.any(|word| words.contains(word))
                || (one.chars().count().min(other.chars().count()) > 3
                    && (one.starts_with(&other) || other.starts_with(&one)))
        };
        (!self.shelves.contains(folder) || shared()).then_some(name)
    }

    fn system(&mut self, folder: &Path) -> &[Listing] {
        if !self.systems.contains_key(folder) {
            let listings = self.read_system(folder);
            self.systems.insert(folder.to_path_buf(), listings);
        }
        self.systems.get(folder).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether a folder may be listed here: on a disk of this computer, by
    /// the mount table, also where a link leads. What cannot be told is not.
    fn on_a_local_disk(&mut self, folder: &Path) -> bool {
        let local = |path: &Path| self.storage.kind(path) == StorageKind::LocalDisk;
        local(folder)
            && self
                .links
                .resolve_path(folder)
                .is_some_and(|real| local(&real))
    }

    fn read_system(&mut self, folder: &Path) -> Vec<Listing> {
        let media_folders = if self.list_now {
            None
        } else if let Some(known) = self.known.get(folder) {
            Some(known.clone())
        } else {
            return Vec::new();
        };
        if self.local_only && !self.on_a_local_disk(folder) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for media in media_folders.unwrap_or_else(|| picture_folders(folder, &self.mounts)) {
            let Some(kind) = kind_of(&media) else {
                continue;
            };
            // A mount can itself be called "media" or "covers": nothing in
            // one is ever listed, whatever its name.
            if media.ancestors().any(|folder| self.mounts.contains(folder)) {
                continue;
            }
            if self.local_only && !self.on_a_local_disk(&media) {
                self.unlooked.insert(folder.to_path_buf());
                continue;
            }
            // Looked through for covers only: they decide whether a game still
            // needs one, and every file looked at costs a read.
            let covers = kind == AssetKind::CoverFront;
            // What is guessed wrong comes with its screenshot, which is shown
            // large behind the game's title.
            let compared = covers || kind == AssetKind::Screenshot;
            let changed = changed_at(&media);
            let kept = match (&self.store, changed) {
                (Some(store), Some(changed)) => {
                    let own = self.own.get(&media).map(Vec::as_slice).unwrap_or(&[]);
                    read_kept(store, &media, changed, own)
                }
                _ => None,
            };
            let kept = if let Some(mut kept) = kept {
                self.reused += 1;
                // A listing an older version kept: looked through once.
                let looked_now = covers
                    && !kept.looked
                    && self.list_now
                    && leave_out_no_pictures(
                        &media,
                        &mut kept.names,
                        &BTreeSet::new(),
                        self.stop.as_deref(),
                    );
                let was_looked = kept.looked;
                kept.looked |= looked_now;
                let compared_now = compared && kept.of_other_games.is_none() && self.list_now;
                if compared_now {
                    kept.of_other_games =
                        pictures_of_other_games(&media, &kept.names, self.stop.as_deref());
                }
                // Folded into the kept listing, so the record of renames can
                // be emptied at the end of this pass.
                if self.list_now
                    && (looked_now
                        || compared_now && kept.of_other_games.is_some()
                        || was_looked && self.own.contains_key(&media))
                    && let (Some(store), Some(changed)) = (&self.store, changed)
                {
                    keep(store, &media, changed, &kept);
                }
                kept
            } else if !self.list_now {
                self.waiting += 1;
                continue;
            } else {
                let (mut names, mut truncated) = list(&media, self.stop.as_deref());
                let mut of_other_games = None;
                if covers {
                    let pictures = (self.store.as_deref())
                        .map(|store| looked_through(store, &media))
                        .unwrap_or_default();
                    truncated |=
                        !leave_out_no_pictures(&media, &mut names, &pictures, self.stop.as_deref());
                }
                if compared {
                    of_other_games = pictures_of_other_games(&media, &names, self.stop.as_deref());
                    truncated |= of_other_games.is_none();
                }
                self.listed += 1;
                self.truncated |= truncated;
                let kept = Kept {
                    names,
                    looked: covers,
                    of_other_games,
                };
                // Kept only when the folder did not change while it was read.
                if let (Some(store), Some(before)) = (&self.store, changed)
                    && !truncated
                    // Some filesystems (FAT, exFAT) do not show every change
                    // in the folder's time: listed afresh each time.
                    && crate::identity_source::hashing::storage_shows_every_change(&media)
                    && changed_at(&media) == Some(before)
                {
                    keep(store, &media, before, &kept);
                }
                kept
            };
            // A picture of some other game is not shown by itself. The file
            // stays where it is.
            let Kept {
                mut names,
                of_other_games,
                ..
            } = kept;
            let others = of_other_games.unwrap_or_default();
            names.retain(|name| !others.contains(name));
            let by_stem = |names: Vec<String>| {
                let mut files = HashMap::with_capacity(names.len());
                for name in names {
                    if let Some(stem) = Path::new(&name).file_stem().and_then(|stem| stem.to_str())
                    {
                        // The first of "Game.jpg" and "Game.png" in name order.
                        files.entry(stem.to_owned()).or_insert(name);
                    }
                }
                files
            };
            let label = media
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.push(Listing {
                folder: media,
                kind,
                label,
                files: by_stem(names),
                of_other_games: by_stem(others.into_iter().collect()),
            });
        }
        out
    }

    /// Whether every picture folder that belongs to `game` is at hand and was
    /// looked into. Ask after [`Self::for_game`]. No for a game on storage
    /// that is away or not listed here: it may well have pictures there.
    pub fn looked_beside(&mut self, game: &Path) -> bool {
        let Some(parent) = game.parent() else {
            return false;
        };
        let folder = match parent
            .ancestors()
            .find(|folder| self.mounts.contains(*folder))
        {
            Some(mount) => match mount.parent() {
                Some(system) => system.to_path_buf(),
                None => return false,
            },
            None => parent.to_path_buf(),
        };
        let above = folder.parent().map(Path::to_path_buf);
        let unlooked = self.truncated
            || self.unlooked.contains(&folder)
            || above.is_some_and(|above| self.unlooked.contains(&above));
        if unlooked {
            return false;
        }
        if let Some(there) = self.there.get(&folder) {
            return *there;
        }
        let there = self.on_a_local_disk(&folder);
        self.there.insert(folder, there);
        there
    }

    /// The pictures named after the game at `game`, one per kind: in the
    /// folders beside it, and for a game in a folder of its own also in the
    /// system folder above, under the game's or its folder's name.
    pub fn for_game(&mut self, game: &Path) -> Vec<BesidePicture> {
        self.set_aside = None;
        self.screenshot_set_aside = None;
        let (Some(parent), Some(stem)) = (game.parent(), stem_of(game)) else {
            return Vec::new();
        };
        let own = self.folder_name(parent, stem);
        if let Some(mount) = parent
            .ancestors()
            .find(|folder| self.mounts.contains(*folder))
        {
            let Some(system) = mount.parent().map(Path::to_path_buf) else {
                return Vec::new();
            };
            // Directly in the mount, the folder's name is the mount's own.
            let own = own.filter(|_| parent != mount);
            // A mount shows an archive as a folder with the archive's full
            // name: "Game.zip" there is the game "Game".
            let bare = own.and_then(without_archive_ending);
            let stems: Vec<&str> = std::iter::once(stem).chain(own).chain(bare).collect();
            return self.find_in(&system, &stems);
        }
        let mut found = self.find_in(parent, &[stem]);
        if found.is_empty()
            && let Some(above) = parent.parent()
        {
            let stems: Vec<&str> = std::iter::once(stem).chain(own).collect();
            found = self.find_in(above, &stems);
        }
        found
    }

    fn find_in(&mut self, system: &Path, stems: &[&str]) -> Vec<BesidePicture> {
        let mut found: Vec<BesidePicture> = Vec::new();
        let mut set_aside = self.set_aside.take();
        let mut screenshot_set_aside = self.screenshot_set_aside.take();
        for listing in self.system(system) {
            if found.iter().any(|picture| picture.kind == listing.kind) {
                continue;
            }
            // The other picture folders were filled by the same guessing:
            // what they have for this game is no better.
            let screenshot = listing.kind == AssetKind::Screenshot;
            if listing.kind == AssetKind::CoverFront && set_aside.is_some()
                || screenshot && screenshot_set_aside.is_some()
            {
                continue;
            }
            // Name by name: one shared under the folder's name does not take
            // away what is there under the game's own.
            let Some((name, shared)) = stems.iter().find_map(|stem| {
                let own = listing.files.get(*stem).map(|name| (name, false));
                own.or_else(|| Some((listing.of_other_games.get(*stem)?, true)))
            }) else {
                continue;
            };
            let path = listing.folder.join(name);
            if shared {
                if screenshot {
                    screenshot_set_aside = Some(path);
                } else {
                    set_aside = Some(path);
                }
                continue;
            }
            // Not looked at here: one look per picture is minutes on a slow
            // drive. Whoever opens the picture finds out if it went away.
            found.push(BesidePicture {
                kind: listing.kind,
                path,
                detail: format!(
                    "Picture in the \"{}\" folder beside the game, {BY_NAME} (likely, not verified)",
                    listing.label
                ),
            });
        }
        self.set_aside = set_aside;
        self.screenshot_set_aside = screenshot_set_aside;
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Every file its own contents, as different pictures have.
        std::fs::write(path, path.to_string_lossy().as_bytes()).unwrap();
    }

    #[test]
    fn a_picture_that_only_says_there_is_none_is_no_picture() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("arcade");
        let names = ["one.png", "two.png"].map(str::to_owned);
        for name in &names {
            touch(&system.join("covers").join(name));
        }
        // Of another length or with other contents a file is a picture.
        let same_length = vec![0u8; NO_PICTURES[0].0 as usize];
        std::fs::write(system.join("covers/two.png"), same_length).unwrap();
        let mut left = names.to_vec();
        let none = BTreeSet::new();
        assert!(leave_out_no_pictures(
            &system.join("covers"),
            &mut left,
            &none,
            None
        ));
        assert_eq!(left, names);
        // A listing kept by a version that did not look is looked through once.
        let store = folder.path().join("store");
        let covers = system.join("covers");
        let changed = changed_at(&covers).unwrap();
        let old = serde_json::json!({
            "folder": covers.to_str().unwrap(),
            "seconds": changed.0, "nanos": changed.1, "names": names,
        });
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(kept_file(&store, &covers), old.to_string()).unwrap();
        assert!(!read_kept(&store, &covers, changed, &[]).unwrap().looked);
        let mut beside = BesideGames::with_store(Some(store.clone()));
        assert_eq!(beside.for_game(&system.join("one.zip")).len(), 1);
        let kept = read_kept(&store, &covers, changed, &[]).unwrap();
        assert!(kept.looked && kept.names == names);
        // Known for the next listing, also after the folder changed.
        assert_eq!(looked_through(&store, &covers), names.into_iter().collect());
    }

    #[test]
    fn a_cover_that_says_there_is_none_gives_way_to_a_real_one_or_to_none() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("arcade");
        touch(&system.join("assets/covers/one.png"));
        touch(&system.join("covers/three.png"));
        touch(&system.join("screenshots/two.png"));
        for name in ["one", "two"] {
            std::fs::write(system.join(format!("covers/{name}.png")), b"none").unwrap();
        }
        let mut beside = BesideGames::with_store(Some(folder.path().join("store")));
        let mut cover = |game: &str| {
            (beside.for_game(&system.join(game)).into_iter())
                .find(|picture| picture.kind == AssetKind::CoverFront)
                .map(|picture| picture.path)
        };
        assert_eq!(cover("one.zip"), Some(system.join("assets/covers/one.png")));
        assert_eq!(cover("two.zip"), None);
        assert_eq!(cover("three.zip"), Some(system.join("covers/three.png")));
        // The files themselves are left alone.
        assert!(system.join("covers/two.png").is_file());
    }

    #[test]
    fn one_picture_under_unrelated_titles_is_shown_for_none_of_them() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("nes");
        let covers = system.join("covers");
        let save = |name: &str, bytes: &[u8]| {
            touch(&covers.join(name));
            std::fs::write(covers.join(name), bytes).unwrap();
        };
        // One picture for four games; for one of them another folder has one
        // too, which is as likely to be a guess.
        for name in ["Diveman (Asia).png", "Five Kids.png", "Gardman (China).png"] {
            save(name, b"same");
        }
        save("Wonder Rabbit.png", b"same");
        touch(&system.join("media/covers/Wonder Rabbit.png"));
        // As long, but another picture.
        save("Monster Brother.png", b"mine");
        // One game under three names, versions, and arcade sets.
        for name in [
            "Catrap (USA).png",
            "Pitman (Japan).png",
            "Cat Walk (World).png",
        ] {
            save(name, b"three");
        }
        for name in ["puckman.png", "pacman.png", "hangly.png", "piranha.png"] {
            save(name, b"arcade");
        }
        for number in 1..6 {
            save(&format!("Big Race {number} (Europe).png"), b"series");
            save(&format!("Game {number}0.png"), b"numbers");
        }
        let store = folder.path().join("store");
        let check = |reused: bool| {
            let mut beside = BesideGames::with_store(Some(store.clone()));
            let mut cover = |game: &str| {
                let found = beside.for_game(&system.join(format!("{game}.nes")));
                found.first().map(|picture| picture.path.clone())
            };
            for game in [
                "Diveman (Asia)",
                "Five Kids",
                "Gardman (China)",
                "Wonder Rabbit",
            ] {
                assert_eq!(cover(game), None, "{game}");
            }
            let mut asked = BesideGames::with_store(Some(store.clone()));
            asked.for_game(&system.join("Five Kids.nes"));
            assert_eq!(asked.set_aside, Some(covers.join("Five Kids.png")));
            asked.for_game(&system.join("Monster Brother.nes"));
            assert_eq!(asked.set_aside, None);
            for game in [
                "Monster Brother",
                "Catrap (USA)",
                "Pitman (Japan)",
                "puckman",
                "piranha",
                "Big Race 3 (Europe)",
                "Game 30",
            ] {
                assert!(cover(game).is_some(), "{game}");
            }
            assert_eq!(beside.reused > 0, reused);
        };
        check(false);
        // The same from the kept listing, and the files are left alone.
        check(true);
        assert!(covers.join("Five Kids.png").is_file());
        // A listing that an older version kept is compared once.
        let changed = changed_at(&covers).unwrap();
        let mut kept = read_kept(&store, &covers, changed, &[]).unwrap();
        assert_eq!(kept.of_other_games.take().unwrap().len(), 4);
        keep(&store, &covers, changed, &kept);
        check(true);
        let kept = read_kept(&store, &covers, changed, &[]).unwrap();
        assert_eq!(kept.of_other_games.unwrap().len(), 4);
    }

    #[test]
    fn a_screenshot_under_unrelated_titles_is_shown_for_none_of_them() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("nes");
        let save = |place: &str, bytes: &[u8]| {
            touch(&system.join(place));
            std::fs::write(system.join(place), bytes).unwrap();
        };
        let games = ["Diveman", "Five Kids", "Wonder Rabbit", "Monster Brother"];
        for game in games {
            save(&format!("screenshots/{game} (Asia).jpg"), b"same");
            save(&format!("covers/{game} (Asia).png"), game.as_bytes());
        }
        // Another folder has one too, which is as likely to be a guess.
        save("media/screenshots/Five Kids (Asia).jpg", b"other");
        save("screenshots/Felix Cat (World).jpg", b"cats");
        let store = folder.path().join("store");
        // The second time from the kept listing.
        for _ in 0..2 {
            let mut beside = BesideGames::with_store(Some(store.clone()));
            let mut kinds = |game: &str| -> Vec<AssetKind> {
                let found = beside.for_game(&system.join(format!("{game}.nes")));
                found.iter().map(|picture| picture.kind).collect()
            };
            for game in games {
                let found = kinds(&format!("{game} (Asia)"));
                assert_eq!(found, [AssetKind::CoverFront], "{game}");
            }
            assert_eq!(kinds("Felix Cat (World)"), [AssetKind::Screenshot]);
            // Only a cover is offered for choosing.
            assert_eq!(beside.set_aside, None);
            beside.for_game(&system.join("Diveman (Asia).nes"));
            let aside = system.join("screenshots/Diveman (Asia).jpg");
            assert_eq!(beside.screenshot_set_aside, Some(aside));
            // In a folder with such a name, but with its own picture.
            let own = system.join("Diveman (Asia)/Felix Cat (World).nes");
            let found = beside.for_game(&own);
            let shown = system.join("screenshots/Felix Cat (World).jpg");
            assert_eq!(found.last().map(|picture| &picture.path), Some(&shown));
            assert_eq!(beside.screenshot_set_aside, None);
        }
    }

    #[test]
    fn a_picture_named_after_the_game_is_found_where_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("snes");
        touch(&system.join("Game One (USA).sfc"));
        touch(&system.join("covers/Game One (USA).png"));
        touch(&system.join("covers/Other Game.png"));
        touch(&system.join("media/screenshots/Game One (USA).jpg"));
        touch(&system.join("manuals/Game One (USA).pdf"));
        touch(&system.join("covers/Game One (USA).txt"));
        let mut beside = BesideGames::with_store(None);
        let found = beside.for_game(&system.join("Game One (USA).sfc"));
        let kinds: Vec<AssetKind> = found.iter().map(|picture| picture.kind).collect();
        assert_eq!(kinds.len(), 2, "{found:?}");
        assert!(kinds.contains(&AssetKind::CoverFront));
        assert!(kinds.contains(&AssetKind::Screenshot));
        assert!(
            found
                .iter()
                .all(|picture| picture.path.starts_with(&system))
        );
        assert!(found[0].detail.contains("likely"));
        assert!(beside.for_game(&system.join("No Picture.sfc")).is_empty());
    }

    #[test]
    fn a_game_in_its_own_folder_finds_the_system_folders_pictures() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("psx");
        touch(&system.join("Big Game/Big Game (Disc 1).cue"));
        touch(&system.join("covers/Big Game.png"));
        let mut beside = BesideGames::with_store(None);
        let found = beside.for_game(&system.join("Big Game/Big Game (Disc 1).cue"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path, system.join("covers/Big Game.png"));
    }

    #[test]
    fn a_shelf_of_games_does_not_lend_them_its_name() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("ps3");
        for cover in [
            "packages",
            "First Game",
            "Macro Wars",
            "Octo Story",
            "Ys II (Maker)",
        ] {
            touch(&system.join(format!("covers/{cover}.png")));
        }
        let games = [
            "packages/First Game.pkg",
            "packages/Second Game.pkg",
            "Macro Wars/Macro (1985)[a].7z",
            "Macro Wars/Macro Wars (1986).7z",
            "Octo Story/CUSA00001 (Disc 1).pkg",
            "Octo Story/CUSA00001 (Disc 2).pkg",
            "Ys II (Maker)/YsII (1988).7z",
            "Ys II (Maker)/Demo.7z",
        ]
        .map(|game| system.join(game));
        let mut beside =
            BesideGames::with_store(None).among(games.iter().map(|game| game.as_path()));
        let found = games.each_ref().map(|game| {
            let found = beside.for_game(game);
            found
                .first()
                .map(|picture| stem_of(&picture.path).unwrap().to_owned())
        });
        assert_eq!(
            found.each_ref().map(Option::as_deref),
            [
                Some("First Game"),
                None,
                Some("Macro Wars"),
                Some("Macro Wars"),
                Some("Octo Story"),
                Some("Octo Story"),
                Some("Ys II (Maker)"),
                None,
            ]
        );
    }

    #[test]
    fn a_pass_that_must_not_wait_uses_only_what_was_kept() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("zxs");
        let store = folder.path().join("store");
        touch(&system.join("Game.tap"));
        touch(&system.join("covers/Game.png"));
        let game = system.join("Game.tap");
        let quick = |store: &Path| BesideGames::with_store(Some(store.to_path_buf())).kept_only();
        let mut first = quick(&store);
        assert!(first.for_game(&game).is_empty());
        assert_eq!((first.reused, first.listed), (0, 0));
        // The later pass lists it and keeps the listing.
        let mut later = BesideGames::with_store(Some(store.clone()));
        assert_eq!(later.for_game(&game).len(), 1);
        later.remember_folders();
        let mut second = quick(&store);
        assert_eq!(second.for_game(&game).len(), 1);
        assert_eq!((second.waiting, second.reused), (0, 1));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_offered_as_a_picture() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("gb");
        touch(&system.join("Linked.gb"));
        touch(&folder.path().join("elsewhere.png"));
        std::fs::create_dir_all(system.join("covers")).unwrap();
        std::os::unix::fs::symlink(
            folder.path().join("elsewhere.png"),
            system.join("covers/Linked.png"),
        )
        .unwrap();
        let mut beside = BesideGames::with_store(None);
        assert!(beside.for_game(&system.join("Linked.gb")).is_empty());
    }

    #[test]
    fn an_unchanged_folder_is_not_listed_again_and_a_changed_one_is() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("zxs");
        let store = folder.path().join("store");
        for number in 0..70 {
            touch(&system.join(format!("covers/Game {number}.png")));
        }
        touch(&system.join("Game 3.tap"));
        let mut first = BesideGames::with_store(Some(store.clone()));
        assert_eq!(first.for_game(&system.join("Game 3.tap")).len(), 1);
        assert_eq!((first.listed, first.reused), (1, 0));

        let mut second = BesideGames::with_store(Some(store.clone()));
        assert_eq!(second.for_game(&system.join("Game 3.tap")).len(), 1);
        assert_eq!((second.listed, second.reused), (0, 1));

        // A new picture changes the folder's own time: it is listed again.
        touch(&system.join("New Game.tap"));
        let covers = system.join("covers");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        touch(&covers.join("New Game.png"));
        std::fs::File::open(&covers)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let mut third = BesideGames::with_store(Some(store));
        assert_eq!(third.for_game(&system.join("New Game.tap")).len(), 1);
        assert_eq!((third.listed, third.reused), (1, 0));
    }

    #[test]
    fn a_rename_emuwiz_made_is_followed_and_any_other_change_is_listed_again() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("zxs");
        let store = folder.path().join("store");
        let covers = system.join("covers");
        touch(&covers.join("Old.png"));
        touch(&covers.join("Other.png"));
        let count = |names: &[&str]| {
            let mut beside = BesideGames::with_store(Some(store.clone()));
            let found: Vec<usize> = names
                .iter()
                .map(|name| beside.for_game(&system.join(name)).len())
                .collect();
            (found, beside.listed, beside.reused)
        };
        assert_eq!(count(&["Old.tap"]), (vec![1], 1, 0));

        let at = |seconds: u64| {
            let time = std::time::SystemTime::now() + std::time::Duration::from_secs(seconds);
            std::fs::File::open(&covers)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        let renames = vec![(covers.join("Old.png"), covers.join("New.png"))];
        let before = BeforeRenames::note_in(store.clone(), &renames).unwrap();
        std::fs::rename(&renames[0].0, &renames[0].1).unwrap();
        at(5);
        before.made(&renames);
        let all = ["Old.tap", "New.tap", "Other.tap"];
        assert_eq!(count(&all), (vec![0, 1, 1], 0, 1));

        // Somebody else changed the folder: the record no longer leads here.
        touch(&covers.join("Added.png"));
        at(10);
        assert_eq!(count(&["New.tap", "Added.tap"]), (vec![1, 1], 1, 0));
    }

    #[test]
    fn a_game_in_a_mounted_collection_finds_the_system_folders_pictures() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("gba");
        let store = folder.path().join("store");
        let mount = system.join("ratarmount");
        touch(&system.join("covers/Deep Game.png"));
        touch(&system.join("covers/ratarmount.png"));
        let deep = mount.join("Some Collection/Deep Game.gba");
        // The mount is not there at all: only its place is known.
        let mut full = BesideGames::with_store(Some(store.clone()));
        assert!(full.for_game(&deep).is_empty());
        full.mounts.insert(mount.clone());
        assert_eq!(full.for_game(&deep).len(), 1);
        // The mount's own name is never taken for a game's.
        assert!(full.for_game(&mount.join("Other.gba")).is_empty());
        // An archive shown as a folder of its own.
        let inside = mount.join("Deep Game.zip/DATA.000");
        assert_eq!(full.for_game(&inside).len(), 1);
        full.remember_folders();
        // The next start still knows, with the mount gone.
        let mut quick = BesideGames::with_store(Some(store)).kept_only();
        assert_eq!(quick.for_game(&deep).len(), 1);
        assert_eq!(quick.listed, 0);
    }

    #[test]
    fn every_folder_looked_for_has_a_kind() {
        for name in PICTURE_FOLDERS {
            assert!(kind_of(Path::new(name)).is_some(), "{name}");
        }
        assert!(PICTURE_FOLDERS.contains(&"wheels"));
    }

    #[test]
    fn a_mount_named_like_a_picture_folder_is_never_listed() {
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("psx");
        let mount = system.join("media");
        touch(&mount.join("covers/Game.png"));
        let mut beside = BesideGames::with_store(None);
        beside.mounts.insert(mount);
        assert!(beside.for_game(&system.join("Game.cue")).is_empty());
        assert_eq!(beside.listed, 0);
    }

    #[test]
    fn a_remembered_mount_that_is_an_ordinary_folder_now_is_forgotten() {
        let folder = tempfile::tempdir().unwrap();
        let store = folder.path().join("store");
        let used = folder.path().join("gb/was-a-mount");
        let waiting = folder.path().join("gba/ratarmount");
        touch(&used.join("Game.gb"));
        std::fs::create_dir_all(&waiting).unwrap();
        let gone = folder.path().join("psx/ratarmount");
        let mut beside = BesideGames::with_store(Some(store.clone()));
        beside.mounts.extend([used, waiting.clone(), gone.clone()]);
        beside.remember_folders();
        assert_eq!(read_mounts(&store), BTreeSet::from([waiting, gone]));
    }

    #[test]
    fn a_game_whose_folder_is_away_was_not_looked_beside() {
        let store = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        let mut beside = BesideGames::with_store(Some(store.path().to_path_buf()));
        let game = system.path().join("Game.gb");
        beside.for_game(&game);
        assert!(beside.looked_beside(&game));
        let away = system.path().join("unplugged/Game.gb");
        beside.for_game(&away);
        assert!(!beside.looked_beside(&away));
    }
}
