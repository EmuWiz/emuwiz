//! Museum "Explore": starts a verified discovery in a disposable RetroArch
//! session (see `archivefs_core::research_launch`). The work (finding the
//! tested core, hashing the game, building the session, starting RetroArch)
//! runs on a worker thread; the screen only shows its progress.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::arcade_mame_routing::{ArcadeReadiness, probe_arcade_set};
use archivefs_core::patch_manager::{
    EXPLORE_MAME, KnownDiscovery, KnownLaunch, session_state_name,
};
use archivefs_core::research_launch::{
    Prepared, Refusal, ResearchCheat, ResearchRequest, Runner, prepare,
};
use archivefs_core::research_launch_mame::{self, MameExplore};
use eframe::egui;
use sha2::{Digest as _, Sha256};

/// What the worker tells the screen.
pub(super) enum Update {
    /// The disposable session is running; these are the steps for the person.
    Running {
        instructions: Vec<String>,
        /// The process this session started (the person closes RetroArch
        /// themselves; the number lets a test stop exactly this one).
        #[allow(dead_code)] // read only by the hand-run demonstration test
        pid: u32,
    },
    /// It could not start, and what the person can do about it.
    Failed(String),
    /// RetroArch was closed and the disposable session folder was removed.
    Ended,
}

/// The state shown on the entry being explored.
#[derive(Default)]
pub(super) enum Explore {
    #[default]
    Idle,
    Preparing {
        entry: String,
        /// Started with the core installed here, not the tested build.
        other_build: bool,
        updates: Receiver<Update>,
    },
    Running {
        entry: String,
        other_build: bool,
        instructions: Vec<String>,
        updates: Receiver<Update>,
    },
    Failed {
        entry: String,
        message: String,
    },
}

impl Explore {
    pub(super) fn entry(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Preparing { entry, .. }
            | Self::Running { entry, .. }
            | Self::Failed { entry, .. } => Some(entry),
        }
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self, Self::Preparing { .. } | Self::Running { .. })
    }

    /// Takes in what the worker has said so far.
    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let (Self::Preparing { updates, .. } | Self::Running { updates, .. }) = &*self else {
            return;
        };
        let mut latest = None;
        while let Ok(update) = updates.try_recv() {
            latest = Some(update);
        }
        let entry = self.entry().map(str::to_string).unwrap_or_default();
        let other_build = matches!(
            &*self,
            Self::Preparing {
                other_build: true,
                ..
            } | Self::Running {
                other_build: true,
                ..
            }
        );
        match latest {
            Some(Update::Running { instructions, .. }) => {
                // It opened on this computer: said beside the research verdict.
                if matches!(self, Self::Preparing { .. }) {
                    super::museum_starts::note_build(&entry, None, other_build);
                }
                let (Self::Preparing { updates, .. } | Self::Running { updates, .. }) =
                    std::mem::take(self)
                else {
                    return;
                };
                *self = Self::Running {
                    entry,
                    other_build,
                    instructions,
                    updates,
                };
            }
            Some(Update::Failed(message)) => {
                super::museum_starts::note_build(&entry, Some(&message), other_build);
                *self = Self::Failed { entry, message }
            }
            Some(Update::Ended) => *self = Self::Idle,
            None => ctx.request_repaint_after(std::time::Duration::from_millis(250)),
        }
    }

    /// Starts exploring `entry` with the person's own game file.
    /// `list_folder` is where the loaded list lives: a saved starting point
    /// is looked for beside it.
    pub(super) fn start(
        &mut self,
        ctx: &egui::Context,
        entry: &KnownDiscovery,
        rom: PathBuf,
        list_folder: Option<PathBuf>,
    ) {
        if self.busy() {
            return;
        }
        // Every Explore button ends here, so no page can start it by mistake.
        if let Some(reason) = entry.restoration_blocked() {
            *self = Self::Failed {
                entry: entry.id.clone(),
                message: reason.to_string(),
            };
            return;
        }
        let (sender, updates) = channel();
        let (entry_copy, repaint) = (entry.clone(), ctx.clone());
        let other_build = take_other_build_once(&entry.id);
        std::thread::spawn(move || {
            run(
                &entry_copy,
                &rom,
                list_folder.as_deref(),
                other_build,
                |update| {
                    let _ = sender.send(update);
                    repaint.request_repaint();
                },
            );
        });
        *self = Self::Preparing {
            entry: entry.id.clone(),
            other_build,
            updates,
        };
    }
}

