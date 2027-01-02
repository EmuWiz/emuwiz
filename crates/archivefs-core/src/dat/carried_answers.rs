//! Whether a game listed in none of a system's lists can be in one that
//! joined since, told without reading the game.
//!
//! An answer "in none of these lists" stays true for the lists it was given
//! for while the file is the very same. So when a system's lists change, only
//! the new or changed ones have a question left, and a list that was removed
//! has none. Two things answer it without the game's contents: the checksums
//! saved for the whole file, and, for a ZIP, its own directory, which gives
//! the size and the CRC of every file inside.
//!
//! This only ever rules a list out. Whatever could be a match, and whatever
//! cannot be told for certain, is checked as before, and nothing here
//! verifies anything or dates a read that did not happen.

use std::collections::HashSet;
use std::fs::File;
use std::path::Path;

use super::audit::normalise_for_lookup;
use super::library_identity_summary::LibraryItemHashes;
use super::model::ParsedDat;

/// Files that are compared by what is inside them, or together with other
/// files: their own checksum does not rule anything out.
const COMPARED_BY_CONTENTS: &[&str] = &[
    "7z", "rar", "lha", "lzh", "lzx", "gz", "bz2", "xz", "zst", "tar", "tgz", "chd", "rvz", "wia",
    "gcz", "cso", "ciso", "zso", "jso", "dax", "wbfs", "wux", "nsz", "xcz", "pbp", "dim", "cue",
    "gdi", "m3u", "ccd", "toc", "mds", "mdf",
];

/// Everything some lists could match a file by.
#[derive(Default)]
pub(crate) struct ListedFiles {
    crc32: HashSet<String>,
    md5: HashSet<String>,
    sha1: HashSet<String>,
    /// Sizes of entries without a CRC: a ZIP's directory cannot rule these
    /// out when the size is the same. `None` is an entry without a size.
    without_crc: HashSet<Option<u64>>,
    /// The same for entries with a SHA-256 alone, which no saved checksum of
    /// a whole file has to answer.
    only_sha256: HashSet<Option<u64>>,
    /// Names of entries without any checksum, in lower case.
    only_name: HashSet<String>,
}

fn last_part(name: &str) -> String {
    name.rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_lowercase()
}

impl ListedFiles {
    pub(crate) fn add(&mut self, list: &ParsedDat) {
        for rom in list.games.iter().flat_map(|game| game.all_roms()) {
            let read = |value: &Option<String>, kind| {
                value
                    .as_deref()
                    .and_then(|value| normalise_for_lookup(value, kind))
            };
            let crc32 = read(&rom.crc32, "CRC32");
            let md5 = read(&rom.md5, "MD5");
            let sha1 = read(&rom.sha1, "SHA-1");
            let sha256 = read(&rom.sha256, "SHA-256");
            if crc32.is_none() {
                if md5.is_some() || sha1.is_some() || sha256.is_some() {
                    self.without_crc.insert(rom.size_bytes);
                } else {
                    self.only_name.insert(last_part(&rom.name));
                }
                if md5.is_none() && sha1.is_none() && sha256.is_some() {
                    self.only_sha256.insert(rom.size_bytes);
                }
            }
            self.crc32.extend(crc32);
            self.md5.extend(md5);
            self.sha1.extend(sha1);
        }
    }

    fn size_fits(sizes: &HashSet<Option<u64>>, size: u64) -> bool {
        sizes.contains(&None) || sizes.contains(&Some(size))
    }

