//! What RetroArch already knows about disc codes: its PlayStation playlists
//! (a code per game file, from its own scan) and its game database (a name
//! per code). Both are read from the person's own install. Nothing here reads
//! a game file, and nothing here confirms a match: these are suggestions.

use super::{plain_code, states::open_plain, storage::Guard};
use crate::memory_card_manager::CardPlatform;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_DATABASE: u64 = 64 * 1024 * 1024;
const MAX_PLAYLIST: u64 = 32 * 1024 * 1024;
const MAX_SETTINGS: u64 = 1024 * 1024;
const MAX_NAMES: usize = 8;
const MAX_DEPTH: usize = 16;

/// A console and a plain disc code.
pub type CodeKey = (&'static str, String);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalogue {
    /// Names RetroArch's database gives a disc code.
    pub names: BTreeMap<CodeKey, BTreeSet<String>>,
    /// Game files RetroArch's playlists list under a disc code.
    pub files: BTreeMap<CodeKey, BTreeSet<PathBuf>>,
}

/// Looks up only `wanted` codes. A missing or unreadable file gives nothing:
/// saves are then matched without it.
pub fn look_up(
    retroarch_configs: &[PathBuf],
    home: Option<&Path>,
    wanted: &BTreeSet<CodeKey>,
    guard: &Guard,
) -> Catalogue {
    let mut catalogue = Catalogue::default();
    for platform in [CardPlatform::PlayStation, CardPlatform::PlayStation2] {
        let label = platform.label();
        let codes: BTreeSet<&str> = wanted
            .iter()
            .filter(|(console, _)| *console == label)
            .map(|(_, code)| code.as_str())
            .collect();
        if codes.is_empty() {
            continue;
        }
        let system = match platform {
            CardPlatform::PlayStation => "Sony - PlayStation",
            CardPlatform::PlayStation2 => "Sony - PlayStation 2",
            CardPlatform::Dreamcast => continue,
        };
        for config in retroarch_configs {
            let settings = read(&config.join("retroarch.cfg"), MAX_SETTINGS, guard)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            let folder = |key: &str, usual: &str| {
                setting(&settings, key, home).unwrap_or_else(|| config.join(usual))
            };
            if let Some(bytes) = read(
                &folder("playlist_directory", "playlists").join(format!("{system}.lpl")),
                MAX_PLAYLIST,
                guard,
            ) {
                for (code, file) in playlist(&bytes) {
                    if codes.contains(code.as_str()) {
                        catalogue
                            .files
                            .entry((label, code))
                            .or_default()
                            .insert(file);
                    }
                }
            }
            if let Some(bytes) = read(
                &folder("content_database_path", "database/rdb").join(format!("{system}.rdb")),
                MAX_DATABASE,
                guard,
            ) {
                for (code, name) in database(&bytes, &codes) {
                    let names = catalogue.names.entry((label, code)).or_default();
                    if names.len() < MAX_NAMES {
                        names.insert(name);
                    }
                }
            }
        }
    }
    catalogue
}

/// Local files only.
fn read(path: &Path, limit: u64, guard: &Guard) -> Option<Vec<u8>> {
    if !guard.is_local(path) {
        return None;
    }
    let mut bytes = Vec::new();
    open_plain(path, limit)
        .ok()?
        .0
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// The folders one RetroArch is told to keep saves and states in, when it
/// names them. `None` if its settings cannot be read.
pub(super) fn kept_in(
    config: &Path,
    home: Option<&Path>,
    guard: &Guard,
) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
    let bytes = read(&config.join("retroarch.cfg"), MAX_SETTINGS, guard)?;
    let settings = String::from_utf8_lossy(&bytes);
    Some((
        setting(&settings, "savefile_directory", home),
        setting(&settings, "savestate_directory", home),
    ))
}