/// Where each RetroArch keeps its cores: the Flatpak's own folder, and the
/// folders a system installation uses.
fn core_folders(home: Option<&Path>) -> [Vec<PathBuf>; 2] {
    let mut system = vec![
        PathBuf::from("/usr/lib/x86_64-linux-gnu/libretro"),
        PathBuf::from("/usr/lib64/libretro"),
        PathBuf::from("/usr/lib/libretro"),
        PathBuf::from("/usr/local/lib/libretro"),
    ];
    let mut flatpak = Vec::new();
    if let Some(home) = home {
        system.push(home.join(".config/retroarch/cores"));
        system.push(home.join(".local/share/libretro/cores"));
        flatpak.push(home.join(".var/app/org.libretro.RetroArch/config/retroarch/cores"));
    }
    [flatpak, system]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_of(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(256 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
    Some(hex(&Sha256::digest(&bytes)))
}

/// Which RetroArch is meant: the Flatpak, or the one installed on the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Flatpak,
    System,
}

impl Side {
    fn index(self) -> usize {
        match self {
            Self::Flatpak => 0,
            Self::System => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Flatpak => "RetroArch (Flatpak)",
            Self::System => "RetroArch (installed on your system)",
        }
    }
}

/// What Explore will run, decided before anything starts.
#[derive(Debug)]
pub(super) struct Found {
    core: PathBuf,
    runner: Runner,
    side: Side,
    /// The very build of the core this was tested with.
    exact: bool,
}

/// The RetroArch the player chose in the installation picker, read the way
/// Play reads it. `None` when nothing was chosen.
fn saved_side(home: Option<&Path>) -> Result<Option<Side>, String> {
    use archivefs_core::emulator_environment::retroarch::installation_selection::{
        EXECUTABLE_OVERRIDE_FILE, FLATPAK_SELECTION_FILE, load_installation_selection_at,
        selected_flatpak_scope,
    };
    let file = |name| archivefs_core::app_dirs::config_path(name).map_err(|e| e.to_string());
    let user = home.map_or_else(PathBuf::new, |h| h.join(".local/share/flatpak"));
    let system = PathBuf::from("/var/lib/flatpak");
    let chosen = load_installation_selection_at(
        &file(EXECUTABLE_OVERRIDE_FILE)?,
        &file(FLATPAK_SELECTION_FILE)?,
        &user,
        &system,
    )
    .map_err(|error| {
        format!(
            "Your saved RetroArch choice cannot be read ({error}), so nothing is started in its \
             place. Choose a RetroArch again under Emulators."
        )
    })?;
    Ok(chosen.map(|path| {
        if selected_flatpak_scope(&path, &user, &system).is_some() {
            Side::Flatpak
        } else {
            Side::System
        }
    }))
}

/// One plain sentence: which RetroArch and which core Explore uses.
fn plan_text(core: &str, found: &Found) -> String {
    format!(
        "Explore uses {} with the {core} core{}.",
        found.side.label(),
        if found.exact {
            " this was tested with"
        } else {
            " installed here, not the build this was tested with"
        }
    )
}

type Plans = std::sync::Mutex<Option<std::collections::HashMap<String, Option<String>>>>;
static PLANS: Plans = std::sync::Mutex::new(None);

/// The one explicit way to explore with a core that is installed here but is
/// not the build the exhibit was tested with. Never automatic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OtherBuild {
    /// Which RetroArch and core it would use.
    pub(super) line: String,
    /// The saved starting point is skipped, so the game starts from the
    /// beginning and the steps say how.
    pub(super) from_the_beginning: bool,
}

type Offers = std::sync::Mutex<Option<std::collections::HashMap<String, Option<OtherBuild>>>>;
static OFFERS: Offers = std::sync::Mutex::new(None);

/// The other-build choice for `entry`, once its plan is known.
pub(super) fn other_build_offer(entry: &KnownDiscovery) -> Option<OtherBuild> {
    OFFERS
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .as_ref()
        .and_then(|offers| offers.get(&entry.id).cloned().flatten())
}

/// Entries whose person pressed the other-build button: used by the very next
/// start of that entry, then forgotten.
static ONCE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub(super) fn allow_other_build_once(entry: &str) {
    let mut held = ONCE.lock().unwrap_or_else(|held| held.into_inner());
    if !held.iter().any(|id| id == entry) {
        held.push(entry.to_string());
    }
}

fn take_other_build_once(entry: &str) -> bool {
    let mut held = ONCE.lock().unwrap_or_else(|held| held.into_inner());
    let before = held.len();
    held.retain(|id| id != entry);
    held.len() != before
}

/// What the exhibit's page says before a start about which RetroArch and
/// core Explore will use, or why it cannot start. Worked out once per
/// exhibit on a thread of its own; `None` until it is known.
pub(super) fn plan_before_start(entry: &KnownDiscovery) -> Option<String> {
    let launch = entry.launch.as_ref()?;
    if launch.core == EXPLORE_MAME || ["pcsx2", "scummvm"].contains(&launch.core.as_str()) {
        return None;
    }
    {
        let mut held = PLANS.lock().unwrap_or_else(|held| held.into_inner());
        let plans = held.get_or_insert_with(Default::default);
        if let Some(known) = plans.get(&entry.id) {
            return known.clone();
        }
        plans.insert(entry.id.clone(), None);
    }
    let (id, core, sha) = (
        entry.id.clone(),
        launch.core.clone(),
        launch.core_sha256.clone(),
    );
    let has_state = !launch.state_sha256.trim().is_empty();
    let _ = std::thread::Builder::new()
        .name("museum-plan".into())
        .spawn(move || {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let text = match saved_side(home.as_deref()).and_then(|chosen| {
                choose(
                    &core,
                    &sha,
                    core_folders(home.as_deref()),
                    runners(home.as_deref()),
                    chosen,
                    false,
                )
            }) {
                Ok(found) => plan_text(&core, &found),
                Err(why) => format!("Explore cannot start yet. {why}"),
            };
            // The one other way, offered only when the tested build is not
            // there but another build of the same core is.
            let offer = if text.starts_with("Explore cannot start yet. ") {
                saved_side(home.as_deref())
                    .and_then(|chosen| {
                        choose(
                            &core,
                            &sha,
                            core_folders(home.as_deref()),
                            runners(home.as_deref()),
                            chosen,
                            true,
                        )
                    })
                    .ok()
                    .map(|found| OtherBuild {
                        line: plan_text(&core, &found),
                        from_the_beginning: has_state,
                    })
            } else {
                None
            };
            OFFERS
                .lock()
                .unwrap_or_else(|held| held.into_inner())
                .get_or_insert_with(Default::default)
                .insert(id.clone(), offer);
            let mut held = PLANS.lock().unwrap_or_else(|held| held.into_inner());
            held.get_or_insert_with(Default::default)
                .insert(id, Some(text));
        });
    None
}

