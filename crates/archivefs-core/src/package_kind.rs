//! What a PlayStation 3, PSP, Vita or PlayStation 4 package is (base game,
//! update or DLC), from the unencrypted first block of the file. Nothing
//! else of the package is read, and a value this module does not know is
//! "not known", never a guess that it is a game.
//!
//! The values are the ones the emulators' own installers use (RPCS3 for
//! `\x7FPKG`, shadPS4 0.5.0 for `\x7FCNT`). [`PackageKind::words`] says so
//! for each kind that was not yet seen in a real package.

use std::path::Path;

use crate::ps3_disc_evidence::{derive_title_id_from_content_id, parse_pkg_header};
use crate::ps3_packages::{package_read_location, parse_metadata};
use crate::safe_read::{TrustedRoots, open_bounded_read};
use crate::scan_links::{LinkResolver, runs_through_link};
use crate::{GameFolder, GameFolderContent};

/// All that is ever read of a package here.
const FIRST_BLOCK: usize = 4096;

/// The patch flag of a PS3, PSP or Vita package.
const PATCH: u32 = 0x10;
/// The first-patch and later-patch flags of a PS4 package; the delta and
/// cumulative patch values contain the second one.
const PS4_PATCH: u32 = 0x0010_0000 | 0x4000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Game,
    Update,
    Dlc,
    /// What the header says fits this kind, but no real package of this
    /// system and kind was seen yet.
    ProbablyUpdate,
    ProbablyDlc,
    NotKnown,
}

impl PackageKind {
    /// The words shown for it. A kind that was not confirmed on a real
    /// package says so.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Game => "Base game (from the package itself)",
            Self::Update => "Update (from the package itself)",
            Self::Dlc => "DLC (from the package itself)",
            Self::ProbablyUpdate => {
                "Probably an update (package rule not yet tested on a real one)"
            }
            Self::ProbablyDlc => "Probably DLC (package rule not yet tested on a real one)",
            Self::NotKnown => "Kind not known",
        }
    }
}