    /// Whether none of the lists can have the unchanged file at `path`, whose
    /// saved checksums are `saved`. `false` whenever that is not certain.
    pub(crate) fn rules_out(&self, path: &Path, saved: &LibraryItemHashes) -> bool {
        let kind = path
            .extension()
            .map(|kind| kind.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if compared_by_contents(path) {
            return false;
        }
        let read = |value: &Option<String>, kind| {
            value
                .as_deref()
                .and_then(|value| normalise_for_lookup(value, kind))
        };
        let (Some(size), Some(crc32), Some(md5), Some(sha1)) = (
            saved.size_bytes,
            read(&saved.crc32, "CRC32"),
            read(&saved.md5, "MD5"),
            read(&saved.sha1, "SHA-1"),
        ) else {
            return false;
        };
        let name = path.file_name().map(|name| name.to_string_lossy());
        if self.crc32.contains(&crc32)
            || self.md5.contains(&md5)
            || self.sha1.contains(&sha1)
            || Self::size_fits(&self.only_sha256, size)
            || name.is_none_or(|name| self.only_name.contains(&last_part(&name)))
        {
            return false;
        }
        kind != "zip" || self.rules_out_members(path)
    }

    /// The same for every file in the ZIP at `path`, from its directory.
    fn rules_out_members(&self, path: &Path) -> bool {
        let Some(mut zip) = File::open(path)
            .ok()
            .and_then(|file| crate::zip_open::open_zip(file).ok())
        else {
            return false;
        };
        (0..zip.len()).all(|index| {
            let Ok(member) = zip.by_index_raw(index) else {
                return false;
            };
            if member.is_dir() {
                return true;
            }
            let Ok(name) = member.name() else {
                return false;
            };
            let name = last_part(&name);
            let packed = name
                .rsplit_once('.')
                .is_some_and(|(_, kind)| kind == "zip" || COMPARED_BY_CONTENTS.contains(&kind));
            let crc32 = normalise_for_lookup(&format!("{:08x}", member.crc32()), "CRC32");
            !packed
                && !member.encrypted()
                && crc32.is_some_and(|crc32| !self.crc32.contains(&crc32))
                && !Self::size_fits(&self.without_crc, member.size())
                && !self.only_name.contains(&name)
        })
    }
}

fn compared_by_contents(path: &Path) -> bool {
    path.extension().is_some_and(|kind| {
        COMPARED_BY_CONTENTS.contains(&kind.to_string_lossy().to_ascii_lowercase().as_str())
    })
}

/// Whether the checksum of the file itself at `path` can answer for the game
/// on this system. Of a ZIP it says only whether the file is the same one.
pub(crate) fn own_checksum_answers(platform: &str, path: &Path) -> bool {
    !compared_by_contents(path) && !compared_in_another_form(platform)
}

/// Whether the system's files are also compared in another form than they
/// have on the disk (without a header, or as an image of another kind). A
/// saved checksum says nothing about that form.
pub(crate) fn compared_in_another_form(platform: &str) -> bool {
    super::header_match::header_kind_for_platform(platform).is_some()
        || super::dim_contents::is_x68000(Some(platform))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// CRC-32 of "123456789", as the standard gives it.
    const DIGITS: &[u8] = b"123456789";
    const DIGITS_CRC: &str = "cbf43926";

    fn lists(entry: &str) -> ListedFiles {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("list.dat");
        std::fs::write(
            &file,
            format!(
                "<datafile><header><name>Synthetic - Games</name><description>x</description>\
                 </header><game name=\"A\"><rom {entry}/></game></datafile>"
            ),
        )
        .unwrap();
        let mut listed = ListedFiles::default();
        listed.add(
            &crate::dat::parsers::parse_dat_file(&file, crate::dat::limits::DatLimits::default())
                .unwrap()
                .dat,
        );
        listed
    }

    fn saved(size: u64, digit: char) -> LibraryItemHashes {
        LibraryItemHashes {
            size_bytes: Some(size),
            crc32: Some(digit.to_string().repeat(8)),
            md5: Some(digit.to_string().repeat(32)),
            sha1: Some(digit.to_string().repeat(40)),
            sha256: None,
        }
    }

    #[test]
    fn a_files_own_checksum_answers_only_where_the_file_itself_is_compared() {
        let answers = |platform: &str, name: &str| own_checksum_answers(platform, Path::new(name));
        for name in ["game.tap", "game.zip", "game.ISO"] {
            assert!(answers("Commodore 64", name), "{name}");
        }
        for name in ["game.7z", "game.RAR", "disc.chd", "disc.rvz", "disc.cue"] {
            assert!(!answers("Commodore 64", name), "{name}");
        }
        assert!(!answers("NES", "game.nes"), "compared without its header");
        assert!(!answers("Sharp X68000", "disk.xdf"));
    }

    #[test]
    fn a_saved_checksum_rules_a_list_out_only_by_the_kind_the_list_has() {
        let game = Path::new("/games/game.tap");
        let size = "name=\"other.tap\" size=\"9\"";
        for (entry, ruled_out) in [
            (format!("{size} sha1=\"{}\"", "b".repeat(40)), true),
            (format!("{size} sha1=\"{}\"", "A".repeat(40)), false),
            (format!("{size} md5=\"{}\"", "a".repeat(32)), false),
            (format!("{size} crc=\"{}\"", "a".repeat(8)), false),
            (format!("{size} crc=\"{}\"", "b".repeat(8)), true),
            // No saved checksum answers a SHA-256: only another size does.
            (format!("{size} sha256=\"{}\"", "b".repeat(64)), false),
            (
                format!("name=\"o.tap\" size=\"8\" sha256=\"{}\"", "b".repeat(64)),
                true,
            ),
            // Without any checksum the list could only go by the name.
            ("name=\"GAME.tap\" size=\"1\"".to_string(), false),
            ("name=\"other.tap\" size=\"9\"".to_string(), true),
        ] {
            let listed = lists(&entry);
            assert_eq!(listed.rules_out(game, &saved(9, 'a')), ruled_out, "{entry}");
        }
        let nothing_like_it = lists(&format!("{size} sha1=\"{}\"", "b".repeat(40)));
        for other in ["/games/game.chd", "/games/game.7z", "/games/game.cue"] {
            assert!(
                !nothing_like_it.rules_out(Path::new(other), &saved(9, 'a')),
                "{other}: what is compared is not the file itself"
            );
        }
        let mut no_sha1 = saved(9, 'a');
        no_sha1.sha1 = None;
        assert!(!nothing_like_it.rules_out(game, &no_sha1));
    }

    #[test]
    fn the_directory_of_a_zip_rules_a_list_out_by_size_and_crc() {
        let dir = tempfile::tempdir().unwrap();
        let zip = |name: &str, member: &str| {
            let path = dir.path().join(name);
            let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
            writer
                .start_file(member, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(DIGITS).unwrap();
            writer.finish().unwrap();
            path
        };
        let game = zip("game.zip", "inside.tap");
        let sha1 = "b".repeat(40);
        for (entry, ruled_out) in [
            (format!("name=\"o\" size=\"9\" crc=\"{DIGITS_CRC}\""), false),
            ("name=\"o\" size=\"9\" crc=\"00000001\"".to_string(), true),
            // No CRC in the list: the same size could be it, another cannot.
            (format!("name=\"o\" size=\"9\" sha1=\"{sha1}\""), false),
            (format!("name=\"o\" size=\"8\" sha1=\"{sha1}\""), true),
            (format!("name=\"o\" sha1=\"{sha1}\""), false),
            ("name=\"Inside.TAP\" size=\"1\"".to_string(), false),
        ] {
            let listed = lists(&entry);
            assert_eq!(
                listed.rules_out(&game, &saved(120, 'a')),
                ruled_out,
                "{entry}"
            );
        }
        let other = lists("name=\"o\" size=\"8\" crc=\"00000001\"");
        assert!(!other.rules_out(&zip("disk.zip", "disk.dim"), &saved(120, 'a')));
        let broken = dir.path().join("broken.zip");
        std::fs::write(&broken, b"no zip").unwrap();
        assert!(!other.rules_out(&broken, &saved(6, 'a')));
    }

    #[test]
    fn systems_compared_without_a_header_or_as_another_image_are_told() {
        for system in ["NES", "Atari Lynx", "Atari7800", "Sharp X68000"] {
            assert!(compared_in_another_form(system), "{system}");
        }
        assert!(!compared_in_another_form("Commodore 64"));
    }
}
