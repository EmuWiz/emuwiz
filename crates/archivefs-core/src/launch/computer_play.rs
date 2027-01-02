//! How a computer game played from a private copy takes its keys and shows its
//! picture in RetroArch, for that game only.
//!
//! Computers are typed on, but RetroArch takes many keys for itself: some are
//! its own commands (pause, reset, quit), others the joystick's. Its Game Focus
//! gives every key to the game, and then no key is the joystick any more. So it
//! is turned on only for a game known to need it, or when the player says so.
//!
//! Every other game is played with a joystick. A C64 joystick has eight
//! directions and no analogue, so a controller's left stick is made to work
//! like its D-pad, which keeps working too, and the joystick port can be
//! chosen for the game.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::copy_settings::{Settings, copy_folder, read, value};
use super::game_working_copy::{create_whole, replace};

/// Beside the private copies, not in them: a backup of a game must not bring
/// back an old choice, or lose the record of what was made in RetroArch.
const STORE: &str = "computer-play";

/// Said wherever a game's disks can be changed.
pub const CHANGING_DISKS: &str = "Change disks only when the game asks for one. While it is still \
    saving or writing, a change can spoil the save, and the rest of it can go onto the next disk. \
    EmuWiz cannot see when a game has finished writing, and waiting a while does not prove it \
    has: wait for the game's own message. Your originals are never written to, but the private \
    disks are, so back them up on the game's Saves page first if a save matters.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Controls {
    /// Every key goes to the game.
    Keyboard,
    /// A controller, or the keys that stand for one: its D-pad and its left
    /// stick both move the joystick.
    Joystick,
}

/// The C64's two joystick ports. VICE starts with port 2, which most games use.
pub const PORTS: [u8; 2] = [1, 2];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub controls: Option<Controls>,
    /// A C128's 80-column screen instead of its 40-column one.
    pub columns_80: Option<bool>,
    /// The joystick port the controller is plugged into: 1 or 2.
    pub port: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// Where the game was when something was last kept.
    game: PathBuf,
    choice: Choice,
    /// Every file made for this game in RetroArch's folders, written here
    /// before the file is there.
    made: Vec<Made>,
    /// The screen last set, from before `options` was kept: by the private
    /// copy's folder, or by the options file it was set in.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    screens: BTreeMap<String, bool>,
    /// The core options last set, by name, keyed by the options file they
    /// were set in (one per RetroArch profile); kept before by the private
    /// copy's folder alone. What is changed in RetroArch afterwards is not
    /// set back.
    options: BTreeMap<String, BTreeMap<String, String>>,
    /// The game's own RetroArch options file, found at the last launch:
    /// RetroArch then reads no other, so nothing chosen here applies. Only
    /// ever read.
    #[serde(skip_serializing_if = "Option::is_none")]
    game_options: Option<PathBuf>,
}

impl Kept {
    /// A record from before `options` keeps its screens there.
    fn settled(mut self) -> Self {
        for (copy, columns_80) in std::mem::take(&mut self.screens) {
            let set = self.options.entry(copy).or_default();
            set.entry(SCREEN.to_string())
                .or_insert_with(|| screen_name(columns_80).to_string());
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Made {
    path: PathBuf,
    /// Of what was written; RetroArch rewrites a screen's file.
    sha256: String,
    /// Seconds since 1970.
    at: u64,
}

/// What became of a file made in RetroArch's folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    AsMade,
    Changed,
    Gone,
}

/// A game played to the end of a save and back with exactly these settings.
struct Verified {
    name: &'static str,
    /// SHA-256 of each original disk.
    disks: &'static [&'static str],
    choice: Choice,
    /// When this game's disks may be changed.
    changing_disks: &'static str,
}

const VERIFIED: &[Verified] = &[Verified {
    name: "Trinity (C128)",
    disks: &[
        "e28ce1ea42bcb364bf17cf6d300e50d2a7abb35deff88f913c070c1db77f56fa",
        "6ed223ef3976f5a1172c5f501c5c025a1b6d79918f6de018f3aac3c725a93d3e",
    ],
    choice: Choice {
        controls: Some(Controls::Keyboard),
        columns_80: Some(true),
        port: None,
    },
    changing_disks: "Trinity: after saving or restoring, leave the save disk in until the game \
        says \"Insert Side 2 of the STORY disk\". Only then change back to Side B.",
}];

fn verified(digest: &str) -> Option<&'static Verified> {
    VERIFIED.iter().find(|game| game.disks.contains(&digest))
}

/// What a game is played with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Play {
    /// What the player chose.
    pub choice: Choice,
    /// The name and settings EmuWiz knows this exact game by.
    pub known: Option<(&'static str, Choice)>,
    /// What is known of when its disks may be changed.
    pub changing_disks: Option<&'static str>,
    /// What was made for it in RetroArch's folders.
    pub made: Vec<(PathBuf, FileState)>,
    /// The game's own RetroArch options, which come before what is chosen
    /// here, as they were when it was last played and are still there.
    pub game_options: Option<GameOptions>,
}

/// A game's own RetroArch options file and what it sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameOptions {
    pub path: PathBuf,
    /// Its screen, if it sets one: the 80-column one or not.
    pub columns_80: Option<bool>,
    /// Its joystick port, if it sets one.
    pub port: Option<u8>,
}

impl GameOptions {
    /// What `path` sets, if it is there.
    fn read(path: &Path) -> Option<Self> {
        let text = read(path).ok().flatten()?;
        Some(Self {
            path: path.to_path_buf(),
            columns_80: value(&text, SCREEN).map(|screen| screen == screen_name(true)),
            port: value(&text, PORT).and_then(|port| port.parse().ok()),
        })
    }
}

/// The game's own RetroArch options, before it is first played: where the
/// launch planner has settled the RetroArch settings (`profile`) and the core
/// (`core_stem`, with or without `_libretro`) Play would use, the file
/// RetroArch would read for `content`, as the launch finds it
/// ([`Play::game_options`]). The private copy is started by the game's own
/// file name (a set by a list of the same name), so it is the same file.
/// `None` when nothing there or the core is not one EmuWiz sets up. Only
/// reads.
pub fn game_options_before_play(
    content: &Path,
    profile: &crate::emulator_environment::retroarch::ProfileRef,
    core_stem: &str,
) -> Option<GameOptions> {
    let settings = Settings::of(profile).ok()?;
    game_options_before_play_with(&settings, content, core_stem)
}

fn game_options_before_play_with(
    settings: &Settings,
    content: &Path,
    core_stem: &str,
) -> Option<GameOptions> {
    let library = format!("{}_libretro", core_stem.trim_end_matches("_libretro"));
    let core = core_name(Path::new(&library))?;
    let started = Path::new(content.file_name()?);
    let own = settings.game_options(core, started).ok().flatten()?;
    GameOptions::read(&own)
}

impl Play {
    pub fn controls(&self) -> Option<Controls> {
        let known = self.known.and_then(|(_, known)| known.controls);
        self.choice.controls.or(known)
    }

    pub fn columns_80(&self) -> Option<bool> {
        let known = self.known.and_then(|(_, known)| known.columns_80);
        self.choice.columns_80.or(known)
    }

    pub fn port(&self) -> Option<u8> {
        let known = self.known.and_then(|(_, known)| known.port);
        self.choice
            .port
            .or(known)
            .filter(|port| PORTS.contains(port))
    }
}

/// Whether EmuWiz can set this for the game `content`.
pub fn applies(platform_id: &str, content: &Path) -> bool {
    // The turbo R's core is not one EmuWiz sets the keys or joystick of.
    platform_id != super::msx_turbo_r::PLATFORM
        && super::game_working_copy::is_loose_disk(platform_id, content)
}

pub fn has_80_columns(platform_id: &str) -> bool {
    platform_id == "Commodore 128"
}

/// Whether the controller's joystick port can be chosen: VICE's two.
pub fn has_joystick_ports(platform_id: &str) -> bool {
    matches!(platform_id, "Commodore 64" | "Commodore 128")
}

/// Whether the game's saves go with its private copy, or it is not played:
/// Caprice32 (cap32) keeps a disk's changes as `<disk file name>.sav` in
/// RetroArch's save folder, never in the disk. Games' disks are often named
/// alike (`Side A.dsk`), so in one shared folder they would take each other's
/// saves, and a rename would lose them.
pub fn saves_kept_with_copy(platform_id: &str) -> bool {
    platform_id == CPC
}

