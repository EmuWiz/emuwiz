//! What a PlayStation 3, PSP, Vita or PlayStation 4 package is (base game,
//! update or DLC), from the unencrypted first block of the file. Nothing
//! else of the package is read, and a value this module does not know is
//! "not known", never a guess that it is a game.
//!
//! The values are the ones the emulators' own installers use (RPCS3 for
//! `\x7FPKG`, shadPS4 0.5.0 for `\x7FCNT`). [`PackageKind::words`] says so
//! for each kind that was not yet seen in a real package.

use std::path::Path;

use crate::ps3_disc_evidence::parse_pkg_header;
use crate::ps3_packages::{package_read_location, parse_metadata};
use crate::safe_read::{TrustedRoots, open_bounded_read};
use crate::scan_links::{LinkResolver, runs_through_link};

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
