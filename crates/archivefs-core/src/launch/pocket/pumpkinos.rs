//! Palm OS programs through PumpkinOS.
//!
//! Contract, read from PumpkinOS 0.0.3 and checked by running it:
//!
//! * It works in a folder with `vfs/app_install`, `vfs/app_storage` and
//!   `vfs/app_card`. At every start it installs what is in `app_install` into
//!   `app_storage` and deletes it, replacing a database of the same name.
//!   A program writes its saves into those databases. So the program and its
//!   data are put there once, never again: a second installation of the data
//!   would undo the player's progress.
//! * Its own programs (`BOOT.prc` and others) are installed the same way.
//! * A small Lua script chooses the window and the program to start. With
//!   `dia` the window has the writing area and buttons of a real Palm.

use std::collections::BTreeMap;

use super::*;
use crate::palm_database::{self, HEADER_BYTES, LIBRARY, MAX_DATABASE_BYTES, PalmDatabase};

const PROGRAM: &str = "pumpkin";
const PLACES: [&str; 2] = ["PumpkinOS", "pumpkinos"];
/// What an unpacked download always has beside the program.
const PARTS: [&str; 4] = [
    "bin/libpit.so",
    "bin/libos.so",
    "bin/libscriptlua.so",
    "vfs/app_install/BOOT.prc",
];
/// The window is 320 wide and 480 high plus the buttons, times the scale.
const WINDOW_HEIGHT: u32 = 544;
const MAX_FOLDER_FILES: usize = 4096;
const MAX_COMPANIONS: usize = 64;

#[derive(Debug, Clone)]
pub struct PalmProgram {
    info: PalmDatabase,
    bytes: Vec<u8>,
    /// The data files that came in the same ZIP.
    packed: Vec<Companion>,
    /// How many companions lie beside the program.
    beside: usize,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Companion {
    name: String,
    bytes: Vec<u8>,
}

impl PalmProgram {
    pub fn summary(&self) -> PocketGame {
        let mut details = vec![format!("Name in the program: {}", self.info.name)];
        let count = self.packed.len() + self.beside;
        if count > 0 {
            details.push(format!("Data files that go with it: {count}"));
        }
        PocketGame {
            title: self.info.name.clone(),
            details,
            sha256: self.sha256.clone(),
        }
    }
}

fn header(bytes: &[u8]) -> Option<PalmDatabase> {
    palm_database::parse_header(bytes.get(..HEADER_BYTES)?, bytes.len() as u64)
}

/// The Palm program at `path`: a `.prc`, or a ZIP holding exactly one.
pub fn read_program(path: &Path) -> Result<PalmProgram, String> {
    if palm_database::is_palm_name(path) {
        let bytes = read_library_file(path, MAX_DATABASE_BYTES)?;
        let info = header(&bytes).ok_or("this is not a Palm OS file")?;
        if !info.is_program() {
            return Err(format!(
                "{}. Choose the program (a .prc file) it belongs to.",
                palm_database::DATA_FILE_TEXT
            ));
        }
        let beside = files_beside(path, &info).len();
        return Ok(PalmProgram {
            sha256: sha256(&bytes),
            info,
            bytes,
            packed: Vec::new(),
            beside,
        });
    }
    let mut programs = Vec::new();
    let mut data = Vec::new();
    for (_, bytes) in zip_members(path, MAX_DATABASE_BYTES, palm_database::is_palm_name)? {
        let Some(info) = header(&bytes) else {
            continue;
        };
        if info.is_program() {
            programs.push((info, bytes));
        } else {
            data.push((info, bytes));
        }
    }
    if programs.len() > 1 {
        return Err(
            "this ZIP holds more than one Palm program; unpack it and choose the one to play"
                .into(),
        );
    }
    let Some((info, bytes)) = programs.pop() else {
        return Err(if data.is_empty() {
            "this ZIP holds no Palm OS program (.prc)".into()
        } else {
            format!(
                "{}: this ZIP holds only data for a program",
                palm_database::DATA_FILE_TEXT
            )
        });
    };
    let packed = data
        .into_iter()
        .filter(|(other, _)| belongs(other, &info))
        .take(MAX_COMPANIONS)
        .map(|(other, bytes)| Companion {
            name: other.name,
            bytes,
        })
        .collect();
    Ok(PalmProgram {
        sha256: sha256(&bytes),
        info,
        bytes,
        packed,
        beside: 0,
    })
}

/// Data a program uses carries its creator code; libraries are shared by any.
fn belongs(other: &PalmDatabase, program: &PalmDatabase) -> bool {
    !other.is_program()
        && other.name != program.name
        && (other.creator == program.creator || other.kind == LIBRARY)
}

/// The data files for `program` in the folder of `path`, from their headers.
fn files_beside(path: &Path, program: &PalmDatabase) -> Vec<(String, PathBuf)> {
    let Some(entries) = path
        .parent()
        .and_then(|folder| std::fs::read_dir(folder).ok())
    else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|other| other != path && palm_database::is_palm_name(other))
        .take(MAX_FOLDER_FILES)
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|file| {
            let info = palm_database::inspect(&file).ok()?;
            belongs(&info, program).then_some((info.name, file))
        })
        .take(MAX_COMPANIONS)
        .collect()
}

