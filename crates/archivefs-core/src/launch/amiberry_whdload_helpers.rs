//! Whether Amiberry has the Amiga helper files a WHDLoad game needs.
//!
//! Amiberry does not bundle WHDLoad. Its own "Update WHDBooter files" button
//! fetches it into the folder `whdboot_path` in `amiberry.conf` names, as the
//! file `WHDLoad`; the Kickstart relocation tables (`kick….RTB`) go into
//! `save-data/Kickstarts` below it (read from Amiberry 8.5.0). Without WHDLoad
//! Amiberry opens and the game does not start, so EmuWiz looks first. It only
//! reads; nothing is fetched and nothing in Amiberry is changed.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::identity_source::whdload::ParsedWHDLoadSlave;

const MAX_SETTINGS_BYTES: u64 = 256 * 1024;
const MAX_KICKSTART_ENTRIES: usize = 4096;
/// The first slave version whose header says which Kickstart the game needs.
const KICKSTART_IN_HEADER: u16 = 16;
/// The tables Amiberry's own button fetches.
const FETCHED_TABLES: &[&str] = &[
    "kick33180.a500.rtb",
    "kick33192.a500.rtb",
    "kick34005.a500.rtb",
    "kick37175.a500.rtb",
    "kick39106.a1200.rtb",
    "kick40063.a600.rtb",
    "kick40068.a1200.rtb",
    "kick40068.a4000.rtb",
];

const GET_THEM: &str = "In Amiberry, open Paths and press \"Update WHDBooter files\". Then press \
     Check again here.";

/// What EmuWiz found out. `Missing` and `NotChecked` carry the sentence for
/// the player; only `Present` is "ready".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperCheck {
    Present,
    NotChecked(String),
    Missing(String),
}

enum Look {
    There,
    Absent,
    Unknown(String),
}

/// `settings` is the profile's `amiberry.conf`; `slave` the game's own
/// start-up file, which may name a Kickstart.
pub fn check_amiberry_helpers(settings: &Path, slave: &ParsedWHDLoadSlave) -> HelperCheck {
    let settings = match read_settings(settings) {
        Ok(settings) => settings,
        Err(why) => return not_checked(&why),
    };
    if settings.jst_instead {
        return not_checked("Amiberry is set to use JST instead of WHDLoad");
    }
    let Some(folder) = settings.folder else {
        return not_checked("Amiberry's settings do not say where its WHDLoad files are");
    };
    let mut missing = Vec::new();
    let mut unknown = None;
    match look_for_file(&folder.join("WHDLoad")) {
        Look::There => {}
        Look::Absent => missing.push("the Amiga helper program WHDLoad".to_string()),
        Look::Unknown(why) => unknown = Some(why),
    }
    let mut fetched = true;
    if let Some(table) = relocation_table(slave) {
        match look_for_table(&folder.join("save-data/Kickstarts"), &table) {
            Look::There => {}
            Look::Absent => {
                fetched = FETCHED_TABLES.contains(&table.to_ascii_lowercase().as_str());
                missing.push(format!("the file {table}, which this game needs"));
            }
            Look::Unknown(why) => unknown = unknown.or(Some(why)),
        }
    }
    if !missing.is_empty() {
        let own = if fetched {
            ""
        } else {
            " That button does not bring the .RTB file; you have to add it yourself, to the \
             folder save-data/Kickstarts below it."
        };
        return HelperCheck::Missing(format!(
            "Amiberry does not have {}. {GET_THEM}{own} EmuWiz looked in {}.",
            missing.join(" and "),
            folder.display()
        ));
    }
    if let Some(why) = unknown {
        return not_checked(&why);
    }
    if slave.runtime_version < KICKSTART_IN_HEADER {
        return HelperCheck::NotChecked(
            "Not checked: Amiberry has WHDLoad, but this older game does not say whether it also \
             needs a Kickstart file (.RTB), so EmuWiz cannot tell if that is there. If the game \
             does not start, press \"Update WHDBooter files\" on Amiberry's Paths page."
                .into(),
        );
    }
    HelperCheck::Present
}

fn not_checked(why: &str) -> HelperCheck {
    HelperCheck::NotChecked(format!(
        "Not checked: {why}, so EmuWiz cannot tell whether the Amiga helper program WHDLoad is \
         there. If the game does not start, press \"Update WHDBooter files\" on Amiberry's Paths \
         page."
    ))
}

struct Settings {
    folder: Option<PathBuf>,
    jst_instead: bool,
}

/// Only these two settings are taken from the file.
fn read_settings(path: &Path) -> Result<Settings, String> {
    let unreadable = || "Amiberry's settings file could not be read".to_string();
    let metadata = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !metadata.is_file() || metadata.len() > MAX_SETTINGS_BYTES {
        return Err(unreadable());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_SETTINGS_BYTES).read_to_end(&mut bytes))
        .map_err(|_| unreadable())?;
    let text = String::from_utf8_lossy(&bytes);
    let mut settings = Settings {
        folder: None,
        jst_instead: false,
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "whdboot_path" => {
                settings.folder = Some(PathBuf::from(value)).filter(|path| path.is_absolute());
            }
            "use_jst_instead_of_whd" => {
                settings.jst_instead =
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "yes" | "true");
            }
            _ => {}
        }
    }
    Ok(settings)
}