const CPC: &str = "Amstrad CPC";
/// The core that plays Amstrad CPC disks from a private copy.
const CPC_CORE: &str = "cap32";
/// Where RetroArch puts a game's saves; set for the copy's folder alone.
const SAVES: &str = "savefile_directory";

/// A choice and a launch must not each write over what the other recorded.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What is kept about one game, by its original disk's SHA-256.
pub(super) struct Store {
    file: PathBuf,
    game: PathBuf,
    digest: String,
}

impl Store {
    /// `copies` is where the private copies are.
    pub(super) fn of(copies: &Path, game: &Path, digest: &str) -> Result<Self, String> {
        let folder = copies.parent().ok_or("EmuWiz has no data folder")?;
        Ok(Self {
            file: folder.join(STORE).join(format!("{digest}.json")),
            game: game.to_path_buf(),
            digest: digest.to_string(),
        })
    }

    fn read(&self) -> Result<Kept, String> {
        match read(&self.file)? {
            Some(text) => serde_json::from_str(&text)
                .map(Kept::settled)
                .map_err(|e| format!("what was chosen for this game cannot be read: {e}")),
            None => Ok(Kept::default()),
        }
    }

    fn write(&self, kept: &mut Kept) -> Result<(), String> {
        kept.game.clone_from(&self.game);
        let fail = |e: String| format!("the choice could not be kept: {e}");
        let text = serde_json::to_vec_pretty(kept).map_err(|e| fail(e.to_string()))?;
        let folder = self.file.parent().ok_or("EmuWiz has no data folder")?;
        std::fs::create_dir_all(folder).map_err(|e| fail(e.to_string()))?;
        replace(&self.file, &text)
            .and_then(|()| sync(folder))
            .and_then(|()| sync(folder.parent().unwrap_or(folder)))
            .map_err(fail)
    }

    /// Records `path` before it is made.
    fn record(&self, kept: &mut Kept, path: &Path, text: &str) -> Result<(), String> {
        kept.made.retain(|made| made.path != path);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        kept.made.push(Made {
            path: path.to_path_buf(),
            sha256: digest(text),
            at: now.map_or(0, |now| now.as_secs()),
        });
        self.write(kept)
    }

    /// Reads nothing but this game's record and the files in it.
    pub(super) fn play(&self) -> Result<Play, String> {
        let kept = self.read()?;
        let mut made = Vec::new();
        for file in &kept.made {
            made.push((file.path.clone(), state(file)?));
        }
        Ok(Play {
            choice: kept.choice,
            known: verified(&self.digest).map(|game| (game.name, game.choice)),
            changing_disks: verified(&self.digest).map(|game| game.changing_disks),
            made,
            game_options: kept.game_options.as_deref().and_then(GameOptions::read),
        })
    }

    pub(super) fn choose(&self, choice: Choice) -> Result<(), String> {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = self.read()?;
        kept.choice = choice;
        self.write(&mut kept)
    }
}

fn digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(text.as_bytes());
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sync(folder: &Path) -> Result<(), String> {
    std::fs::File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(|e| e.to_string())
}

/// The text of `path` if it is a file itself and not a link to one.
fn own_text(path: &Path) -> Result<Option<(String, std::fs::Metadata)>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    let about = file.metadata().map_err(|e| e.to_string())?;
    let mut text = Vec::new();
    if about.is_file() {
        file.take(1024 * 1024)
            .read_to_end(&mut text)
            .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    }
    let text = about
        .is_file()
        .then(|| String::from_utf8(text).ok())
        .flatten();
    Ok(text.map(|text| (text, about)))
}

fn state(made: &Made) -> Result<FileState, String> {
    match std::fs::symlink_metadata(&made.path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileState::Gone),
        Err(e) => return Err(format!("{} could not be read: {e}", made.path.display())),
        Ok(_) => {}
    }
    Ok(match own_text(&made.path)? {
        Some((text, _)) if digest(&text) == made.sha256 => FileState::AsMade,
        _ => FileState::Changed,
    })
}

/// Takes away a file made here that is still exactly what was made.
fn take_away(made: &Made) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let fail = |e: String| format!("{} could not be removed: {e}", made.path.display());
    let Some((text, about)) = own_text(&made.path)? else {
        return Err(fail("it is not the file that was made".into()));
    };
    let now = std::fs::symlink_metadata(&made.path).map_err(|e| fail(e.to_string()))?;
    if digest(&text) != made.sha256 || (now.dev(), now.ino()) != (about.dev(), about.ino()) {
        return Err(fail("it is not the file that was made".into()));
    }
    std::fs::remove_file(&made.path).map_err(|e| fail(e.to_string()))?;
    sync(made.path.parent().unwrap_or(Path::new("/"))).map_err(fail)
}

const SETTING: &str = "input_auto_game_focus";
/// RetroArch's "detect": on for a core that takes the keyboard.
const KEYBOARD: &str = "input_auto_game_focus = \"2\"\n";
const SCREEN: &str = "vice_c128_video_output";
const PORT: &str = "vice_joyport";
/// What a joystick port is used for; "1" is a joystick. A mouse or paddles
/// are analogue, and the stick is then left to them.
const PORT_TYPE: &str = "vice_joyport_type";

/// How far, from 0 to 1, the stick is pushed along one axis before that
/// direction is pressed. RetroArch tests each axis by itself, so a diagonal is
/// both axes past this. sin 22.5 degrees makes all eight directions equally
/// wide (45 degrees each) at a full push; its own 0.5 leaves a diagonal only
/// 30 degrees. It is also the dead zone: a stick resting off-centre (an Xbox
/// stick drifts by under 0.1) presses nothing.
pub const STICK_THRESHOLD: f32 = 0.383;

/// RetroArch's settings for the controller of each of two players: the left
/// stick works as the D-pad. "Forced", for VICE asks for the stick itself (to
/// move a mouse), which turns the plain "left analog" mode off; the core then
/// sees the stick as directions only.
const STICK: &str = "input_player1_analog_dpad_mode = \"3\"\n\
                     input_player2_analog_dpad_mode = \"3\"\n\
                     input_axis_threshold = \"0.383000\"\n";

/// The name RetroArch's folders have for a core this was tried with.
fn core_name(library: &Path) -> Option<&'static str> {
    match library.file_stem()?.to_str()? {
        "vice_x128_libretro" => Some("VICE x128"),
        "vice_x64sc_libretro" => Some("VICE x64sc"),
        // Its library name, which RetroArch names the folder by, not the
        // `corename` in its .info ("Caprice32").
        "cap32_libretro" => Some(CPC_CORE),
        _ => None,
    }
}

/// Sets up what `started`, a private copy of the game in `store`, is played
/// with. The same for every launch, so a choice taken back is undone here.
/// `home` is the folder of the copy's disks; `own_saves` is
/// [`saves_kept_with_copy`]: then the saves are put in `home`, or the game is
/// not played.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    settings: &Settings,
    arguments: &[OsString],
    started: &Path,
    home: &Path,
    own_saves: bool,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    let core = arguments
        .iter()
        .position(|argument| argument == "-L")
        .and_then(|at| arguments.get(at + 1))
        .and_then(|library| core_name(Path::new(library)));
    if own_saves && (core != Some(CPC_CORE) || copy_folder(started).is_none()) {
        return Err(CPC_ONLY.into());
    }
    let (Some(core), Some(copy)) = (core, copy_folder(started)) else {
        return match play.controls() {
            Some(Controls::Keyboard) if play.choice.controls.is_some() => Err(
                "typing in this game was chosen, and EmuWiz cannot set that for this core. \
                 Choose another core, or Joystick"
                    .into(),
            ),
            _ => Ok(()),
        };
    };
    let core_folder = settings.core_folder(core)?;
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let saves = own_saves.then_some(home);
    controls(
        settings,
        core,
        &core_folder,
        copy,
        started,
        saves,
        store,
        play,
    )?;
    options(settings, core, &core_folder, copy, started, store, play)
}

const CPC_ONLY: &str = "EmuWiz plays Amstrad CPC disks with RetroArch's Caprice32 (cap32) core, \
    which it can keep each game's saves apart for. Choose that core for this game.";