fn u32_at(block: &[u8], at: usize) -> Option<u32> {
    let bytes = block.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// The kind the first block of a package states.
#[must_use]
pub fn kind_in_first_block(block: &[u8]) -> PackageKind {
    if block.starts_with(b"\x7fCNT") {
        return ps4_kind(block).unwrap_or(PackageKind::NotKnown);
    }
    let Some(header) = parse_pkg_header(block) else {
        return PackageKind::NotKnown;
    };
    if header.revision != 0x8000 || !matches!(header.package_type, 1 | 2) {
        return PackageKind::NotKnown;
    }
    let table = usize::try_from(header.metadata_offset)
        .ok()
        .and_then(|at| block.get(at..))
        .unwrap_or_default();
    let stated = parse_metadata(table, header.metadata_count);
    let (Some(content), Some(flags)) = (stated.content, stated.flags) else {
        return PackageKind::NotKnown;
    };
    let patch = flags & PATCH != 0;
    match content {
        // A PS3 update has the type of its game and is marked as a patch.
        0x05 if patch => PackageKind::Update,
        // Game data of a PS3 game: DLC, unless it is marked as a patch.
        0x04 if patch => PackageKind::ProbablyUpdate,
        0x04 => PackageKind::Dlc,
        // A PS3 game, a classic, a PSP, PC Engine, minis or NEOGEO title,
        // and a Vita game.
        0x05 | 0x06 | 0x07 | 0x0E | 0x0F | 0x10 | 0x12 | 0x14 | 0x15 if !patch => PackageKind::Game,
        0x15 => PackageKind::ProbablyUpdate,
        0x16 => PackageKind::ProbablyDlc,
        _ => PackageKind::NotKnown,
    }
}

fn ps4_kind(block: &[u8]) -> Option<PackageKind> {
    let (content, flags) = (u32_at(block, 0x74)?, u32_at(block, 0x78)?);
    Some(match content {
        0x1A if flags & PS4_PATCH == 0 => PackageKind::Game,
        0x1A | 0x1E => PackageKind::ProbablyUpdate,
        0x1B => PackageKind::ProbablyDlc,
        _ => PackageKind::NotKnown,
    })
}

/// The kind of the package of a library row, read at its real place. `None`
/// for a file that is not a `.pkg`. A package on remote storage is not read.
/// Reads the disk: never call it on the window's own thread.
#[must_use]
pub fn kind_of_row(row: &Path, storage: &LinkResolver) -> Option<PackageKind> {
    if !row
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
    {
        return None;
    }
    if !runs_through_link(row) && storage.is_remote(row) {
        return Some(PackageKind::NotKnown);
    }
    Some(first_block(row).map_or(PackageKind::NotKnown, |block| kind_in_first_block(&block)))
}

/// The library's name for the Vita.
pub(crate) const VITA: &str = "PlayStation Vita";

/// Whether `raw` is the title ID of a retail Vita game: `PCS`, a region
/// letter and five digits. PS3, PSP and PS4 IDs never have that shape.
#[must_use]
pub fn is_vita_title_id(raw: &str) -> bool {
    let id = raw.as_bytes();
    id.len() == 9
        && id.starts_with(b"PCS")
        && id[3].is_ascii_uppercase()
        && id[4..].iter().all(u8::is_ascii_digit)
}

/// Whether the first block is of a Vita package: its content type is the
/// Vita one (game or add-on) and its content ID names a Vita title.
fn is_vita_first_block(block: &[u8]) -> bool {
    let Some(header) = parse_pkg_header(block) else {
        return false;
    };
    let table = usize::try_from(header.metadata_offset)
        .ok()
        .and_then(|at| block.get(at..))
        .unwrap_or_default();
    let content = parse_metadata(table, header.metadata_count).content;
    header.revision == 0x8000
        && header.package_type == 2
        && matches!(content, Some(0x15 | 0x16))
        && derive_title_id_from_content_id(&header.content_id)
            .is_some_and(|id| is_vita_title_id(&id))
}

/// Whether the first block is of a package for the PSP: made for the PSP or
/// the Vita, with a content type only the PSP has (a PSP game, a PSP go
/// game, a mini, a NEOGEO title). A PS1 Classic is not among them: the PS3
/// takes those too.
fn is_psp_first_block(block: &[u8]) -> bool {
    let Some(header) = parse_pkg_header(block) else {
        return false;
    };
    let table = usize::try_from(header.metadata_offset)
        .ok()
        .and_then(|at| block.get(at..))
        .unwrap_or_default();
    let content = parse_metadata(table, header.metadata_count).content;
    header.revision == 0x8000
        && header.package_type == 2
        && matches!(content, Some(0x07 | 0x0E | 0x0F | 0x10))
}

/// Whether a row keeps the system it is listed under although other evidence
/// names `other`: a package moves from one PlayStation to another by a
/// person's choice only. The game in it may come from an older one.
pub(crate) fn keeps_its_playstation(row: &Path, listed: &str, other: &str) -> bool {
    let playstation = |name: &str| {
        let id = crate::canonical_platform_for_alias(name).unwrap_or(name);
        matches!(id, "PSX" | "PS2" | "PS3" | "PS4" | "PS5" | "PSP") || id == VITA
    };
    listed != other
        && playstation(listed)
        && playstation(other)
        && row
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"))
}

/// The library's name for the PSP or the Vita, when the `.pkg` of a library
/// row is for one of them by its own header: one small read. Reads the disk.
pub(crate) fn psp_or_vita_package(row: &Path) -> Option<&'static str> {
    let block = first_block(row)?;
    if is_vita_first_block(&block) {
        Some(VITA)
    } else {
        is_psp_first_block(&block).then_some("PSP")
    }
}

/// The unpacked Vita game in `real`, from its own `sce_sys/param.sfo`. A
/// folder of saves or of system files has the same layout and is not one.
#[must_use]
pub fn vita_game_folder(real: &Path) -> Option<GameFolder> {
    let observed = crate::ps4_layout_evidence::observe_ps4_directory(real);
    let title_id = observed.raw_title_id()?.trim();
    if !is_vita_title_id(title_id) {
        return None;
    }
    let content = match observed.category()?.trim() {
        "gd" => GameFolderContent::Game,
        "gp" => GameFolderContent::Update,
        "ac" => GameFolderContent::AddOn,
        _ => return None,
    };
    Some(GameFolder {
        platform: VITA,
        title_id: title_id.to_owned(),
        title: observed.title().map(str::to_owned),
        content,
    })
}

/// The size a package gives itself in its first block.
fn stated_size(block: &[u8]) -> Option<u64> {
    let at = |offset: usize| {
        let bytes = block.get(offset..offset + 8)?;
        Some(u64::from_be_bytes(bytes.try_into().ok()?))
    };
    if block.starts_with(b"\x7fPKG") {
        at(0x18)
    } else if block.starts_with(b"\x7fCNT") {
        at(0x430)
    } else {
        None
    }
}

