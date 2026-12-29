//! What a PlayStation 3 `.pkg` says about itself, read-only and bounded: the
//! fixed header (through [`crate::ps3_disc_evidence::parse_pkg_header`]) and
//! the small unencrypted metadata table that follows it. Nothing is
//! decrypted, extracted, installed, written or moved, and no licence file is
//! ever opened: a licence is reported by path and presence only.
//!
//! The metadata fields used here (`0x1` licence type, `0x2` content type) are
//! the ones RPCS3's own installer reads; their values were checked against
//! real packages of each kind (a PS3 game, a PS1 classic, a PS2 classic, a
//! free game and episode add-ons) before being relied on. A value this
//! module does not know is reported as not stated, never guessed from the
//! file name.

use std::path::{Path, PathBuf};

use crate::ps3_disc_evidence::{
    PKG_HEADER_BYTES, derive_title_id_from_content_id, parse_pkg_header,
};
use crate::safe_read::{TrustedRoots, open_bounded_read};

/// The most metadata this module reads from one package.
const MAX_METADATA_BYTES: usize = 16 * 1024;
const MAX_METADATA_ENTRIES: u32 = 64;

/// What kind of content a package installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum PackageClass {
    /// A complete game (a PS3 game, or a PSP, minis or NEOGEO title sold
    /// for PS3): installing it gives something to play.
    Game,
    /// A PlayStation 1 classic sold for PS3. RPCS3 installs it but gives
    /// nothing to start (measured with RPCS3 0.0.42, 2026-12-05): it is
    /// shown, never offered as ready to install and play.
    Ps1Classic,
    /// A PlayStation 2 classic sold for PS3: the same (measured with RPCS3
    /// 0.0.42, 2026-12-05: installed, no program to start).
    Ps2Classic,
    /// Data for a game that must already be installed: an update, an
    /// episode or other add-on content. The package does not say which.
    GameData,
    /// Something that is not a game (a theme, an avatar, a licence, a
    /// system module).
    Other,
    /// The package does not say, or says something EmuWiz does not know.
    NotStated,
}

impl PackageClass {
    /// A classic of an older console sold for PS3, which RPCS3 installs but
    /// cannot start.
    pub fn is_classic(self) -> bool {
        matches!(self, Self::Ps1Classic | Self::Ps2Classic)
    }
}

/// Whether installing needs a licence file (`.rap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum LicenceNeed {
    /// A free package: no licence file is needed.
    NotNeeded,
    /// A local licence: a `.rap` named after the content ID is needed.
    Required,
    /// A network licence, or a type EmuWiz does not know.
    NotStated,
}

/// One package, as it describes itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PackageFact {
    pub path: PathBuf,
    pub content_id: String,
    /// The game this package belongs to (from the content ID's own grammar).
    pub title_id: Option<String>,
    pub class: PackageClass,
    pub licence_need: LicenceNeed,
    /// A `.rap` named after the content ID, when one is found beside the
    /// package or in a licence folder given by the caller. Never opened.
    pub licence: Option<PathBuf>,
    /// The package file's size.
    pub size: u64,
    /// The size of the package's content: the closest the header comes to an
    /// installed size (the installer may need a little more).
    pub content_size: u64,
}

impl PackageFact {
    /// Whether everything needed to install is at hand: a licence where the
    /// package needs one. A package that does not state its licence type is
    /// not called ready.
    pub fn licence_satisfied(&self) -> bool {
        match self.licence_need {
            LicenceNeed::NotNeeded => true,
            LicenceNeed::Required => self.licence.is_some(),
            LicenceNeed::NotStated => false,
        }
    }
}

fn class_of(content_type: u32) -> PackageClass {
    match content_type {
        // PS3 game, PS1 classic, PSP / PC Engine, PSP go, minis, NEOGEO,
        // PS2 classic, PSP remaster.
        0x05 | 0x07 | 0x0E | 0x0F | 0x10 | 0x14 => PackageClass::Game,
        0x06 => PackageClass::Ps1Classic,
        0x12 => PackageClass::Ps2Classic,
        0x04 => PackageClass::GameData,
        // Theme, widget, licence, system module, avatar, memory card.
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x11 => PackageClass::Other,
        _ => PackageClass::NotStated,
    }
}

