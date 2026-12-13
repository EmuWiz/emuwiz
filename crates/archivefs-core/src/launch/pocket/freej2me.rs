//! Java phone games through FreeJ2ME-Plus.
//!
//! Contract, read from FreeJ2ME-Plus 1.53 and checked by running it:
//!
//! * `java -jar freej2me_plus.jar <file URL> <fullscreen> <width> <height>
//!   <scale>`. The URL is decoded, so a `+` or a space in a name breaks it;
//!   the game always has the same plain path inside the sandbox.
//! * Width and height replace the ones the player chose in FreeJ2ME-Plus's
//!   own menu, so the kept ones are passed back.
//! * A `.jad` beside the JAR with the same name is read by itself.
//! * Saves (`rms/`), settings (`config/`) and keys (`freej2me_system/`) are
//!   written below the working folder.

use super::*;
use crate::midlet::{self, MidletInfo};

/// The name the download gives the desktop program.
const PROGRAM: &str = "freej2me_plus.jar";
const PLACES: [&str; 5] = [
    "",
    "freej2me-plus",
    "freej2me_plus",
    "FreeJ2ME-Plus",
    "FreeJ2ME",
];
const MAX_EMULATOR_BYTES: u64 = 64 * 1024 * 1024;
/// The screen most phone games were made for.
const SCREEN: (u32, u32) = (240, 320);

#[derive(Debug, Clone)]
pub struct PhoneGame {
    info: MidletInfo,
    jar: Vec<u8>,
    jad: Option<Vec<u8>>,
    pub sha256: String,
}

impl PhoneGame {
    pub fn summary(&self) -> PocketGame {
        let mut details = vec![format!("Name in the game file: {}", self.info.name)];
        if let Some(vendor) = &self.info.vendor {
            details.push(format!("Made by: {vendor}"));
        }
        if let Some(version) = &self.info.version {
            details.push(format!("Version: {version}"));
        }
        PocketGame {
            title: self.info.name.clone(),
            details,
            sha256: self.sha256.clone(),
        }
    }

    /// A phone tells games apart by maker and name, so a newer version keeps
    /// its progress. Without a maker the file itself is the identity.
    fn identity(&self) -> [&str; 2] {
        [
            self.info.vendor.as_deref().unwrap_or(&self.sha256),
            &self.info.name,
        ]
    }
}

/// The phone game at `path`: a JAR, or a ZIP holding exactly one.
pub fn read_game(path: &Path) -> Result<PhoneGame, String> {
    if !midlet::is_jar_name(path) {
        return read_zipped(path);
    }
    let jar = read_library_file(path, midlet::MAX_JAR_BYTES)?;
    let jad = midlet::companion_jad(path)
        .and_then(|jad| read_library_file(&jad, super::MAX_SMALL_FILE).ok());
    from_bytes(jar, jad)
}

fn read_zipped(path: &Path) -> Result<PhoneGame, String> {
    let mut members = zip_members(path, midlet::MAX_JAR_BYTES, |name| {
        name.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("jar") || extension.eq_ignore_ascii_case("jad")
        })
    })?;
    let mut jars = Vec::new();
    while let Some(index) = members
        .iter()
        .position(|(name, _)| midlet::is_jar_name(Path::new(name)))
    {
        jars.push(members.swap_remove(index));
    }
    if jars.len() > 1 {
        return Err(
            "this ZIP holds more than one .jar; EmuWiz cannot tell which one is the game".into(),
        );
    }
    let (name, jar) = jars
        .pop()
        .ok_or("this ZIP holds no mobile phone game (.jar)")?;
    let jad = members
        .into_iter()
        .find(|(other, _)| {
            Path::new(other).with_extension("") == Path::new(&name).with_extension("")
        })
        .map(|(_, bytes)| bytes);
    from_bytes(jar, jad)
}