/// The `.RTB` file for the Kickstart the slave's header names, if it names one.
fn relocation_table(slave: &ParsedWHDLoadSlave) -> Option<String> {
    let name = slave.kick_name.as_deref()?.trim();
    if name.is_empty() || name.contains(['/', ':', '\\']) {
        return None;
    }
    // WHDLoad puts "kick" before the name a slave gives ("34005.a500").
    let prefix = if name.to_ascii_lowercase().starts_with("kick") {
        ""
    } else {
        "kick"
    };
    Some(format!("{prefix}{name}.RTB"))
}

fn look_for_file(path: &Path) -> Look {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() > 0 => Look::There,
        // An empty file or a folder of that name is not the program.
        Ok(_) => Look::Absent,
        Err(error) if error.kind() == ErrorKind::NotFound => Look::Absent,
        Err(error) => Look::Unknown(format!("{} could not be read ({error})", path.display())),
    }
}

/// The Amiga does not tell capital letters apart in file names.
fn look_for_table(folder: &Path, table: &str) -> Look {
    let unknown =
        |error: std::io::Error| format!("{} could not be read ({error})", folder.display());
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Look::Absent,
        Err(error) => return Look::Unknown(unknown(error)),
    };
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_KICKSTART_ENTRIES {
            return Look::Unknown(format!("{} holds too many files", folder.display()));
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return Look::Unknown(unknown(error)),
        };
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(table))
            && matches!(look_for_file(&entry.path()), Look::There)
        {
            return Look::There;
        }
    }
    Look::Absent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::amiga_whdload_command::tests::input;
    use crate::patch_manager::AmigaEmulatorKind;

    struct Lab {
        root: tempfile::TempDir,
        slave: ParsedWHDLoadSlave,
    }

    impl Lab {
        fn new() -> Self {
            let lab = Self {
                root: tempfile::tempdir().unwrap(),
                slave: input(AmigaEmulatorKind::Amiberry).slave.unwrap().parsed,
            };
            std::fs::create_dir_all(lab.boot().join("save-data/Kickstarts")).unwrap();
            lab.settings(&format!("whdboot_path={}/", lab.boot().display()));
            lab
        }
        fn boot(&self) -> PathBuf {
            self.root.path().join("WHDBoot")
        }
        fn settings(&self, text: &str) {
            std::fs::write(self.root.path().join("amiberry.conf"), text).unwrap();
        }
        fn add(&self, name: &str) {
            std::fs::write(self.boot().join(name), b"made up").unwrap();
        }
        fn check(&self) -> HelperCheck {
            check_amiberry_helpers(&self.root.path().join("amiberry.conf"), &self.slave)
        }
        fn missing(&self) -> String {
            match self.check() {
                HelperCheck::Missing(said) => said,
                other => panic!("expected missing, got {other:?}"),
            }
        }
        fn not_checked(&self) -> String {
            match self.check() {
                HelperCheck::NotChecked(said) => said,
                other => panic!("expected not checked, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_missing_whdload_names_the_button_and_is_seen_once_it_is_there() {
        let lab = Lab::new();
        let said = lab.missing();
        assert!(said.contains("helper program WHDLoad"), "{said}");
        assert!(said.contains("Update WHDBooter files"), "{said}");
        assert!(said.contains(&lab.boot().display().to_string()), "{said}");
        // An empty file left by a broken download is not the program.
        std::fs::write(lab.boot().join("WHDLoad"), b"").unwrap();
        lab.missing();
        lab.add("WHDLoad");
        assert_eq!(lab.check(), HelperCheck::Present);
    }

    #[test]
    fn a_kickstart_the_game_names_needs_its_table() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        lab.slave.kick_name = Some("34005.a500".into());
        let said = lab.missing();
        assert!(said.contains("kick34005.a500.RTB"), "{said}");
        assert!(!said.contains("helper program WHDLoad"), "{said}");
        assert!(!said.contains("add it yourself"), "{said}");
        // Amiberry writes the name in other capitals.
        lab.add("save-data/Kickstarts/kick34005.A500.RTB");
        assert_eq!(lab.check(), HelperCheck::Present);
        // One Amiberry's button does not bring.
        lab.slave.kick_name = Some("99999.x".into());
        assert!(lab.missing().contains("add it yourself"));
    }

    #[test]
    fn what_cannot_be_known_is_not_checked_and_never_present() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        lab.slave.runtime_version = 15;
        assert!(lab.not_checked().contains("older game"));
        lab.slave.runtime_version = 18;
        lab.settings("rom_path=/roms");
        assert!(lab.not_checked().contains("do not say where"));
        lab.settings("whdboot_path=WHDBoot");
        assert!(lab.not_checked().contains("do not say where"));
        lab.settings(&format!(
            "whdboot_path={}\nuse_jst_instead_of_whd=yes",
            lab.boot().display()
        ));
        assert!(lab.not_checked().contains("JST"));
        std::fs::remove_file(lab.root.path().join("amiberry.conf")).unwrap();
        assert!(lab.not_checked().starts_with("Not checked"));
    }
}
