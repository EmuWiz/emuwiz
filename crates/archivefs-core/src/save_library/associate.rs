//! Which library game a group of saves belongs to, and how that is known.
//!
//! Strongest first: the disc code EmuWiz verified inside the library's game
//! file; a disc check the person asked for; the exact game file the emulator
//! recorded; the person's own choice; a matching name. A name never confirms.

use super::storage::{MountWatch, Mounts, Place, Storage};
use super::{EntryKind, GameSaves, SaveLibrary, path_text, plain_code};
use crate::game_identity::{IdentityKind, IdentityStatus, inspect_game_identity};
use crate::memory_card_manager::CardPlatform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// What is needed to know about a game in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryGame {
    pub id: i64,
    pub title: String,
    pub path: PathBuf,
    pub platform: CardPlatform,
    /// Disc codes EmuWiz verified inside the game file.
    pub verified_codes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Strength {
    NotInLibrary,
    PossibleByName,
    SuggestedByCatalogue,
    ChosenByYou,
    RecordedByEmulator,
    DiscChecked,
    DiscVerified,
}

impl Strength {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInLibrary => "Not matched to a library game",
            Self::PossibleByName => "Possible match by name",
            Self::SuggestedByCatalogue => "Suggested, not confirmed",
            Self::ChosenByYou => "Linked by you",
            Self::RecordedByEmulator => "Emulator recorded this game file",
            Self::DiscChecked => "Disc code checked",
            Self::DiscVerified => "Disc code matches",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::NotInLibrary => {
                "EmuWiz knows no game in your library with this disc code or name. If you have it, find it below and check its disc, or link it."
            }
            Self::PossibleByName => {
                "Only the name matches. Check the disc to confirm, or link the game yourself."
            }
            Self::SuggestedByCatalogue => {
                "RetroArch's game lists connect this disc code with these games. EmuWiz has not confirmed it: check the disc, or link the game yourself."
            }
            Self::ChosenByYou => "You linked these saves to this game. EmuWiz has not checked it.",
            Self::RecordedByEmulator => {
                "The emulator wrote this exact game file into the save state."
            }
            Self::DiscChecked => {
                "EmuWiz read the disc code inside the game file, and it is the code in the save."
            }
            Self::DiscVerified => {
                "The disc code in the save is the one EmuWiz verified inside the game file."
            }
        }
    }

    /// Anything better than a suggestion.
    pub fn is_link(self) -> bool {
        self > Self::SuggestedByCatalogue
    }
}

/// One file in the library that these saves may belong to. Copies of a game
/// are judged one by one: what is known of one says nothing of another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GameCopy {
    pub id: i64,
    pub strength: Strength,
    pub storage: Storage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Association {
    /// The best of the copies.
    pub strength: Strength,
    /// Matched copies before suggestions, then local before remote.
    pub copies: Vec<GameCopy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CheckedDisc {
    size: u64,
    modified_unix: i64,
    inode: u64,
    device: u64,
    code: String,
}

/// Links the person made and discs they had checked. EmuWiz's own small file;
/// it holds nothing of the saves themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Links {
    format_version: u32,
    /// Group key to game file.
    #[serde(with = "path_text::values")]
    chosen: BTreeMap<String, PathBuf>,
    /// Files on local storage.
    #[serde(with = "path_text::keys")]
    checked: BTreeMap<PathBuf, CheckedDisc>,
    /// Files on other storage, with the mount they were read from. Such
    /// storage cannot show that a file was replaced, and asking it can hang,
    /// so these last only until anything is mounted or unmounted, and are
    /// never saved.
    #[serde(skip)]
    this_session: BTreeMap<PathBuf, (u64, MountWatch, String)>,
}

const LINKS_VERSION: u32 = 1;
const MAX_LINKS_BYTES: u64 = 8 * 1024 * 1024;

