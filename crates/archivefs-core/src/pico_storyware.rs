//! The picture book (Storyware) of a Sega Pico game.
//!
//! A Pico cartridge came with a printed book. PicoDrive can show a picture of
//! the open page: it looks for `<rom>_0.png` (the closed book) to
//! `<rom>_6.png` and `<rom>_pad.png` beside the ROM it was given, and changes
//! the picture itself when the player turns the page. A player's game folders
//! are read-only, so EmuWiz keeps its own copies of the pictures the player
//! chose, under its data folder, and puts them beside a temporary copy of the
//! ROM for one launch (the same private folder a zipped cartridge is played
//! from, removed when the game ends).
//!
//! Pictures are remembered by the game file's content, not its name or place.
//! [`live`] follows the page while the game runs.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::launch::unverified_media::{SEGA_PICO_PLATFORM, platform_media_identity_fresh};
use crate::manual_document::order::{PageGroup, compare_page_names, page_group};
use crate::zip_cartridge_stage::StagedCartridge;

pub mod live;
#[cfg(test)]
mod tests;

/// Open pages of the longest book the Pico knows, not counting the cover.
pub const LAST_PAGE: u8 = 6;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SIDE: u32 = 12_000;
/// Longest side of the copy EmuWiz keeps and shows.
const KEPT_SIDE: u32 = 2_400;
/// A folder with more files than this is not a folder of book pages.
const MAX_FOLDER_ENTRIES: usize = 4_096;
const BOOK_FILE: &str = "book.json";
/// Start of the names unreadable books are set aside under.
const ASIDE: &str = "book-aside-";

/// Where a picture belongs. The order is the order of the book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    /// The closed book: page 0 to the console.
    Cover,
    /// Open pages 1 to [`LAST_PAGE`].
    Page(u8),
    /// The sheet some games lay over the drawing pad.
    Pad,
}

impl Slot {
    /// Every place a picture can have, in order.
    pub fn all() -> impl Iterator<Item = Slot> {
        std::iter::once(Slot::Cover)
            .chain((1..=LAST_PAGE).map(Slot::Page))
            .chain(std::iter::once(Slot::Pad))
    }

    /// The place for a page number the console reports.
    pub fn for_page(page: u8) -> Option<Slot> {
        match page {
            0 => Some(Slot::Cover),
            1..=LAST_PAGE => Some(Slot::Page(page)),
            _ => None,
        }
    }

    pub fn label(self) -> String {
        match self {
            Slot::Cover => "Cover".into(),
            Slot::Page(n) => format!("Page {n}"),
            Slot::Pad => "Drawing pad".into(),
        }
    }

    /// What PicoDrive adds to the ROM's name.
    fn suffix(self) -> String {
        match self {
            Slot::Cover => "_0".into(),
            Slot::Page(n) => format!("_{n}"),
            Slot::Pad => "_pad".into(),
        }
    }

    /// The size PicoDrive draws this picture at. It scales without smoothing,
    /// so the picture is brought to this size beforehand.
    fn screen(self) -> (u32, u32) {
        match self {
            Slot::Pad => (320, 224),
            _ => (320, 160),
        }
    }
}

/// One kept picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    /// Content name of the kept copy.
    id: String,
    /// The file name the player chose, for telling pictures apart.
    pub original_name: String,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// The same for the same picture, however it was chosen.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Taller than an open book: probably one page, where the console's pen
    /// positions cover both open pages.
    pub fn looks_like_one_page(&self) -> bool {
        u64::from(self.width) * 10 < u64::from(self.height) * 13
    }
}

/// The pictures kept for one game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Book {
    pub pictures: BTreeMap<Slot, Picture>,
}

#[derive(Serialize, Deserialize)]
struct SavedBook {
    version: u32,
    pictures: Vec<(Slot, Picture)>,
}

/// What choosing pictures did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub book: Book,
    /// Files that were not used, each with the reason.
    pub left_out: Vec<String>,
}