/// A folder named in `retroarch.cfg`, if it is a full path (or under `~`).
fn setting(settings: &str, key: &str, home: Option<&Path>) -> Option<PathBuf> {
    let value = settings.lines().find_map(|line| {
        let (found, value) = line.split_once('=')?;
        (found.trim() == key).then(|| value.trim().trim_matches('"').to_string())
    })?;
    let path = match value.strip_prefix("~/") {
        Some(rest) => home?.join(rest),
        None => PathBuf::from(value),
    };
    path.is_absolute().then_some(path)
}

#[derive(serde::Deserialize)]
struct Playlist {
    items: Vec<PlaylistItem>,
}

#[derive(serde::Deserialize)]
struct PlaylistItem {
    #[serde(default)]
    path: String,
    /// `SLUS-00404|serial` when the scan read the disc code.
    #[serde(default)]
    crc32: String,
}

fn playlist(bytes: &[u8]) -> Vec<(String, PathBuf)> {
    let Ok(playlist) = serde_json::from_slice::<Playlist>(bytes) else {
        return Vec::new();
    };
    playlist
        .items
        .into_iter()
        .filter_map(|item| {
            let code = plain_code(item.crc32.strip_suffix("|serial")?);
            let file = PathBuf::from(item.path);
            (!code.is_empty() && file.is_absolute()).then_some((code, file))
        })
        .collect()
}

