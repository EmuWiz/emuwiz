//! The disk drive's own ROM for a C64 disk game started through a launcher
//! script.
//!
//! VICE needs the ROM of the drive a disk belongs in. A launcher script that
//! names the computer's ROMs (`-kernal ... -basic ... -chargen ...`) but no
//! drive ROM leaves every disk game waiting for ever at `SEARCHING FOR *`
//! (measured with VICE 3.7.1, ledger
//! `2026-12-13-excalibur-classic/c64-drive-rom`). The drive ROM is usually in
//! the `DRIVES` folder beside the folder those ROMs are in, so it is passed
//! for this launch only.
//!
//! Nothing is changed or passed when the person's own setup may already
//! answer it: VICE itself instead of a script, a script that chooses the
//! drive, a drive setting in VICE's own settings, or a drive ROM where VICE looks by
//! itself. The script and the settings are only read.

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A drive a disk image can be used in, best first.
struct Drive {
    /// VICE's `-drive8type`.
    kind: &'static str,
    /// VICE's option for this drive's ROM.
    option: &'static str,
    file: &'static str,
    size: u64,
}

const DRIVE_1541: &[Drive] = &[
    Drive {
        kind: "1541",
        option: "-dos1541",
        file: "dos1541-325302-01+901229-05.bin",
        size: 16384,
    },
    Drive {
        kind: "1542",
        option: "-dos1541II",
        file: "dos1541ii-251968-03.bin",
        size: 16384,
    },
];
const DRIVE_1571: &[Drive] = &[Drive {
    kind: "1571",
    option: "-dos1571",
    file: "dos1571-310654-05.bin",
    size: 32768,
}];
const DRIVE_1581: &[Drive] = &[Drive {
    kind: "1581",
    option: "-dos1581",
    file: "dos1581-318045-02.bin",
    size: 32768,
}];

fn drives(content: &Path) -> &'static [Drive] {
    let extension = content
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match extension.as_deref() {
        Some("d64" | "g64") => DRIVE_1541,
        Some("d71") => DRIVE_1571,
        Some("d81" | "d81ns") => DRIVE_1581,
        _ => &[],
    }
}

/// Where VICE keeps the person's settings and looks for ROMs by itself.
pub(super) struct ViceFolders {
    /// Settings files in VICE's order: it reads the first that exists.
    settings: Vec<PathBuf>,
    roms: Vec<PathBuf>,
}

impl ViceFolders {
    pub(super) fn from_environment() -> Self {
        let folder = |key: &str, beside_home: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(beside_home)))
                .map(|p| p.join("vice"))
        };
        let settings = folder("XDG_CONFIG_HOME", ".config");
        let data = folder("XDG_DATA_HOME", ".local/share");
        ViceFolders {
            roms: settings
                .iter()
                .cloned()
                .chain(data)
                .chain(
                    ["/usr/share/vice", "/usr/local/share/vice", "/usr/lib/vice"]
                        .map(PathBuf::from),
                )
                .collect(),
            // Measured on VICE 3.7.1: with `~/.vicerc` the other is not opened.
            settings: std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".vicerc"))
                .into_iter()
                .chain(settings.map(|folder| folder.join("vicerc")))
                .collect(),
        }
    }

    /// The person's own settings say something about disk drives.
    fn choose_a_drive(&self) -> bool {
        let text = self
            .settings
            .iter()
            .find(|file| file.exists())
            .and_then(|file| read_text(file, 1024 * 1024));
        text.is_some_and(|text| {
            text.lines().any(|l| {
                let l = l.trim_start();
                ["Drive8", "DosName", "VirtualDevice", "Directory"]
                    .iter()
                    .any(|key| l.starts_with(key))
            })
        })
    }
}