/// The identity pictures are remembered under: the game file's content.
/// Reads the file (a cartridge, at most 16 MiB; larger files in part), so
/// never on the interface thread.
pub fn game_key(game: &Path) -> Option<String> {
    let identity = platform_media_identity_fresh(game, SEGA_PICO_PLATFORM)?;
    let digest = identity.game_key.rsplit(':').next()?;
    is_hex(digest, 16).then(|| digest.to_string())
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The picture files directly inside `folder`, in reading order.
pub fn pictures_in_folder(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let entries =
        fs::read_dir(folder).map_err(|error| format!("The folder could not be read: {error}"))?;
    let mut files = Vec::new();
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_FOLDER_ENTRIES {
            return Err("This folder holds too many files. Choose the folder that has only this game's book pages.".into());
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if is_picture_name(&path) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            files.push(path);
        }
    }
    if files.is_empty() {
        return Err("There are no PNG, JPEG or WebP pictures directly inside this folder.".into());
    }
    sort(&mut files);
    Ok(files)
}

/// Pictures in one folder that go together: one game's pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSet {
    /// What the file or folder names call the game.
    pub name: String,
    pub files: Vec<PathBuf>,
    pub fit: Fit,
}

/// How a set's name compares with a game's. Only ever a suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    Same,
    Similar,
    Other,
}

/// The sets of pages in `folder`, the ones named like `titles` first. One set
/// is simply this folder's pictures. A collection holds several games: files
/// named `<game>_0` to `<game>_6`, or one folder for each game. The player
/// chooses from those, because names in collections are often shortened.
pub fn page_sets(folder: &Path, titles: &[String]) -> Result<Vec<PageSet>, String> {
    let set = |name: String, files: Vec<PathBuf>| PageSet {
        fit: fit(&name, titles),
        name,
        files,
    };
    let here = pictures_in_folder(folder);
    let mut sets = Vec::new();
    match &here {
        Ok(files) => {
            let (named, pad, rest) = by_game(files);
            if named.len() < 2 {
                return Ok(vec![set(name_of(folder), files.clone())]);
            }
            if !rest.is_empty() {
                sets.push(set(name_of(folder), rest));
            }
            for (name, mut files) in named {
                if !files.iter().any(|file| stem_of(file).ends_with("_pad")) {
                    files.extend(pad.clone());
                }
                sets.push(set(name, files));
            }
        }
        Err(error) if !has_folder(folder) => return Err(error.clone()),
        Err(_) => {}
    }
    for (seen, entry) in fs::read_dir(folder)
        .map_err(|error| format!("The folder could not be read: {error}"))?
        .enumerate()
    {
        if seen >= MAX_FOLDER_ENTRIES {
            break;
        }
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if let Ok(files) = pictures_in_folder(&entry.path()) {
            sets.push(set(name, files));
        }
    }
    if sets.is_empty() {
        return here.map(|_| Vec::new());
    }
    sets.sort_by(|a, b| (a.fit, &a.name).cmp(&(b.fit, &b.name)));
    Ok(sets)
}

fn has_folder(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .take(MAX_FOLDER_ENTRIES)
            .flatten()
            .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
    })
}

/// Files named `<game>_<page>` by their game, the one drawing pad picture such
/// a collection shares, and the files named otherwise.
#[allow(clippy::type_complexity)]
fn by_game(files: &[PathBuf]) -> (Vec<(String, Vec<PathBuf>)>, Option<PathBuf>, Vec<PathBuf>) {
    // Names that differ only in capitals are one game.
    let mut games: BTreeMap<String, (String, Vec<PathBuf>)> = BTreeMap::new();
    let mut pad = None;
    let mut rest = Vec::new();
    for file in files {
        let stem = file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if stem.eq_ignore_ascii_case("pad") {
            pad = Some(file.clone());
        } else if let Some((game, page)) = stem.rsplit_once('_')
            && !game.is_empty()
            && (page.eq_ignore_ascii_case("pad")
                || (page.len() == 1 && page.parse().ok().and_then(Slot::for_page).is_some()))
        {
            games
                .entry(game.to_lowercase())
                .or_insert_with(|| (game.into(), Vec::new()))
                .1
                .push(file.clone());
        } else {
            rest.push(file.clone());
        }
    }
    (games.into_values().collect(), pad, rest)
}