/// The core to explore with and the RetroArch it belongs to. A core is only
/// ever run by the RetroArch whose folder it is in, and only the very build it
/// was tested with is used: another RetroArch or another build of the core
/// would show something other than what was tested, so nothing is swapped in.
/// A RetroArch the player chose is the only one looked at. With none chosen,
/// the tested build is used when one installation has it (the Flatpak first
/// when both do); `Found` says which, so the person is told before the start.
fn choose(
    name: &str,
    want: &str,
    folders: [Vec<PathBuf>; 2],
    runners: [Option<Runner>; 2],
    chosen: Option<Side>,
    allow_other: bool,
) -> Result<Found, String> {
    let sides = [Side::Flatpak, Side::System];
    if let Some(side) = chosen
        && runners[side.index()].is_none()
    {
        return Err(format!(
            "You chose {}, but it cannot be found, so nothing is started in its place. \
             Fix: install it again, or choose another RetroArch under Emulators.",
            side.label()
        ));
    }
    if runners.iter().all(Option::is_none) {
        return Err(
            "RetroArch was not found. Install RetroArch (the Flatpak or your system's own), then \
             try again."
                .into(),
        );
    }
    let want = want.to_ascii_lowercase();
    let mut exact: Option<Found> = None;
    let mut other: Option<Found> = None;
    for side in sides {
        let at = side.index();
        if chosen.is_some_and(|c| c != side) {
            continue;
        }
        let Some(runner) = runners[at].as_ref() else {
            continue;
        };
        for path in folders[at].iter().map(|f| f.join(format!("{name}.so"))) {
            let Some(found) = sha256_of(&path) else {
                continue;
            };
            if found == want {
                exact.get_or_insert(Found {
                    core: path,
                    runner: runner.clone(),
                    side,
                    exact: true,
                });
            } else {
                other.get_or_insert(Found {
                    core: path,
                    runner: runner.clone(),
                    side,
                    exact: false,
                });
            }
        }
    }
    if let Some(found) = exact {
        return Ok(found);
    }
    // Only when the person pressed the explicit button, once.
    if allow_other && let Some(found) = other {
        return Ok(found);
    }
    let in_which = |side: Side| side.label();
    Err(match other.map(|found| found.side) {
        Some(side) => format!(
            "{} has a {name} core, but not the build this was tested with, and that build is \
             not installed on this computer. Explore never swaps in another build by itself. \
             You can still play the game itself with Play.",
            in_which(side),
        ),
        None => format!(
            "No {name} core is installed{}. Install it in RetroArch, then try again.",
            chosen.map_or(String::new(), |side| format!(" in {}", side.label()))
        ),
    })
}

/// Where RetroArch keeps core info files.
fn info_folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut folders = vec![
        PathBuf::from("/usr/share/libretro/info"),
        PathBuf::from("/usr/local/share/libretro/info"),
    ];
    if let Some(home) = home {
        folders.push(home.join(".config/retroarch/info"));
    }
    folders
}

/// Whether the core has an info file beside it or in one of `folders`.
fn core_info_found(core: &Path, folders: &[PathBuf]) -> bool {
    let Some(stem) = core.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let info = format!("{stem}.info");
    core.parent()
        .into_iter()
        .map(Path::to_path_buf)
        .chain(folders.iter().cloned())
        .any(|folder| folder.join(&info).is_file())
}

/// A real program (ELF), not a script: a wrapper script would start
/// RetroArch outside the session's sandbox and settings.
fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

/// The player's own BIOS with the wanted SHA-1 and the installed PCSX2
/// Flatpak, which must be exactly the build the recipe was verified on. Their
/// settings are only read, to learn where the BIOS folder is.
fn find_pcsx2(
    launch: &archivefs_core::patch_manager::KnownLaunch,
    home: Option<&Path>,
) -> Result<(PathBuf, Runner), String> {
    let home = home.ok_or("Your home folder is not known.")?;
    let program = PathBuf::from("/usr/bin/flatpak");
    let commit = std::process::Command::new(&program)
        .args(["info", "--show-commit", "net.pcsx2.PCSX2"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .ok_or("Install the Flatpak net.pcsx2.PCSX2, then try again.")?;
    if commit != launch.core_sha256 {
        return Err(format!(
            "Your PCSX2 is a different build from the one this starting point was made with \
             ({}), so Explore will not use it. The steps still work in your own PCSX2.",
            launch.core_version
        ));
    }
    let data = home.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let ini = std::fs::read_to_string(data.join("inis/PCSX2.ini")).unwrap_or_default();
    let folder = ini
        .lines()
        .find_map(|l| l.strip_prefix("Bios = "))
        .map_or_else(|| PathBuf::from("bios"), PathBuf::from);
    // The configured folder may be a sandbox-only path (a document portal
    // grant), so the usual places are searched too. Only the hash decides.
    let folders = [
        data.join(folder),
        data.join("bios"),
        home.join(".config/PCSX2/bios"),
    ];
    let want = launch
        .core_options
        .get("bios-sha1")
        .cloned()
        .unwrap_or_default();
    let bios = folders
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == 4 * 1024 * 1024))
        .find(|p| {
            std::fs::read(p).is_ok_and(|bytes| {
                let found: String = sha1::Sha1::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                found.eq_ignore_ascii_case(&want)
            })
        })
        .ok_or("The BIOS this starting point was made with is not in your PCSX2 BIOS folders.")?;
    let user_dir = home.join(".local/share/flatpak");
    Ok((bios, Runner::Flatpak { program, user_dir }))
}