fn licence_need_of(drm_type: u32) -> LicenceNeed {
    match drm_type {
        0x2 => LicenceNeed::Required,
        0x3 => LicenceNeed::NotNeeded,
        _ => LicenceNeed::NotStated,
    }
}

/// What a package's metadata table states of the fields EmuWiz uses.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StatedMetadata {
    pub(crate) drm: Option<u32>,
    pub(crate) content: Option<u32>,
    pub(crate) flags: Option<u32>,
}

/// Reads a metadata table: entries of a 4-byte id, a 4-byte size and that
/// many bytes, all big-endian.
pub(crate) fn parse_metadata(table: &[u8], count: u32) -> StatedMetadata {
    let mut stated = StatedMetadata::default();
    let mut at = 0_usize;
    for _ in 0..count.min(MAX_METADATA_ENTRIES) {
        let Some(head) = table.get(at..at + 8) else {
            break;
        };
        let id = u32::from_be_bytes(head[..4].try_into().unwrap());
        let size = u32::from_be_bytes(head[4..].try_into().unwrap()) as usize;
        let Some(data) = at
            .checked_add(8)
            .and_then(|start| table.get(start..start.checked_add(size)?))
        else {
            break;
        };
        if size == 4 {
            let value = u32::from_be_bytes(data.try_into().unwrap());
            match id {
                0x1 => stated.drm = stated.drm.or(Some(value)),
                0x2 => stated.content = stated.content.or(Some(value)),
                0x3 => stated.flags = stated.flags.or(Some(value)),
                _ => {}
            }
        }
        at += 8 + size;
    }
    stated
}

/// The licence file for `content_id`: `<content_id>.rap` beside the package
/// or in one of `licence_folders`. Looked up by exact name only (no folder
/// is listed) and never opened.
fn find_licence(package: &Path, content_id: &str, licence_folders: &[PathBuf]) -> Option<PathBuf> {
    if content_id.is_empty()
        || !content_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let name = format!("{content_id}.rap");
    package
        .parent()
        .into_iter()
        .chain(licence_folders.iter().map(PathBuf::as_path))
        .map(|folder| folder.join(&name))
        .find(|candidate| {
            std::fs::symlink_metadata(candidate).is_ok_and(|metadata| metadata.is_file())
        })
}

/// Observes one `.pkg`. `Err` says in plain words why it is not a usable
/// PS3 package (a truncated download is caught here: the header's declared
/// size must be the file's size).
pub fn observe_package(
    path: &Path,
    trusted: &TrustedRoots,
    licence_folders: &[PathBuf],
) -> Result<PackageFact, String> {
    let mut file = open_bounded_read(path, trusted).map_err(|refusal| refusal.detail())?;
    let size = file.len();
    let header = file
        .read_exact_at(0, PKG_HEADER_BYTES, PKG_HEADER_BYTES)
        .ok_or("the file is shorter than a package header")?;
    let fact = parse_pkg_header(&header).ok_or("this is not a PlayStation package")?;
    if fact.revision != 0x8000 {
        return Err("this is a development (unsigned) package, not a retail one".into());
    }
    if !matches!(fact.package_type, 0x0001 | 0x0002) {
        return Err(format!(
            "this package type (0x{:04x}) is not a PlayStation 3 package",
            fact.package_type
        ));
    }
    if fact.total_size != size {
        return Err(format!(
            "the package is incomplete: it says it is {} bytes but the file is {size} bytes",
            fact.total_size
        ));
    }
    let data_end = fact.data_offset.checked_add(fact.data_size);
    if data_end.is_none_or(|end| end > size) {
        return Err("the package's content range is outside the file".into());
    }
    let StatedMetadata { drm, content, .. } = if fact.metadata_count == 0 {
        StatedMetadata::default()
    } else {
        let available = size.saturating_sub(u64::from(fact.metadata_offset));
        let wanted = usize::try_from(available)
            .unwrap_or(usize::MAX)
            .min(MAX_METADATA_BYTES);
        match file.read_exact_at(u64::from(fact.metadata_offset), wanted, MAX_METADATA_BYTES) {
            Some(table) => parse_metadata(&table, fact.metadata_count),
            None => StatedMetadata::default(),
        }
    };
    let licence = find_licence(path, &fact.content_id, licence_folders);
    Ok(PackageFact {
        path: path.to_path_buf(),
        title_id: derive_title_id_from_content_id(&fact.content_id),
        content_id: fact.content_id,
        class: content.map_or(PackageClass::NotStated, class_of),
        licence_need: drm.map_or(LicenceNeed::NotStated, licence_need_of),
        licence,
        size,
        content_size: fact.data_size,
    })
}