/// RetroArch's database: a 16-byte header, then MessagePack records up to a
/// nil. Damage ends the reading; what was read before it still counts.
fn database(bytes: &[u8], wanted: &BTreeSet<&str>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if !bytes.starts_with(b"RARCHDB\0") || bytes.len() < 16 {
        return out;
    }
    let mut reader = Reader { bytes, at: 16 };
    while let Some(record) = reader.record() {
        let Some((codes, name)) = record else { break };
        for code in codes {
            let code = plain_code(&code);
            if wanted.contains(code.as_str()) && !name.is_empty() {
                out.push((code, name.clone()));
            }
        }
    }
    out
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

type Record = (Vec<String>, String);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let found = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(found)
    }

    fn number(&mut self, width: usize) -> Option<usize> {
        let mut value = 0u64;
        for byte in self.take(width)? {
            value = value << 8 | u64::from(*byte);
        }
        usize::try_from(value).ok()
    }

    /// The next record's serials and name. `Some(None)` is the closing nil;
    /// `None` is the end of readable data.
    fn record(&mut self) -> Option<Option<Record>> {
        let pairs = match *self.take(1)?.first()? {
            0xc0 => return Some(None),
            tag @ 0x80..=0x8f => usize::from(tag & 0x0f),
            0xde => self.number(2)?,
            0xdf => self.number(4)?,
            _ => return None,
        };
        let mut codes = Vec::new();
        let mut name = String::new();
        for _ in 0..pairs {
            let key = self.text()??;
            let Some(value) = self.text()? else { continue };
            match key.as_str() {
                "serial" if codes.len() < MAX_NAMES => codes.push(value),
                "name" => name = value,
                _ => {}
            }
        }
        Some(Some((codes, name)))
    }

    /// A string or byte string; `Some(None)` for any other value, skipped.
    fn text(&mut self) -> Option<Option<String>> {
        let tag = *self.take(1)?.first()?;
        let length = match tag {
            0xa0..=0xbf => usize::from(tag & 0x1f),
            0xc4 | 0xd9 => self.number(1)?,
            0xc5 | 0xda => self.number(2)?,
            0xc6 | 0xdb => self.number(4)?,
            _ => {
                self.skip(tag, 0)?;
                return Some(None);
            }
        };
        let text = self.take(length)?;
        Some(Some(String::from_utf8_lossy(text).into_owned()))
    }

    fn skip(&mut self, tag: u8, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let nested = match tag {
            0x00..=0x7f | 0xe0..=0xff | 0xc0 | 0xc2 | 0xc3 => 0,
            0xcc | 0xd0 => {
                self.take(1)?;
                0
            }
            0xcd | 0xd1 => {
                self.take(2)?;
                0
            }
            0xca | 0xce | 0xd2 => {
                self.take(4)?;
                0
            }
            0xcb | 0xcf | 0xd3 => {
                self.take(8)?;
                0
            }
            0x80..=0x8f => usize::from(tag & 0x0f) * 2,
            0x90..=0x9f => usize::from(tag & 0x0f),
            0xdc => self.number(2)?,
            0xdd => self.number(4)?,
            0xde => self.number(2)?.checked_mul(2)?,
            0xdf => self.number(4)?.checked_mul(2)?,
            0xa0..=0xbf => {
                self.take(usize::from(tag & 0x1f))?;
                0
            }
            0xc4 | 0xd9 => {
                let length = self.number(1)?;
                self.take(length)?;
                0
            }
            0xc5 | 0xda => {
                let length = self.number(2)?;
                self.take(length)?;
                0
            }
            0xc6 | 0xdb => {
                let length = self.number(4)?;
                self.take(length)?;
                0
            }
            _ => return None,
        };
        for _ in 0..nested {
            let tag = *self.take(1)?.first()?;
            self.skip(tag, depth + 1)?;
        }
        Some(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn text(out: &mut Vec<u8>, value: &[u8], bytes: bool) {
        if bytes {
            out.extend([0xc4, value.len() as u8]);
        } else if value.len() < 32 {
            out.push(0xa0 | value.len() as u8);
        } else {
            out.extend([0xd9, value.len() as u8]);
        }
        out.extend(value);
    }

    /// A RetroArch database of `(serial, name)` records.
    pub(in crate::save_library) fn rdb(records: &[(&str, &str)]) -> Vec<u8> {
        let mut out = b"RARCHDB\0\0\0\0\0\0\0\0\0".to_vec();
        for (serial, name) in records {
            out.push(0x85);
            text(&mut out, b"size", false);
            out.extend([0xce, 1, 2, 3, 4]);
            text(&mut out, b"name", false);
            text(&mut out, name.as_bytes(), false);
            text(&mut out, b"crc", false);
            text(&mut out, &[1, 2, 3, 4], true);
            text(&mut out, b"list", false);
            out.extend([0x92, 1, 0x81, 2, 0xc3]);
            text(&mut out, b"serial", false);
            text(&mut out, serial.as_bytes(), true);
        }
        out.push(0xc0);
        out.extend([0xff; 8]);
        out
    }

    #[test]
    fn database_and_playlist_are_read_and_damage_gives_nothing_wrong() {
        let wanted = BTreeSet::from(["SLUS00404"]);
        let bytes = rdb(&[
            ("SLUS-00403", "Other"),
            (
                "SLUS-00404",
                "A Name That Is Longer Than Thirty-One Characters (USA)",
            ),
        ]);
        let found = database(&bytes, &wanted);
        assert_eq!(found.len(), 1);
        assert!(found[0].1.starts_with("A Name"));
        for cut in 0..bytes.len() {
            assert!(database(&bytes[..cut], &wanted).len() <= 1);
        }
        assert!(database(b"not a database at all", &wanted).is_empty());

        let list = br#"{"items":[
            {"path":"/g/a.chd","crc32":"SLUS-00404|serial"},
            {"path":"/g/b.chd","crc32":"12345678|crc"},
            {"path":"relative.chd","crc32":"SLUS-00404|serial"},
            {"path":"/g/c.chd"}]}"#;
        assert_eq!(
            playlist(list),
            [("SLUS00404".to_string(), PathBuf::from("/g/a.chd"))]
        );
        assert!(playlist(b"{").is_empty());
    }

    #[test]
    fn folders_set_in_retroarch_are_used() {
        let home = Path::new("/home/me");
        let text = "a = \"b\"\nplaylist_directory = \"~/lists\"\ncontent_database_path = \":/x\"\n";
        assert_eq!(
            setting(text, "playlist_directory", Some(home)),
            Some(PathBuf::from("/home/me/lists"))
        );
        assert_eq!(setting(text, "content_database_path", Some(home)), None);
    }
}