/// The ScummVM that Play uses. The launcher checks its version and that it
/// recognises the game.
fn find_scummvm() -> Result<(PathBuf, Runner), String> {
    let program = archivefs_core::scummvm_detection::resolve_scummvm_executable()
        .ok_or("ScummVM was not found. Install it (version 2.8.0 or newer), then try again.")?;
    Ok((program.clone(), Runner::Native { program }))
}

/// What to say on the exhibit before a start about controllers. Only for an
/// exhibit that RetroArch from Flatpak may run, on a computer whose Flatpak
/// has been asked (once, on a thread of its own) and cannot pass a controller
/// in. `None` while that is still being asked, and for everything else.
pub(super) fn controller_note_before_start(entry: &KnownDiscovery) -> Option<&'static str> {
    let launch = entry.launch.as_ref()?;
    if launch.core == EXPLORE_MAME || ["pcsx2", "scummvm"].contains(&launch.core.as_str()) {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    runners(home.as_deref())[0].as_ref()?;
    (archivefs_core::research_launch::flatpak_controller_support() == Some(false)).then_some(
        "When RetroArch comes from Flatpak, a controller cannot be used in this protected \
         session on this computer (its Flatpak is too old to pass one in safely). The \
         keyboard works.",
    )
}

/// The installed RetroArch programs: the Flatpak, and the system's own.
fn runners(home: Option<&Path>) -> [Option<Runner>; 2] {
    let flatpak = Path::new("/usr/bin/flatpak");
    let installed = |dir: &Path| dir.join("app/org.libretro.RetroArch").is_dir();
    let flatpak = home
        .map(|h| h.join(".local/share/flatpak"))
        .filter(|user| {
            flatpak.is_file() && (installed(user) || installed(Path::new("/var/lib/flatpak")))
        })
        .map(|user_dir| Runner::Flatpak {
            program: flatpak.to_path_buf(),
            user_dir,
        });
    let mut system = vec![
        PathBuf::from("/usr/games/retroarch"),
        PathBuf::from("/usr/bin/retroarch"),
        PathBuf::from("/usr/local/bin/retroarch"),
    ];
    if let Some(home) = home {
        system.insert(0, home.join(".local/bin/retroarch"));
    }
    let system = system
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .find(|p| is_elf(p))
        .map(|program| Runner::Native { program });
    [flatpak, system]
}

