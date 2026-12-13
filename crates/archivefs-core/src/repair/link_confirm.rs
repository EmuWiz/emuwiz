//! Is the file found for a broken link the game the link names? Answered by
//! checksum, against the person's own catalogues (DATs), before anything is
//! repaired. Read-only.
//!
//! Where a link's file was found says how sure the place is; it says nothing
//! about the content, and a file that only shares the link's name proves
//! nothing at all. A catalogue that lists the file's SHA-1 does: under the
//! link's own name it is that game ([`Confirmation::SameName`]), under
//! another name it is whatever the catalogue says it is.

use std::path::Path;

use crate::folder_platform_check::{Catalogue, read_check_file, sha1_hex};
use crate::safe_read::TrustedRoots;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmation {
    /// A catalogue lists this exact content under the link's name.
    SameName { catalogue: String },
    /// A catalogue lists this exact content, under another name.
    OtherName { name: String, catalogue: String },
    /// Read, and in none of the catalogues. That does not mean damaged.
    NotListed,
    /// Not read, with why.
    NotRead(String),
}

impl Confirmation {
    /// The content is the game the link names.
    pub fn is_confirmed(&self) -> bool {
        matches!(self, Self::SameName { .. })
    }

    pub fn describe(&self) -> String {
        match self {
            Self::SameName { catalogue } => format!("confirmed by checksum ({catalogue})"),
            Self::OtherName { name, catalogue } => {
                format!("checksum known under another name: {name} ({catalogue})")
            }
            Self::NotListed => "checksum in none of your catalogues".into(),
            Self::NotRead(why) => format!("not checked: the file {why}"),
        }
    }
}

/// Compares names as a person does: without the file's extension, letter
/// case or how many spaces there are.
fn same_title(a: &str, b: &str) -> bool {
    let plain = |name: &str| {
        name.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    plain(a) == plain(b)
}

fn stem(name: &str) -> &str {
    Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name)
}

/// Reads the file `found` for `link` once and looks its SHA-1 up in the
/// catalogues of `system`, the one the link is filed under. Network
/// and archive-mounted storage is never read here.
pub fn confirm(
    link: &Path,
    found: &Path,
    system: Option<&str>,
    catalogues: &[Catalogue],
) -> Confirmation {
    let Some(system) = system else {
        return Confirmation::NotRead("is not filed under a system EmuWiz knows".into());
    };
    if crate::identity_source::hashing::is_remote(found) {
        return Confirmation::NotRead("is on network or archive-mounted storage".into());
    }
    let Some(folder) = found.parent() else {
        return Confirmation::NotRead("has no folder".into());
    };
    let trusted = TrustedRoots::from_paths([folder]);
    let bytes = match read_check_file(found, &trusted) {
        Ok((_, bytes)) => bytes,
        Err(refusal) => return Confirmation::NotRead(refusal.describe()),
    };
    let sha1 = sha1_hex(&bytes);
    let wanted = link
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut other = None;
    for catalogue in catalogues
        .iter()
        .filter(|catalogue| catalogue.platform == system)
    {
        for rom in catalogue.index.lookup_sha1(&sha1) {
            if same_title(&rom.game_name, &wanted) || same_title(stem(&rom.rom_name), &wanted) {
                return Confirmation::SameName {
                    catalogue: catalogue.dat_name.clone(),
                };
            }
            other.get_or_insert_with(|| Confirmation::OtherName {
                name: rom.game_name.clone(),
                catalogue: catalogue.dat_name.clone(),
            });
        }
    }
    other.unwrap_or(Confirmation::NotListed)
}

/// The system a link is filed under: the nearest folder above it, inside the
/// library folder, that names one.
pub fn system_of(link: &Path, library_folder: &Path) -> Option<&'static str> {
    crate::detect_platform_from_folder_alias_with_match(link, library_folder)
        .map(|(platform, _)| platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::limits::DatLimits;
    use crate::folder_platform_check::catalogue_from_parsed;

    /// A catalogue listing `bytes` as `name` for the Atari ST.
    fn catalogue(dir: &Path, name: &str, bytes: &[u8]) -> Catalogue {
        let path = dir.join("st.dat");
        std::fs::write(
            &path,
            format!(
                r#"<?xml version="1.0"?><datafile><header><name>Atari ST - Games - [ST]</name><homepage>TOSEC</homepage></header><game name="{name}"><description>{name}</description><rom name="{name}.st" size="{}" sha1="{}"/></game></datafile>"#,
                bytes.len(),
                sha1_hex(bytes)
            ),
        )
        .unwrap();
        let parsed = crate::dat::parsers::parse_dat_file(&path, DatLimits::default()).unwrap();
        let platform = crate::canonical_platform_for_alias("atari-st").unwrap();
        catalogue_from_parsed(&parsed.dat, "test", "test", &[platform]).expect("an ST catalogue")
    }

    #[test]
    fn only_listed_content_under_the_links_own_name_is_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let found = dir.join("Found (19xx).st");
        std::fs::write(&found, b"the disk").unwrap();
        let catalogues = [catalogue(&dir, "Game (1990)", b"the disk")];

        let st = crate::canonical_platform_for_alias("atari-st");
        // Another system's catalogue says nothing about this link.
        assert_eq!(
            confirm(
                Path::new("/g/Game (1990).gba"),
                &found,
                crate::canonical_platform_for_alias("gba"),
                &catalogues
            ),
            Confirmation::NotListed
        );
        let same = confirm(Path::new("/g/game  (1990).ST"), &found, st, &catalogues);
        assert!(same.is_confirmed(), "{same:?}");
        assert!(same.describe().contains("confirmed by checksum"));

        let other = confirm(Path::new("/g/Another Game.st"), &found, st, &catalogues);
        assert!(
            !other.is_confirmed(),
            "the content is not what the link names"
        );
        assert!(other.describe().contains("another name: Game (1990)"));

        // The same name alone proves nothing.
        std::fs::write(dir.join("Game (1990).st"), b"something else").unwrap();
        assert_eq!(
            confirm(
                Path::new("/g/Game (1990).st"),
                &dir.join("Game (1990).st"),
                st,
                &catalogues
            ),
            Confirmation::NotListed
        );
        assert!(matches!(
            confirm(
                Path::new("/g/Gone.st"),
                &dir.join("Gone.st"),
                st,
                &catalogues
            ),
            Confirmation::NotRead(_)
        ));
    }

    #[test]
    fn the_system_is_the_nearest_folder_that_names_one() {
        let library = Path::new("/games");
        for (link, alias) in [
            ("/games/atari-st/A.st", "atari-st"),
            ("/games/gba/Some Set/B.gba", "gba"),
        ] {
            assert_eq!(
                system_of(Path::new(link), library),
                crate::canonical_platform_for_alias(alias)
            );
            assert!(system_of(Path::new(link), library).is_some());
        }
        assert_eq!(system_of(Path::new("/games/A.st"), library), None);
    }
}