/// What the copy's own settings file holds: the keys or the controller, and
/// where the game's saves go when they are kept with its copy.
fn wanted_text(keyboard: bool, saves: Option<&Path>) -> Result<String, String> {
    let mut text = String::from(if keyboard { KEYBOARD } else { STICK });
    if let Some(home) = saves {
        let home = home
            .to_str()
            .filter(|home| !home.contains(['"', '\n', '\r']))
            .ok_or("the private copy's folder has a name RetroArch's settings cannot hold")?;
        text.push_str(&format!("{SAVES} = \"{home}\"\n"));
    }
    Ok(text)
}

/// Why the game's saves cannot be kept with its copy.
fn saves_refused(why: &str) -> String {
    format!("this game is not started, because its saves could not be kept with it: {why}")
}

/// Sets up the keys or the controller for the copy `copy`, in its own
/// RetroArch settings file, and where its saves go when `saves` is given:
/// then anything that stops that refuses the launch.
#[allow(clippy::too_many_arguments)]
fn controls(
    settings: &Settings,
    core: &str,
    core_folder: &Path,
    copy: &str,
    started: &Path,
    saves: Option<&Path>,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    let target = core_folder.join(format!("{copy}.cfg"));
    let done = controls_file(
        settings,
        core,
        core_folder,
        &target,
        started,
        saves,
        store,
        play,
    );
    let Some(home) = saves else {
        return done;
    };
    done.map_err(|why| saves_refused(&why))?;
    // Whoever made the file, RetroArch must read it, and put its own save
    // folder back after the game: a file made by the player (left as it is,
    // and not looked at above) is no exception. Otherwise the game would
    // save into the shared folder, where same-named disks of other games are.
    if !settings.on("auto_overrides_enable", true) {
        return Err(saves_refused(
            "RetroArch is set not to load settings for one folder (Settings > Configuration > \
             \"Load Override Files Automatically\"). Turn that on",
        ));
    }
    if settings.value(SAVES).is_none() {
        return Err(saves_refused(
            "RetroArch's settings file does not name its save folder yet, and RetroArch could \
             then keep the game's for every game. Save its settings once (Main Menu > \
             Configuration File > \"Save Current Configuration\")",
        ));
    }
    // What RetroArch will use: its own settings, then each override file
    // over them in its order (the core's, the copy's folder's, the game's),
    // the last that sets one winning. Every setting that decides where a
    // save goes must leave it in the copy, whichever file sets it.
    let layers = super::retroarch_overrides::override_layers(core_folder, core, started)
        .map_err(|why| saves_refused(&format!("{why}. EmuWiz leaves it as it is")))?;
    let in_use = |setting: &str| -> (Option<String>, Option<PathBuf>) {
        let mut found = (settings.value(setting), None);
        for (path, text) in &layers {
            if let Some(set) = text.as_deref().and_then(|text| value(text, setting)) {
                found = (Some(set), Some(path.clone()));
            }
        }
        found
    };
    let (folder, from) = in_use(SAVES);
    if folder.as_deref().map(Path::new) != Some(home) {
        let from = from.unwrap_or_else(|| target.clone());
        return Err(saves_refused(&format!(
            "{} does not send them to the game's private copy, and RetroArch would use it. \
             EmuWiz leaves that file as it is; remove it, or what in it sends the saves \
             elsewhere, to let EmuWiz set it up again",
            from.display()
        )));
    }
    // Where in the save folder: by core is in the copy, and read there; by
    // the game's folder or into it is not (each disk played by itself and a
    // set's list are in different folders, a list outside the copy).
    for (setting, called) in SAVES_ELSEWHERE {
        if in_use(setting).0.as_deref() == Some("true") {
            return Err(saves_refused(&format!(
                "RetroArch is set to {called}, which puts them outside the game's private copy. \
                 Turn that off (Settings > Saving), and in RetroArch's settings for this core or \
                 game if they set it"
            )));
        }
    }
    Ok(())
}

/// RetroArch settings that put a game's saves somewhere by its content's
/// folder, and what RetroArch calls them. With [`SAVES`] these are all that
/// decide where a core's save file goes (RetroArch 1.22
/// `path_set_redirect`); sorting by core keeps it inside the folder.
const SAVES_ELSEWHERE: [(&str, &str); 2] = [
    (
        "sort_savefiles_by_content_enable",
        "\"Sort Saves into Folders by Content Directory\"",
    ),
    (
        "savefiles_in_content_dir",
        "\"Write Saves to Content Directory\"",
    ),
];

#[allow(clippy::too_many_arguments)]
fn controls_file(
    settings: &Settings,
    core: &str,
    core_folder: &Path,
    target: &Path,
    started: &Path,
    saves: Option<&Path>,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    let target = target.to_path_buf();
    let mut kept = store.read()?;
    let mut made = kept.made.iter().find(|made| made.path == target).cloned();
    let was = made.as_ref().map(state).transpose()?;
    let mut ours = was == Some(FileState::AsMade);
    let forget = |kept: &mut Kept| {
        kept.made.retain(|made| made.path != target);
        store.write(kept)
    };
    // Only what was made here, and is still that, is taken away.
    let take_back = |kept: &mut Kept, made: &Option<Made>| match (made, was) {
        (Some(made), Some(FileState::AsMade)) => {
            take_away(made)?;
            forget(kept)
        }
        (Some(_), Some(FileState::Gone)) => forget(kept),
        _ => Ok(()),
    };
    let keyboard = play.controls() == Some(Controls::Keyboard);
    let wanted = wanted_text(keyboard, saves)?;
    let wanted = wanted.as_str();
    // Made for the other way of playing, or another folder: taken away first.
    if ours
        && made
            .as_ref()
            .is_some_and(|made| made.sha256 != digest(wanted))
    {
        take_back(&mut kept, &made)?;
        (made, ours) = (None, false);
    }
    if !keyboard {
        return match stick(
            settings,
            core,
            core_folder,
            started,
            store,
            kept,
            &target,
            ours,
            wanted,
        ) {
            Ok(()) => Ok(()),
            // Without the stick the D-pad still works; without the saves'
            // folder the game is not played.
            Err(()) if saves.is_some() => {
                take_back(&mut store.read()?, &made)?;
                Err(STICK_REFUSED.into())
            }
            Err(()) => take_back(&mut store.read()?, &made),
        };
    }
    // Something else is there, and it is the player's.
    if !ours && std::fs::symlink_metadata(&target).is_ok() {
        return Ok(());
    }
    let refuse = |why: &str| Err(format!("typing in this game cannot be set up: {why}"));
    if !settings.on("auto_overrides_enable", true) {
        return refuse(
            "RetroArch is set not to load settings for one folder (Settings > Configuration > \
             \"Load Override Files Automatically\"). Turn that on, or choose Joystick",
        );
    }
    // RetroArch 1.21.0 puts back what an override changed only if its settings
    // name it; otherwise it saves the override's value for every game.
    // Looked at for every launch, since the line can go.
    let unnamed: Vec<&str> = wanted
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, _)| name.trim())
        .filter(|name| settings.value(name).is_none())
        .collect();
    if !unnamed.is_empty() {
        if ours {
            take_back(&mut kept, &made)?;
        }
        let what = if unnamed == [SETTING] {
            "\"Auto Enable 'Game Focus' Mode\"".to_string()
        } else {
            unnamed.join(", ")
        };
        return refuse(&format!(
            "RetroArch's settings file does not name {what} yet, and RetroArch could then keep \
             it for every game. Save its settings once (Main Menu > Configuration File > \"Save \
             Current Configuration\"), or choose Joystick"
        ));
    }
    let way_out = "input_game_focus_toggle";
    if settings.value(way_out).as_deref() == Some("nul") {
        return refuse(
            "RetroArch has no key to leave the game's keyboard with (Settings > Input > Hotkeys > \
             \"Game Focus\"). Set one, or choose Joystick",
        );
    }
    if ours {
        return Ok(());
    }
    store.record(&mut kept, &target, wanted)?;
    std::fs::create_dir_all(core_folder)
        .map_err(|e| e.to_string())
        .and_then(|()| create_whole(&target, wanted.as_bytes()))
        .and_then(|()| sync(core_folder))
        .map_err(|e| format!("typing in this game could not be set up: {e}"))
}