impl Links {
    /// `<data dir>/save-manager/links.json`.
    pub fn default_path() -> crate::Result<PathBuf> {
        Ok(crate::app_dirs::data_dir()?.join("save-manager/links.json"))
    }

    /// Missing is empty. Unreadable is an error, so it is never overwritten.
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Ok(meta) if meta.is_file() && meta.len() <= MAX_LINKS_BYTES => {}
            _ => return Err(format!("{} cannot be read", path.display())),
        }
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        let links: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{} is damaged: {error}", path.display()))?;
        if links.format_version != LINKS_VERSION {
            return Err(format!(
                "{} was written by another version of EmuWiz",
                path.display()
            ));
        }
        Ok(links)
    }

    /// Written beside the old file, then renamed over it.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let folder = path.parent().ok_or("no folder for the links file")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(|error| error.to_string())?;
        let links = Self {
            format_version: LINKS_VERSION,
            ..self.clone()
        };
        let text = serde_json::to_vec_pretty(&links).map_err(|error| error.to_string())?;
        let work = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&work)
            .and_then(|mut file| {
                file.write_all(&text)?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&work, path));
        if let Err(error) = written {
            let _ = fs::remove_file(&work);
            return Err(error.to_string());
        }
        Ok(())
    }

    /// Saves over `known`, what the file was last seen to hold. Anything else
    /// there now is kept instead.
    pub fn save_over(&self, known: &Self, path: &Path) -> Result<(), String> {
        let now = Self::load(path)?;
        if now.chosen != known.chosen || now.checked != known.checked {
            return Err(format!(
                "{} is not as it was when it was read; choose “Look again”",
                path.display()
            ));
        }
        self.save(path)
    }

    /// Keeps what `before` was told this session, when the file is read again.
    pub fn keep_session(&mut self, before: &Self) {
        self.this_session = before.this_session.clone();
    }

    pub fn choose(&mut self, game: &GameSaves, file: &Path) {
        self.chosen.insert(game.key(), file.to_path_buf());
    }

    pub fn unlink(&mut self, game: &GameSaves) {
        self.chosen.remove(&game.key());
    }

    pub fn chosen(&self, game: &GameSaves) -> Option<&Path> {
        self.chosen.get(&game.key()).map(PathBuf::as_path)
    }

    /// Remembers what [`check_disc`] read, for that one file as it was and
    /// where it was. False if it cannot be told to be the same later.
    pub fn remember(&mut self, check: &DiscCheck) -> bool {
        self.checked.remove(&check.path);
        self.this_session.remove(&check.path);
        match (check.place.storage, check.place.mount_id, &check.watch) {
            (Storage::Local, ..) => {
                self.checked.insert(
                    check.path.clone(),
                    CheckedDisc {
                        size: check.size,
                        modified_unix: check.modified_unix,
                        inode: check.inode,
                        device: check.device,
                        code: check.code.clone(),
                    },
                );
                true
            }
            (_, Some(mount), Some(watch)) if !watch.changed() => {
                // One that saw as much, and for longer, will do for all.
                let shared = self
                    .this_session
                    .values()
                    .map(|(_, shared, _)| shared)
                    .find(|shared| !shared.changed());
                let watch = shared.unwrap_or(watch).clone();
                let known = (mount, watch, check.code.clone());
                self.this_session.insert(check.path.clone(), known);
                true
            }
            _ => false,
        }
    }

    /// Forgets results from other storage once anything was mounted or
    /// unmounted. True if there were any.
    pub fn forget_lapsed(&mut self) -> bool {
        let before = self.this_session.len();
        self.this_session
            .retain(|_, (_, watch, _)| !watch.changed());
        self.this_session.len() != before
    }

    /// The code read from `path`, if it is still the file that was checked,
    /// on the storage it was on. Looks at local files only.
    fn checked_code(&self, path: &Path, mounts: &Mounts) -> Option<&str> {
        // Kept by an earlier version, which looked at the cue sheet alone.
        if not_checkable(path).is_some() {
            return None;
        }
        if let Some((mount, watch, code)) = self.this_session.get(path) {
            return (!watch.changed() && mounts.place(path).mount_id == Some(*mount))
                .then_some(code.as_str());
        }
        let checked = self.checked.get(path)?;
        if mounts.place(path).storage != Storage::Local {
            return None;
        }
        let meta = fs::metadata(path).ok()?;
        (meta.len() == checked.size
            && meta.mtime() == checked.modified_unix
            && meta.ino() == checked.inode
            && meta.dev() == checked.device)
            .then_some(checked.code.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscCheck {
    /// Not part of a reader's answer.
    #[serde(skip)]
    pub path: PathBuf,
    pub code: String,
    /// Where the file was while it was read.
    pub place: Place,
    /// Started before the file was looked at, for storage that is not local.
    #[serde(skip)]
    pub(super) watch: Option<MountWatch>,
    size: u64,
    modified_unix: i64,
    inode: u64,
    device: u64,
}

/// Why this file cannot be checked: the disc of a cue sheet is in other files,
/// and a check reads, names and remembers exactly one.
pub fn not_checkable(path: &Path) -> Option<&'static str> {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"))
        .then_some(
            "a .cue file cannot be checked: its disc is in other files, which EmuWiz does not keep track of yet",
        )
}

/// Reads the disc code inside one game file, as EmuWiz's identity inspection
/// verifies it. The game file is only read. `Err` says why there is none.
/// `shown` is the storage the person was told: a file now elsewhere is not read.
pub fn check_disc(
    platform: CardPlatform,
    path: &Path,
    shown: Storage,
) -> Result<DiscCheck, String> {
    check_disc_on(platform, path, shown, Mounts::live)
}

fn check_disc_on(
    platform: CardPlatform,
    path: &Path,
    shown: Storage,
    mounts: impl Fn() -> Mounts,
) -> Result<DiscCheck, String> {
    if let Some(why) = not_checkable(path) {
        return Err(why.into());
    }
    let place = mounts().place(path);
    if place.storage != shown {
        return Err(format!(
            "it was listed as {}, and is now {}; look again first",
            shown.label(),
            place.storage.label()
        ));
    }
    let before = fs::metadata(path).map_err(|error| error.to_string())?;
    let (hint, kind) = match platform {
        CardPlatform::PlayStation => ("PSX", IdentityKind::Ps1Serial),
        CardPlatform::PlayStation2 => ("PS2", IdentityKind::Ps2Serial),
    };
    // A library game reached through a link (the file, or a followed folder
    // above it) is read through the library-link gate, as the scanner read
    // it; `place` above already names the storage the link leads to. `path`
    // is always a library row here, never a path somebody typed.
    let report = if crate::scan_links::runs_through_link(path) {
        crate::game_identity::inspect_game_identity_in_roots(
            path,
            Some(hint),
            &crate::scan_links::library_link_roots(path),
        )
    } else {
        inspect_game_identity(path, Some(hint))
    };
    let code = report
        .evidence
        .iter()
        .find(|evidence| evidence.kind == kind && evidence.status == IdentityStatus::Verified)
        .and_then(|evidence| evidence.value.clone())
        .ok_or_else(|| {
            format!(
                "EmuWiz could not read a {} disc code in it",
                platform.label()
            )
        })?;
    let after = fs::metadata(path).map_err(|error| error.to_string())?;
    if (before.len(), before.mtime(), before.ino()) != (after.len(), after.mtime(), after.ino()) {
        return Err("the file changed while it was read".into());
    }
    if mounts().place(path) != place {
        return Err("its storage changed while it was read".into());
    }
    Ok(DiscCheck {
        path: path.to_path_buf(),
        code,
        place,
        watch: None,
        size: after.len(),
        modified_unix: after.mtime(),
        inode: after.ino(),
        device: after.dev(),
    })
}

/// A title reduced to what two spellings of it share: no bracketed tags, no
/// punctuation, no case, no leading or trailing article.
pub fn plain_title(title: &str) -> String {
    let mut depth = 0u32;
    let mut text = String::new();
    for character in title.chars() {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => text.push(character),
            _ => {}
        }
    }
    let lower = text.to_lowercase();
    let lower = lower.trim();
    let lower = lower
        .strip_prefix("the ")
        .or_else(|| lower.strip_suffix(", the"))
        .unwrap_or(lower);
    lower
        .replace(", the -", " -")
        .chars()
        .filter(|character| character.is_alphanumeric())
        .collect()
}