pub(crate) fn read_text(path: &Path, limit: u64) -> Option<String> {
    let file = super::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// The words of a simple shell script, quotes and line continuations
/// undone. Anything it computes (`$`, backquotes) stays as written, and is
/// then never an absolute path.
pub(crate) fn words(script: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.get_or_insert_default().push(c),
            (_, '\\') => match chars.next() {
                Some('\n') | None => {}
                Some(next) => word.get_or_insert_default().push(next),
            },
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '#') if word.is_none() => {
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// The options that give VICE the drive ROM `content` needs: empty when
/// nothing is needed or the person's own setup decides. `Err`: a disk game
/// that could only hang, with what is missing in plain words.
pub(super) fn options(
    content: &Path,
    executable: &Path,
    folders: &ViceFolders,
) -> Result<Vec<OsString>, String> {
    let drives = drives(content);
    if drives.is_empty() {
        return Ok(Vec::new());
    }
    let Some(script) = read_text(executable, 64 * 1024).filter(|t| t.starts_with("#!")) else {
        return Ok(Vec::new());
    };
    let words = words(&script);
    let chooses_drive = |w: &String| {
        ["-dos15", "-drive8", "-directory", "-virtualdev"]
            .iter()
            .any(|option| w.starts_with(option))
            || w == "-config"
            || w == "-addconfig"
    };
    // The folder of the computer's ROMs, as the script names it.
    let Some(roms) = words
        .windows(2)
        .find(|pair| pair[0] == "-kernal")
        .map(|pair| PathBuf::from(&pair[1]))
        .filter(|kernal| kernal.is_absolute())
        .and_then(|kernal| kernal.parent().map(Path::to_path_buf))
    else {
        return Ok(Vec::new());
    };
    let of_size =
        |path: &Path, size: u64| fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == size);
    let found_by_vice = folders.roms.iter().any(|folder| {
        drives
            .iter()
            .any(|d| of_size(&folder.join("DRIVES").join(d.file), d.size))
    });
    if words.iter().any(chooses_drive) || found_by_vice || folders.choose_a_drive() {
        return Ok(Vec::new());
    }
    let beside = roms.parent().map(|p| p.join("DRIVES"));
    for drive in drives {
        for folder in beside.iter().chain([&roms]) {
            let rom = folder.join(drive.file);
            if of_size(&rom, drive.size) {
                return Ok(vec![
                    "-drive8type".into(),
                    drive.kind.into(),
                    drive.option.into(),
                    rom.into_os_string(),
                ]);
            }
        }
    }
    let place = beside.as_deref().unwrap_or(&roms).display().to_string();
    Err(format!(
        "this game is on a disk, and VICE needs the {} disk drive's ROM to read it. \
         Put {} in {place} and press Play again.",
        drives[0].kind, drives[0].file
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Setup {
        dir: tempfile::TempDir,
        folders: ViceFolders,
        script: PathBuf,
    }

    /// The owner's launcher, with ROMs in a folder whose name has brackets.
    fn setup(extra: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().join(p);
        fs::create_dir_all(at("[BIOS]/vice-roms/C64")).unwrap();
        fs::create_dir_all(at("[BIOS]/vice-roms/DRIVES")).unwrap();
        fs::create_dir_all(at("config/vice")).unwrap();
        let script = at("x64sc");
        fs::write(
            &script,
            format!(
                "#!/usr/bin/env bash\n# -kernal /not/this/one\nexec /usr/bin/x64sc \\\n  \
                 -kernal '{}' \\\n  -basic 'b.bin' {extra}\\\n  \"$@\"\n",
                at("[BIOS]/vice-roms/C64/kernal.bin").display()
            ),
        )
        .unwrap();
        Setup {
            folders: ViceFolders {
                settings: vec![at(".vicerc"), at("config/vice/vicerc")],
                roms: vec![at("config/vice")],
            },
            script,
            dir,
        }
    }

    impl Setup {
        fn rom(&self, name: &str, size: usize) -> PathBuf {
            let path = self.dir.path().join("[BIOS]/vice-roms/DRIVES").join(name);
            fs::write(&path, vec![0; size]).unwrap();
            path
        }

        fn run(&self, game: &str) -> Result<Vec<OsString>, String> {
            options(Path::new(game), &self.script, &self.folders)
        }
    }

    #[test]
    fn a_disk_game_gets_the_rom_of_the_drive_it_belongs_in() {
        let s = setup("");
        let rom = s.rom("dos1541-325302-01+901229-05.bin", 16384);
        let want: Vec<OsString> = vec![
            "-drive8type".into(),
            "1541".into(),
            "-dos1541".into(),
            rom.into(),
        ];
        assert_eq!(s.run("/g/Game.d64").unwrap(), want);
        assert_eq!(s.run("/g/Game.G64").unwrap(), want);
        let rom = s.rom("dos1571-310654-05.bin", 32768);
        assert_eq!(s.run("/g/Game.d71").unwrap()[3], rom);
        let rom = s.rom("dos1581-318045-02.bin", 32768);
        assert_eq!(s.run("/g/Game.d81").unwrap()[3], rom);
    }

    #[test]
    fn tapes_and_cartridges_need_no_drive() {
        let s = setup("");
        assert!(s.run("/g/Game.t64").unwrap().is_empty());
        assert!(s.run("/g/Game.crt").unwrap().is_empty());
    }

    #[test]
    fn a_missing_or_wrong_rom_is_said_plainly_instead_of_hanging() {
        let s = setup("");
        s.rom("dos1541-325302-01+901229-05.bin", 100);
        let why = s.run("/g/Game.d64").unwrap_err();
        assert!(
            why.contains("disk drive's ROM") && why.contains("DRIVES"),
            "{why}"
        );
        // The later 1541 model reads the same disks.
        s.rom("dos1541ii-251968-03.bin", 16384);
        assert_eq!(s.run("/g/Game.d64").unwrap()[1], "1542");
    }

    #[test]
    fn the_persons_own_drive_setup_is_never_overridden() {
        let disk = "/g/Game.d64";
        for extra in [
            "-dos1541 'mine.bin' ",
            "-directory '/r' ",
            "-drive8type 1571 ",
        ] {
            let s = setup(extra);
            s.rom("dos1541-325302-01+901229-05.bin", 16384);
            assert!(s.run(disk).unwrap().is_empty(), "{extra}");
        }
        let s = setup("");
        s.rom("dos1541-325302-01+901229-05.bin", 16384);
        let [home, xdg] = [0, 1].map(|i| s.folders.settings[i].clone());
        fs::write(&xdg, "[C64SC]\nDosName1541=\"jiffy.bin\"\n").unwrap();
        assert!(s.run(disk).unwrap().is_empty());
        // VICE reads only `~/.vicerc` when there is one.
        fs::write(&home, "[C64SC]\nSoundVolume=50\n").unwrap();
        assert!(!s.run(disk).unwrap().is_empty());
        fs::write(&home, "[C64SC]\nDrive8Type=1581\n").unwrap();
        fs::remove_file(&xdg).unwrap();
        assert!(s.run(disk).unwrap().is_empty());
        let s = setup("");
        fs::create_dir(s.folders.roms[0].join("DRIVES")).unwrap();
        fs::write(
            s.folders.roms[0].join("DRIVES/dos1541-325302-01+901229-05.bin"),
            vec![0; 16384],
        )
        .unwrap();
        assert!(s.run(disk).unwrap().is_empty());
        // VICE itself, not a script.
        fs::write(&s.script, b"\x7fELF").unwrap();
        assert!(s.run(disk).unwrap().is_empty());
    }
}