fn passthrough_env() -> Vec<(OsString, OsString)> {
    [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XAUTHORITY",
        "PATH",
        "LANG",
        "EMUWIZ_EXPLORE_NO_INPUT",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect()
}

/// The disc a discovery was made on, from a playlist that names every disc of
/// its game. The launcher checks that disc itself, like any other.
fn disc_in_playlist(playlist: &Path, game: &str) -> Result<PathBuf, String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(playlist)
        .and_then(|file| file.take(64 * 1024).read_to_string(&mut text))
        .map_err(|why| format!("Your game's playlist could not be read: {why}"))?;
    let discs: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let number = game
        .to_ascii_lowercase()
        .split_once("disc ")
        .and_then(|(_, rest)| {
            rest.split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(1_usize);
    let name = number
        .checked_sub(1)
        .and_then(|at| discs.get(at))
        .ok_or_else(|| format!("This needs disc {number}, and your playlist does not name it."))?;
    // Only a disc beside the playlist or below it.
    let plain = |part| matches!(part, std::path::Component::Normal(_));
    if !Path::new(name).components().all(plain) {
        return Err("Your game's playlist points outside its own folder.".into());
    }
    Ok(playlist.with_file_name(name))
}

const ARCHIVE_SUFFIXES: [&str; 3] = ["rar", "tar", "gz"];

/// The player's game as a plain file, ready to be checked.
pub(super) struct OpenedGame {
    path: PathBuf,
    /// The playlist it came from, when the game is on several discs.
    playlist: Option<PathBuf>,
    /// Keeps a game taken out of an archive available.
    _staged: Option<archivefs_core::zip_cartridge_stage::StagedCartridge>,
}

impl OpenedGame {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// The file the emulator is given when the game is played.
    pub(super) fn played_as(&self) -> &Path {
        self.playlist.as_deref().unwrap_or(&self.path)
    }
}

/// Opens the player's copy: the right disc of a playlist, or the one game in a
/// ZIP (taken out into a private temporary folder) or 7z (read through a
/// read-only mount). Goes away when the result is dropped; the copy itself is
/// only read.
pub(super) fn open_game(entry: &KnownDiscovery, file: &Path) -> Result<OpenedGame, String> {
    let extension = |path: &Path| {
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default()
    };
    let playlist = (extension(file) == "m3u").then(|| file.to_path_buf());
    let path = match &playlist {
        Some(playlist) => disc_in_playlist(playlist, &entry.game)?,
        None => file.to_path_buf(),
    };
    let kind = extension(&path);
    if kind == "zip" || kind == "7z" {
        let staged = archivefs_core::research_launch::stage_zipped_game(&entry.system, &path)?;
        return Ok(OpenedGame {
            path: staged.path().to_path_buf(),
            playlist,
            _staged: Some(staged),
        });
    }
    if ARCHIVE_SUFFIXES.contains(&kind.as_str()) {
        return Err(format!(
            "EmuWiz needs the plain game file, and this copy is inside a .{kind} archive. \
             Extract the game next to it (or use the unpacked copy), then try again."
        ));
    }
    Ok(OpenedGame {
        path,
        playlist,
        _staged: None,
    })
}

pub(super) fn run(
    entry: &KnownDiscovery,
    rom: &Path,
    list_folder: Option<&Path>,
    other_build: bool,
    say: impl Fn(Update),
) {
    let fail = |text: String| say(Update::Failed(text));
    let Some(launch) = entry.launch.as_ref() else {
        return fail(
            "This discovery has no launch recipe yet. Read its steps and try it yourself.".into(),
        );
    };
    let arcade = launch.core == EXPLORE_MAME;
    // MAME reads its own archives; every other emulator needs the plain file.
    let opened = if arcade {
        None
    } else {
        match open_game(entry, rom) {
            Ok(opened) => Some(opened),
            Err(why) => return fail(why),
        }
    };
    let rom = opened.as_ref().map_or(rom, OpenedGame::path);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Some(parent) = session_parent(home.as_deref(), &fail) else {
        return;
    };
    if arcade {
        return match prepare_mame(launch, rom, &parent) {
            Ok(prepared) => play(&parent, &prepared, &["-sound", "none"], say),
            Err(message) => fail(message),
        };
    }
    // For PlayStation 2 the "core" is the player's BIOS, and the exact
    // emulator build is checked instead of a core file.
    let mut plan_line: Option<String> = None;
    let found = if launch.core == "pcsx2" {
        find_pcsx2(launch, home.as_deref())
    } else if launch.core == "scummvm" {
        find_scummvm()
    } else {
        match saved_side(home.as_deref()).and_then(|chosen| {
            choose(
                &launch.core,
                &launch.core_sha256,
                core_folders(home.as_deref()),
                runners(home.as_deref()),
                chosen,
                other_build,
            )
        }) {
            Ok(found) => {
                plan_line = Some(plan_text(&launch.core, &found));
                Ok((found.core, found.runner))
            }
            Err(message) => Err(message),
        }
    };
    let (core, runner) = match found {
        Ok(found) => found,
        Err(message) => return fail(message),
    };
    let cheat = entry
        .native
        .as_ref()
        .filter(|n| n.format == "retroarch_cht" && !n.code.is_empty())
        .map(|n| ResearchCheat {
            description: &entry.title,
            code: &n.code,
        });
    // RetroArch only reads a core's cheat folder when it has the core's info
    // file; without it the game would start with no cheat and say nothing.
    if ["fceumm_libretro", "mesen_libretro"].contains(&launch.core.as_str())
        && cheat.is_some()
        && matches!(runner, Runner::Native { .. })
        && !core_info_found(&core, &info_folders(home.as_deref()))
    {
        return fail(
            "This cheat cannot be applied with your system's NES core: RetroArch does not \
             know that core, so it would ignore the cheat. Install the core in the RetroArch \
             Flatpak, then try again."
                .into(),
        );
    }
    let state = list_folder
        .filter(|_| {
            entry
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        .zip(session_state_name(&launch.state_sha256))
        .map(|(folder, name)| folder.join("evidence").join(&entry.id).join(name));
    let request = ResearchRequest {
        state: state.as_deref(),
        launch,
        cheat,
        rom,
        core: &core,
        runner,
        scratch_parent: &parent,
        real_home: home.as_deref(),
        passthrough_env: passthrough_env(),
    };
    let mut prepared = match prepare(&request) {
        Ok(prepared) => prepared,
        Err(refusal) => return fail(describe(&refusal)),
    };
    if let Some(line) = plan_line {
        prepared.instructions.insert(0, line);
    }
    // The session now holds its own copy. Removing this one before the emulator
    // starts means a killed EmuWiz cannot leave it behind.
    drop(opened);
    play(&parent, &prepared, &[], say);
}

/// Where session folders are made. Folders left by an EmuWiz that no longer
/// runs are removed first.
fn session_parent(home: Option<&Path>, fail: &impl Fn(String)) -> Option<PathBuf> {
    let made = archivefs_core::cheat_finder::finder::scratch_parent(None, || {
        research_cache(home).ok_or_else(|| "no cache folder".to_string())
    });
    match made {
        Ok(parent) => {
            retire_stale_sessions(&parent);
            Some(parent)
        }
        Err(why) => {
            fail(format!(
                "The disposable session folder could not be made: {why}"
            ));
            None
        }
    }
}

/// The player's own MAME, its verdict on their copy of the game, and the
/// session that opens the discovery.
fn prepare_mame(launch: &KnownLaunch, set: &Path, parent: &Path) -> Result<Prepared, String> {
    use crate::arcade_mame_probe::{Lookup, configured_extra_rompaths, lookup, with_blocking};
    let executable = ["/usr/games/mame", "/usr/bin/mame", "/usr/local/bin/mame"]
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .find(|p| is_elf(p))
        .ok_or("MAME was not found. Install MAME, then try again.")?;
    let version = mame_version(&executable, parent).ok_or("Your MAME did not say its version.")?;
    // MAME checks every file of the set itself: an incomplete or different
    // copy is explained here, not started.
    let cancel = std::sync::atomic::AtomicBool::new(false);
    // The library's cached check knows where a corrected copy was prepared.
    let extra_rompaths = match with_blocking(&cancel, || lookup(&executable, set)) {
        Some(Lookup::Done(probe)) => probe.extra_rompaths.clone(),
        Some(Lookup::Checking) => {
            return Err("MAME is still checking your copy. Try again in a moment.".into());
        }
        // An archive rather than a set folder.
        None => configured_extra_rompaths().0,
    };
    // Asked afresh, because a recipe needs the file-by-file answer.
    let probe = probe_arcade_set(
        &executable,
        &launch.machine,
        &set.with_file_name(&launch.machine),
        &extra_rompaths,
        std::time::Duration::from_secs(120),
        &cancel,
    );
    if probe.verdict.readiness == ArcadeReadiness::Blocked {
        return Err(probe
            .verdict
            .blockers
            .first()
            .cloned()
            .unwrap_or_else(|| "MAME says your copy of this game cannot be played.".to_string()));
    }
    if let Some(why) = research_launch_mame::not_exact(&probe.verify) {
        return Err(why);
    }
    research_launch_mame::prepare(&MameExplore {
        launch,
        executable: &executable,
        version: &version,
        set,
        extra_rompaths: &extra_rompaths,
        scratch_parent: parent,
        passthrough_env: passthrough_env(),
    })
    .map_err(|refusal| describe(&refusal))
}

/// `0.264` from what `mame -version` prints.
fn mame_version(executable: &Path, empty_home: &Path) -> Option<String> {
    let output = std::process::Command::new(executable)
        .arg("-version")
        .env("HOME", empty_home)
        .current_dir(empty_home)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let word = text.split_whitespace().next()?;
    word.starts_with("0.").then(|| word.to_string())
}

/// Starts the emulator of a prepared session.
fn start(prepared: &Prepared, more: &[&str]) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(&prepared.program);
    command
        .args(&prepared.args)
        .args(more)
        .env_clear()
        .envs(prepared.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&prepared.scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0);
    match std::fs::File::create(prepared.scratch.join("retroarch.log")) {
        Ok(file) => command.stderr(file),
        Err(_) => command.stderr(Stdio::null()),
    };
    // The game never outlives EmuWiz: the calling thread waits for it.
    // SAFETY: prctl is a single async-signal-safe system call.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    command.spawn()
}

/// Whether the emulator crashed by itself (not closed or stopped).
fn crashed(status: &std::io::Result<std::process::ExitStatus>) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status
        .as_ref()
        .is_ok_and(|s| matches!(s.signal(), Some(libc::SIGSEGV | libc::SIGABRT)))
}

/// Runs a prepared session until the person closes it, then removes it.
/// `silent` are the options that start the emulator without sound: some
/// builds crash at once on a computer with no sound device, so such a crash
/// is followed by one start without sound.
fn play(parent: &Path, prepared: &Prepared, silent: &[&str], say: impl Fn(Update)) {
    let fail = |text: String| say(Update::Failed(text));
    let mut instructions = prepared.instructions.clone();
    let begun = std::time::Instant::now();
    let mut more: &[&str] = &[];
    let status = loop {
        let mut child = match start(prepared, more) {
            Ok(child) => child,
            Err(error) => {
                remove_session(parent, &prepared.scratch);
                return fail(format!("The emulator could not be started: {error}"));
            }
        };
        say(Update::Running {
            instructions: instructions.clone(),
            pid: child.id(),
        });
        let status = child.wait();
        let at_once = begun.elapsed() < std::time::Duration::from_secs(10);
        if !silent.is_empty() && more.is_empty() && at_once && crashed(&status) {
            more = silent;
            instructions.push(
                "It stopped at the first start, so it is now running without sound. This \
                 happens on a computer with no sound device."
                    .into(),
            );
            continue;
        }
        break status;
    };
    let early = status.as_ref().is_ok_and(|s| !s.success());
    let tail = early
        .then(|| std::fs::read_to_string(prepared.scratch.join("retroarch.log")).ok())
        .flatten()
        .map(|text| {
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(6)..].join("\n")
        });
    let stopped = research_launch_mame::stopped_because(&prepared.scratch);
    remove_session(parent, &prepared.scratch);
    if let Some(why) = stopped {
        return fail(why);
    }
    match tail {
        Some(tail) if !tail.is_empty() => say(Update::Failed(format!(
            "The emulator stopped with an error. Its last messages:\n{tail}"
        ))),
        _ => say(Update::Ended),
    }
}

fn describe(refusal: &Refusal) -> String {
    refusal.explain()
}

/// Removes one finished session folder: only a folder this feature made
/// (named `research-…`, a real folder, directly inside `parent`).
fn remove_session(parent: &Path, scratch: &Path) {
    let named = scratch
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("research-"));
    let direct = scratch.parent() == Some(parent);
    let real = std::fs::symlink_metadata(scratch).is_ok_and(|m| m.is_dir());
    if named && direct && real {
        let _ = std::fs::remove_dir_all(scratch);
    }
}