/// What a game may be called in a collection of pages: its file name without
/// the notes in brackets, and the names inside the cartridge, which older
/// collections use. Reads the start of the game, so never on the interface
/// thread.
pub fn titles_of(game: &Path) -> Vec<String> {
    let mut titles = vec![
        game.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
    ];
    let zipped = game
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    let head = if zipped {
        crate::zip_cartridge_stage::zip_cartridge_member_head(game, SEGA_PICO_PLATFORM, 0x180)
            .map(|(_, head)| head)
    } else {
        crate::safe_read::open_regular_file_nonblocking(game, true)
            .ok()
            .and_then(|file| {
                let mut head = Vec::new();
                file.take(0x180).read_to_end(&mut head).ok()?;
                Some(head)
            })
    };
    for at in [0x120, 0x150] {
        if let Some(name) = head.as_deref().and_then(|head| head.get(at..at + 0x30))
            && name.is_ascii()
        {
            titles.push(String::from_utf8_lossy(name).trim().to_string());
        }
    }
    titles
}

/// Letters and digits only, without notes in brackets.
fn plain_name(name: &str) -> String {
    let name = name.split(['(', '[']).next().unwrap_or(name);
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn fit(name: &str, titles: &[String]) -> Fit {
    let name = plain_name(name);
    titles
        .iter()
        .map(|title| plain_name(title))
        .filter(|title| !title.is_empty() && !name.is_empty())
        .map(|title| {
            let (short, long) = if title.len() < name.len() {
                (&title, &name)
            } else {
                (&name, &title)
            };
            if short == long {
                Fit::Same
            } else if short.chars().count() >= 5 && long.contains(short.as_str()) {
                Fit::Similar
            } else {
                Fit::Other
            }
        })
        .min()
        .unwrap_or(Fit::Other)
}

fn is_picture_name(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    !name.starts_with('.')
        && path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        })
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn sort(files: &mut [PathBuf]) {
    files.sort_by(|a, b| compare_page_names(&name_of(a), &name_of(b)));
}

/// Where each chosen file probably belongs. PicoDrive's own names (`_0` to
/// `_6`, `_pad`) are obeyed. Otherwise the files are taken in reading order,
/// and a picture named as the cover is the cover, as is the first of exactly
/// seven. Only a first suggestion: the player can correct it.
pub fn suggest_places(files: &[PathBuf]) -> (Vec<(Slot, PathBuf)>, Vec<PathBuf>) {
    let mut files = files.to_vec();
    sort(&mut files);
    let mut pad = None;
    files.retain(|file| {
        let is_pad = pad.is_none() && {
            let stem = stem_of(file);
            stem == "pad" || stem.ends_with("_pad")
        };
        if is_pad {
            pad = Some(file.clone());
        }
        !is_pad
    });
    let named: Option<Vec<Slot>> = files
        .iter()
        .map(|file| {
            let stem = stem_of(file);
            let (_, number) = stem.rsplit_once('_')?;
            (number.len() == 1)
                .then(|| number.parse().ok())
                .flatten()
                .and_then(Slot::for_page)
        })
        .collect();
    let distinct = |slots: &Vec<Slot>| {
        let mut sorted = slots.clone();
        sorted.sort();
        sorted.dedup();
        sorted.len() == slots.len()
    };
    let mut placed: Vec<(Slot, PathBuf)> = Vec::new();
    let mut left = Vec::new();
    if let Some(slots) = named.filter(|slots| !slots.is_empty() && distinct(slots)) {
        placed.extend(slots.into_iter().zip(files));
    } else {
        let has_cover = files
            .first()
            .is_some_and(|first| page_group(&name_of(first)) == PageGroup::Cover)
            || files.len() == usize::from(LAST_PAGE) + 1;
        let mut places = Slot::all()
            .filter(|slot| *slot != Slot::Pad)
            .skip(usize::from(!has_cover));
        for file in files {
            match places.next() {
                Some(slot) => placed.push((slot, file)),
                None => left.push(file),
            }
        }
    }
    placed.extend(pad.map(|file| (Slot::Pad, file)));
    placed.sort();
    (placed, left)
}