/// Whether the file of a library row is empty or shorter than its own
/// header/directory says: a download still under way or broken off. Never said
/// of a part of a package in several files, whose header counts all of them.
pub(crate) fn is_shorter_than_it_says(row: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(row) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let length = metadata.len();
    if length == 0 {
        return true;
    }
    let Some(extension) = row.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    if extension.eq_ignore_ascii_case("zip") {
        // Only reads the ZIP end-of-central-directory tail (no decompression or hashing).
        // One part of a ZIP in several cannot be opened alone and says nothing.
        return !is_part_of_a_split_zip(row)
            && std::fs::File::open(row).is_ok_and(|file| zip::ZipArchive::new(file).is_err());
    }
    if extension.eq_ignore_ascii_case("7z") {
        return is_truncated_7z(row, length);
    }
    if !extension.eq_ignore_ascii_case("pkg") {
        return false;
    }
    let one_of_several = row
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| {
            stem.rsplit_once('_').is_some_and(|(_, part)| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
            })
        })
        || row.with_extension("pkg.66600").exists();
    !one_of_several
        && first_block(row)
            .and_then(|block| stated_size(&block))
            .is_some_and(|stated| length < stated)
}

/// Whether `row` is the last part of a ZIP in several files (`.z01`, `.z02`,
/// … `.zip`): another part is beside it, or its end says it is not the first.
fn is_part_of_a_split_zip(row: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    if ["z01", "Z01"]
        .iter()
        .any(|part| row.with_extension(part).exists())
    {
        return true;
    }
    // The end record is the last 22 bytes and a comment of at most 64 KiB.
    let mut end = Vec::new();
    let read = std::fs::File::open(row).and_then(|mut file| {
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(22 + 0xFFFF)))?;
        file.take(22 + 0xFFFF).read_to_end(&mut end)
    });
    read.is_ok()
        && end
            .windows(22)
            .rev()
            .find(|record| record.starts_with(b"PK\x05\x06"))
            .is_some_and(|record| {
                let disk = u16::from_le_bytes([record[4], record[5]]);
                disk != 0 && disk != u16::MAX
            })
}

fn is_truncated_7z(row: &Path, length: u64) -> bool {
    use std::io::Read;
    if length < 32 {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(row) else {
        return false;
    };
    let mut header = [0_u8; 32];
    if file.read_exact(&mut header).is_err() {
        return true;
    }
    if !header.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return true;
    }
    let next_header_offset = u64::from_le_bytes(header[12..20].try_into().unwrap());
    let next_header_size = u64::from_le_bytes(header[20..28].try_into().unwrap());
    32_u64
        .checked_add(next_header_offset)
        .and_then(|end| end.checked_add(next_header_size))
        .is_none_or(|needed| length < needed)
}