fn from_bytes(jar: Vec<u8>, jad: Option<Vec<u8>>) -> Result<PhoneGame, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&jar))
        .map_err(|error| format!("this JAR cannot be read: {error}"))?;
    let info = midlet::inspect_archive(&mut archive).map_err(|problem| problem.explanation())?;
    Ok(PhoneGame {
        info,
        sha256: sha256(&jar),
        jar,
        jad,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    java: Java,
    emulator: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Java {
    program: PathBuf,
    /// The folder the runtime lives in.
    home: PathBuf,
}

/// Finds Java and FreeJ2ME-Plus. The error says what to do next.
pub fn discover() -> Result<Installation, String> {
    let chosen = selected_program(PocketSystem::Phone);
    let places = usual_places(&PLACES)
        .into_iter()
        .map(|place| place.join(PROGRAM));
    let path = std::env::var_os("PATH").unwrap_or_default();
    discover_in(chosen, places, std::env::split_paths(&path))
}

pub(super) fn discover_in(
    chosen: Option<PathBuf>,
    places: impl Iterator<Item = PathBuf>,
    path: impl Iterator<Item = PathBuf>,
) -> Result<Installation, String> {
    let java = find_java(path)?;
    let emulator = match chosen {
        Some(chosen) => {
            check_emulator(&chosen)?;
            chosen
        }
        None => places
            .filter_map(|place| std::fs::canonicalize(place).ok())
            .find(|place| check_emulator(place).is_ok())
            .ok_or_else(|| {
                format!(
                    "FreeJ2ME-Plus is not here yet. Download it from {} and unpack it, then choose its {PROGRAM} in Emulator Setup (or unpack it to ~/Applications/freej2me-plus).",
                    PocketSystem::Phone.download_page()
                )
            })?,
    };
    Ok(Installation { java, emulator })
}

fn find_java(path: impl Iterator<Item = PathBuf>) -> Result<Java, String> {
    const INSTALL: &str = "Install a Java runtime (on Debian and Ubuntu the package is default-jre), then check again.";
    let mut headless = false;
    for directory in path.filter(|directory| directory.is_absolute()) {
        // `/usr/bin/java` is a chain of links; the sandbox needs the real one.
        let Ok(program) = std::fs::canonicalize(directory.join("java")) else {
            continue;
        };
        let runnable = std::fs::metadata(&program)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        let home = program.parent().filter(|bin| bin.ends_with("bin"));
        let Some(home) = home.and_then(Path::parent).filter(|_| runnable) else {
            continue;
        };
        // The library Java draws windows with; "headless" packages lack it.
        if [
            "lib/libawt_xawt.so",
            "lib/amd64/libawt_xawt.so",
            "jre/lib/amd64/libawt_xawt.so",
        ]
        .iter()
        .any(|library| home.join(library).exists())
        {
            return Ok(Java {
                home: home.to_path_buf(),
                program,
            });
        }
        headless = true;
    }
    Err(if headless {
        format!(
            "FreeJ2ME-Plus needs a Java that can open windows, and the one here is a \"headless\" one. {INSTALL}"
        )
    } else {
        format!("Java is not installed, and FreeJ2ME-Plus needs it. {INSTALL}")
    })
}

/// Whether the file at `path` is FreeJ2ME-Plus's desktop program, by its
/// manifest. The same download holds a RetroArch part that cannot start by
/// itself.
pub fn check_emulator(path: &Path) -> Result<(), String> {
    let wrong = |why: &str| {
        Err(format!(
            "{} {why} Choose the {PROGRAM} from the FreeJ2ME-Plus download.",
            path.display()
        ))
    };
    let Ok(file) = crate::safe_read::open_regular_file_nonblocking(path, false) else {
        return wrong("cannot be opened.");
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_EMULATOR_BYTES)
    {
        return wrong("is not FreeJ2ME-Plus.");
    }
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return wrong("is not FreeJ2ME-Plus.");
    };
    let mut manifest = String::new();
    let read = archive
        .by_name("META-INF/MANIFEST.MF")
        .ok()
        .and_then(|member| {
            member
                .take(MAX_SMALL_FILE)
                .read_to_string(&mut manifest)
                .ok()
        });
    let main = manifest
        .lines()
        .find_map(|line| line.strip_prefix("Main-Class:"))
        .map(str::trim);
    match (read, main) {
        (Some(_), Some("org.recompile.freej2me.FreeJ2ME")) => Ok(()),
        (Some(_), Some("org.recompile.freej2me.Libretro")) => {
            wrong("is the RetroArch part of FreeJ2ME-Plus, which does not start by itself.")
        }
        _ => wrong("is not FreeJ2ME-Plus."),
    }
}

/// The screen size the player last chose for this game, kept by FreeJ2ME-Plus
/// in `config/<game>/game.conf`.
fn kept_screen(data: &Path) -> Option<(u32, u32)> {
    let mut folders = std::fs::read_dir(data.join("config")).ok()?.flatten();
    let folder = folders.next()?;
    if folders.next().is_some() || !folder.file_type().ok()?.is_dir() {
        return None;
    }
    let text = read_small(&folder.path().join("game.conf"))?;
    let text = String::from_utf8_lossy(&text);
    let value = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|value| (64..=2048).contains(value))
    };
    Some((value("scrwidth")?, value("scrheight")?))
}

pub(super) fn prepare(
    root: &Path,
    installation: &Installation,
    game: &PhoneGame,
    screen_height: Option<u32>,
) -> Result<(Session, Run), String> {
    let session = Session::open(root, &game.info.name, &game.identity())?;
    write_file(&session.game().join("game.jar"), &game.jar, 0o400)?;
    let jad = session.game().join("game.jad");
    match &game.jad {
        Some(bytes) => write_file(&jad, bytes, 0o400)?,
        None => match std::fs::remove_file(&jad) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{} cannot be removed: {error}", jad.display()));
            }
            _ => {}
        },
    }
    let (width, height) = kept_screen(&session.data()).unwrap_or(SCREEN);
    let Java { program, home } = &installation.java;
    let mut read_only = vec![
        (
            installation.emulator.clone(),
            PathBuf::from("/app/freej2me.jar"),
        ),
        (session.game(), PathBuf::from("/game")),
    ];
    // Distributions keep a runtime's own settings in /etc/java-*.
    if let Ok(entries) = std::fs::read_dir("/etc") {
        read_only.extend(
            entries
                .flatten()
                .filter(|entry| {
                    entry.file_name().to_string_lossy().starts_with("java") && entry.path().is_dir()
                })
                .map(|entry| (entry.path(), entry.path())),
        );
    }
    if !home.starts_with("/usr") {
        read_only.push((home.clone(), home.clone()));
    }
    let run = Run {
        read_only,
        environment: Vec::new(),
        program: program.clone(),
        arguments: [
            "-Dfile.encoding=ISO_8859_1".to_string(),
            "-Duser.home=/tmp/home".into(),
            "-jar".into(),
            "/app/freej2me.jar".into(),
            "file:///game/game.jar".into(),
            "0".into(),
            width.to_string(),
            height.to_string(),
            window_scale(screen_height, height).to_string(),
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
    };
    Ok((session, run))
}