/// The names this group goes by: what games and emulators wrote, and the name
/// of a per-game card (`Title (Region)_1.mcd`).
fn names(library: &SaveLibrary, game: &GameSaves) -> Vec<String> {
    let mut names = vec![plain_title(&game.title)];
    for index in &game.entries {
        let entry = &library.entries[*index];
        if let Some(title) = &entry.title {
            names.push(plain_title(title));
        }
        if matches!(entry.kind, EntryKind::CardSave { .. })
            && let Some(stem) = entry.source.file_stem().and_then(|stem| stem.to_str())
        {
            let stem = stem
                .strip_suffix("_1")
                .or_else(|| stem.strip_suffix("_2"))
                .unwrap_or(stem);
            names.push(plain_title(stem));
        }
    }
    // Too short to mean anything ("007" would match a whole series).
    names.retain(|name| name.chars().count() >= 4);
    names.sort();
    names.dedup();
    names
}

/// The library as [`associate`] needs it, prepared once.
pub struct LibraryIndex<'a> {
    games: &'a [LibraryGame],
    by_code: BTreeMap<(&'static str, String), Vec<usize>>,
    by_path: BTreeMap<&'a Path, usize>,
    by_title: BTreeMap<(&'static str, String), Vec<usize>>,
    /// Position to the code its disc was checked to have.
    checked: BTreeMap<usize, String>,
    mounts: Mounts,
}

/// Whether saves with `code` may be tied to `game` at all: not if its disc
/// code, verified or checked, is known to be another.
pub fn may_belong(code: &str, game: &LibraryGame, checked: Option<&str>) -> bool {
    let code = plain_code(code);
    let mut known = game.verified_codes.iter().map(|known| plain_code(known));
    (game.verified_codes.is_empty() || known.any(|known| known == code))
        && checked.is_none_or(|checked| plain_code(checked) == code)
}

impl<'a> LibraryIndex<'a> {
    /// Game id to the code its disc was checked to have.
    pub fn checked_codes(&self) -> impl Iterator<Item = (i64, &str)> {
        self.checked
            .iter()
            .map(|(at, code)| (self.games[*at].id, code.as_str()))
    }

    pub fn new(games: &'a [LibraryGame], links: &Links, mounts: Mounts) -> Self {
        let mut index = Self {
            games,
            by_code: BTreeMap::new(),
            by_path: BTreeMap::new(),
            by_title: BTreeMap::new(),
            checked: BTreeMap::new(),
            mounts,
        };
        for (position, game) in games.iter().enumerate() {
            let platform = game.platform.label();
            for code in &game.verified_codes {
                index
                    .by_code
                    .entry((platform, plain_code(code)))
                    .or_default()
                    .push(position);
            }
            if let Some(code) = links.checked_code(&game.path, &index.mounts) {
                index.checked.insert(position, plain_code(code));
            }
            index.by_path.insert(&game.path, position);
            index
                .by_title
                .entry((platform, plain_title(&game.title)))
                .or_default()
                .push(position);
        }
        index
    }
}

pub fn associate(
    library: &SaveLibrary,
    game: &GameSaves,
    index: &LibraryIndex<'_>,
    links: &Links,
) -> Association {
    let platform = game.platform.label();
    // Saves with no code at all share one group; nothing ties them to a game.
    let Some(code) = game.product_code.as_deref().map(plain_code) else {
        return Association {
            strength: Strength::NotInLibrary,
            copies: Vec::new(),
        };
    };
    let key = (platform, code);
    // A file the library knows under this console, whose disc code is not
    // already known to be a different one.
    let usable = |at: &usize| {
        let candidate = &index.games[*at];
        candidate.platform == game.platform
            && candidate.verified_codes.is_empty()
            && index.checked.get(at).is_none_or(|code| *code == key.1)
    };
    let at_path = |path: &Path| index.by_path.get(path).copied();
    let titled = |name: String| {
        index
            .by_title
            .get(&(platform, name))
            .into_iter()
            .flatten()
            .copied()
    };
    let mut found: BTreeMap<usize, Strength> = BTreeMap::new();
    let mut add = |at: usize, strength: Strength| {
        let known = found.entry(at).or_insert(strength);
        *known = (*known).max(strength);
    };
    for name in names(library, game) {
        titled(name)
            .filter(&usable)
            .for_each(|at| add(at, Strength::PossibleByName));
    }
    for name in library.catalogue.names.get(&key).into_iter().flatten() {
        titled(plain_title(name))
            .filter(&usable)
            .for_each(|at| add(at, Strength::SuggestedByCatalogue));
    }
    for file in library.catalogue.files.get(&key).into_iter().flatten() {
        if let Some(at) = at_path(file).filter(&usable) {
            add(at, Strength::SuggestedByCatalogue);
        }
    }
    if let Some(at) = links.chosen(game).and_then(at_path).filter(&usable) {
        add(at, Strength::ChosenByYou);
    }
    for at in &game.entries {
        if let EntryKind::State {
            game_file: Some(file),
            ..
        } = &library.entries[*at].kind
            && let Some(at) = at_path(file).filter(&usable)
        {
            add(at, Strength::RecordedByEmulator);
        }
    }
    // One file cannot be two games: where the check and the verified code
    // disagree, neither confirms anything.
    let agreed = |at: &usize| {
        let checked = index.checked.get(at).map(String::as_str);
        may_belong(&key.1, &index.games[*at], checked)
    };
    for (at, code) in &index.checked {
        if *code == key.1 && index.games[*at].platform == game.platform && agreed(at) {
            add(*at, Strength::DiscChecked);
        }
    }
    for at in index.by_code.get(&key).into_iter().flatten() {
        if agreed(at) {
            add(*at, Strength::DiscVerified);
        }
    }
    let mut copies: Vec<GameCopy> = found
        .into_iter()
        .map(|(at, strength)| GameCopy {
            id: index.games[at].id,
            strength,
            storage: index.mounts.place(&index.games[at].path).storage,
        })
        .collect();
    // A local suggestion comes before a better-supported remote one.
    copies.sort_by_key(|copy| {
        (
            !copy.strength.is_link(),
            copy.storage,
            std::cmp::Reverse(copy.strength),
        )
    });
    Association {
        strength: copies
            .iter()
            .map(|copy| copy.strength)
            .max()
            .unwrap_or(Strength::NotInLibrary),
        copies,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::save_library) fn checked(path: &Path, code: &str, mounts: &Mounts) -> DiscCheck {
        let meta = fs::metadata(path).unwrap();
        DiscCheck {
            path: path.to_path_buf(),
            code: code.into(),
            place: mounts.place(path),
            watch: Some(MountWatch::quiet()),
            size: meta.len(),
            modified_unix: meta.mtime(),
            inode: meta.ino(),
            device: meta.dev(),
        }
    }

    #[test]
    fn a_file_now_on_other_storage_than_shown_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.chd");
        fs::write(&path, b"x").unwrap();
        let mounts = || Mounts::parse(b"1 1 0:1 / / rw - ext4 /dev/a rw\n");
        let check = |shown| check_disc_on(CardPlatform::PlayStation, &path, shown, mounts);
        assert!(check(Storage::Remote).unwrap_err().contains("look again"));
        assert!(check(Storage::Local).unwrap_err().contains("disc code"));
        fs::remove_file(&path).unwrap();
        assert!(check(Storage::Local).unwrap_err().contains("look again"));
    }

    /// A minimal PS1 disc image whose SYSTEM.CNF boots `SLUS_123.45`.
    fn ps1_iso() -> Vec<u8> {
        const SECTOR: usize = 2_048;
        fn record(name: &[u8], extent: u32, size: u32, directory: bool) -> Vec<u8> {
            let length = 33 + name.len() + usize::from(name.len().is_multiple_of(2));
            let mut record = vec![0_u8; length];
            record[0] = length as u8;
            record[2..6].copy_from_slice(&extent.to_le_bytes());
            record[6..10].copy_from_slice(&extent.to_be_bytes());
            record[10..14].copy_from_slice(&size.to_le_bytes());
            record[14..18].copy_from_slice(&size.to_be_bytes());
            record[25] = if directory { 2 } else { 0 };
            record[28..30].copy_from_slice(&1_u16.to_le_bytes());
            record[30..32].copy_from_slice(&1_u16.to_be_bytes());
            record[32] = name.len() as u8;
            record[33..33 + name.len()].copy_from_slice(name);
            record
        }
        let mut iso = vec![0_u8; 24 * SECTOR];
        for (sector, kind) in [(16, 1_u8), (17, 255)] {
            iso[sector * SECTOR] = kind;
            iso[sector * SECTOR + 1..sector * SECTOR + 6].copy_from_slice(b"CD001");
            iso[sector * SECTOR + 6] = 1;
        }
        let root = record(&[0], 20, SECTOR as u32, true);
        iso[16 * SECTOR + 156..16 * SECTOR + 156 + root.len()].copy_from_slice(&root);
        let cnf = b"BOOT = cdrom:\\SLUS_123.45;1\r\nTCB = 4\r\n";
        let cnf_record = record(b"SYSTEM.CNF;1", 21, cnf.len() as u32, false);
        iso[20 * SECTOR..20 * SECTOR + cnf_record.len()].copy_from_slice(&cnf_record);
        iso[21 * SECTOR..21 * SECTOR + cnf.len()].copy_from_slice(cnf);
        let program = record(b"SLUS_123.45;1", 22, 12, false);
        let at = 20 * SECTOR + cnf_record.len();
        iso[at..at + program.len()].copy_from_slice(&program);
        iso[22 * SECTOR..22 * SECTOR + 12].copy_from_slice(b"PS-X EXE\0\0\0\0");
        iso
    }

    #[test]
    fn a_linked_library_game_is_checked_and_its_storage_is_where_the_link_leads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (elsewhere, library) = (root.join("elsewhere"), root.join("library"));
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(&library).unwrap();
        fs::write(elsewhere.join("game.iso"), ps1_iso()).unwrap();
        let link = library.join("game.iso");
        std::os::unix::fs::symlink(elsewhere.join("game.iso"), &link).unwrap();

        // On local storage: the disc code is read through the link, and the
        // check is recorded under the library's own path.
        let local = || Mounts::parse(b"1 1 0:1 / / rw - ext4 /dev/a rw\n");
        let check = check_disc_on(CardPlatform::PlayStation, &link, Storage::Local, local).unwrap();
        assert_eq!(plain_code(&check.code), plain_code("SLUS-12345"));
        assert_eq!(check.path, link);

        // The link is on local disk, but leads to remote storage: it is never
        // called local, and is not read when it was shown as local.
        let table = format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - nfs server:/x rw\n",
            elsewhere.display()
        );
        let remote = || Mounts::parse(table.as_bytes());
        assert_eq!(remote().place(&link).storage, Storage::Remote);
        let refused = check_disc_on(CardPlatform::PlayStation, &link, Storage::Local, remote);
        assert!(refused.unwrap_err().contains("look again"));
    }
}
