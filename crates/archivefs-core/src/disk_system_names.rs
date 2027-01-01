//! What the first bytes of a floppy image say about the computers it is for.
//!
//! `.ipf` and `.dsk` are shared by many home computers, so the ending alone
//! settles nothing. Some of these images say more in their first bytes, and
//! only those are read, never the whole file:
//!
//! * `.ipf`: the `INFO` record lists the machines ([`crate::ipf_info`]);
//! * `.dsk`, MSX: the boot sector starts with the jump `EB FE 90` (MSX-DOS;
//!   the MSX Technical Data Book), where a PC disk has a real jump. It says
//!   MSX, never which generation;
//! * `.dsk`, Amstrad: the `MV - CPC` / `EXTENDED CPC DSK` container of CPCEMU,
//!   also used for Spectrum +3 disks.
//!
//! When more than one system is named, this is a help for the person's choice
//! and never a system set by itself.

use std::io::Read;
use std::path::Path;

/// Bytes read of a `.dsk`: the start of its boot sector or container name.
const DSK_START: u64 = 22;

/// The systems the image itself names, in its own order. `None` when it says
/// nothing EmuWiz knows, names a machine EmuWiz does not know, or cannot be
/// read. Never follows a final symlink or blocks on a FIFO.
pub fn systems_named(path: &Path) -> Option<Vec<&'static str>> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        // One unknown machine among them: the list would be incomplete.
        "ipf" => crate::ipf_info::read_ipf_platforms(path)
            .ok()??
            .into_iter()
            .collect(),
        "dsk" => {
            let file = crate::launch::process_spawn::open_regular_file_nonblocking(path).ok()?;
            let mut start = Vec::new();
            file.take(DSK_START).read_to_end(&mut start).ok()?;
            dsk_systems(&start).map(<[_]>::to_vec)
        }
        _ => None,
    }
}

fn dsk_systems(start: &[u8]) -> Option<&'static [&'static str]> {
    // The media byte at 0x15 (F8 to FF) of a FAT floppy, beside the jump.
    if start.starts_with(&[0xEB, 0xFE, 0x90]) && start.get(0x15).is_some_and(|m| *m >= 0xF8) {
        return Some(&["MSX", "MSX2", "MSX turboR"]);
    }
    (start.starts_with(b"MV - CPC") || start.starts_with(b"EXTENDED CPC DSK"))
        .then_some(&["Amstrad CPC", "ZX Spectrum"])
}

/// Formats that one system alone uses, with the first bytes each must have
/// where the format defines them (empty: the ending is all there is to go by).
///
/// Chosen by hand from the platform registry, not derived from it: an ending
/// the registry lists once can still be used elsewhere (`.cso` also holds
/// PlayStation 2 discs, `.lha` any files at all). Shared endings (`.rvz`,
/// `.pbp`, `.gb`) are never here.
const ONE_SYSTEM_FORMATS: &[(&str, &[u8])] = &[
    ("wbfs", b"WBFS"),
    ("nes", b"NES\x1a"),
    ("fds", b""),
    ("unf", b"UNIF"),
    ("nds", b""),
    ("gba", b""),
    ("gbc", b""),
    ("3ds", b""),
    ("cia", b""),
    ("cci", b""),
    ("z64", b""),
    ("n64", b""),
    ("v64", b""),
    ("xci", b""),
    ("nsp", b""),
    ("nsz", b""),
    ("wud", b""),
    ("wux", b"WUX0"),
    ("vpk", b"PK"),
    ("xbe", b"XBEH"),
    ("gdi", b""),
    ("gg", b""),
    ("sms", b""),
    ("sfc", b""),
    ("smc", b""),
    ("32x", b""),
    ("a26", b""),
    ("a52", b""),
    ("a78", b""),
    ("lnx", b""),
    ("stx", b"RSY\0"),
    ("msa", b"\x0e\x0f"),
    ("adz", b"\x1f\x8b"),
    ("dms", b"DMS!"),
    ("vb", b""),
    ("ngc", b""),
    ("wsc", b""),
];

/// The one system that uses files with this ending (lower case, no dot).
pub fn only_system_of(extension: &str) -> Option<&'static str> {
    ONE_SYSTEM_FORMATS.iter().find(|(e, _)| *e == extension)?;
    let mut using = crate::platform::PLATFORMS
        .iter()
        .filter(|platform| platform.accepts_extension(extension));
    let only = using.next()?;
    using.next().is_none().then_some(only.id)
}