fn stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// EmuWiz's own folder of kept books.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open_default() -> Result<Self, String> {
        crate::app_dirs::data_path("pico-books")
            .map(Self::at)
            .map_err(|error| error.to_string())
    }

    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    fn folder(&self, key: &str) -> Result<PathBuf, String> {
        if !is_hex(key, 16) {
            return Err("This game could not be recognised.".into());
        }
        Ok(self.root.join(key))
    }

    /// The pictures kept for a game; an empty book when there are none.
    pub fn load(&self, key: &str) -> Result<Book, String> {
        let file = self.folder(key)?.join(BOOK_FILE);
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Book::default());
            }
            Err(error) => return Err(format!("The saved book could not be read: {error}")),
        };
        let saved: SavedBook = serde_json::from_str(&text)
            .map_err(|_| "The saved book is damaged. Choose its pictures again.".to_string())?;
        if saved.version != 1 {
            return Err("This book was saved by a newer EmuWiz.".into());
        }
        let pictures: BTreeMap<_, _> = saved.pictures.into_iter().collect();
        let sound = pictures.iter().all(|(slot, picture)| {
            is_hex(&picture.id, 32)
                && !matches!(slot, Slot::Page(n) if !(1..=LAST_PAGE).contains(n))
        });
        if !sound {
            return Err("The saved book is damaged. Choose its pictures again.".into());
        }
        Ok(Book { pictures })
    }

    /// The kept copy of a picture, for showing it.
    pub fn picture_path(&self, key: &str, picture: &Picture) -> Result<PathBuf, String> {
        Ok(self.folder(key)?.join(format!("{}.png", picture.id)))
    }

    /// Replaces the game's book with `files`. Nothing is written beside them
    /// or beside the game.
    pub fn import(&self, key: &str, files: &[PathBuf]) -> Result<Imported, String> {
        let (placed, left) = suggest_places(files);
        let mut book = Book::default();
        let mut left_out: Vec<String> = left
            .iter()
            .map(|file| {
                format!(
                    "{}: a Pico book has a cover and at most {LAST_PAGE} open pages",
                    name_of(file)
                )
            })
            .collect();
        for (slot, file) in placed {
            match self.keep(key, &file) {
                Ok(picture) => {
                    book.pictures.insert(slot, picture);
                }
                Err(error) => left_out.push(format!("{}: {error}", name_of(&file))),
            }
        }
        if book.pictures.is_empty() {
            // With an unreadable book nothing is known to be unused.
            if let Ok(kept) = self.load(key) {
                self.tidy(key, &kept);
            }
            return Err(format!("No picture could be used. {}", left_out.join(" ")));
        }
        self.save(key, &book)?;
        Ok(Imported { book, left_out })
    }

    /// Puts one picture in one place, replacing the one there.
    pub fn set_picture(&self, key: &str, slot: Slot, file: &Path) -> Result<Book, String> {
        let mut book = self.load(key)?;
        book.pictures.insert(slot, self.keep(key, file)?);
        self.save(key, &book)?;
        Ok(book)
    }

    /// Moves the picture at `from` to `to`. A picture already there changes
    /// places with it, so none is ever lost by reordering.
    pub fn swap(&self, key: &str, from: Slot, to: Slot) -> Result<Book, String> {
        let mut book = self.load(key)?;
        let moving = book.pictures.remove(&from);
        let there = book.pictures.remove(&to);
        if let Some(picture) = moving {
            book.pictures.insert(to, picture);
        }
        if let Some(picture) = there {
            book.pictures.insert(from, picture);
        }
        self.save(key, &book)?;
        Ok(book)
    }

    /// Forgets one picture. Only EmuWiz's copy goes; the player's file stays.
    pub fn remove(&self, key: &str, slot: Slot) -> Result<Book, String> {
        let mut book = self.load(key)?;
        book.pictures.remove(&slot);
        self.save(key, &book)?;
        Ok(book)
    }

    fn save(&self, key: &str, book: &Book) -> Result<(), String> {
        let saved = SavedBook {
            version: 1,
            pictures: book
                .pictures
                .iter()
                .map(|(slot, picture)| (*slot, picture.clone()))
                .collect(),
        };
        let text = serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())?;
        if self.load(key).is_err() {
            self.set_aside(key)?;
        }
        crate::atomic_text::write(&self.folder(key)?.join(BOOK_FILE), &text)
            .map_err(|error| format!("The book could not be saved: {error}"))?;
        self.tidy(key, book);
        Ok(())
    }

    /// Keeps a book that cannot be read under another name, so that a new one
    /// can be saved without losing it.
    fn set_aside(&self, key: &str) -> Result<(), String> {
        let folder = self.folder(key)?;
        let free = (1..1000)
            .map(|n| folder.join(format!("{ASIDE}{n}.json")))
            .find(|path| fs::symlink_metadata(path).is_err())
            .ok_or("The damaged book could not be set aside.")?;
        fs::rename(folder.join(BOOK_FILE), free)
            .map_err(|error| format!("The damaged book could not be set aside: {error}"))
    }

    /// Removes this store's own copies that neither `book` nor a book set
    /// aside uses.
    fn tidy(&self, key: &str, book: &Book) {
        let Ok(entries) = self
            .folder(key)
            .and_then(|f| fs::read_dir(f).map_err(|e| e.to_string()))
        else {
            return;
        };
        let entries: Vec<_> = entries.flatten().collect();
        let aside: Vec<u8> = entries
            .iter()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(ASIDE))
            .flat_map(|entry| fs::read(entry.path()).unwrap_or_default())
            .collect();
        let aside = String::from_utf8_lossy(&aside);
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ours = name
                .strip_suffix(".png")
                .map(|stem| stem.split('-').next().unwrap_or(stem))
                .filter(|id| is_hex(id, 32));
            if let Some(id) = ours
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && !book.pictures.values().any(|picture| picture.id == id)
                && !aside.contains(id)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Decodes a chosen file and keeps a copy for showing and one for each
    /// size PicoDrive draws.
    fn keep(&self, key: &str, file: &Path) -> Result<Picture, String> {
        let decoded = decode(file)?;
        let (width, height) = (decoded.width(), decoded.height());
        let kept = if width.max(height) > KEPT_SIDE {
            decoded.resize(KEPT_SIDE, KEPT_SIDE, image::imageops::FilterType::Triangle)
        } else {
            decoded
        };
        let shown = png(&kept)?;
        let digest = Sha256::digest(&shown);
        let id: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        let folder = self.folder(key)?;
        fs::create_dir_all(&folder)
            .map_err(|error| format!("EmuWiz's own folder could not be made: {error}"))?;
        let write = |name: String, bytes: &[u8]| {
            let path = folder.join(name);
            if path.is_file() {
                return Ok(());
            }
            crate::atomic_text::create_new_private(&path, bytes)
                .map_err(|error| format!("the copy could not be saved: {error}"))
        };
        write(format!("{id}.png"), &shown)?;
        for slot in [Slot::Cover, Slot::Pad] {
            let (w, h) = slot.screen();
            write(format!("{id}-{w}x{h}.png"), &png(&for_screen(&kept, w, h))?)?;
        }
        Ok(Picture {
            id,
            original_name: name_of(file),
            width,
            height,
        })
    }

    /// Puts a game's pictures beside `rom` (in EmuWiz's own private folder)
    /// under the names PicoDrive looks for.
    fn place_beside(&self, key: &str, book: &Book, rom: &Path) -> Result<(), String> {
        let folder = rom.parent().ok_or("the staged game has no folder")?;
        let stem = rom
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or("the staged game has no usable name")?;
        for (slot, picture) in &book.pictures {
            let (w, h) = slot.screen();
            let from = self
                .folder(key)?
                .join(format!("{}-{w}x{h}.png", picture.id));
            let bytes =
                fs::read(&from).map_err(|error| format!("a page picture is missing: {error}"))?;
            crate::atomic_text::create_new_private(
                &folder.join(format!("{stem}{}.png", slot.suffix())),
                &bytes,
            )
            .map_err(|error| format!("a page picture could not be prepared: {error}"))?;
        }
        Ok(())
    }
}