/// Where a library row's package is really read from: the row itself, or,
/// for a row reached through a library link, its real file (resolved through
/// the link gate; `None` when it cannot be reached now).
pub(crate) fn package_read_location(row: &Path) -> Option<PathBuf> {
    if crate::scan_links::runs_through_link(row) {
        crate::scan_links::linked_game_binding(row)
            .ok()
            .map(|binding| binding.target)
    } else {
        Some(row.to_path_buf())
    }
}

/// [`observe_package`] for a library row: read at its real place (licence
/// files are looked for beside the real package and in `exdata` there and
/// one folder up), reported under the row's own path.
pub fn observe_package_row(row: &Path) -> Result<PackageFact, String> {
    let real = package_read_location(row).ok_or("the linked package cannot be reached now")?;
    let parent = real.parent().ok_or("the package has no folder")?;
    let mut licence_folders = vec![parent.join("exdata")];
    if let Some(above) = parent.parent() {
        licence_folders.push(above.join("exdata"));
    }
    let mut fact = observe_package(&real, &TrustedRoots::from_paths([parent]), &licence_folders)?;
    fact.path = row.to_path_buf();
    Ok(fact)
}

/// The packages that belong to a library entry, for its install panel: the
/// entry's title ID and every package of that title found in the entry's own
/// folder and the folder above it (two listings, never a crawl; at most
/// 4,000 names each), base game first, then game data, then the rest, each
/// in path order. `row` is a package or an extracted PS3 game folder.
/// `None` when the row states no title ID. Only header reads; nothing is
/// changed. A package behind a link is read through the library link gate.
pub fn packages_for_row(row: &Path) -> Option<(String, Vec<PackageFact>)> {
    let is_package = |path: &Path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
    };
    let title_id = if is_package(row) {
        observe_package_row(row).ok()?.title_id?
    } else {
        crate::game_identity::inspect_library_game_identity(row, Some("PS3"))
            .verified_ps3_title_id()?
            .to_string()
    };
    let mut folders = Vec::new();
    if let Some(own) = row.parent() {
        folders.push(own.to_path_buf());
        if let Some(above) = own.parent() {
            folders.push(above.to_path_buf());
        }
    }
    let mut facts = Vec::new();
    for folder in folders {
        let Ok(listing) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in listing.take(4000).flatten() {
            let path = entry.path();
            if !is_package(&path) || facts.iter().any(|fact: &PackageFact| fact.path == path) {
                continue;
            }
            if let Ok(fact) = observe_package_row(&path)
                && fact.title_id.as_deref() == Some(title_id.as_str())
            {
                facts.push(fact);
            }
        }
    }
    let rank = |fact: &PackageFact| match fact.class {
        PackageClass::Game | PackageClass::Ps1Classic | PackageClass::Ps2Classic => 0,
        PackageClass::GameData => 1,
        PackageClass::Other | PackageClass::NotStated => 2,
    };
    facts.sort_by(|left, right| (rank(left), &left.path).cmp(&(rank(right), &right.path)));
    Some((title_id, facts))
}

