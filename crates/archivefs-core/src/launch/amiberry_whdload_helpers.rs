//! Whether Amiberry has the Amiga helper files a WHDLoad game needs.
//!
//! Read from Amiberry's source, 4.1.2 to 8.6.0. `whdboot_path` in
//! `amiberry.conf` names the folder. Up to 8.4.2 Amiberry brought WHDLoad and
//! the Kickstart relocation tables (`kick….RTB`) with it; from 8.5.0 on its
//! own "Update WHDBooter files" button fetches them. The places are the same:
//! the file `WHDLoad` in that folder and `save-data/Kickstarts` below it.
//!
//! WHDLoad may also be in the start drive (`boot-data.zip`, else the folder
//! `boot-data`): every version adds that drive's `C` to the Amiga's search
//! path. Its `Devs` is not added to `DEVS:`, so a table there is not found and
//! does not count.
//!
//! Without WHDLoad Amiberry opens and the game does not start, so EmuWiz looks
//! first. It only reads; nothing is fetched and nothing in Amiberry is changed.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub use super::amiberry_kickstarts::KickstartPlaces;
use super::amiberry_kickstarts::{self, HandedOver};
use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::zip_preflight::preflight_zip;
use crate::identity_source::whdload::ParsedWHDLoadSlave;

const MAX_SETTINGS_BYTES: u64 = 256 * 1024;
const MAX_KICKSTART_ENTRIES: usize = 4096;
/// The first slave version whose header says which Kickstart the game needs.
const KICKSTART_IN_HEADER: u16 = 16;
/// The newest version whose source was read. A newer one, or a program that
/// does not say its version, may find its files elsewhere: Play stays.
const READ_UP_TO: (u32, u32) = (8, 6);
/// Moves `save-data` elsewhere when Amiberry finds it in its environment.
const SAVE_DATA_ELSEWHERE: &str = "WHDBOOT_SAVE_DATA";
/// The start drive is small; more than this is not one.
const MAX_BOOT_DRIVE_ENTRIES: usize = 20_000;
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

/// What was found out for one start, and the Kickstarts to hand over with it.
#[derive(Clone)]
pub struct AmiberryStart {
    pub check: HelperCheck,
    hand_over: Vec<HandedOver>,
}

impl AmiberryStart {
    fn only(check: HelperCheck) -> Self {
        Self {
            check,
            hand_over: Vec::new(),
        }
    }

    /// Belongs before `--autoload`.
    pub(super) fn arguments(&self) -> Vec<std::ffi::OsString> {
        amiberry_kickstarts::arguments(&self.hand_over)
    }

    /// The files to hand over, read once more.
    pub(super) fn still_the_same(&self) -> bool {
        amiberry_kickstarts::still_the_same(&self.hand_over)
    }
}