fn decode(file: &Path) -> Result<image::DynamicImage, String> {
    use image::{ImageDecoder as _, ImageFormat, ImageReader};
    let opened = crate::safe_read::open_regular_file_nonblocking(file, true)
        .map_err(|error| format!("it could not be opened ({error})"))?;
    let mut bytes = Vec::new();
    opened
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("it could not be read ({error})"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("it is larger than 64 MB".into());
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    ) {
        return Err("it is not a PNG, JPEG or WebP picture".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let unreadable = |error: image::ImageError| format!("the picture could not be read ({error})");
    let mut decoder = reader.into_decoder().map_err(unreadable)?;
    // Phone photographs are stored on their side with a note to turn them.
    let turn = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(unreadable)?;
    decoded.apply_orientation(turn);
    if decoded.width() < 16 || decoded.height() < 16 {
        return Err("the picture is too small".into());
    }
    Ok(on_white(&decoded))
}

/// PicoDrive ignores transparency, so it is settled here: paper is white.
fn on_white(picture: &image::DynamicImage) -> image::DynamicImage {
    if !picture.color().has_alpha() {
        return picture.to_rgb8().into();
    }
    let source = picture.to_rgba8();
    image::RgbImage::from_fn(source.width(), source.height(), |x, y| {
        let [r, g, b, a] = source.get_pixel(x, y).0;
        let over = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
        image::Rgb([over(r), over(g), over(b)])
    })
    .into()
}

/// The picture at exactly the size PicoDrive draws. The pen's position is
/// measured over that whole area, so a picture near the right shape fills it;
/// a very different shape keeps its proportions between black borders.
fn for_screen(picture: &image::DynamicImage, width: u32, height: u32) -> image::DynamicImage {
    use image::imageops::FilterType::Lanczos3;
    let wanted = f64::from(width) / f64::from(height);
    let shape = f64::from(picture.width()) / f64::from(picture.height());
    if (0.75..=1.35).contains(&(shape / wanted)) {
        return picture
            .resize_exact(width, height, Lanczos3)
            .to_rgb8()
            .into();
    }
    let fitted = picture.resize(width, height, Lanczos3).to_rgb8();
    let mut screen = image::RgbImage::new(width, height);
    image::imageops::overlay(
        &mut screen,
        &fitted,
        i64::from((width - fitted.width()) / 2),
        i64::from((height - fitted.height()) / 2),
    );
    screen.into()
}

fn png(picture: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut bytes = Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|error| format!("the picture could not be prepared ({error})"))?;
    Ok(bytes.into_inner())
}

/// The game's book, if this is a Pico game that has one. Never an error: a
/// game must start whether or not its pictures can be used.
fn book_for(store: &Store, game: &Path, platform_id: &str) -> Option<(String, Book)> {
    if platform_id != SEGA_PICO_PLATFORM || !store.root.is_dir() {
        return None;
    }
    let key = game_key(game)?;
    let book = match store.load(&key) {
        Ok(book) => book,
        Err(error) => {
            live::note(&key, error);
            return None;
        }
    };
    (!book.pictures.is_empty()).then_some((key, book))
}

/// Adds the game's book pages to a staged copy of it. A read-only mount of an
/// archive is replaced by a private copy of the ROM, which the pages can lie
/// beside. If anything fails the game starts as it would have without pages,
/// and the reason is kept for the book's panel ([`live::state`]).
pub(crate) fn add_to_staged(
    game: &Path,
    platform_id: &str,
    staged: StagedCartridge,
) -> StagedCartridge {
    match Store::open_default() {
        Ok(store) => add_to_staged_from(&store, game, platform_id, staged),
        Err(_) => staged,
    }
}

fn add_to_staged_from(
    store: &Store,
    game: &Path,
    platform_id: &str,
    staged: StagedCartridge,
) -> StagedCartridge {
    let Some((key, book)) = book_for(store, game, platform_id) else {
        return staged;
    };
    let staged = if staged.is_mounted() {
        match private_copy(staged.path(), |_| true) {
            Ok(copy) => copy,
            Err(error) => {
                live::note(&key, format!("The book pages were left out: {error}."));
                return staged;
            }
        }
    } else {
        staged
    };
    match store.place_beside(&key, &book, staged.path()) {
        Ok(()) => live::begin(&key, staged.path()),
        Err(error) => {
            live::begin(&key, staged.path());
            live::note(&key, format!("Some book pages were left out: {error}."));
        }
    }
    staged
}

/// A temporary copy of a loose Pico ROM with its book pages, or `None` when
/// the game has no book (it is then played from where it is). `safe_to_stage`
/// answers whether RetroArch keeps saves away from the temporary folder.
/// `accept` re-checks the approved file on the handle that is copied.
pub(crate) fn stage_loose(
    game: &Path,
    platform_id: &str,
    safe_to_stage: impl FnOnce() -> Result<(), String>,
    accept: impl FnOnce(&mut fs::File) -> bool,
) -> Option<StagedCartridge> {
    let store = Store::open_default().ok()?;
    stage_loose_from(&store, game, platform_id, safe_to_stage, accept)
}

fn stage_loose_from(
    store: &Store,
    game: &Path,
    platform_id: &str,
    safe_to_stage: impl FnOnce() -> Result<(), String>,
    accept: impl FnOnce(&mut fs::File) -> bool,
) -> Option<StagedCartridge> {
    let (key, book) = book_for(store, game, platform_id)?;
    let prepared = safe_to_stage()
        .and_then(|()| private_copy(game, accept))
        .and_then(|copy| {
            store.place_beside(&key, &book, copy.path())?;
            Ok(copy)
        });
    match prepared {
        Ok(copy) => {
            live::begin(&key, copy.path());
            Some(copy)
        }
        Err(error) => {
            live::note(
                &key,
                format!("The game was started without its book pages: {error}."),
            );
            None
        }
    }
}

/// Copies a cartridge ROM into a fresh private folder.
fn private_copy(
    rom: &Path,
    accept: impl FnOnce(&mut fs::File) -> bool,
) -> Result<StagedCartridge, String> {
    use crate::game_identity::{MAX_LOOSE_ROM_BYTES, open_read_only_regular};
    use std::io::{Seek, SeekFrom};
    let mut file = open_read_only_regular(rom, &crate::safe_read::TrustedRoots::none())?;
    if !accept(&mut file) {
        return Err("the game file changed".into());
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let length = file.metadata().map_err(|e| e.to_string())?.len();
    if length > MAX_LOOSE_ROM_BYTES {
        return Err("the game file is too large for a cartridge".into());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_LOOSE_ROM_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("the game could not be read: {error}"))?;
    if bytes.len() as u64 != length {
        return Err("the game file changed while it was read".into());
    }
    let name = rom.file_name().ok_or("the game has no file name")?;
    let dir = crate::zip_cartridge_stage::private_folder()?;
    let path = dir.path().join(name);
    crate::atomic_text::create_new_private(&path, &bytes)
        .map_err(|error| format!("the temporary copy could not be made: {error}"))?;
    Ok(StagedCartridge::copied(dir, path))
}