fn first_block(row: &Path) -> Option<Vec<u8>> {
    let real = package_read_location(row)?;
    let mut file = open_bounded_read(&real, &TrustedRoots::from_paths(real.parent())).ok()?;
    let wanted = usize::try_from(file.len())
        .unwrap_or(FIRST_BLOCK)
        .min(FIRST_BLOCK);
    file.read_exact_at(0, wanted, FIRST_BLOCK)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up package header with a content type and flags.
    fn pkg(content: u32, flags: Option<u32>) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x280];
        bytes[..4].copy_from_slice(b"\x7fPKG");
        bytes[4..6].copy_from_slice(&0x8000_u16.to_be_bytes());
        bytes[6..8].copy_from_slice(&2_u16.to_be_bytes());
        bytes[8..12].copy_from_slice(&0x280_u32.to_be_bytes());
        let values = [(2, Some(content)), (3, flags)];
        let stated: Vec<(u32, u32)> = values
            .into_iter()
            .filter_map(|(id, value)| Some((id, value?)))
            .collect();
        bytes[12..16].copy_from_slice(&(stated.len() as u32).to_be_bytes());
        for (id, value) in stated {
            for part in [id, 4, value] {
                bytes.extend_from_slice(&part.to_be_bytes());
            }
        }
        bytes
    }

    fn ps4(content: u32, flags: u32) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x100];
        bytes[..4].copy_from_slice(b"\x7fCNT");
        bytes[0x74..0x78].copy_from_slice(&content.to_be_bytes());
        bytes[0x78..0x7C].copy_from_slice(&flags.to_be_bytes());
        bytes
    }

    #[test]
    fn a_package_header_tells_game_update_and_dlc_apart() {
        for (bytes, kind) in [
            (pkg(0x05, Some(0x4E)), PackageKind::Game),
            (pkg(0x05, Some(0x5E)), PackageKind::Update),
            (pkg(0x04, Some(0x1E)), PackageKind::ProbablyUpdate),
            (pkg(0x04, Some(0x0E)), PackageKind::Dlc),
            (pkg(0x15, Some(0x200E)), PackageKind::Game),
            (pkg(0x15, Some(0x1E)), PackageKind::ProbablyUpdate),
            (pkg(0x16, Some(0x0E)), PackageKind::ProbablyDlc),
            (ps4(0x1A, 0x0A00_0000), PackageKind::Game),
            (ps4(0x1A, 0x0010_0000), PackageKind::ProbablyUpdate),
            (ps4(0x1A, 0x6000_0000), PackageKind::ProbablyUpdate),
            (ps4(0x1E, 0x4100_0000), PackageKind::ProbablyUpdate),
            (ps4(0x1B, 0), PackageKind::ProbablyDlc),
        ] {
            assert_eq!(kind_in_first_block(&bytes), kind);
        }
    }

    #[test]
    fn what_a_header_does_not_say_is_never_called_a_game() {
        let mut debug = pkg(0x05, Some(0));
        debug[4] = 0;
        let mut cut = pkg(0x05, Some(0));
        cut.truncate(0x284);
        for bytes in [
            pkg(0x99, Some(0)),
            pkg(0x05, None),
            pkg(0x06, Some(0x10)),
            pkg(0x09, Some(0)),
            ps4(0x99, 0),
            ps4(0x1C, 0),
            b"\x7fCNT".to_vec(),
            b"\x7fPKG".to_vec(),
            debug,
            cut,
            vec![0; 4096],
            Vec::new(),
        ] {
            assert_eq!(kind_in_first_block(&bytes), PackageKind::NotKnown);
        }
    }

    #[test]
    fn a_kind_not_seen_in_a_real_package_says_so() {
        for kind in [PackageKind::ProbablyUpdate, PackageKind::ProbablyDlc] {
            assert!(kind.words().contains("not yet tested"), "{kind:?}");
        }
        for kind in [PackageKind::Game, PackageKind::Update, PackageKind::Dlc] {
            assert!(!kind.words().contains("not yet"), "{kind:?}");
        }
    }

    /// The header above with a content ID in it.
    fn pkg_of(content: u32, content_id: &str) -> Vec<u8> {
        let mut bytes = pkg(content, Some(0x0E));
        bytes[0x30..0x30 + content_id.len()].copy_from_slice(content_id.as_bytes());
        bytes
    }

    #[test]
    fn a_vita_package_is_known_by_its_content_type_and_title_id_together() {
        assert!(is_vita_first_block(&pkg_of(
            0x15,
            "UP0000-PCSE00001_00-MADEUPMADEUP0000"
        )));
        assert!(is_vita_first_block(&pkg_of(
            0x16,
            "EP0000-PCSB00001_00-MADEUPMADEUP0000"
        )));
        for other in [
            pkg_of(0x05, "UP0000-NPUB00001_00-MADEUPMADEUP0000"),
            pkg_of(0x06, "UP0000-NPUJ00001_00-MADEUPMADEUP0000"),
            pkg_of(0x05, "UP0000-PCSE00001_00-MADEUPMADEUP0000"),
            pkg_of(0x15, "UP0000-NPUB00001_00-MADEUPMADEUP0000"),
            pkg_of(0x15, ""),
            ps4(0x1A, 0),
            Vec::new(),
        ] {
            assert!(!is_vita_first_block(&other));
        }
    }

    #[test]
    fn a_package_only_the_psp_uses_is_one_of_the_psp() {
        let id = "UP0000-NPUH00001_00-MADEUPMADEUP0000";
        for content in [0x07, 0x0E, 0x0F, 0x10] {
            assert!(is_psp_first_block(&pkg_of(content, id)), "{content:#x}");
            let mut ps3 = pkg_of(content, id);
            ps3[6..8].copy_from_slice(&1_u16.to_be_bytes());
            assert!(!is_psp_first_block(&ps3), "made for the PS3");
        }
        for other in [
            pkg_of(0x05, id),
            pkg_of(0x06, id),
            pkg_of(0x15, "UP0000-PCSE00001_00-MADEUPMADEUP0000"),
            ps4(0x1A, 0),
            Vec::new(),
        ] {
            assert!(!is_psp_first_block(&other));
        }
    }

    #[test]
    fn a_package_shorter_than_it_says_is_not_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut ps3 = pkg(0x05, Some(0x4E));
        ps3[0x18..0x20].copy_from_slice(&9000_u64.to_be_bytes());
        ps3.resize(8000, 0);
        let mut four = ps4(0x1A, 0);
        four.resize(8000, 0);
        four[0x430..0x438].copy_from_slice(&9000_u64.to_be_bytes());
        for (name, bytes) in [("Three.pkg", ps3), ("Four.pkg", four)] {
            let path = root.join(name);
            std::fs::write(&path, &bytes).unwrap();
            assert!(is_shorter_than_it_says(&path), "{name}");
            // The first of several files states the size of all of them.
            let part = root.join(name.replace(".pkg", "_0.pkg"));
            std::fs::write(&part, &bytes).unwrap();
            assert!(!is_shorter_than_it_says(&part), "{name}");
            let mut whole = bytes;
            whole.resize(9000, 0);
            std::fs::write(&path, whole).unwrap();
            assert!(!is_shorter_than_it_says(&path), "{name}");
        }
    }

    #[test]
    fn a_zip_in_several_parts_is_not_judged_by_one_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("game.bin", zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, &[7; 500]).unwrap();
        let whole = zip.finish().unwrap().into_inner();
        // The last part: its end record says it is the second disk.
        let mut last = whole[whole.len() / 2..].to_vec();
        let end = last.len() - 22;
        last[end + 4] = 1;
        let path = dir.path().join("Made Up.zip");
        std::fs::write(&path, &last).unwrap();
        assert!(!is_shorter_than_it_says(&path), "the first part is away");
        std::fs::write(dir.path().join("Made Up.z01"), &whole[..50]).unwrap();
        assert!(!is_shorter_than_it_says(&path));
        // One that broke off is still not whole.
        let broken = dir.path().join("Broken.zip");
        std::fs::write(&broken, &whole[..whole.len() / 2]).unwrap();
        assert!(is_shorter_than_it_says(&broken));
        std::fs::write(&broken, &whole).unwrap();
        assert!(!is_shorter_than_it_says(&broken));
    }

    #[test]
    fn a_package_in_a_ps3_folder_stays_there_whatever_its_header_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("ps3")).unwrap();
        for (name, content, id, system) in [
            (
                "Vita.pkg",
                0x15,
                "UP0000-PCSE00001_00-MADEUPMADEUP0000",
                "PS3",
            ),
            (
                "Three.pkg",
                0x05,
                "UP0000-NPUB00001_00-MADEUPMADEUP0000",
                "PS3",
            ),
        ] {
            let path = root.join("ps3").join(name);
            let mut bytes = pkg_of(content, id);
            bytes.resize(9000, 0xAB);
            std::fs::write(&path, bytes).unwrap();
            let row = crate::Archive::from_path_in_root(&path, &root).unwrap();
            assert_eq!(row.identity.platform.as_deref(), Some(system), "{name}");
        }
        // No folder names a system: then the package's own header does.
        let path = root.join("Vita.pkg");
        let mut bytes = pkg_of(0x15, "UP0000-PCSE00001_00-MADEUPMADEUP0000");
        bytes.resize(9000, 0xAB);
        std::fs::write(&path, bytes).unwrap();
        let row = crate::Archive::from_path_in_root(&path, &root).unwrap();
        assert_eq!(row.identity.platform.as_deref(), Some(VITA));
    }

    #[test]
    fn only_a_package_between_two_playstations_keeps_its_system() {
        let keeps =
            |file: &str, listed, other| keeps_its_playstation(Path::new(file), listed, other);
        assert!(keeps("/games/a.pkg", "PS3", "PSP"));
        assert!(keeps("/games/a.PKG", "PS4", "PS2"));
        assert!(!keeps("/games/a.pkg", "PS3", "PS3"));
        assert!(!keeps("/games/a.iso", "PS3", "PSP"));
        assert!(!keeps("/games/a.pkg", "Xbox", "PS3"));
    }

    #[test]
    fn a_row_is_read_at_its_file_and_only_when_it_is_a_package() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let storage = LinkResolver::live(None);
        let path = root.join("Made Up.PKG");
        let mut bytes = pkg(0x05, Some(0x4E));
        bytes.resize(9000, 0xAB);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(kind_of_row(&path, &storage), Some(PackageKind::Game));
        assert_eq!(kind_of_row(&root.join("Made Up.iso"), &storage), None);
        let gone = root.join("Gone.pkg");
        assert_eq!(kind_of_row(&gone, &storage), Some(PackageKind::NotKnown));
    }
}