/// `settings` is the profile's `amiberry.conf`; `package` the packed game;
/// `slave` its own start-up file, which may name a Kickstart. Reads files: not for the
/// window's thread.
pub fn check_amiberry_helpers(
    settings: &Path,
    package: &Path,
    slave: &ParsedWHDLoadSlave,
    executable: Option<&Path>,
    places: &KickstartPlaces,
) -> AmiberryStart {
    let configuration = settings;
    let settings = match read_settings(settings) {
        Ok(settings) => settings,
        Err(why) => return AmiberryStart::only(not_checked(&why)),
    };
    if settings.jst_instead {
        return AmiberryStart::only(not_checked("Amiberry is set to use JST instead of WHDLoad"));
    }
    let Some(folder) = settings.folder else {
        return AmiberryStart::only(not_checked(
            "Amiberry's settings do not say where its WHDLoad files are",
        ));
    };
    let mut missing = Vec::new();
    let mut unknown = None;
    match look_for_whdload(&folder) {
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
    let mut probably = Vec::new();
    for name in &slave.kick_hints {
        match look_for_table(&folder.join("save-data/Kickstarts"), &format!("{name}.RTB")) {
            Look::There => {}
            Look::Absent => probably.push(format!(
                "Amiberry does not have the file {name}.RTB, which this game probably needs. In \
                 Amiberry, open Paths and press \"Update WHDBooter files\" (this needs the \
                 internet)."
            )),
            Look::Unknown(why) => unknown = unknown.or(Some(why)),
        }
    }
    let mut said = Vec::new();
    if !missing.is_empty() {
        // What to do comes first: the Library card has room for two lines.
        let lacks = missing.join(" and ");
        if fetched || missing.len() > 1 {
            said.push(format!(
                "In Amiberry, open Paths and press \"Update WHDBooter files\" (this needs the \
                 internet). Amiberry does not have {lacks}. EmuWiz looked in {}.",
                folder.display()
            ));
            if !fetched {
                said.push(
                    "That button does not bring the .RTB file; you have to add it yourself, to the \
                     folder save-data/Kickstarts below it."
                        .into(),
                );
            }
        } else {
            said.push(format!(
                "You have to add it yourself: Amiberry does not have {lacks}, and its \"Update \
                 WHDBooter files\" button does not bring it. It belongs in {}.",
                folder.join("save-data/Kickstarts").display()
            ));
        }
    }
    let (own_settings, unsure) = own_settings(settings.configurations.as_deref(), package);
    unknown = unknown.or(unsure);
    let kickstarts = amiberry_kickstarts::look(&amiberry_kickstarts::Start {
        settings: configuration,
        roms: settings.roms.as_deref(),
        whdboot: &folder,
        executable,
        slave,
        places,
        own_settings,
    });
    said.extend(kickstarts.missing);
    probably.extend(kickstarts.probably);
    unknown = unknown.or(kickstarts.unknown);
    let elsewhere = match executable.and_then(amiberry_kickstarts::version_of) {
        None => Some("EmuWiz cannot tell which version of Amiberry this is"),
        Some((major, minor, _)) if (major, minor) > READ_UP_TO => {
            Some("EmuWiz does not know this version of Amiberry yet")
        }
        Some(_) if std::env::var_os(SAVE_DATA_ELSEWHERE).is_some() => {
            Some("this computer is set to keep Amiberry's save-data folder elsewhere")
        }
        Some(_) => None,
    };
    AmiberryStart {
        check: match elsewhere {
            Some(why) if !said.is_empty() => {
                said.extend(probably);
                HelperCheck::NotChecked(format!(
                    "Not checked: {why}, so it may have what it needs in another place. You can \
                     try to play it as it is. If the game does not start: {}",
                    said.join(" ")
                ))
            }
            _ => judged(said, probably, unknown, slave),
        },
        hand_over: kickstarts.hand_over,
    }
}

fn judged(
    mut said: Vec<String>,
    probably: Vec<String>,
    unknown: Option<String>,
    slave: &ParsedWHDLoadSlave,
) -> HelperCheck {
    if !said.is_empty() {
        said.extend(probably);
        said.push("Then press Check again here.".into());
        return HelperCheck::Missing(said.join(" "));
    }
    if let Some(why) = unknown {
        let mut text = vec![format!(
            "Not checked: {why}, so EmuWiz cannot tell whether Amiberry has everything this game \
             needs. If the game does not start, look at Amiberry's Paths page."
        )];
        text.extend(probably);
        return HelperCheck::NotChecked(text.join(" "));
    }
    // A name in the start-up file is a hint: it can say what to look at, but
    // neither that the game needs it nor that it needs nothing else.
    if !probably.is_empty() {
        return HelperCheck::NotChecked(format!(
            "Not checked: this older game does not say for certain which Kickstart files it needs. \
             {} You can try to play it as it is.",
            probably.join(" ")
        ));
    }
    if slave.runtime_version < KICKSTART_IN_HEADER && !slave.kick_hints.is_empty() {
        return HelperCheck::NotChecked(format!(
            "Not checked: this older game does not say for certain which Kickstart files it needs. \
             It probably needs {}, and that is there with its .RTB file. If the game does not \
             start, its own ReadMe names what it needs.",
            slave.kick_hints.join(" and ")
        ));
    }
    if slave.runtime_version < KICKSTART_IN_HEADER {
        return HelperCheck::NotChecked(
            "Not checked: Amiberry has WHDLoad and its own Kickstart, but this older game does not \
             say whether it needs one more Kickstart and its .RTB file, so EmuWiz cannot tell if \
             they are there. The game's own ReadMe names them."
                .into(),
        );
    }
    HelperCheck::Present
}

fn not_checked(why: &str) -> HelperCheck {
    HelperCheck::NotChecked(format!(
        "Not checked: {why}, so EmuWiz cannot tell whether the Amiga helper program WHDLoad is \
         there. If the game does not start, press \"Update WHDBooter files\" on Amiberry's Paths \
         page (this needs the internet)."
    ))
}

/// The settings file Amiberry uses for this one game, if there is one:
/// `<game>.uae` in its configurations folder (`build_uae_config_filename`).
/// The second value says why that is not known.
fn own_settings(folder: Option<&Path>, package: &Path) -> (Option<String>, Option<String>) {
    let (Some(folder), Some(game)) = (folder, package.file_stem()) else {
        return (None, None);
    };
    let mut name = game.to_os_string();
    name.push(".uae");
    match std::fs::metadata(folder.join(&name)) {
        Ok(_) => (Some(name.to_string_lossy().into_owned()), None),
        Err(error) if error.kind() == ErrorKind::NotFound => (None, None),
        Err(_) => (
            None,
            Some("Amiberry's configurations folder could not be read".into()),
        ),
    }
}

struct Settings {
    folder: Option<PathBuf>,
    configurations: Option<PathBuf>,
    roms: Option<PathBuf>,
    jst_instead: bool,
}

/// Only these four settings are taken from the file.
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
        configurations: None,
        roms: None,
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
            "config_path" => {
                settings.configurations =
                    Some(PathBuf::from(value)).filter(|path| path.is_absolute());
            }
            "rom_path" => {
                settings.roms = Some(PathBuf::from(value)).filter(|path| path.is_absolute());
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
    // The header holds the whole file name ("kick34005.A500"); WHDLoad only
    // puts "DEVS:Kickstarts/" before it (autodoc, ws_kickname).
    Some(format!("{name}.RTB"))
}

/// WHDLoad beside the start drive, or in the drive's own `C`.
fn look_for_whdload(folder: &Path) -> Look {
    match look_for_file(&folder.join("WHDLoad")) {
        Look::Absent => {}
        other => return other,
    }
    let packed = folder.join("boot-data.zip");
    match std::fs::metadata(&packed) {
        Ok(_) => return look_in_boot_drive(&packed),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Look::Unknown(format!("{} could not be read ({error})", packed.display()));
        }
    }
    let drive = folder.join("boot-data");
    let entries = match std::fs::read_dir(&drive) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Look::Absent,
        Err(error) => {
            return Look::Unknown(format!("{} could not be read ({error})", drive.display()));
        }
    };
    entries
        .take(MAX_KICKSTART_ENTRIES)
        .flatten()
        .filter(|entry| entry.file_name().eq_ignore_ascii_case("c"))
        .map(|entry| look_for_table(&entry.path(), "WHDLoad"))
        .find(|look| !matches!(look, Look::Absent))
        .unwrap_or(Look::Absent)
}