/// Where disposable session folders are kept.
fn research_cache(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|h| h.join(".cache")))
        .map(|base| base.join("emuwiz").join("research"))
}

/// Run when EmuWiz opens: clears sessions a killed EmuWiz could not remove.
pub(super) fn retire_left_over_sessions() {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(parent) = research_cache(home.as_deref()) {
        std::thread::spawn(move || retire_stale_sessions(&parent));
    }
}

/// Removes session folders left by an EmuWiz that no longer runs.
fn retire_stale_sessions(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix("research-"))
            .and_then(|n| n.split('-').next())
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists() {
            remove_session(parent, &entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_at_the_first_start_is_followed_by_one_start_without_sound() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("research-1-1");
        std::fs::create_dir(&scratch).unwrap();
        // Crashes unless it is told to keep quiet.
        let prepared = Prepared {
            scratch: scratch.clone(),
            program: "/bin/sh".into(),
            args: ["-c", r#"[ "$1" = -sound ] || kill -SEGV $$"#, "sh"]
                .map(Into::into)
                .to_vec(),
            env: vec![],
            instructions: vec!["one".into()],
        };
        let heard = std::cell::RefCell::new(Vec::new());
        let hear = |update| {
            heard.borrow_mut().push(match update {
                Update::Running { instructions, .. } => format!("running {}", instructions.len()),
                Update::Failed(_) => "failed".into(),
                Update::Ended => "ended".into(),
            });
        };
        play(dir.path(), &prepared, &["-sound", "none"], hear);
        assert_eq!(*heard.borrow(), ["running 1", "running 2", "ended"]);
        assert!(!scratch.exists());
        // Without a quiet option, a crash is reported once.
        std::fs::create_dir(&scratch).unwrap();
        heard.borrow_mut().clear();
        play(dir.path(), &prepared, &[], hear);
        assert_eq!(heard.borrow()[0], "running 1");
        assert_eq!(heard.borrow().len(), 2);
        assert!(!scratch.exists());
    }

    #[test]
    fn uncredited_community_work_is_refused_whichever_button_asked() {
        let entry: KnownDiscovery = serde_json::from_str(
            r#"{"id":"c","system":"s","game":"g","restoration":{"origin":"community"}}"#,
        )
        .unwrap();
        let mut explore = Explore::default();
        let rom = PathBuf::from("/nonexistent/game.sfc");
        explore.start(&egui::Context::default(), &entry, rom, None);
        assert!(matches!(&explore, Explore::Failed { entry, .. } if entry == "c"));
    }

    #[test]
    fn explore_never_swaps_in_another_retroarch_or_another_build_of_the_core() {
        let home = tempfile::tempdir().unwrap();
        let folders = || {
            [
                vec![home.path().join("flatpak")],
                vec![home.path().join("system")],
            ]
        };
        let put = |at: &str, bytes: &[u8]| {
            let path = home.path().join(at);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        };
        let flatpak = || {
            Some(Runner::Flatpak {
                program: "/usr/bin/flatpak".into(),
                user_dir: "/u".into(),
            })
        };
        let system = || {
            Some(Runner::Native {
                program: "/usr/bin/retroarch".into(),
            })
        };
        let want = hex(&Sha256::digest(b"tested"));
        let pick_with = |runners, chosen, allow_other| {
            choose("x_libretro", &want, folders(), runners, chosen, allow_other).map(|found| {
                (
                    found.core.starts_with(home.path().join("flatpak")),
                    matches!(found.runner, Runner::Flatpak { .. }),
                    found.exact,
                )
            })
        };
        let pick = |runners, chosen| pick_with(runners, chosen, false);
        let none = pick([flatpak(), system()], None).unwrap_err();
        assert!(none.contains("Install it in RetroArch"), "{none}");
        // Another build of the core only on the system: not used, and the
        // reason names the choices. (Before: it was run, silently.)
        put("system/x_libretro.so", b"newer");
        let refused = pick([flatpak(), system()], None).unwrap_err();
        assert!(
            refused.contains("not the build this was tested with"),
            "{refused}"
        );
        // No "Fix": there is no known way to get that exact build; Play still works.
        assert!(
            !refused.contains("Fix:") && refused.contains("Play"),
            "{refused}"
        );
        // Only the explicit once-only choice runs the other build, and it says
        // so: not the tested build.
        assert_eq!(
            pick_with([flatpak(), system()], None, true),
            Ok((false, false, false))
        );
        // A core of the system folder never runs in the Flatpak, and the
        // other way round, even when only one program is installed.
        put("flatpak/x_libretro.so", b"tested");
        assert_eq!(pick([flatpak(), None], None), Ok((true, true, true)));
        assert!(
            pick([None, system()], None)
                .unwrap_err()
                .contains("not the build")
        );
        // The tested build is used from whichever installation has it.
        put("system/x_libretro.so", b"tested");
        assert_eq!(pick([flatpak(), system()], None), Ok((true, true, true)));
        // A chosen RetroArch is the only one looked at.
        assert_eq!(
            pick([flatpak(), system()], Some(Side::System)),
            Ok((false, false, true))
        );
        let gone = pick([flatpak(), None], Some(Side::System)).unwrap_err();
        assert!(gone.contains("nothing is started in its place"), "{gone}");
        assert!(pick([None, None], None).unwrap_err().contains("not found"));
    }

    #[test]
    fn a_wrapper_script_is_never_taken_for_retroarch() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("retroarch");
        std::fs::write(
            &script,
            "#!/usr/bin/env bash\nexec flatpak run org.libretro.RetroArch \"$@\"\n",
        )
        .unwrap();
        assert!(!is_elf(&script));
        assert!(is_elf(Path::new("/bin/sh")) || is_elf(Path::new("/usr/bin/env")));
    }

    #[test]
    fn only_a_session_folder_this_feature_made_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let mine = parent.join("research-1-2");
        let other = parent.join("something-else");
        std::fs::create_dir_all(mine.join("home")).unwrap();
        std::fs::create_dir(&other).unwrap();
        remove_session(parent, &other);
        assert!(other.exists(), "not one of ours");
        let link = parent.join("research-9-9");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        remove_session(parent, &link);
        assert!(other.exists() && link.exists(), "a link is never followed");
        remove_session(parent, &mine);
        assert!(!mine.exists());
        // A session of a process that no longer exists is retired; ours is not.
        let stale = parent.join("research-4194999-1");
        let live = parent.join(format!("research-{}-1", std::process::id()));
        std::fs::create_dir(&stale).unwrap();
        std::fs::create_dir(&live).unwrap();
        retire_stale_sessions(parent);
        assert!(!stale.exists() && live.exists());
    }

    #[test]
    fn a_playlist_gives_the_disc_the_discovery_was_made_on() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("Zed (USA).m3u");
        std::fs::write(
            &list,
            "#EXTM3U\nZed (Disc 1).chd\r\n\ndiscs/Zed (Disc 2).chd\n",
        )
        .unwrap();
        let disc = |game: &str| disc_in_playlist(&list, game);
        assert_eq!(disc("Zed (USA)"), Ok(dir.path().join("Zed (Disc 1).chd")));
        let second = dir.path().join("discs/Zed (Disc 2).chd");
        assert_eq!(disc("Zed (USA) (Disc 2)"), Ok(second.clone()));
        assert_eq!(disc("Zed (NA - Disc 2)"), Ok(second));
        assert!(disc("Zed (USA) (Disc 3)").unwrap_err().contains("disc 3"));
        std::fs::write(&list, "../elsewhere.chd\n").unwrap();
        assert!(disc("Zed").unwrap_err().contains("outside"));
        std::fs::write(&list, "/elsewhere.chd\n").unwrap();
        assert!(disc("Zed").unwrap_err().contains("outside"));
    }

    #[test]
    fn a_core_with_no_info_file_is_found_out() {
        let dir = tempfile::tempdir().unwrap();
        let cores = dir.path().join("cores");
        let info = dir.path().join("info");
        std::fs::create_dir_all(&cores).unwrap();
        std::fs::create_dir_all(&info).unwrap();
        let core = cores.join("fceumm_libretro.so");
        std::fs::write(&core, b"x").unwrap();
        let folders = [info.clone()];
        assert!(!core_info_found(&core, &folders));
        std::fs::write(info.join("fceumm_libretro.info"), b"x").unwrap();
        assert!(core_info_found(&core, &folders));
        std::fs::remove_file(info.join("fceumm_libretro.info")).unwrap();
        std::fs::write(cores.join("fceumm_libretro.info"), b"x").unwrap();
        assert!(core_info_found(&core, &[]));
    }

    #[test]
    fn an_archived_game_is_explained_not_started() {
        let entry: KnownDiscovery = serde_json::from_str(
            r#"{"id":"x","system":"s","game":"g","launch":{"core":"parallel_n64_libretro"}}"#,
        )
        .unwrap();
        let (sender, receiver) = channel();
        run(&entry, Path::new("/games/pm.rar"), None, false, |u| {
            let _ = sender.send(u);
        });
        match receiver.try_recv() {
            Ok(Update::Failed(text)) => assert!(text.contains("inside a .rar archive"), "{text}"),
            _ => panic!("expected an explanation"),
        }
    }

    /// A hand-run demonstration, never part of a normal test run: starts the
    /// first entry of `EXPLORE_DEMO_LIST` whose title contains
    /// `EXPLORE_DEMO_TITLE` with `EXPLORE_DEMO_ROM`, on the display in
    /// `DISPLAY` (a private one), waits `EXPLORE_DEMO_SECONDS`, saves a
    /// screenshot to `EXPLORE_DEMO_SHOT` (xwd), then stops exactly the
    /// process it started.
    #[test]
    #[ignore]
    fn demo_a_real_explore_session() {
        let (Some(list), Some(title), Some(rom), Some(shot)) = (
            std::env::var_os("EXPLORE_DEMO_LIST"),
            std::env::var("EXPLORE_DEMO_TITLE").ok(),
            std::env::var_os("EXPLORE_DEMO_ROM"),
            std::env::var_os("EXPLORE_DEMO_SHOT"),
        ) else {
            return;
        };
        let seconds: u64 = std::env::var("EXPLORE_DEMO_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(40);
        // Tests run under a private HOME; a demonstration may name the one
        // holding the files a player would have.
        for (name, key) in [
            ("EXPLORE_DEMO_HOME", "HOME"),
            ("EXPLORE_DEMO_RUNTIME", "XDG_RUNTIME_DIR"),
        ] {
            if let Some(value) = std::env::var_os(name) {
                // SAFETY: this ignored test is run alone, before any thread starts.
                unsafe { std::env::set_var(key, value) };
            }
        }
        let folder = Path::new(&list).parent().map(Path::to_path_buf);
        let list = archivefs_core::patch_manager::load_known_discoveries(Path::new(&list)).unwrap();
        let entry = list
            .search(&title, 50)
            .into_iter()
            .find(|e| e.title.contains(&title) && e.launch.is_some())
            .cloned()
            .expect("an entry with a launch recipe");
        let (sender, receiver) = channel();
        let rom = PathBuf::from(rom);
        let worker = std::thread::spawn(move || {
            run(&entry, &rom, folder.as_deref(), false, |u| {
                let _ = sender.send(u);
            })
        });
        let pid = match receiver.recv().expect("the session reported nothing") {
            Update::Running {
                instructions,
                pid: p,
            } => {
                println!("RUNNING pid {p}");
                for line in &instructions {
                    println!("  - {line}");
                }
                p
            }
            Update::Failed(text) => panic!("did not start: {text}"),
            Update::Ended => panic!("ended at once"),
        };
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        let status = std::process::Command::new("xwd")
            .args(["-root", "-silent", "-out"])
            .arg(&shot)
            .status();
        println!("screenshot: {status:?}");
        // SAFETY: this number is the child this test's own session started.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        let _ = worker.join();
        for update in receiver.try_iter() {
            if let Update::Failed(text) = update {
                println!("closed with: {text}");
            }
        }
    }
}