/// The content ID and title ID a PlayStation 4 package states in its own
/// header (`\x7FCNT`, content ID at 0x40). One small read; `None` for
/// anything that is not such a package or does not state a title ID. Never
/// taken from the file name.
pub fn observe_ps4_package_title(row: &Path) -> Option<(String, String)> {
    let real = package_read_location(row)?;
    let mut file = open_bounded_read(&real, &TrustedRoots::from_paths(real.parent())).ok()?;
    let header = file.read_exact_at(0, 0x64, 0x64)?;
    if header.get(..4)? != [0x7F, b'C', b'N', b'T'] {
        return None;
    }
    let content_id: String = header
        .get(0x40..0x64)?
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as char)
        .collect();
    if !content_id.is_ascii() {
        return None;
    }
    let title_id = derive_title_id_from_content_id(&content_id)?;
    Some((content_id, title_id))
}

/// Why a folder that has a `PS3_GAME` folder is not a playable game: the
/// items an extracted PlayStation 3 game must have and this one lacks.
/// `None` when `folder` has no `PS3_GAME` folder at all (it is then not an
/// extracted game, complete or not); `Some(empty)` when nothing is missing.
/// Only looks; nothing is repaired or created.
pub fn missing_ps3_game_items(folder: &Path) -> Option<Vec<&'static str>> {
    let is = |relative: &str, file: bool| {
        std::fs::symlink_metadata(folder.join(relative)).is_ok_and(|metadata| {
            !metadata.file_type().is_symlink()
                && if file {
                    metadata.is_file() && metadata.len() > 0
                } else {
                    metadata.is_dir()
                }
        })
    };
    if !is("PS3_GAME", false) {
        return None;
    }
    let mut missing = Vec::new();
    if !is("PS3_GAME/PARAM.SFO", true) {
        missing.push("PS3_GAME/PARAM.SFO (the file that names the game)");
    }
    if !is("PS3_GAME/USRDIR", false) {
        missing.push("PS3_GAME/USRDIR (the game's program folder)");
    } else if !is("PS3_GAME/USRDIR/EBOOT.BIN", true) {
        missing.push("PS3_GAME/USRDIR/EBOOT.BIN (the program that starts the game)");
    }
    Some(missing)
}

/// The packages of one game, grouped by title ID so the library shows one
/// entry: its game package (when there is one), the data packages that
/// belong to it, and anything that is neither.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PackageGroup {
    pub title_id: String,
    pub games: Vec<PackageFact>,
    pub game_data: Vec<PackageFact>,
    pub other: Vec<PackageFact>,
}

/// What can be done with a group as it stands on disk (before asking the
/// emulator whether the game is already installed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum PackageGroupState {
    /// A game package with its licence (or needing none): it can be installed.
    ReadyToInstall,
    /// A game package whose licence file is missing or whose licence type is
    /// not stated.
    LicenceMissing,
    /// Only add-on or update data: the game itself is not here.
    GameMissing,
    /// The game is a PlayStation 1 or 2 classic: RPCS3 can install it but
    /// cannot start it.
    NotPlayableInRpcs3,
}

impl PackageGroup {
    pub fn state(&self) -> PackageGroupState {
        if self.games.is_empty() {
            PackageGroupState::GameMissing
        } else if self.games.iter().all(|fact| fact.class.is_classic()) {
            PackageGroupState::NotPlayableInRpcs3
        } else if self
            .games
            .iter()
            .any(|fact| fact.class == PackageClass::Game && fact.licence_satisfied())
        {
            PackageGroupState::ReadyToInstall
        } else {
            PackageGroupState::LicenceMissing
        }
    }
}

