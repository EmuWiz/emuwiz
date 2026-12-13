//! Whether an Atari ST disk starts by itself, and what to start when not.
//!
//! An ST boots a disk with an executable boot sector or a program in `AUTO`.
//! Any other disk stops at the desktop, where a person opens drive A and
//! double-clicks the game. When such a disk holds exactly one program, Hatari
//! can do that (`--auto`). With several, EmuWiz never guesses.
//!
//! Read from the disk image's own FAT12 directory; nothing is written.

use std::borrow::Cow;
use std::path::Path;

const SECTOR: usize = 512;
const MAX_DEPTH: usize = 4;
/// Directory entries read in all, files and folders: far more than a real
/// disk has.
const MAX_ENTRIES: usize = 4096;
const MAX_IMAGE: usize = 4 * 1024 * 1024;

/// How a disk starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskStart {
    /// By itself, or the disk cannot be read as a plain ST disk: it is left
    /// to the machine.
    ByItself,
    /// It stops at the desktop and this is its one program (`DIR\GAME.PRG`).
    Program(String),
    /// It stops at the desktop and a person must choose.
    Choose(Vec<String>),
}

impl DiskStart {
    /// What to do at the desktop, when somebody has to do it. `starts_one`:
    /// whether the TOS in use lets Hatari start the one program itself.
    #[must_use]
    pub fn at_the_desktop(&self, starts_one: bool) -> Option<String> {
        match self {
            Self::ByItself => None,
            Self::Program(_) if starts_one => None,
            Self::Program(program) => Some(format!(
                "This disk stops at the Atari desktop, and this TOS version is too old for EmuWiz to start the game from there. Double-click drive A, then {}.",
                program.replace('\\', ", then ")
            )),
            Self::Choose(programs) => Some(format!(
                "This disk stops at the Atari desktop and EmuWiz cannot tell which program is the game. Double-click drive A, then the game: {}.",
                programs.join(", ")
            )),
        }
    }
}

/// Whether the TOS image starting with `header` can be told to start a
/// program: Hatari needs TOS 1.04 or later, which every EmuTOS says it is.
#[must_use]
pub fn tos_can_start(header: &[u8]) -> bool {
    header
        .get(2..4)
        .is_some_and(|v| (0x0104..0x0500).contains(&u16::from_be_bytes([v[0], v[1]])))
}

/// [`tos_can_start`] for the image at `path`.
#[must_use]
pub fn tos_file_can_start(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && tos_can_start(&header)
}

/// The `--auto` value for a disk named `name` with these bytes, when Hatari
/// should start its one program.
#[must_use]
pub fn auto_argument(name: &Path, bytes: &[u8], tos: &Path) -> Option<String> {
    match disk_start(name, bytes) {
        DiskStart::Program(program) if tos_file_can_start(tos) => Some(format!("A:\\{program}")),
        _ => None,
    }
}

/// How the disk image `bytes` starts; `name` gives its format.
#[must_use]
pub fn disk_start(name: &Path, bytes: &[u8]) -> DiskStart {
    let extension = name
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let image = match extension.as_str() {
        "st" => Some(Cow::Borrowed(bytes)),
        "msa" => unpack_msa(bytes).map(Cow::Owned),
        _ => None,
    };
    image
        .and_then(|image| look(&image))
        .unwrap_or(DiskStart::ByItself)
}

fn unpack_msa(bytes: &[u8]) -> Option<Vec<u8>> {
    let word = |at: usize| {
        Some(usize::from(u16::from_be_bytes([
            *bytes.get(at)?,
            *bytes.get(at + 1)?,
        ])))
    };
    let (sectors, sides, first, last) = (word(2)?, word(4)? + 1, word(6)?, word(8)?);
    if word(0)? != 0x0e0f || !(1..=36).contains(&sectors) || sides > 2 || first != 0 || last > 90 {
        return None;
    }
    let track = sectors * SECTOR;
    let mut image = Vec::with_capacity((last + 1) * sides * track);
    let mut at = 10;
    for _ in 0..(last + 1) * sides {
        let length = word(at)?;
        let packed = bytes.get(at + 2..at + 2 + length)?;
        at += 2 + length;
        let end = image.len() + track;
        if length == track {
            image.extend_from_slice(packed);
            continue;
        }
        let mut i = 0;
        while i < packed.len() {
            if packed[i] == 0xe5 {
                let run = packed.get(i + 1..i + 4)?;
                let count = usize::from(u16::from_be_bytes([run[1], run[2]]));
                if image.len() + count > end {
                    return None;
                }
                image.resize(image.len() + count, run[0]);
                i += 4;
            } else {
                image.push(packed[i]);
                i += 1;
            }
        }
        if image.len() != end {
            return None;
        }
    }
    Some(image)
}

struct Volume<'a> {
    image: &'a [u8],
    fat: &'a [u8],
    data: usize,
    cluster: usize,
}

/// One look through a disk's folders.
struct Walk {
    found: Vec<Found>,
    folders: std::collections::HashSet<usize>,
    entries: usize,
}

struct Found {
    path: String,
    first_cluster: usize,
    size: usize,
}