/// Everything that must be installed with `program`.
pub fn companions(path: &Path, program: &PalmProgram) -> Vec<Companion> {
    if !palm_database::is_palm_name(path) {
        return program.packed.clone();
    }
    files_beside(path, &program.info)
        .into_iter()
        .filter_map(|(name, file)| {
            let bytes = read_library_file(&file, MAX_DATABASE_BYTES).ok()?;
            Some(Companion { name, bytes })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    folder: PathBuf,
}

/// Finds PumpkinOS. The error says what to do next.
pub fn discover() -> Result<Installation, String> {
    discover_in(
        selected_program(PocketSystem::Palm),
        usual_places(&PLACES)
            .into_iter()
            .map(|place| place.join(PROGRAM)),
    )
}

pub(super) fn discover_in(
    chosen: Option<PathBuf>,
    places: impl Iterator<Item = PathBuf>,
) -> Result<Installation, String> {
    if let Some(chosen) = chosen {
        return check_emulator(&chosen);
    }
    places
        .filter_map(|place| std::fs::canonicalize(place).ok())
        .find_map(|place| check_emulator(&place).ok())
        .ok_or_else(|| {
            format!(
                "PumpkinOS is not here yet. Download the Linux version from {} and unpack it, then choose its program \"{PROGRAM}\" in Emulator Setup (or unpack it to ~/Applications/PumpkinOS).",
                PocketSystem::Palm.download_page()
            )
        })
}

/// Whether `path` is the PumpkinOS program inside its whole unpacked folder.
pub fn check_emulator(path: &Path) -> Result<Installation, String> {
    let wrong = |why: String| {
        Err(format!(
            "{} {why} Choose the program \"{PROGRAM}\" inside the unpacked PumpkinOS folder.",
            path.display()
        ))
    };
    let runnable =
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let Some(folder) = path
        .parent()
        .filter(|_| runnable && path.ends_with(PROGRAM))
    else {
        return wrong("is not PumpkinOS.".into());
    };
    if let Some(part) = PARTS.iter().find(|part| !folder.join(part).is_file()) {
        return wrong(format!("has no {part} beside it."));
    }
    Ok(Installation {
        folder: folder.to_path_buf(),
    })
}

/// What has been handed to PumpkinOS for this game. Kept outside the folder
/// the game can write.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Installed {
    #[serde(default)]
    system_sha256: String,
    #[serde(default)]
    program_sha256: String,
    /// Data files, by the name Palm OS knows them by.
    #[serde(default)]
    data: BTreeMap<String, String>,
}

/// Puts what PumpkinOS has not been given yet into its install folder.
fn install(
    session: &Session,
    installation: &Installation,
    program: &PalmProgram,
    companions: &[Companion],
) -> Result<(), String> {
    let vfs = session.data().join("vfs");
    let inbox = vfs.join("app_install");
    for folder in [
        &vfs,
        &inbox,
        &vfs.join("app_storage"),
        &vfs.join("app_card"),
    ] {
        own_directory(folder)?;
    }
    let record = session.root.join("record.json");
    let known: Option<Installed> =
        read_small(&record).and_then(|bytes| serde_json::from_slice(&bytes).ok());
    // Without a readable record, a folder PumpkinOS already used may hold
    // progress in the very data files that would be installed over it. Then
    // only the programs are installed again, which hold none.
    let used_before = known.is_none()
        && std::fs::read_dir(vfs.join("app_storage"))
            .map_err(|error| format!("the saved games cannot be checked: {error}"))?
            .next()
            .is_some();
    let mut installed = known.unwrap_or_default();

    let mut system = Vec::new();
    let folder = installation.folder.join("vfs/app_install");
    let entries = std::fs::read_dir(&folder)
        .map_err(|error| format!("{} cannot be read: {error}", folder.display()))?;
    for entry in entries.flatten().take(MAX_COMPANIONS) {
        let path = entry.path();
        if palm_database::is_palm_name(&path) {
            let bytes = read_library_file(&path, MAX_DATABASE_BYTES)?;
            system.push((entry.file_name(), bytes));
        }
    }
    system.sort();
    let mut digest = Sha256::new();
    for (_, bytes) in &system {
        digest.update(bytes);
    }
    let digest = hex(&digest.finalize());
    if installed.system_sha256 != digest {
        for (index, (_, bytes)) in system.iter().enumerate() {
            write_file(&inbox.join(format!("system-{index}.prc")), bytes, 0o600)?;
        }
        installed.system_sha256 = digest;
    }
    if installed.program_sha256 != program.sha256 {
        write_file(&inbox.join("program.prc"), &program.bytes, 0o600)?;
        installed.program_sha256.clone_from(&program.sha256);
    }
    for companion in companions {
        if installed.data.contains_key(&companion.name) {
            continue;
        }
        let digest = sha256(&companion.bytes);
        if !used_before {
            let file = inbox.join(format!("data-{}.pdb", &digest[..16]));
            write_file(&file, &companion.bytes, 0o600)?;
        }
        installed.data.insert(companion.name.clone(), digest);
    }
    let bytes = serde_json::to_vec_pretty(&installed).map_err(|error| error.to_string())?;
    write_file(&record, &bytes, 0o600)
}

/// The start script. The program's name comes from the game file, so every
/// byte that is not a plain letter or digit is written as a number.
///
/// PumpkinOS takes a text of digits ("2048") for a number, ignores it and
/// shows its home screen instead of the game. The closing zero byte keeps the
/// name a text, and PumpkinOS stops reading at it.
fn script(name: &str, scale: u32) -> String {
    let name: String = name
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c.to_string(),
            // Read as Latin-1, so this is the byte of the file again.
            c => format!("\\{:03}", u32::from(c).min(255)),
        })
        .collect();
    format!(
        r#"pit.cleanup(function() if pumpkin then pumpkin.finish() end end)
lib = pit.loadlib("liblsdl3") or pit.loadlib("liblsdl2")
if not lib then
  io.stderr:write("PumpkinOS could not load SDL; install the SDL2 library (libsdl2-2.0-0)\n")
  pit.finish(1)
  return
end
pit.mount("./vfs/", "/")
pumpkin = pit.loadlib("libos")
pumpkin.init()
pumpkin.start {{ dia = true, width = 320, height = 480, xfactor = {scale}, yfactor = {scale}, density = 144, depth = 16, hdepth = lib.hdepth, launcher = "{name}\000" }}
"#
    )
}