/// Whether a file starts the way its one-system format must. `None` when the
/// format defines no start EmuWiz checks, or the file cannot be read now.
/// Never follows a final symlink or blocks on a FIFO.
pub fn starts_as_its_format(path: &Path) -> Option<bool> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let (_, wanted) = ONE_SYSTEM_FORMATS
        .iter()
        .find(|(e, start)| *e == extension && !start.is_empty())?;
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut start = Vec::new();
    file.take(wanted.len() as u64)
        .read_to_end(&mut start)
        .ok()?;
    Some(start == *wanted)
}

/// What the disks of one folder say, all together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSays {
    /// The systems every disk read names, in the disks' order.
    pub systems: Vec<&'static str>,
    /// How many disks were read, and how many of those said so.
    pub read: usize,
    pub said: usize,
}

/// Disks read of one folder: enough for a hint, quick on a slow drive.
pub const READ_PER_FOLDER: usize = 16;

/// Reads the start of up to [`READ_PER_FOLDER`] of `paths`. `None` when no
/// disk says anything, or two of them contradict each other.
pub fn folder_says<'a>(paths: impl Iterator<Item = &'a Path>) -> Option<FolderSays> {
    let mut systems: Option<Vec<&'static str>> = None;
    let (mut read, mut said) = (0, 0);
    for path in paths.take(READ_PER_FOLDER) {
        read += 1;
        let Some(named) = systems_named(path) else {
            continue;
        };
        said += 1;
        match &mut systems {
            None => systems = Some(named),
            Some(all) => all.retain(|id| named.contains(id)),
        }
    }
    let systems = systems.filter(|systems| !systems.is_empty())?;
    Some(FolderSays {
        systems,
        read,
        said,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipf_info::tests::ipf_naming;

    fn msx_boot() -> Vec<u8> {
        let mut boot = vec![0; 512];
        boot[..3].copy_from_slice(&[0xEB, 0xFE, 0x90]);
        boot[0x15] = 0xF9;
        boot
    }

    #[test]
    fn a_disk_image_names_its_systems_and_a_plain_one_names_none() {
        let dir = tempfile::tempdir().unwrap();
        let says = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            systems_named(&path)
        };
        assert_eq!(
            says("a.ipf", &ipf_naming(&[1, 2])),
            Some(vec!["Amiga", "AtariST"])
        );
        // A machine EmuWiz does not know is among them: nothing is claimed.
        assert_eq!(says("b.ipf", &ipf_naming(&[1, 9])), None);
        assert_eq!(
            says("c.DSK", &msx_boot()),
            Some(vec!["MSX", "MSX2", "MSX turboR"])
        );
        assert_eq!(
            says("d.dsk", b"EXTENDED CPC DSK File\r\n"),
            Some(vec!["Amstrad CPC", "ZX Spectrum"])
        );
        // A PC boot sector, an empty file, and an ending that says nothing.
        let mut pc = msx_boot();
        pc[1] = 0x3C;
        assert_eq!(says("e.dsk", &pc), None);
        assert_eq!(says("f.dsk", b""), None);
        assert_eq!(says("g.img", &msx_boot()), None);
        for id in ["MSX", "MSX2", "MSX turboR", "Amstrad CPC", "ZX Spectrum"] {
            let known = crate::platform::platform_by_id(id).expect(id);
            assert!(known.accepts_extension("dsk"), "{id}");
        }
    }

    /// Every format listed is one system's in the registry too, so neither
    /// can start sharing an ending without this failing.
    #[test]
    fn a_one_system_format_belongs_to_exactly_one_system() {
        for (extension, _) in ONE_SYSTEM_FORMATS {
            let system = only_system_of(extension).unwrap_or_else(|| panic!("{extension}"));
            let platform = crate::platform::platform_by_id(system).unwrap();
            assert!(platform.has_strong_extension(extension), "{extension}");
            assert!(!crate::platform::is_shared_extension(extension));
        }
        assert_eq!(only_system_of("wbfs"), Some("Wii"));
        for shared in ["rvz", "gcz", "iso", "pbp", "cso", "gb", "ipf", "dsk", "lha"] {
            assert_eq!(only_system_of(shared), None, "{shared}");
        }
    }

    #[test]
    fn a_folder_says_only_what_its_disks_agree_on() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let both = write("both.ipf", &ipf_naming(&[1, 2]));
        let amiga = write("amiga.ipf", &ipf_naming(&[1]));
        let msx = write("msx.dsk", &msx_boot());
        let silent = write("silent.dsk", b"nothing known");
        let says = |paths: &[&std::path::PathBuf]| folder_says(paths.iter().map(|p| p.as_path()));
        let found = says(&[&both, &amiga]).unwrap();
        assert_eq!(found.systems, ["Amiga"]);
        let found = says(&[&msx, &silent]).unwrap();
        assert_eq!((found.read, found.said), (2, 1));
        assert_eq!(says(&[&both, &msx]), None);
        assert_eq!(says(&[&silent]), None);
    }
}
