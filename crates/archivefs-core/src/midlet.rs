//! Recognises Java mobile phone games (J2ME) by what their JAR says.
//!
//! `.jar` is the extension of every Java program, so it proves nothing. A
//! phone game is a JAR whose manifest carries the MIDP `MIDlet-` lines. Only
//! the ZIP directory and the manifest are read, both bounded; no class is
//! loaded and nothing in the JAR is run here.

use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use zip::ZipArchive;

pub const PLATFORM_ID: &str = "J2ME";
/// Far above the largest phone game, so a desktop program is not read whole.
pub const MAX_JAR_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_TEXT: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidletInfo {
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JarProblem {
    /// A Java program or library with no `MIDlet-` line.
    OrdinaryJava,
    /// Not a JAR that can be read at all.
    Damaged(String),
    /// The storage did not answer; it says nothing about the file.
    Unavailable(String),
}

impl JarProblem {
    pub fn explanation(&self) -> String {
        match self {
            Self::OrdinaryJava => {
                "An ordinary Java program, not a mobile phone game: its manifest has no MIDlet lines."
                    .into()
            }
            Self::Damaged(why) => format!("This JAR cannot be read: {why}."),
            Self::Unavailable(why) => format!("This JAR could not be checked: {why}."),
        }
    }
}

pub fn is_jar_name(path: &Path) -> bool {
    has_extension(path, "jar")
}

fn has_extension(path: &Path, wanted: &str) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
}

/// The manifest or JAD attributes, in order. A line that starts with a space
/// continues the one before it (manifests fold at 72 bytes).
fn attributes(text: &str) -> Vec<(String, String)> {
    let mut lines: Vec<String> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        match (line.strip_prefix(' '), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(line.to_string()),
        }
    }
    lines
        .iter()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

fn clean(value: &str) -> Option<String> {
    let text: String = value
        .chars()
        .filter(|c| !c.is_control() && *c != char::REPLACEMENT_CHARACTER)
        .take(MAX_TEXT)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The phone game a manifest describes, if it describes one.
pub fn parse_manifest(bytes: &[u8]) -> Option<MidletInfo> {
    let attributes = attributes(&String::from_utf8_lossy(bytes));
    let value = |wanted: &str| {
        attributes
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(wanted))
            .and_then(|(_, value)| clean(value))
    };
    // `MIDlet-1: <name>, <icon>, <class>`
    let first = value("MIDlet-1");
    let name = value("MIDlet-Name").or_else(|| {
        first
            .as_deref()
            .and_then(|entry| entry.split(',').next())
            .and_then(clean)
    })?;
    Some(MidletInfo {
        name,
        vendor: value("MIDlet-Vendor"),
        version: value("MIDlet-Version"),
    })
}

/// The phone game inside an opened JAR.
pub fn inspect_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<MidletInfo, JarProblem> {
    let name = archive
        .file_names()
        .filter_map(Result::ok)
        .find(|name| name.eq_ignore_ascii_case("META-INF/MANIFEST.MF"))
        .map(|name| name.to_string())
        .ok_or(JarProblem::OrdinaryJava)?;
    let manifest = archive
        .by_name(&name)
        .map_err(|error| JarProblem::Damaged(error.to_string()))?;
    let mut bytes = Vec::new();
    manifest
        .take(MAX_MANIFEST_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|error| JarProblem::Damaged(format!("its manifest is unreadable ({error})")))?;
    parse_manifest(&bytes).ok_or(JarProblem::OrdinaryJava)
}

/// Reads only the directory and the manifest of the JAR at `path`.
pub fn inspect_jar(path: &Path) -> Result<MidletInfo, JarProblem> {
    let file = crate::scan_links::open_scanned_row(path)
        .map_err(|error| JarProblem::Unavailable(error.detail()))?;
    if file.len() > MAX_JAR_BYTES {
        return Err(JarProblem::OrdinaryJava);
    }
    let mut archive = crate::zip_open::open_zip(file.into_file()).map_err(|error| {
        let io = matches!(error, zip::result::ZipError::Io(_));
        if io || crate::zip_open::is_unsearched(&error) {
            JarProblem::Unavailable(error.to_string())
        } else {
            JarProblem::Damaged(error.to_string())
        }
    })?;
    inspect_archive(&mut archive)
}

/// The JAD beside a JAR with the same name (`Game.jar`, `Game.jad`).
pub fn companion_jad(jar: &Path) -> Option<PathBuf> {
    ["jad", "JAD", "Jad"]
        .iter()
        .map(|extension| jar.with_extension(extension))
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()))
}

/// The JAR a JAD belongs to: the same name beside it.
pub fn jar_beside(jad: &Path) -> Option<PathBuf> {
    ["jar", "JAR", "Jar"]
        .iter()
        .map(|extension| jad.with_extension(extension))
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    pub(crate) fn jar(manifest: Option<&str>) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        if let Some(manifest) = manifest {
            writer.start_file("META-INF/MANIFEST.MF", options).unwrap();
            writer.write_all(manifest.as_bytes()).unwrap();
        }
        writer.start_file("Game.class", options).unwrap();
        writer.write_all(b"not really a class").unwrap();
        writer.finish().unwrap().into_inner()
    }

    pub(crate) const MANIFEST: &str = "Manifest-Version: 1.0\r\nMIDlet-1: Snake,/i.png,Snake\r\n\
        MIDlet-Name: Snake Delu\r\n xe\r\nMIDlet-Vendor: Example Games\r\nMIDlet-Version: 1.2\r\n";

    fn inspected(bytes: &[u8]) -> Result<MidletInfo, JarProblem> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.jar");
        std::fs::write(&path, bytes).unwrap();
        inspect_jar(&path)
    }

    #[test]
    fn a_midlet_jar_is_a_phone_game_with_its_name_vendor_and_version() {
        assert_eq!(
            inspected(&jar(Some(MANIFEST))),
            Ok(MidletInfo {
                // The folded manifest line is joined again.
                name: "Snake Deluxe".into(),
                vendor: Some("Example Games".into()),
                version: Some("1.2".into()),
            })
        );
    }

    #[test]
    fn a_name_can_come_from_the_first_midlet_line() {
        let info = parse_manifest(b"MIDlet-1: Solo, , Main\n").unwrap();
        assert_eq!(info.name, "Solo");
        assert_eq!(info.vendor, None);
    }

    #[test]
    fn an_ordinary_java_program_is_never_a_phone_game() {
        for manifest in [None, Some("Manifest-Version: 1.0\nMain-Class: app.Main\n")] {
            assert_eq!(
                inspected(&jar(manifest)),
                Err(JarProblem::OrdinaryJava),
                "{manifest:?}"
            );
        }
    }

    #[test]
    fn a_damaged_jar_is_not_called_an_ordinary_program() {
        assert!(matches!(
            inspected(b"this is not a zip"),
            Err(JarProblem::Damaged(_))
        ));
    }

    #[test]
    fn a_jad_belongs_to_the_jar_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let jar = dir.path().join("Snake.jar");
        let jad = dir.path().join("Snake.jad");
        std::fs::write(&jar, b"x").unwrap();
        assert_eq!(companion_jad(&jar), None);
        std::fs::write(&jad, b"x").unwrap();
        assert_eq!(companion_jad(&jar), Some(jad.clone()));
        assert_eq!(jar_beside(&jad), Some(jar));
    }
}