/// The left stick as the D-pad. Never a reason not to play: the D-pad works
/// without it. `Err(())` is "not for this game": what was made here goes.
#[allow(clippy::too_many_arguments)]
fn stick(
    settings: &Settings,
    core: &str,
    core_folder: &Path,
    started: &Path,
    store: &Store,
    mut kept: Kept,
    target: &Path,
    ours: bool,
    wanted: &str,
) -> Result<(), ()> {
    // A mouse or paddles: the stick is theirs. Read from the options in use,
    // the game's or its folder's before the core's.
    let port_type = settings
        .options_in_use(core, started)
        .map(|text| value(&text, PORT_TYPE))
        .map_err(|_| ())?;
    if port_type.is_some_and(|kind| kind != "1") {
        return Err(());
    }
    // Overrides must be read, and, as for the keyboard, every setting changed
    // must be named in RetroArch's own, or it is kept for every game.
    let named = wanted
        .lines()
        .filter_map(|line| line.split_once('='))
        .all(|(name, _)| settings.value(name.trim()).is_some());
    if !settings.on("auto_overrides_enable", true) || !named {
        return Err(());
    }
    // Made here and still that; or something else is there (the player's,
    // or what was made and changed since), which is left as it is.
    if ours || std::fs::symlink_metadata(target).is_ok() {
        return Ok(());
    }
    store.record(&mut kept, target, wanted).map_err(|_| ())?;
    std::fs::create_dir_all(core_folder)
        .map_err(|e| e.to_string())
        .and_then(|()| create_whole(target, wanted.as_bytes()))
        .and_then(|()| sync(core_folder))
        .map_err(|_| ())
}

/// Why the copy's settings file could not be made with the joystick.
const STICK_REFUSED: &str = "RetroArch must load settings for one folder (Settings > \
    Configuration > \"Load Override Files Automatically\"), and its settings file must name \
    every setting changed for the game, or RetroArch could keep them for every game. Save its \
    settings once (Main Menu > Configuration File > \"Save Current Configuration\")";

/// What a core option is called where it is said.
fn about(option: &str) -> &'static str {
    match option {
        SCREEN => "the game's screen",
        _ => "the joystick port",
    }
}

/// The core's own value when nothing is chosen.
fn own_default(option: &str) -> &'static str {
    match option {
        SCREEN => screen_name(false),
        _ => "2",
    }
}

/// The core options chosen for this game, by name; `None` is the core's own.
fn wanted_options(core: &str, play: &Play) -> Vec<(&'static str, Option<String>)> {
    let mut wanted = Vec::new();
    if core == "VICE x128" {
        wanted.push((SCREEN, play.columns_80().map(|on| screen_name(on).into())));
    }
    if core.starts_with("VICE ") {
        wanted.push((PORT, play.port().map(|port| port.to_string())));
    }
    wanted
}

/// Sets the chosen core options in the copy's own options file, and gives
/// back the core's own for what is no longer chosen.
#[allow(clippy::too_many_arguments)]
fn options(
    settings: &Settings,
    core: &str,
    core_folder: &Path,
    copy: &str,
    started: &Path,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    let mut kept = store.read()?;
    let target = core_folder.join(format!("{copy}.opt"));
    let key = options_key(&mut kept, &target, copy);
    let last = kept.options.get(&key).cloned().unwrap_or_default();
    // Set already only in this profile's file, and only while it is there.
    let there = std::fs::symlink_metadata(&target).is_ok();
    let mut set = Vec::new();
    let mut back = Vec::new();
    for (option, wanted) in wanted_options(core, play) {
        match (wanted, last.get(option)) {
            (Some(wanted), was) if !there || was != Some(&wanted) => set.push((option, wanted)),
            (None, Some(was)) => back.push((option, was.clone())),
            _ => {}
        }
    }
    // The game's own options come first, and RetroArch then reads no other:
    // they are the player's, so nothing is set beside them, and the game's
    // page says so.
    kept.game_options = settings
        .game_options(core, started)?
        .filter(|own| std::fs::symlink_metadata(own).is_ok());
    if kept.game_options.is_some() {
        set.clear();
    }
    if set.is_empty() && back.is_empty() {
        return store.write(&mut kept);
    }
    let recorded = kept.made.iter().any(|made| made.path == target);
    for (option, was) in &back {
        if recorded
            && let Some((text, _)) = own_text(&target)?
            && value(&text, option).as_deref() == Some(was.as_str())
        {
            let own = settings
                .option(core, option)?
                .unwrap_or_else(|| own_default(option).into());
            let line = format!("{option} = \"{own}\"\n");
            replace(&target, with_line(&text, option, &line).as_bytes())
                .map_err(|e| format!("{} could not be set back: {e}", about(option)))?;
        }
        if let Some(set) = kept.options.get_mut(&key) {
            set.remove(*option);
        }
    }
    kept.options.retain(|_, set| !set.is_empty());
    if let Some((first, _)) = set.first() {
        let fail = |e: String| format!("{} could not be set: {e}", about(first));
        if !settings.on("game_specific_options", true) {
            return Err(format!(
                "{} cannot be set: RetroArch is set not to load options for one folder. Turn on \
                 Settings > Configuration > \"Load Content-Specific Core Options Automatically\" \
                 and try again",
                about(first)
            ));
        }
        match own_text(&target)? {
            // RetroArch reads this instead of the core's options, so it starts
            // as a copy of them.
            None if !there => {
                // Only what is set here is left out: the rest stays the core's own.
                let mine: Vec<&str> = set.iter().map(|(option, _)| *option).collect();
                let mut text = settings.options(core, "vice_", &mine)?;
                for (option, wanted) in &set {
                    text.push_str(&format!("{option} = \"{wanted}\"\n"));
                }
                store.record(&mut kept, &target, &text)?;
                std::fs::create_dir_all(core_folder).map_err(|e| fail(e.to_string()))?;
                create_whole(&target, text.as_bytes()).map_err(fail)?;
                sync(core_folder).map_err(fail)?;
            }
            // RetroArch has rewritten it since, so it is known by its record.
            Some((mut text, _)) if recorded && text.lines().any(|l| l.starts_with("vice_")) => {
                for (option, wanted) in &set {
                    text = with_line(&text, option, &format!("{option} = \"{wanted}\"\n"));
                }
                replace(&target, text.as_bytes()).map_err(fail)?;
            }
            // Not made here: the player's own.
            _ => {}
        }
        let remembered = kept.options.entry(key).or_default();
        for (option, wanted) in set {
            remembered.insert(option.to_string(), wanted);
        }
    }
    store.write(&mut kept)
}

/// The options' key: their file. Options kept by the copy's folder alone move
/// to this file, so they are still given back when no longer chosen.
fn options_key(kept: &mut Kept, target: &Path, copy: &str) -> String {
    let key = target.to_string_lossy().into_owned();
    if let Some(was) = kept.options.remove(copy) {
        let set = kept.options.entry(key.clone()).or_default();
        for (option, value) in was {
            set.entry(option).or_insert(value);
        }
    }
    key
}

/// `text` with `option`'s line as `line`, added at the end if it had none.
fn with_line(text: &str, option: &str, line: &str) -> String {
    let is_it = |text: &str| {
        text.split_once('=')
            .is_some_and(|(name, _)| name.trim() == option)
    };
    let mut found = false;
    let mut out: String = text
        .lines()
        .map(|other| match is_it(other) {
            true => {
                found = true;
                line.to_string()
            }
            false => format!("{other}\n"),
        })
        .collect();
    if !found {
        out.push_str(line);
    }
    out
}

