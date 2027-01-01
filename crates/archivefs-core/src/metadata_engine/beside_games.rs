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

use crate::metadata_aggregation::AssetKind;
use crate::rom_folder_media::media_folders;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Names kept from one media folder, at most. A larger folder is read only up
/// to it, and says so.
const MAX_NAMES: usize = 400_000;

/// A listing shorter than this is not worth a file of its own.
const KEPT_FROM: usize = 64;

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
}

/// The pictures beside the games, listed folder by folder as they are asked for.
pub struct BesideGames {
    store: Option<PathBuf>,
    /// Whether network, FUSE and archive-mounted folders are left unlisted.
    local_only: bool,
    systems: HashMap<PathBuf, Vec<Listing>>,
    /// Media folders listed from the disk in this run.
    pub listed: usize,
    /// Media folders whose kept listing was still right.
    pub reused: usize,
    /// Whether a folder held more names than were read.
    pub truncated: bool,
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

fn read_kept(store: &Path, folder: &Path, changed: (u64, u32)) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(kept_file(store, folder)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let same_folder = value.get("folder")?.as_str()? == folder.to_str()?;
    let same_time = value.get("seconds")?.as_u64()? == changed.0
        && value.get("nanos")?.as_u64()? == u64::from(changed.1);
    if !(same_folder && same_time) {
        return None;
    }
    Some(
        value
            .get("names")?
            .as_array()?
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
    )
}

fn keep(store: &Path, folder: &Path, changed: (u64, u32), names: &[String]) {
    let Some(folder_text) = folder.to_str() else {
        return;
    };
    let value = serde_json::json!({
        "folder": folder_text,
        "seconds": changed.0,
        "nanos": changed.1,
        "names": names,
    });
    if std::fs::create_dir_all(store).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&value)
    {
        // A listing that cannot be kept is only listed again next time.
        let _ = crate::homebrew_library::write_atomic(&kept_file(store, folder), &bytes);
    }
}

/// The picture files directly in `folder`, by name. Links and folders are not
/// followed or offered. The flag says the folder held more than were read.
fn list(folder: &Path) -> (Vec<String>, bool) {
    let Ok(read) = std::fs::read_dir(folder) else {
        return (Vec::new(), false);
    };
    let mut names = Vec::new();
    for entry in read.flatten() {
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
        let store = crate::default_database_path()
            .ok()
            .and_then(|database| database.parent().map(Path::to_path_buf))
            .map(|data| data.join("cache/artwork-beside-games"));
        Self {
            local_only: true,
            ..Self::with_store(store)
        }
    }

    /// With `None`, nothing is kept between starts. Every folder is listed,
    /// wherever it is.
    #[must_use]
    pub fn with_store(store: Option<PathBuf>) -> Self {
        Self {
            store,
            local_only: false,
            systems: HashMap::new(),
            listed: 0,
            reused: 0,
            truncated: false,
        }
    }

    fn system(&mut self, folder: &Path) -> &[Listing] {
        if !self.systems.contains_key(folder) {
            let listings = self.read_system(folder);
            self.systems.insert(folder.to_path_buf(), listings);
        }
        self.systems.get(folder).map(Vec::as_slice).unwrap_or(&[])
    }

    fn read_system(&mut self, folder: &Path) -> Vec<Listing> {
        if self.local_only && crate::identity_source::hashing::is_remote(folder) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for media in media_folders(folder) {
            let Some(kind) = kind_of(&media) else {
                continue;
            };
            let changed = changed_at(&media);
            let kept = match (&self.store, changed) {
                (Some(store), Some(changed)) => read_kept(store, &media, changed),
                _ => None,
            };
            let names = if let Some(names) = kept {
                self.reused += 1;
                names
            } else {
                let (names, truncated) = list(&media);
                self.listed += 1;
                self.truncated |= truncated;
                // Kept only when the folder did not change while it was read.
                if let (Some(store), Some(before)) = (&self.store, changed)
                    && names.len() >= KEPT_FROM
                    && !truncated
                    && changed_at(&media) == Some(before)
                {
                    keep(store, &media, before, &names);
                }
                names
            };
            let mut files = HashMap::with_capacity(names.len());
            for name in names {
                if let Some(stem) = Path::new(&name).file_stem().and_then(|stem| stem.to_str()) {
                    // The first of "Game.jpg" and "Game.png" in name order.
                    files.entry(stem.to_owned()).or_insert(name);
                }
            }
            let label = media
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.push(Listing {
                folder: media,
                kind,
                label,
                files,
            });
        }
        out
    }

    /// The pictures named after the game at `game`, one per kind: in the
    /// folders beside it, and for a game in a folder of its own also in the
    /// system folder above, under the game's or its folder's name.
    pub fn for_game(&mut self, game: &Path) -> Vec<BesidePicture> {
        let (Some(parent), Some(stem)) = (
            game.parent(),
            game.file_stem().and_then(|stem| stem.to_str()),
        ) else {
            return Vec::new();
        };
        let mut found = self.find_in(parent, &[stem]);
        if found.is_empty()
            && let (Some(above), Some(own)) = (
                parent.parent(),
                parent.file_name().and_then(|name| name.to_str()),
            )
        {
            found = self.find_in(above, &[stem, own]);
        }
        found
    }

    fn find_in(&mut self, system: &Path, stems: &[&str]) -> Vec<BesidePicture> {
        let mut found: Vec<BesidePicture> = Vec::new();
        for listing in self.system(system) {
            if found.iter().any(|picture| picture.kind == listing.kind) {
                continue;
            }
            let Some(name) = stems.iter().find_map(|stem| listing.files.get(*stem)) else {
                continue;
            };
            let path = listing.folder.join(name);
            // A picture that went away since the listing is simply not offered.
            if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
                continue;
            }
            found.push(BesidePicture {
                kind: listing.kind,
                path,
                detail: format!(
                    "Picture in the \"{}\" folder beside the game, matched by the file name (likely, not verified)",
                    listing.label
                ),
            });
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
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
        for number in 0..KEPT_FROM + 6 {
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
}