/// Reads the names in the ZIP's own list only; nothing is unpacked.
fn look_in_boot_drive(packed: &Path) -> Look {
    let limits = ArchiveLimits {
        max_members: MAX_BOOT_DRIVE_ENTRIES,
        ..ArchiveLimits::default()
    };
    let listed = File::open(packed)
        .and_then(|mut file| {
            let length = file.metadata()?.len();
            Ok(preflight_zip(
                &mut file,
                length,
                &limits,
                &AtomicBool::new(false),
            ))
        })
        .ok()
        .and_then(Result::ok);
    let Some(listed) = listed else {
        return Look::Unknown(format!("{} could not be read", packed.display()));
    };
    if listed.entries.iter().any(|entry| {
        !entry.is_directory
            && entry.logical_size > 0
            && entry.name_raw.eq_ignore_ascii_case(b"C/WHDLoad")
    }) {
        Look::There
    } else {
        Look::Absent
    }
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

    /// Made-up bytes Amiberry would take for the A1200's Kickstart 3.1.
    fn a1200() -> Vec<u8> {
        super::super::amiberry_kickstarts::made_up_rom(512 * 1024, 0x1483_a091)
    }

    struct Lab {
        root: tempfile::TempDir,
        slave: ParsedWHDLoadSlave,
        program: &'static str,
        places: KickstartPlaces,
    }

    impl Lab {
        fn new() -> Self {
            let lab = Self {
                root: tempfile::tempdir().unwrap(),
                slave: input(AmigaEmulatorKind::Amiberry).slave.unwrap().parsed,
                program: "/apps/Amiberry-8.5.0-x86_64.AppImage",
                places: KickstartPlaces::default(),
            };
            std::fs::create_dir_all(lab.boot().join("save-data/Kickstarts")).unwrap();
            std::fs::create_dir_all(lab.roms()).unwrap();
            lab.settings(&format!(
                "whdboot_path={}/\nrom_path={}/",
                lab.boot().display(),
                lab.roms().display()
            ));
            lab.rom("any name.bin", &a1200());
            lab
        }
        fn boot(&self) -> PathBuf {
            self.root.path().join("WHDBoot")
        }
        fn roms(&self) -> PathBuf {
            self.root.path().join("ROMs")
        }
        fn rom(&self, name: &str, bytes: &[u8]) {
            std::fs::write(self.roms().join(name), bytes).unwrap();
        }
        fn settings(&self, text: &str) {
            std::fs::write(self.root.path().join("amiberry.conf"), text).unwrap();
        }
        fn add(&self, name: &str) {
            std::fs::write(self.boot().join(name), b"made up").unwrap();
        }
        fn start(&self) -> AmiberryStart {
            check_amiberry_helpers(
                &self.root.path().join("amiberry.conf"),
                Path::new("/games/My Game v1.2.lha"),
                &self.slave,
                Some(Path::new(self.program)),
                &self.places,
            )
        }
        fn check(&self) -> HelperCheck {
            self.start().check
        }
        /// Amiberry's own list, as it writes it.
        fn list(&self, entries: &[(u16, &str)]) {
            let mut text = "[DetectedROMs]\nROM_062=AROS KS ROM / \":AROS\"\n".to_string();
            for (id, path) in entries {
                text += &format!("ROM_{id:03}=KS ROM (title) / \"{path}\"\n");
            }
            std::fs::write(self.root.path().join("amiberry.ini"), text).unwrap();
        }
        /// A BIOS folder with this file in it.
        fn bios(&mut self, name: &str, bytes: &[u8]) -> PathBuf {
            let folder = self.root.path().join("my drive [BIOS]");
            std::fs::create_dir_all(folder.join("amiga")).unwrap();
            let file = folder.join("amiga").join(name);
            std::fs::write(&file, bytes).unwrap();
            self.places.remembered = Some(folder);
            file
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

    /// Every version adds the start drive's C to the search path.
    #[test]
    fn whdload_in_the_start_drive_counts_and_a_table_there_does_not() {
        use std::io::Write;
        let mut lab = Lab::new();
        let packed = lab.boot().join("boot-data.zip");
        let pack = |names: &[&str]| {
            let mut zip = zip::ZipWriter::new(File::create(&packed).unwrap());
            for name in names {
                zip.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"made up").unwrap();
            }
            zip.finish().unwrap();
        };
        pack(&["C/Assign", "S/WHDLoad", "C/WHDLoad.prefs"]);
        assert!(lab.missing().contains("helper program WHDLoad"));
        // One the player made; capitals make no difference to the Amiga.
        pack(&["c/whdload", "Devs/Kickstarts/kick34005.A500.RTB"]);
        assert_eq!(lab.check(), HelperCheck::Present);
        lab.slave.kick_name = Some("kick34005.A500".into());
        assert!(lab.missing().contains("kick34005.A500.RTB"));
        lab.slave.kick_name = None;
        // The folder is used only when there is no ZIP.
        std::fs::create_dir_all(lab.boot().join("boot-data/C")).unwrap();
        lab.add("boot-data/C/WHDLoad");
        pack(&["C/Assign"]);
        lab.missing();
        std::fs::write(&packed, b"not a ZIP").unwrap();
        assert!(
            lab.not_checked()
                .contains("boot-data.zip could not be read")
        );
        std::fs::remove_file(&packed).unwrap();
        assert_eq!(lab.check(), HelperCheck::Present);
    }

    #[test]
    fn a_version_nobody_looked_at_keeps_play() {
        let mut lab = Lab::new();
        for (program, why) in [
            ("/usr/bin/amiberry", "cannot tell which version"),
            ("/apps/Amiberry-8.7.0-x86_64.AppImage", "does not know this"),
        ] {
            lab.program = program;
            let said = lab.not_checked();
            assert!(said.contains(why), "{said}");
            assert!(said.contains("try to play"), "{said}");
            assert!(said.contains("helper program WHDLoad"), "{said}");
        }
        // Versions that brought WHDLoad with them keep it in the same place.
        lab.program = "/apps/Amiberry-8.4.2-x86_64.AppImage";
        lab.missing();
        lab.add("WHDLoad");
        assert_eq!(lab.check(), HelperCheck::Present);
        lab.program = "/usr/bin/amiberry";
        assert_eq!(lab.check(), HelperCheck::Present);
    }

    #[test]
    fn a_kickstart_the_game_names_needs_its_table() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        lab.slave.kick_name = Some("kick34005.A500".into());
        let said = lab.missing();
        assert!(said.contains("kick34005.A500.RTB"), "{said}");
        assert!(!said.contains("helper program WHDLoad"), "{said}");
        assert!(!said.contains("add it yourself"), "{said}");
        assert!(
            said.starts_with("In Amiberry, open Paths and press"),
            "{said}"
        );
        // Capitals make no difference to the Amiga.
        lab.add("save-data/Kickstarts/kick34005.a500.rtb");
        // The Kickstart itself is found by its content, not by its name.
        let rom = super::super::amiberry_kickstarts::made_up_rom(256 * 1024, 0xc4f0_f55f);
        let mut crc = crate::dat::archive::lha_header::Crc16::default();
        crc.update(&rom);
        lab.slave.kick_size = Some(256 * 1024);
        lab.slave.kick_crc = Some(crc.finish());
        lab.rom("kick34005.A500", &vec![8u8; 256 * 1024]);
        let said = lab.missing();
        assert!(said.contains("kick34005.A500"), "{said}");
        assert!(said.contains(&lab.roms().display().to_string()), "{said}");
        lab.rom("old one.rom", &rom);
        assert_eq!(lab.check(), HelperCheck::Present);
        // One Amiberry's button does not bring.
        lab.slave.kick_name = Some("kick99999.x".into());
        let said = lab.missing();
        assert!(said.starts_with("You have to add it yourself"), "{said}");
        assert!(!said.contains("open Paths and press"), "{said}");
    }

    /// An ordinary Amiberry whose ROM folder holds only the free AROS files.
    #[test]
    fn the_a1200_kickstart_is_looked_for_in_amiberrys_rom_folder_by_content() {
        let lab = Lab::new();
        lab.add("WHDLoad");
        assert_eq!(lab.check(), HelperCheck::Present);
        std::fs::remove_file(lab.roms().join("any name.bin")).unwrap();
        let mut aros = vec![0u8; 512 * 1024];
        aros[100..104].copy_from_slice(b"AROS");
        lab.rom("aros-rom.bin", &aros);
        let said = lab.missing();
        assert!(said.contains("Kickstart 3.1 for the Amiga 1200"), "{said}");
        assert!(said.contains("Firmware page"), "{said}");
        assert!(said.contains("Rescan ROMs"), "{said}");
        assert!(!said.contains("helper program WHDLoad"), "{said}");
        // An encrypted ROM may be the right one: that is not known.
        let mut encrypted = b"AMIROMTYPE1".to_vec();
        encrypted.resize(512 * 1024 + 11, 1);
        lab.rom("amiga-os-310-a1200.rom", &encrypted);
        assert!(lab.not_checked().contains("encrypted"));
        std::fs::create_dir(lab.roms().join("mine")).unwrap();
        lab.rom("mine/a.rom", &a1200());
        assert_eq!(lab.check(), HelperCheck::Present);
    }

    /// The owner's own shape: Amiberry's list holds only the free AROS files,
    /// and the Kickstarts are in the BIOS folder.
    #[test]
    fn kickstarts_in_the_bios_folder_are_handed_over_for_the_start() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        std::fs::remove_file(lab.roms().join("any name.bin")).unwrap();
        lab.list(&[]);
        let named = super::super::amiberry_kickstarts::made_up_rom(256 * 1024, 0xc4f0_f55f);
        let mut crc = crate::dat::archive::lha_header::Crc16::default();
        crc.update(&named);
        lab.slave.kick_name = Some("kick34005.A500".into());
        lab.slave.kick_size = Some(256 * 1024);
        lab.slave.kick_crc = Some(crc.finish());
        lab.add("save-data/Kickstarts/kick34005.A500.RTB");
        // A file with the right name and other content is not it.
        lab.bios("kick40068.A1200", &vec![1u8; 512 * 1024]);
        let said = lab.missing();
        assert!(said.contains("Kickstart 3.1 for the Amiga 1200"), "{said}");
        assert!(said.contains("kick34005.A500"), "{said}");
        // What to do comes first, and once for both.
        assert!(
            said.starts_with("Put your own copy into your BIOS folder: "),
            "{said}"
        );
        assert_eq!(said.matches("BIOS folder").count(), 1, "{said}");

        let host = lab.bios("Kick 3.1 (A1200) [!].rom", &a1200());
        let game = lab.bios("b.bin", &named);
        let start = lab.start();
        assert_eq!(start.check, HelperCheck::Present);
        let argument = |file: &Path| format!("kickstart_rom_file={}", file.display());
        assert_eq!(
            start.arguments(),
            ["-s", &argument(&host), "-s", &argument(&game)]
        );
        // Changed since: seen on the file itself.
        assert!(start.still_the_same());
        std::fs::write(&host, vec![2u8; 512 * 1024]).unwrap();
        assert!(!start.still_the_same());
        std::fs::write(&host, a1200()).unwrap();

        // The .RTB file stays a condition of its own.
        std::fs::remove_file(lab.boot().join("save-data/Kickstarts/kick34005.A500.RTB")).unwrap();
        assert!(lab.missing().contains("kick34005.A500.RTB"));
        lab.add("save-data/Kickstarts/kick34005.A500.RTB");

        // Only for an Amiberry known to take them.
        lab.program = "/apps/Amiberry-8.2.0-x86_64.AppImage";
        assert!(lab.missing().contains("from Amiberry 8.3.0 on"));
        lab.program = "/apps/amiberry";
        let start = lab.start();
        assert!(start.arguments().is_empty());
        assert!(lab.not_checked().contains("cannot tell which version"));
        lab.program = "/apps/Amiberry-8.5.0-x86_64.AppImage";

        // A drive that is away is named; the files are not "missing" from it.
        let away = lab.root.path().join("away/[BIOS]");
        lab.places.remembered = Some(away.clone());
        let said = lab.missing();
        assert!(said.contains("is not connected"), "{said}");
        assert!(said.contains(&away.display().to_string()), "{said}");
        assert!(
            said.starts_with("Connect the drive with your BIOS folder."),
            "{said}"
        );
    }

    /// King's Quest VI's shape: version 15, the name only in its code.
    #[test]
    fn a_kickstart_an_older_game_hints_at_is_handed_over_but_never_makes_it_ready() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        std::fs::remove_file(lab.roms().join("any name.bin")).unwrap();
        lab.list(&[]);
        let host = lab.bios("a.rom", &a1200());
        lab.slave.runtime_version = 15;
        lab.slave.kick_hints = vec!["kick34005.A500"];
        // Not found: said, and Play stays available.
        let said = lab.not_checked();
        assert!(said.contains("kick34005.A500.RTB"), "{said}");
        assert!(
            said.contains("BIOS folder: kick34005.A500, which this game probably needs"),
            "{said}"
        );
        assert_eq!(lab.start().arguments().len(), 2);

        let named = super::super::amiberry_kickstarts::made_up_rom(256 * 1024, 0xc4f0_f55f);
        let game = lab.bios("b.rom", &named);
        lab.add("save-data/Kickstarts/kick34005.a500.rtb");
        let said = lab.not_checked();
        assert!(
            said.contains("probably needs kick34005.A500, and that is there"),
            "{said}"
        );
        let argument = |file: &Path| format!("kickstart_rom_file={}", file.display());
        assert_eq!(
            lab.start().arguments(),
            ["-s", &argument(&host), "-s", &argument(&game)]
        );
        // What it certainly needs still stops Play.
        std::fs::remove_file(host).unwrap();
        assert!(lab.missing().contains("Kickstart 3.1 for the Amiga 1200"));
    }

    #[test]
    fn amiberrys_own_list_decides_about_its_rom_folder() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        // In the folder, but Amiberry does not look there again by itself: a
        // version that takes files for one start is given it.
        lab.list(&[]);
        let file = lab.roms().join("any name.bin");
        let start = lab.start();
        assert_eq!(start.check, HelperCheck::Present);
        assert_eq!(
            start.arguments(),
            ["-s", &format!("kickstart_rom_file={}", file.display())]
        );
        lab.program = "/apps/Amiberry-8.2.0-x86_64.AppImage";
        assert!(lab.missing().contains("has not listed it yet"));
        lab.program = "/apps/Amiberry-8.5.0-x86_64.AppImage";
        lab.list(&[(15, file.to_str().unwrap())]);
        assert_eq!(lab.check(), HelperCheck::Present);
        assert!(lab.start().arguments().is_empty());
        // A listed file that is gone is what Amiberry would still take.
        lab.bios("mine.rom", &a1200());
        lab.list(&[(15, "/gone/a1200.rom")]);
        assert!(lab.missing().contains("is gone or has changed"));
        // A list of a form EmuWiz does not know.
        std::fs::write(
            lab.root.path().join("amiberry.ini"),
            "[DetectedROMs]\nsomething else\n",
        )
        .unwrap();
        assert!(lab.not_checked().contains("a form EmuWiz does not know"));
    }

    /// Amiberry takes the Kickstart named in the game's own settings file.
    #[test]
    fn a_game_with_its_own_settings_in_amiberry_is_never_said_to_be_ready() {
        let lab = Lab::new();
        lab.add("WHDLoad");
        let folder = lab.root.path().join("Configurations");
        std::fs::create_dir(&folder).unwrap();
        lab.settings(&format!(
            "config_path={}/\nwhdboot_path={}/\nrom_path={}/",
            folder.display(),
            lab.boot().display(),
            lab.roms().display()
        ));
        std::fs::write(folder.join("Another Game.uae"), b"").unwrap();
        assert_eq!(lab.check(), HelperCheck::Present);
        std::fs::write(folder.join("My Game v1.2.uae"), b"").unwrap();
        let said = lab.not_checked();
        assert!(said.contains("My Game v1.2.uae"), "{said}");
        // Not refused either: that file may name one EmuWiz does not see.
        std::fs::remove_file(lab.roms().join("any name.bin")).unwrap();
        lab.not_checked();
        assert!(lab.start().arguments().is_empty());
    }

    /// Amiberry's A1200 also starts with Kickstart 3.1.4 to 3.2.2.
    #[test]
    fn a_newer_kickstart_counts_where_amiberry_is_known_to_know_it() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        std::fs::remove_file(lab.roms().join("any name.bin")).unwrap();
        for (id, crc32) in [
            (276, 0xf17f_a97f),
            (281, 0xb875_06a7),
            (286, 0xbd1f_f75e),
            (291, 0x2b65_3371),
            (304, 0x5c40_328a),
        ] {
            let rom = super::super::amiberry_kickstarts::made_up_rom(512 * 1024, crc32);
            let file = lab.roms().join(format!("newer {id}.rom"));
            std::fs::write(&file, &rom).unwrap();
            assert_eq!(lab.check(), HelperCheck::Present, "{id}");
            lab.list(&[(id, file.to_str().unwrap())]);
            assert_eq!(lab.check(), HelperCheck::Present, "{id} in the list");
            // Another file under that number is not it.
            std::fs::remove_file(&file).unwrap();
            let other = lab.roms().join(format!("other {id}.rom"));
            std::fs::write(&other, vec![7_u8; 512 * 1024]).unwrap();
            lab.list(&[(id, other.to_str().unwrap())]);
            assert!(lab.missing().contains("is gone or has changed"));
            std::fs::remove_file(lab.root.path().join("amiberry.ini")).unwrap();
        }
        let rom = super::super::amiberry_kickstarts::made_up_rom(512 * 1024, 0x5c40_328a);
        lab.rom("newer.rom", &rom);
        for program in ["/apps/Amiberry-6.3.4-x86_64.AppImage", "/usr/bin/amiberry"] {
            lab.program = program;
            assert!(lab.not_checked().contains("newer than this Amiberry"));
        }
        // 3.1 is known to all of them.
        lab.rom("old.rom", &a1200());
        assert_eq!(lab.check(), HelperCheck::Present);
    }

    /// Beside WHDLoad's tables: "wrong" is only what was read.
    #[test]
    fn a_kickstart_that_cannot_be_judged_is_not_called_the_wrong_one() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        lab.add("save-data/Kickstarts/kick34005.A500.RTB");
        lab.slave.kick_name = Some("kick34005.A500".into());
        lab.slave.kick_size = Some(256 * 1024);
        lab.slave.kick_crc = Some(1);
        let beside = lab.boot().join("save-data/Kickstarts/kick34005.A500");
        std::fs::write(&beside, vec![3_u8; 256 * 1024]).unwrap();
        assert!(lab.missing().contains("Move it out of that folder"));
        std::fs::write(&beside, b"short").unwrap();
        assert!(lab.missing().contains("Move it out of that folder"));
        let mut encrypted = b"AMIROMTYPE1".to_vec();
        encrypted.resize(256 * 1024 + 11, 1);
        std::fs::write(&beside, &encrypted).unwrap();
        let said = lab.not_checked();
        assert!(said.contains("is encrypted"), "{said}");
        assert!(!said.contains("Move it out"), "{said}");
    }

    #[test]
    fn what_cannot_be_known_is_not_checked_and_never_present() {
        let mut lab = Lab::new();
        lab.add("WHDLoad");
        lab.slave.runtime_version = 15;
        assert!(lab.not_checked().contains("older game"));
        lab.slave.runtime_version = 18;
        lab.settings(&format!("rom_path={}", lab.roms().display()));
        assert!(lab.not_checked().contains("do not say where"));
        lab.settings("whdboot_path=WHDBoot");
        assert!(lab.not_checked().contains("do not say where"));
        lab.settings(&format!(
            "whdboot_path={}\nuse_jst_instead_of_whd=yes",
            lab.boot().display()
        ));
        assert!(lab.not_checked().contains("JST"));
        lab.settings(&format!("whdboot_path={}", lab.boot().display()));
        assert!(lab.not_checked().contains("Kickstart files are"));
        std::fs::remove_file(lab.root.path().join("amiberry.conf")).unwrap();
        assert!(lab.not_checked().starts_with("Not checked"));
    }
}