/// Groups packages by title ID (in title-ID order). A package whose content
/// ID does not carry a title ID is returned separately, ungrouped.
pub fn group_packages(facts: Vec<PackageFact>) -> (Vec<PackageGroup>, Vec<PackageFact>) {
    let mut groups: std::collections::BTreeMap<String, PackageGroup> = Default::default();
    let mut ungrouped = Vec::new();
    for fact in facts {
        let Some(title_id) = fact.title_id.clone() else {
            ungrouped.push(fact);
            continue;
        };
        let group = groups
            .entry(title_id.clone())
            .or_insert_with(|| PackageGroup {
                title_id,
                games: Vec::new(),
                game_data: Vec::new(),
                other: Vec::new(),
            });
        match fact.class {
            PackageClass::Game | PackageClass::Ps1Classic | PackageClass::Ps2Classic => {
                group.games.push(fact)
            }
            PackageClass::GameData => group.game_data.push(fact),
            PackageClass::Other | PackageClass::NotStated => group.other.push(fact),
        }
    }
    (groups.into_values().collect(), ungrouped)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic retail package header with a metadata table.
    fn package(content_id: &str, drm: u32, content: u32, payload: usize) -> Vec<u8> {
        let mut metadata = Vec::new();
        for (id, value) in [(0x1_u32, drm), (0x2, content), (0x3, 0x4E)] {
            metadata.extend_from_slice(&id.to_be_bytes());
            metadata.extend_from_slice(&4_u32.to_be_bytes());
            metadata.extend_from_slice(&value.to_be_bytes());
        }
        let metadata_offset = 0xC0_u32;
        let data_offset = u64::from(metadata_offset) + metadata.len() as u64;
        let total = data_offset + payload as u64;
        let mut bytes = vec![0_u8; 0xC0];
        bytes[..4].copy_from_slice(&[0x7f, b'P', b'K', b'G']);
        bytes[4..6].copy_from_slice(&0x8000_u16.to_be_bytes());
        bytes[6..8].copy_from_slice(&1_u16.to_be_bytes());
        bytes[8..12].copy_from_slice(&metadata_offset.to_be_bytes());
        bytes[12..16].copy_from_slice(&3_u32.to_be_bytes());
        bytes[16..20].copy_from_slice(&0xC0_u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&1_u32.to_be_bytes());
        bytes[24..32].copy_from_slice(&total.to_be_bytes());
        bytes[32..40].copy_from_slice(&data_offset.to_be_bytes());
        bytes[40..48].copy_from_slice(&(payload as u64).to_be_bytes());
        bytes[0x30..0x30 + content_id.len()].copy_from_slice(content_id.as_bytes());
        bytes.extend(metadata);
        bytes.extend(std::iter::repeat_n(0xAB_u8, payload));
        bytes
    }

    fn observe(path: &Path, licences: &[PathBuf]) -> Result<PackageFact, String> {
        observe_package(path, &TrustedRoots::none(), licences)
    }

    #[test]
    fn a_game_an_add_on_and_a_free_game_are_told_apart_and_grouped_as_one_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let exdata = root.join("exdata");
        std::fs::create_dir(&exdata).unwrap();
        let write = |name: &str, bytes: Vec<u8>| {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let game = write(
            "Game.pkg",
            package("UP0001-NPUB30001_00-SYNTHETICGAME001", 2, 5, 64),
        );
        let episode = write(
            "Episode 2.pkg",
            package("UP0001-NPUB30001_00-EPISODE000000002", 2, 4, 32),
        );
        let free = write(
            "Free.pkg",
            package("EP9000-NPEA00004_00-SYNTHETICFREE001", 3, 5, 16),
        );
        let classic = write(
            "Classic.pkg",
            package("UP9000-NPUJ00879_00-0000000000000001", 2, 6, 16),
        );
        let locked = write(
            "Locked.pkg",
            package("UP0001-NPUB30009_00-SYNTHETICLOCK001", 2, 5, 16),
        );
        // The game's licence is in the collection's licence folder; the
        // file is only looked up, never opened (it is empty here).
        std::fs::write(
            exdata.join("UP0001-NPUB30001_00-SYNTHETICGAME001.rap"),
            b"x",
        )
        .unwrap();

        let licences = [exdata.clone()];
        let game_fact = observe(&game, &licences).unwrap();
        assert_eq!(game_fact.class, PackageClass::Game);
        assert_eq!(game_fact.title_id.as_deref(), Some("NPUB30001"));
        assert_eq!(game_fact.licence_need, LicenceNeed::Required);
        assert!(game_fact.licence_satisfied());
        assert_eq!(game_fact.content_size, 64);
        let episode_fact = observe(&episode, &licences).unwrap();
        assert_eq!(episode_fact.class, PackageClass::GameData);
        assert!(
            !episode_fact.licence_satisfied(),
            "its own licence is absent"
        );
        let free_fact = observe(&free, &licences).unwrap();
        assert_eq!(free_fact.licence_need, LicenceNeed::NotNeeded);
        assert!(free_fact.licence_satisfied());
        let classic_fact = observe(&classic, &licences).unwrap();
        // A PlayStation 1 classic is told apart: never "ready to install".
        assert_eq!(classic_fact.class, PackageClass::Ps1Classic);
        assert_eq!(class_of(0x12), PackageClass::Ps2Classic);
        assert!(PackageClass::Ps2Classic.is_classic() && !PackageClass::Game.is_classic());
        let locked_fact = observe(&locked, &licences).unwrap();
        assert!(!locked_fact.licence_satisfied());

        let (groups, ungrouped) = group_packages(vec![
            episode_fact,
            game_fact,
            free_fact,
            classic_fact,
            locked_fact,
        ]);
        assert!(ungrouped.is_empty());
        let states: Vec<_> = groups
            .iter()
            .map(|group| {
                (
                    group.title_id.as_str(),
                    group.games.len(),
                    group.game_data.len(),
                    group.state(),
                )
            })
            .collect();
        assert_eq!(
            states,
            vec![
                ("NPEA00004", 1, 0, PackageGroupState::ReadyToInstall),
                ("NPUB30001", 1, 1, PackageGroupState::ReadyToInstall),
                ("NPUB30009", 1, 0, PackageGroupState::LicenceMissing),
                ("NPUJ00879", 1, 0, PackageGroupState::NotPlayableInRpcs3),
            ]
        );
        // The install panel's list for an entry: its own title only, the
        // base game first, read from the entry's folder and the one above.
        let (title, panel) = packages_for_row(&root.join("Game.pkg")).unwrap();
        assert_eq!(title, "NPUB30001");
        let classes: Vec<_> = panel.iter().map(|fact| fact.class).collect();
        assert_eq!(classes, vec![PackageClass::Game, PackageClass::GameData]);
    }

    #[test]
    fn a_cut_short_download_and_a_file_that_is_not_a_package_are_refused_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut bytes = package("UP0001-NPUB30001_00-SYNTHETICGAME001", 2, 5, 64);
        bytes.truncate(bytes.len() - 10);
        let cut = root.join("Cut.pkg");
        std::fs::write(&cut, bytes).unwrap();
        assert!(observe(&cut, &[]).unwrap_err().contains("incomplete"));
        let other = root.join("Other.pkg");
        std::fs::write(&other, vec![0_u8; 4096]).unwrap();
        assert!(observe(&other, &[]).is_err());
        // Episodes alone: the game itself is not here.
        let episode = root.join("Episode.pkg");
        std::fs::write(
            &episode,
            package("UP0001-NPUB30001_00-EPISODE000000002", 2, 4, 8),
        )
        .unwrap();
        let (groups, _) = group_packages(vec![observe(&episode, &[]).unwrap()]);
        assert_eq!(groups[0].state(), PackageGroupState::GameMissing);
    }

    #[test]
    fn an_incomplete_extracted_game_is_reported_by_its_missing_items_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert_eq!(missing_ps3_game_items(&root), None);
        for folder in ["LICDIR", "PKGDIR", "TROPDIR", "USRDIR"] {
            std::fs::create_dir_all(root.join("PS3_GAME").join(folder)).unwrap();
        }
        let before: Vec<_> = walk(&root);
        assert_eq!(
            missing_ps3_game_items(&root).unwrap(),
            vec![
                "PS3_GAME/PARAM.SFO (the file that names the game)",
                "PS3_GAME/USRDIR/EBOOT.BIN (the program that starts the game)",
            ]
        );
        // Nothing was created to "repair" it.
        assert_eq!(walk(&root), before);
        std::fs::write(root.join("PS3_GAME/PARAM.SFO"), b"x").unwrap();
        std::fs::write(root.join("PS3_GAME/USRDIR/EBOOT.BIN"), b"x").unwrap();
        assert!(missing_ps3_game_items(&root).unwrap().is_empty());
    }

    fn walk(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(folder) = stack.pop() {
            for entry in std::fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                out.push(path);
            }
        }
        out.sort();
        out
    }
}