impl Volume<'_> {
    fn next(&self, cluster: usize) -> Option<usize> {
        let at = cluster * 3 / 2;
        let pair = u16::from_le_bytes([*self.fat.get(at)?, *self.fat.get(at + 1)?]);
        let next = usize::from(if cluster % 2 == 1 {
            pair >> 4
        } else {
            pair & 0xfff
        });
        (2..0xff0).contains(&next).then_some(next)
    }

    fn chain(&self, first: usize, limit: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut cluster = Some(first).filter(|first| *first >= 2);
        while let Some(current) = cluster {
            let start = self.data + (current - 2) * self.cluster;
            let Some(part) = self.image.get(start..start + self.cluster) else {
                break;
            };
            bytes.extend_from_slice(part);
            if bytes.len() >= limit {
                break;
            }
            cluster = self.next(current);
        }
        bytes.truncate(limit);
        bytes
    }

    /// `None` when the folders cannot all be read: one leads back to itself
    /// or is named twice, they go too deep, or there are too many entries.
    /// What was not seen might be a second program.
    fn list(&self, entries: &[u8], inside: &str, depth: usize, walk: &mut Walk) -> Option<()> {
        for entry in entries.chunks_exact(32) {
            if entry[0] == 0 {
                break;
            }
            walk.entries += 1;
            if walk.entries > MAX_ENTRIES {
                return None;
            }
            // Deleted, a volume label, or `.` and `..`.
            if entry[0] == 0xe5 || entry[11] & 8 != 0 || entry[0] == b'.' {
                continue;
            }
            let text = |part: &[u8]| String::from_utf8_lossy(part).trim_end().to_string();
            let (stem, kind) = (text(&entry[..8]), text(&entry[8..11]));
            let name = if kind.is_empty() {
                stem
            } else {
                format!("{stem}.{kind}")
            };
            let path = format!("{inside}{name}");
            let first_cluster = usize::from(u16::from_le_bytes([entry[26], entry[27]]));
            if entry[11] & 16 != 0 {
                if depth >= MAX_DEPTH || !walk.folders.insert(first_cluster) {
                    return None;
                }
                let folder = self.chain(first_cluster, 64 * 1024);
                self.list(&folder, &format!("{path}\\"), depth + 1, walk)?;
            } else {
                walk.found.push(Found {
                    path,
                    first_cluster,
                    size: u32::from_le_bytes([entry[28], entry[29], entry[30], entry[31]]) as usize,
                });
            }
        }
        Some(())
    }
}

/// `None` when this is not a disk a desktop could show.
fn look(image: &[u8]) -> Option<DiskStart> {
    let boot = image.get(..SECTOR)?;
    if image.len() > MAX_IMAGE {
        return None;
    }
    let sum = boot.chunks_exact(2).fold(0u16, |sum, pair| {
        sum.wrapping_add(u16::from_be_bytes([pair[0], pair[1]]))
    });
    if sum == 0x1234 {
        return Some(DiskStart::ByItself);
    }
    let word = |at: usize| usize::from(u16::from_le_bytes([boot[at], boot[at + 1]]));
    let (per_cluster, reserved, fats) = (usize::from(boot[13]), word(14), usize::from(boot[16]));
    let (root_entries, per_fat) = (word(17), word(22));
    if word(11) != SECTOR
        || !matches!(per_cluster, 1 | 2 | 4)
        || !(1..=2).contains(&fats)
        || reserved == 0
        || root_entries == 0
        || per_fat == 0
    {
        return None;
    }
    let root = (reserved + fats * per_fat) * SECTOR;
    let data = root + (root_entries * 32).div_ceil(SECTOR) * SECTOR;
    let volume = Volume {
        image,
        fat: image.get(reserved * SECTOR..(reserved + per_fat) * SECTOR)?,
        data,
        cluster: per_cluster * SECTOR,
    };
    let mut walk = Walk {
        found: Vec::new(),
        folders: std::collections::HashSet::new(),
        entries: 0,
    };
    volume.list(image.get(root..root + root_entries * 32)?, "", 0, &mut walk)?;
    let files = walk.found;

    let kind = |file: &Found| {
        file.path
            .rsplit_once('.')
            .map(|(_, kind)| kind.to_ascii_uppercase())
            .unwrap_or_default()
    };
    let programs: Vec<&Found> = files
        .iter()
        .filter(|file| matches!(kind(file).as_str(), "PRG" | "TOS" | "APP") && file.size > 28)
        // A GEMDOS program starts with a branch over its header.
        .filter(|file| volume.chain(file.first_cluster, 2) == [0x60, 0x1a])
        .collect();
    if programs.iter().any(|p| p.path.starts_with("AUTO\\")) {
        return Some(DiskStart::ByItself);
    }
    // The desktop's own settings may name a program to start (`#Z`).
    let starts_one = files
        .iter()
        .filter(|f| {
            matches!(
                f.path.as_str(),
                "DESKTOP.INF" | "NEWDESK.INF" | "EMUDESK.INF"
            )
        })
        .any(|f| {
            volume
                .chain(f.first_cluster, f.size.min(16 * 1024))
                .windows(2)
                .any(|pair| pair == b"#Z")
        });
    if starts_one {
        return Some(DiskStart::ByItself);
    }
    match programs.as_slice() {
        [] => None,
        [one] if is_plain(&one.path) && !is_tool(&one.path) => {
            Some(DiskStart::Program(one.path.clone()))
        }
        several => Some(DiskStart::Choose(
            several.iter().take(8).map(|p| p.path.clone()).collect(),
        )),
    }
}

/// Whether the path can be handed over as it is.
fn is_plain(path: &str) -> bool {
    path.bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'/' | b':' | b'*' | b'?'))
}

/// A program that prepares disks rather than being a game is never started
/// without a person asking for it.
fn is_tool(path: &str) -> bool {
    let name = path
        .rsplit('\\')
        .next()
        .unwrap_or(path)
        .to_ascii_uppercase();
    ["INSTAL", "BACKUP", "FORMAT", "COPY", "DISKCOPY"]
        .iter()
        .any(|tool| name.starts_with(tool))
}

#[cfg(test)]
#[path = "hatari_autostart_tests.rs"]
pub(crate) mod tests;