fn screen_name(columns_80: bool) -> &'static str {
    if columns_80 { "VDC" } else { "VICII" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const COPY: &str = "0123456789abcdef01234567";
    const FULL: &str = "input_auto_game_focus = \"0\"\ninput_game_focus_toggle = \"scroll_lock\"\n";
    const OPTIONS: &str = "vice_autostart = \"enabled\"\nvice_c128_video_output = \"VICII\"\n";

    struct Player {
        dir: tempfile::TempDir,
    }

    impl Player {
        fn new(settings: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("config/VICE x128")).unwrap();
            fs::write(dir.path().join("retroarch.cfg"), settings).unwrap();
            fs::write(dir.path().join("config/VICE x128/VICE x128.opt"), OPTIONS).unwrap();
            Self { dir }
        }
        fn store(&self, digest: &str) -> Store {
            let copies = self.dir.path().join("game-working");
            Store::of(&copies, Path::new("/games/Game.d64"), digest).unwrap()
        }
        fn choose(&self, digest: &str, choice: Choice) {
            self.store(digest).choose(choice).unwrap();
        }
        fn launch(&self, digest: &str) -> Result<(), String> {
            let store = self.store(digest);
            let play = store.play()?;
            let settings = Settings::at(&self.dir.path().join("retroarch.cfg"), None)?;
            let core = "/cores/vice_x128_libretro.so";
            let started = PathBuf::from(format!("/data/game-working/by-name/{COPY}/Game.m3u"));
            let arguments = ["-L".into(), core.into(), started.clone().into_os_string()];
            let home = Path::new("/data/game-working/home");
            prepare(&settings, &arguments, &started, home, false, &store, &play)
        }
        /// An Amstrad CPC disk, its saves kept with the copy, with `core`.
        fn launch_cpc(&self, digest: &str, core: &str) -> Result<(), String> {
            self.launch_cpc_disk(digest, core, "Side A.dsk")
        }
        /// The same, started from the disk called `disk` in the copy.
        fn launch_cpc_disk(&self, digest: &str, core: &str, disk: &str) -> Result<(), String> {
            let store = self.store(digest);
            let play = store.play()?;
            let settings = Settings::at(&self.dir.path().join("retroarch.cfg"), None)?;
            let core = format!("/cores/{core}_libretro.so");
            let started = PathBuf::from(format!("/data/game-working/home/{COPY}/{disk}"));
            let arguments = ["-L".into(), core.into(), started.clone().into_os_string()];
            let home = Path::new(CPC_HOME);
            prepare(&settings, &arguments, &started, home, true, &store, &play)
        }
        fn cpc_file(&self) -> PathBuf {
            self.dir.path().join(format!("config/cap32/{COPY}.cfg"))
        }
        fn file(&self, kind: &str) -> PathBuf {
            let folder = self.dir.path().join("config/VICE x128");
            folder.join(format!("{COPY}.{kind}"))
        }
        fn text(&self, kind: &str) -> Option<String> {
            fs::read_to_string(self.file(kind)).ok()
        }
        fn unchanged(&self, settings: &str) {
            let now = |name: &str| fs::read_to_string(self.dir.path().join(name)).unwrap();
            assert_eq!(now("retroarch.cfg"), settings);
            assert_eq!(now("config/VICE x128/VICE x128.opt"), OPTIONS);
        }
    }

    fn pick(controls: Controls, columns_80: bool) -> Choice {
        Choice {
            controls: Some(controls),
            columns_80: Some(columns_80),
            port: None,
        }
    }

    #[test]
    fn an_unknown_game_gets_nothing_it_was_not_given() {
        let player = Player::new("");
        player.launch("other").unwrap();
        assert!(player.text("cfg").is_none() && player.text("opt").is_none());
        // Nor does another game of the same system get a known one's.
        assert_eq!(player.store("other").play().unwrap(), Play::default());
        player.unchanged("");
    }

    #[test]
    fn a_known_game_is_set_up_by_its_exact_disk_and_the_player_comes_first() {
        let player = Player::new(FULL);
        let disk = VERIFIED[0].disks[0];
        player.launch(disk).unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        let options = player.text("opt").unwrap();
        assert!(options.contains("vice_autostart = \"enabled\""));
        assert_eq!(value(&options, SCREEN).unwrap(), "VDC");
        // What is then changed in RetroArch stays.
        let own = options.replace("VDC", "VICII");
        fs::write(player.file("opt"), &own).unwrap();
        player.launch(disk).unwrap();
        assert_eq!(player.text("opt").unwrap(), own);
        // The player takes it back, and then again.
        player.choose(disk, pick(Controls::Joystick, false));
        player.launch(disk).unwrap();
        assert!(player.text("cfg").is_none());
        assert_eq!(
            value(&player.text("opt").unwrap(), SCREEN).unwrap(),
            "VICII"
        );
        player.choose(disk, Choice::default());
        player.launch(disk).unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        assert_eq!(value(&player.text("opt").unwrap(), SCREEN).unwrap(), "VDC");
        player.unchanged(FULL);
    }

    #[test]
    fn a_screen_that_is_no_longer_chosen_is_the_cores_own_again() {
        let player = Player::new(FULL);
        let screen = || value(&player.text("opt").unwrap(), SCREEN).unwrap();
        let nothing = || Choice::default();
        for keeps_own in [false, true] {
            player.choose("other", pick(Controls::Joystick, true));
            player.launch("other").unwrap();
            assert_eq!(screen(), "VDC");
            let mut set = player.text("opt").unwrap();
            if keeps_own {
                // Set in RetroArch meanwhile.
                set = set.replace("VDC", "VICII");
            }
            set.push_str("vice_own = \"kept\"\n");
            fs::write(player.file("opt"), &set).unwrap();
            player.choose("other", nothing());
            player.launch("other").unwrap();
            assert_eq!(screen(), "VICII");
            assert!(player.text("opt").unwrap().contains("vice_own = \"kept\""));
        }
        player.unchanged(FULL);
    }

    #[test]
    fn a_chosen_screen_is_set_in_every_profile_and_again_once_its_file_is_gone() {
        let player = Player::new(FULL);
        let screen = |file: &Path| value(&fs::read_to_string(file).unwrap(), SCREEN).unwrap();
        player.choose("other", pick(Controls::Joystick, true));
        player.launch("other").unwrap();
        assert_eq!(screen(&player.file("opt")), "VDC");
        // Deleted since: made again.
        fs::remove_file(player.file("opt")).unwrap();
        player.launch("other").unwrap();
        assert_eq!(screen(&player.file("opt")), "VDC");
        // Another profile, by RetroArch's own configuration folder.
        let second = player.dir.path().join("second");
        fs::create_dir_all(second.join("VICE x128")).unwrap();
        fs::write(second.join("VICE x128/VICE x128.opt"), OPTIONS).unwrap();
        let other = format!("{FULL}rgui_config_directory = \"{}\"\n", second.display());
        fs::write(player.dir.path().join("retroarch.cfg"), &other).unwrap();
        player.launch("other").unwrap();
        let there = second.join(format!("VICE x128/{COPY}.opt"));
        assert_eq!(screen(&there), "VDC");
        // No longer chosen: each profile's file is given back in that profile.
        player.choose("other", Choice::default());
        player.launch("other").unwrap();
        assert_eq!(screen(&there), "VICII");
        assert_eq!(screen(&player.file("opt")), "VDC");
        fs::write(player.dir.path().join("retroarch.cfg"), FULL).unwrap();
        player.launch("other").unwrap();
        assert_eq!(screen(&player.file("opt")), "VICII");
        player.unchanged(FULL);
    }

    #[test]
    fn a_players_own_files_are_left_alone() {
        let player = Player::new("");
        fs::write(player.file("cfg"), "video_smooth = \"true\"\n").unwrap();
        fs::write(player.file("opt"), OPTIONS).unwrap();
        for controls in [Controls::Keyboard, Controls::Joystick] {
            player.choose("other", pick(controls, true));
            player.launch("other").unwrap();
            assert_eq!(player.text("cfg").unwrap(), "video_smooth = \"true\"\n");
            assert_eq!(player.text("opt").unwrap(), OPTIONS);
        }
    }

    #[test]
    fn what_would_not_work_is_refused() {
        for settings in [
            "input_auto_game_focus = \"0\"\nauto_overrides_enable = \"false\"\n",
            "input_auto_game_focus = \"0\"\ninput_game_focus_toggle = \"nul\"\n",
            // The setting would stay on for every game.
            "input_game_focus_toggle = \"scroll_lock\"\n",
            "# input_auto_game_focus = \"0\"\n",
        ] {
            let player = Player::new(settings);
            player.choose("other", pick(Controls::Keyboard, false));
            assert!(player.launch("other").unwrap_err().contains("Joystick"));
            assert!(player.text("cfg").is_none());
            player.unchanged(settings);
        }
        // The line is gone later, and what was made here with it.
        let player = Player::new(FULL);
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        fs::write(player.dir.path().join("retroarch.cfg"), "").unwrap();
        assert!(player.launch("other").unwrap_err().contains("every game"));
        assert!(player.text("cfg").is_none());
        let player = Player::new("");
        player.choose("other", Choice::default());
        fs::write(&player.store("other").file, "{").unwrap();
        assert!(player.launch("other").is_err());
    }

    #[test]
    fn every_stop_between_the_record_and_the_file_is_survived() {
        let joystick = pick(Controls::Joystick, false);
        // Recorded, and then nothing: made at the next launch, or forgotten.
        let player = Player::new(FULL);
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        fs::remove_file(player.file("cfg")).unwrap();
        let made = |player: &Player| player.store("other").play().unwrap().made;
        assert_eq!(made(&player)[0].1, FileState::Gone);
        player.launch("other").unwrap();
        let again = (player.file("cfg"), FileState::AsMade);
        assert!(made(&player).contains(&again));
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        fs::remove_file(player.file("cfg")).unwrap();
        player.choose("other", joystick);
        player.launch("other").unwrap();
        assert!(
            made(&player)
                .iter()
                .all(|(path, _)| *path != player.file("cfg"))
        );
        // The same text without a record is the player's.
        fs::write(player.file("cfg"), KEYBOARD).unwrap();
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        // Changed since: left, and said.
        fs::remove_file(player.file("cfg")).unwrap();
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        fs::write(player.file("cfg"), "video_smooth = \"true\"\n").unwrap();
        player.choose("other", joystick);
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), "video_smooth = \"true\"\n");
        let changed = (player.file("cfg"), FileState::Changed);
        assert!(made(&player).contains(&changed));
    }

    #[test]
    fn a_link_is_neither_written_through_nor_removed() {
        let player = Player::new(FULL);
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        let elsewhere = player.dir.path().join("mine.cfg");
        fs::rename(player.file("cfg"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, player.file("cfg")).unwrap();
        player.choose("other", pick(Controls::Joystick, false));
        player.launch("other").unwrap();
        assert!(player.file("cfg").is_symlink());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), KEYBOARD);
        // Nor is a link to nothing.
        fs::remove_file(&elsewhere).unwrap();
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        assert!(player.file("cfg").is_symlink() && !elsewhere.exists());
    }

    /// RetroArch's settings naming everything the stick changes.
    const NAMED: &str = "input_auto_game_focus = \"0\"\ninput_game_focus_toggle = \"scroll_lock\"\n\
        input_player1_analog_dpad_mode = \"0\"\ninput_player2_analog_dpad_mode = \"0\"\n\
        input_axis_threshold = \"0.500000\"\n";
    const CPC_HOME: &str = "/data/game-working/home";
    /// [`NAMED`], with the save folder named as RetroArch saves it.
    const CPC_NAMED: &str = "input_auto_game_focus = \"0\"\ninput_game_focus_toggle = \"scroll_lock\"\n\
        input_player1_analog_dpad_mode = \"0\"\ninput_player2_analog_dpad_mode = \"0\"\n\
        input_axis_threshold = \"0.500000\"\nsavefile_directory = \"/saves\"\n";

    #[test]
    fn a_cpc_disk_sends_its_saves_to_its_own_copy_whichever_way_it_is_played() {
        let player = Player::new(CPC_NAMED);
        let saves = format!("savefile_directory = \"{CPC_HOME}\"\n");
        player.launch_cpc("cpc", "cap32").unwrap();
        assert_eq!(
            fs::read_to_string(player.cpc_file()).unwrap(),
            format!("{STICK}{saves}")
        );
        player.choose("cpc", pick(Controls::Keyboard, false));
        player.launch_cpc("cpc", "cap32").unwrap();
        assert_eq!(
            fs::read_to_string(player.cpc_file()).unwrap(),
            format!("{KEYBOARD}{saves}")
        );
        // No port or screen options for the CPC, even if one was chosen.
        player.choose(
            "cpc",
            Choice {
                controls: Some(Controls::Joystick),
                columns_80: None,
                port: Some(1),
            },
        );
        player.launch_cpc("cpc", "cap32").unwrap();
        assert!(
            !player
                .dir
                .path()
                .join(format!("config/cap32/{COPY}.opt"))
                .exists()
        );
        player.unchanged(CPC_NAMED);
    }

    #[test]
    fn a_cpc_disk_is_not_started_where_its_saves_could_not_be_kept_with_it() {
        // Another core: its saves would go wherever it puts them.
        let player = Player::new(CPC_NAMED);
        let refused = player.launch_cpc("cpc", "crocods").unwrap_err();
        assert!(refused.contains("Caprice32"), "{refused}");
        assert!(!player.cpc_file().exists());
        // RetroArch's settings do not name the save folder: it could keep the
        // copy's for every game.
        for settings in [
            NAMED,
            &format!("{CPC_NAMED}auto_overrides_enable = \"false\"\n"),
        ] {
            let player = Player::new(settings);
            let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
            assert!(refused.contains("saves could not be kept"), "{refused}");
            assert!(!player.cpc_file().exists(), "{settings}");
            player.choose("cpc", pick(Controls::Keyboard, false));
            let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
            assert!(refused.contains("saves could not be kept"), "{refused}");
            assert!(!player.cpc_file().exists(), "{settings}");
            player.unchanged(settings);
        }
        // Settings for every game of this name sending saves elsewhere win
        // over the copy's: refused, and left as they are.
        let player = Player::new(CPC_NAMED);
        let named = player.dir.path().join("config/cap32/Side A.cfg");
        fs::create_dir_all(named.parent().unwrap()).unwrap();
        fs::write(&named, "savefile_directory = \"/elsewhere\"\n").unwrap();
        let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
        assert!(
            refused.contains("Side A.cfg does not send them"),
            "{refused}"
        );
        assert_eq!(
            fs::read_to_string(&named).unwrap(),
            "savefile_directory = \"/elsewhere\"\n"
        );
        // A file that is not EmuWiz's is left as it is, and refuses.
        let player = Player::new(CPC_NAMED);
        fs::create_dir_all(player.cpc_file().parent().unwrap()).unwrap();
        fs::write(player.cpc_file(), "video_scale = \"3\"\n").unwrap();
        let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
        assert!(refused.contains("does not send them"), "{refused}");
        assert_eq!(
            fs::read_to_string(player.cpc_file()).unwrap(),
            "video_scale = \"3\"\n"
        );
    }

    /// Codex P1 on #709 (and #695, #698, #700 before it): every setting that
    /// decides where a CPC game's save goes, set in every file RetroArch
    /// reads for it, in RetroArch's order (its settings, then the core's,
    /// the copy's folder's and the game's override, the last winning).
    #[test]
    fn where_a_cpc_save_goes_is_decided_over_every_retroarch_settings_file() {
        let elsewhere = "savefile_directory = \"/elsewhere\"\n";
        let content_dir = "savefiles_in_content_dir = \"true\"\n";
        let by_content = "sort_savefiles_by_content_enable = \"true\"\n";
        // (layer, line, started): a save folder set before the copy's own
        // file is overridden by it; anything after it, or moving saves by the
        // content's folder anywhere, refuses.
        let cases: [(&str, &str, bool); 12] = [
            ("base", elsewhere, true),
            ("core", elsewhere, true),
            ("copy", elsewhere, false),
            ("game", elsewhere, false),
            ("base", content_dir, false),
            ("core", content_dir, false),
            ("copy", content_dir, false),
            ("game", content_dir, false),
            ("base", by_content, false),
            ("core", by_content, false),
            ("copy", by_content, false),
            ("game", by_content, false),
        ];
        let layer = |player: &Player, layer: &str| match layer {
            "core" => player.dir.path().join("config/cap32/cap32.cfg"),
            "copy" => player.cpc_file(),
            "game" => player.dir.path().join("config/cap32/Side A.cfg"),
            _ => player.dir.path().join("retroarch.cfg"),
        };
        for (at, line, started) in cases {
            let player = Player::new(CPC_NAMED);
            player.launch_cpc("cpc", "cap32").unwrap();
            let file = layer(&player, at);
            let was = fs::read_to_string(&file).unwrap_or_default();
            // Put first: within one file RetroArch keeps the first of a name.
            fs::write(&file, format!("{line}{was}")).unwrap();
            let launched = player.launch_cpc("cpc", "cap32");
            assert_eq!(launched.is_ok(), started, "{at}: {line}{launched:?}");
            if let Err(refused) = launched {
                assert!(refused.contains("saves could not be kept"), "{refused}");
            }
            assert_eq!(fs::read_to_string(&file).unwrap(), format!("{line}{was}"));
        }
        // Turned on early and off later: the later file wins, and it starts.
        for setting in [content_dir, by_content] {
            let off = setting.replace("true", "false");
            for (on_at, off_at) in [("base", "core"), ("core", "copy"), ("copy", "game")] {
                let player = Player::new(CPC_NAMED);
                player.launch_cpc("cpc", "cap32").unwrap();
                let on_file = layer(&player, on_at);
                let was = fs::read_to_string(&on_file).unwrap_or_default();
                fs::write(&on_file, format!("{setting}{was}")).unwrap();
                let off_file = layer(&player, off_at);
                let was = fs::read_to_string(&off_file).unwrap_or_default();
                fs::write(&off_file, format!("{off}{was}")).unwrap();
                let launched = player.launch_cpc("cpc", "cap32");
                assert!(launched.is_ok(), "{on_at} on, {off_at} off: {launched:?}");
            }
        }
        // A settings file RetroArch reads that cannot be read safely refuses.
        let player = Player::new(CPC_NAMED);
        player.launch_cpc("cpc", "cap32").unwrap();
        let core = layer(&player, "core");
        std::os::unix::fs::symlink(player.dir.path().join("elsewhere.cfg"), &core).unwrap();
        let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
        assert!(refused.contains("could not be read safely"), "{refused}");
    }

    /// Codex P2 on #711: a disk named longer than the cheat name rule allows
    /// (201 bytes) still has its own RetroArch settings read, which RetroArch
    /// loads whatever the length: one sending saves elsewhere refuses. One
    /// too long to be looked at refuses too, never passed over.
    #[test]
    fn a_cpc_disk_with_a_long_name_has_its_own_settings_read_too() {
        let stem = "S".repeat(201);
        let disk = format!("{stem}.dsk");
        let player = Player::new(CPC_NAMED);
        player.launch_cpc_disk("cpc", "cap32", &disk).unwrap();
        let own = player.dir.path().join(format!("config/cap32/{stem}.cfg"));
        fs::write(&own, "savefiles_in_content_dir = \"true\"\n").unwrap();
        let refused = player.launch_cpc_disk("cpc", "cap32", &disk).unwrap_err();
        assert!(refused.contains("Content Directory"), "{refused}");
        fs::write(&own, "savefile_directory = \"/elsewhere\"\n").unwrap();
        let refused = player.launch_cpc_disk("cpc", "cap32", &disk).unwrap_err();
        assert!(refused.contains("does not send them"), "{refused}");
        fs::remove_file(&own).unwrap();
        player.launch_cpc_disk("cpc", "cap32", &disk).unwrap();
        // Past what the folder can name: cannot be looked at, so refused
        // (by whichever check meets it first), never started unchecked.
        let disk = format!("{}.dsk", "S".repeat(260));
        let refused = player.launch_cpc_disk("cpc", "cap32", &disk).unwrap_err();
        assert!(refused.contains("saves could not be kept"), "{refused}");
    }

    /// Codex P1 on #700: with saves sorted by the content's folder, or
    /// written into it, a disk played by itself and the set's list save in
    /// different folders, one outside the copy. Refused while either is on,
    /// set by RetroArch or by settings for the game.
    #[test]
    fn a_cpc_game_is_not_started_while_retroarch_puts_saves_by_the_games_folder() {
        for setting in [
            "sort_savefiles_by_content_enable",
            "savefiles_in_content_dir",
        ] {
            let player = Player::new(&format!("{CPC_NAMED}{setting} = \"true\"\n"));
            let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
            assert!(
                refused.contains("outside the game's private copy"),
                "{refused}"
            );
            assert!(refused.contains("Content Directory"), "{refused}");
            // Turned on only for games of this name: the same.
            let player = Player::new(CPC_NAMED);
            player.launch_cpc("cpc", "cap32").unwrap();
            let named = player.dir.path().join("config/cap32/Side A.cfg");
            fs::write(&named, format!("{setting} = \"true\"\n")).unwrap();
            assert!(player.launch_cpc("cpc", "cap32").is_err());
            // Turned off there, over RetroArch's own: started.
            let player = Player::new(&format!("{CPC_NAMED}{setting} = \"true\"\n"));
            fs::create_dir_all(named.parent().unwrap()).ok();
            let named = player.dir.path().join("config/cap32/Side A.cfg");
            fs::create_dir_all(named.parent().unwrap()).unwrap();
            fs::write(&named, format!("{setting} = \"false\"\n")).unwrap();
            player.launch_cpc("cpc", "cap32").unwrap();
        }
        // Sorted by core is kept in the copy: started.
        let player = Player::new(&format!("{CPC_NAMED}sort_savefiles_enable = \"true\"\n"));
        player.launch_cpc("cpc", "cap32").unwrap();
    }

    /// Codex P1 on #698: a file the player edited is left as it is, and was
    /// not looked at for whether RetroArch reads it. Overrides turned off
    /// since, or the save folder unnamed, the game would save into the shared
    /// folder: refused, whoever made the file, and the file left alone.
    #[test]
    fn a_cpc_game_whose_own_file_retroarch_would_not_read_is_not_started() {
        let edited =
            format!("{KEYBOARD}savefile_directory = \"{CPC_HOME}\"\nvideo_scale = \"3\"\n");
        for later in [
            format!("{CPC_NAMED}auto_overrides_enable = \"false\"\n"),
            NAMED.to_string(),
        ] {
            for keyboard in [true, false] {
                let player = Player::new(CPC_NAMED);
                if keyboard {
                    player.choose("cpc", pick(Controls::Keyboard, false));
                }
                player.launch_cpc("cpc", "cap32").unwrap();
                // The player's own now, saves still sent to the copy.
                fs::write(player.cpc_file(), &edited).unwrap();
                player.launch_cpc("cpc", "cap32").unwrap();
                fs::write(player.dir.path().join("retroarch.cfg"), &later).unwrap();
                let refused = player.launch_cpc("cpc", "cap32").unwrap_err();
                assert!(refused.contains("saves could not be kept"), "{refused}");
                assert_eq!(fs::read_to_string(player.cpc_file()).unwrap(), edited);
            }
        }
    }

    #[test]
    fn a_joystick_game_gets_the_left_stick_as_its_d_pad_and_nothing_else() {
        let player = Player::new(NAMED);
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), STICK);
        // No copy of the core's options: the player's own stay in use.
        assert!(player.text("opt").is_none());
        // Both players' sticks, forced past VICE's own use of the stick.
        for player_number in [1, 2] {
            let name = format!("input_player{player_number}_analog_dpad_mode");
            assert_eq!(value(STICK, &name).unwrap(), "3");
        }
        assert_eq!(
            value(STICK, "input_axis_threshold").unwrap(),
            format!("{STICK_THRESHOLD:.6}")
        );
        player.unchanged(NAMED);
    }

    #[test]
    fn keyboard_and_joystick_each_take_the_others_file_away() {
        let player = Player::new(NAMED);
        // Controls alone: a chosen screen would rightly add the options file.
        let pick = |controls| Choice {
            controls: Some(controls),
            ..Choice::default()
        };
        player.choose("other", pick(Controls::Joystick));
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), STICK);
        player.choose("other", pick(Controls::Keyboard));
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        player.choose("other", Choice::default());
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), STICK);
        let made = player.store("other").play().unwrap().made;
        assert_eq!(made, vec![(player.file("cfg"), FileState::AsMade)]);
        // Changed in RetroArch since: the player's, and left.
        fs::write(player.file("cfg"), "video_smooth = \"true\"\n").unwrap();
        player.choose("other", pick(Controls::Keyboard));
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), "video_smooth = \"true\"\n");
        player.unchanged(NAMED);
    }

    #[test]
    fn the_stick_is_left_alone_where_it_is_analogue_or_would_stay_for_every_game() {
        // Paddles or a mouse on the port: the stick is theirs.
        let player = Player::new(NAMED);
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), STICK);
        let paddles = format!("{OPTIONS}vice_joyport_type = \"3\"\n");
        fs::write(
            player.dir.path().join("config/VICE x128/VICE x128.opt"),
            &paddles,
        )
        .unwrap();
        player.launch("other").unwrap();
        assert!(player.text("cfg").is_none());
        // Never a reason not to play, chosen or not.
        for settings in [
            FULL.to_string(),
            format!("{NAMED}auto_overrides_enable = \"false\"\n"),
        ] {
            let player = Player::new(&settings);
            for choice in [Choice::default(), pick(Controls::Joystick, false)] {
                player.choose("other", choice);
                player.launch("other").unwrap();
                assert!(player.text("cfg").is_none());
            }
            player.unchanged(&settings);
        }
    }

    #[test]
    fn paddles_set_for_the_game_or_its_folder_keep_the_stick_analogue() {
        let paddles = format!("{OPTIONS}vice_joyport_type = \"3\"\n");
        // RetroArch reads the game's own options, then its folder's.
        for own in ["Game", COPY] {
            let player = Player::new(NAMED);
            player.launch("other").unwrap();
            assert_eq!(player.text("cfg").unwrap(), STICK);
            let file = player
                .dir
                .path()
                .join(format!("config/VICE x128/{own}.opt"));
            fs::write(&file, &paddles).unwrap();
            player.launch("other").unwrap();
            assert!(player.text("cfg").is_none(), "{own}");
            // A joystick there again: the stick is the joystick again.
            fs::write(&file, OPTIONS).unwrap();
            player.launch("other").unwrap();
            assert_eq!(player.text("cfg").unwrap(), STICK);
            player.unchanged(NAMED);
        }
        // Not read when RetroArch is set not to load them.
        let settings = format!("{NAMED}game_specific_options = \"false\"\n");
        let player = Player::new(&settings);
        let file = player.dir.path().join("config/VICE x128/Game.opt");
        fs::write(&file, &paddles).unwrap();
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), STICK);
        player.unchanged(&settings);
    }

    #[test]
    fn a_games_own_options_come_first_and_nothing_is_set_beside_them() {
        let player = Player::new(FULL);
        let own = player.dir.path().join("config/VICE x128/Game.opt");
        fs::write(&own, OPTIONS).unwrap();
        player.choose(
            "other",
            Choice {
                port: Some(1),
                ..Choice::default()
            },
        );
        player.launch("other").unwrap();
        assert!(player.text("opt").is_none());
        assert_eq!(fs::read_to_string(&own).unwrap(), OPTIONS);
        // Gone: the chosen port is set in the copy's own file.
        fs::remove_file(&own).unwrap();
        player.launch("other").unwrap();
        assert_eq!(value(&player.text("opt").unwrap(), PORT).unwrap(), "1");
        player.unchanged(FULL);
    }

    #[test]
    fn a_games_own_options_are_shown_with_what_they_set_and_never_changed() {
        let player = Player::new(FULL);
        let own = player.dir.path().join("config/VICE x128/Game.opt");
        let text = format!("{OPTIONS}{PORT} = \"1\"\n").replace("VICII", "VDC");
        fs::write(&own, &text).unwrap();
        // Not known before the game is played.
        assert_eq!(player.store("other").play().unwrap().game_options, None);
        player.choose(
            "other",
            Choice {
                port: Some(2),
                columns_80: Some(false),
                ..Choice::default()
            },
        );
        player.launch("other").unwrap();
        let shown = player.store("other").play().unwrap().game_options;
        assert_eq!(
            shown,
            Some(GameOptions {
                path: own.clone(),
                columns_80: Some(true),
                port: Some(1),
            })
        );
        assert_eq!(fs::read_to_string(&own).unwrap(), text);
        // Removed in RetroArch: no longer shown, and the choice is set.
        fs::remove_file(&own).unwrap();
        assert_eq!(player.store("other").play().unwrap().game_options, None);
        player.launch("other").unwrap();
        assert_eq!(player.store("other").play().unwrap().game_options, None);
        assert_eq!(value(&player.text("opt").unwrap(), PORT).unwrap(), "2");
        player.unchanged(FULL);
    }

    /// Owner decision 2026-12-03 (B17): where the RetroArch settings and core
    /// Play would use are known, the game's own options are found before it
    /// is first played: the same file the launch then finds.
    #[test]
    fn a_games_own_options_are_found_before_it_is_first_played() {
        let player = Player::new(FULL);
        let settings = Settings::at(&player.dir.path().join("retroarch.cfg"), None).unwrap();
        let content = Path::new("/games/Game.d64");
        let before = |core: &str| game_options_before_play_with(&settings, content, core);
        assert_eq!(before("vice_x128_libretro"), None, "none there yet");
        let own = player.dir.path().join("config/VICE x128/Game.opt");
        let text = format!("{OPTIONS}{PORT} = \"1\"\n").replace("VICII", "VDC");
        fs::write(&own, &text).unwrap();
        let expected = Some(GameOptions {
            path: own.clone(),
            columns_80: Some(true),
            port: Some(1),
        });
        assert_eq!(before("vice_x128_libretro"), expected);
        assert_eq!(before("vice_x128"), expected, "the planner's stem");
        // Another core's folder, or one EmuWiz does not set up: not this file.
        assert_eq!(before("vice_x64sc"), None);
        assert_eq!(before("snes9x"), None);
        // The launch finds the same, and the file is only read.
        assert_eq!(player.store("other").play().unwrap().game_options, None);
        player.launch("other").unwrap();
        assert_eq!(player.store("other").play().unwrap().game_options, expected);
        assert_eq!(fs::read_to_string(&own).unwrap(), text);
    }

    #[test]
    fn a_chosen_port_is_set_for_the_game_and_given_back_after() {
        let player = Player::new(NAMED);
        let port = || value(&player.text("opt").unwrap(), PORT);
        let with_port = |port| Choice {
            port: Some(port),
            ..Choice::default()
        };
        player.choose("other", with_port(1));
        player.launch("other").unwrap();
        let options = player.text("opt").unwrap();
        assert!(options.contains("vice_autostart = \"enabled\""));
        assert_eq!(port().unwrap(), "1");
        // The screen was not chosen, so it is the core's own as it was.
        assert_eq!(value(&options, SCREEN).unwrap(), "VICII");
        player.choose("other", with_port(2));
        player.launch("other").unwrap();
        assert_eq!(port().unwrap(), "2");
        // Taken back: the core's own, which VICE starts with as port 2.
        player.choose("other", with_port(1));
        player.launch("other").unwrap();
        player.choose("other", Choice::default());
        player.launch("other").unwrap();
        assert_eq!(port().unwrap(), "2");
        // Only ports 1 and 2 are ever set.
        player.choose("other", with_port(3));
        assert_eq!(player.store("other").play().unwrap().port(), None);
        player.unchanged(NAMED);
    }

    #[test]
    fn a_record_from_before_options_keeps_its_screen() {
        let player = Player::new(FULL);
        let store = player.store("other");
        fs::create_dir_all(store.file.parent().unwrap()).unwrap();
        let old = format!("{{\"game\":\"/games/Game.d64\",\"screens\":{{\"{COPY}\":true}}}}");
        fs::write(&store.file, old).unwrap();
        let kept = store.read().unwrap();
        assert!(kept.screens.is_empty());
        assert_eq!(kept.options[COPY][SCREEN], "VDC");
    }

    /// The eight directions a stick gives, by the angle it is pushed at.
    fn directions(threshold: f32, push: f32, degrees: f32) -> (bool, bool) {
        let (sin, cos) = degrees.to_radians().sin_cos();
        (
            (push * cos).abs() > threshold,
            (push * sin).abs() > threshold,
        )
    }

    #[test]
    fn all_eight_directions_are_equally_wide_and_a_resting_stick_presses_nothing() {
        // The width of a diagonal at a full push, in tenths of a degree.
        let diagonal = |threshold: f32| {
            (0..900)
                .filter(|tenth| directions(threshold, 1.0, *tenth as f32 / 10.0) == (true, true))
                .count()
        };
        assert!((diagonal(STICK_THRESHOLD) as i32 - 450).abs() <= 2);
        // RetroArch's own 0.5 leaves a diagonal two-thirds as wide.
        assert!((diagonal(0.5) as i32 - 300).abs() <= 2);
        // A cardinal direction between two diagonals is as wide, 45 degrees.
        let straight = (0..900)
            .filter(|tenth| directions(STICK_THRESHOLD, 1.0, *tenth as f32 / 10.0) == (true, false))
            .count();
        assert!((straight as i32 - 225).abs() <= 2);
        // An Xbox stick at rest drifts by under 0.1: nothing is pressed.
        for degrees in (0..360).step_by(5) {
            assert_eq!(
                directions(STICK_THRESHOLD, 0.1, degrees as f32),
                (false, false)
            );
        }
        // A firm half push is already a direction.
        assert_eq!(directions(STICK_THRESHOLD, 0.5, 0.0), (true, false));
    }
}