pub(super) fn prepare(
    root: &Path,
    installation: &Installation,
    program: &PalmProgram,
    companions: &[Companion],
    screen_height: Option<u32>,
) -> Result<(Session, Run), String> {
    let creator = String::from_utf8_lossy(&program.info.creator).into_owned();
    // Palm OS itself tells programs apart by name and creator code, so a
    // newer version keeps its progress.
    let session = Session::open(root, &program.info.name, &[&creator, &program.info.name])?;
    install(&session, installation, program, companions)?;
    write_file(
        &session.game().join("start.lua"),
        script(
            &program.info.name,
            window_scale(screen_height, WINDOW_HEIGHT),
        )
        .as_bytes(),
        0o400,
    )?;
    let run = Run {
        read_only: vec![
            (installation.folder.clone(), PathBuf::from("/app")),
            (session.game(), PathBuf::from("/game")),
        ],
        environment: vec![("LD_LIBRARY_PATH", "/app/bin")],
        program: PathBuf::from("/app").join(PROGRAM),
        arguments: [
            "-d",
            "1",
            "-f",
            "pumpkin.log",
            "-s",
            "libscriptlua",
            "/game/start.lua",
        ]
        .iter()
        .map(OsString::from)
        .collect(),
    };
    Ok((session, run))
}
