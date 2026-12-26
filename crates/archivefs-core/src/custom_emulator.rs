//! Emulators the player registers themselves (a custom build, or one EmuWiz
//! does not know): one more candidate in the ordinary emulator choice, never a
//! separate subsystem.
//!
//! Stored in `custom_emulators.json` in EmuWiz's settings folder, written
//! whole and then renamed over the old file. A registered emulator is never
//! picked automatically: it starts only when the player chose it (the saved
//! choice id is [`choice_id`], `custom:<id>`). EmuWiz does not know where it
//! keeps saves, cheats or settings, so it never backs them up, restores them
//! or updates it; the card says so once ([`NOT_KNOWN_SENTENCE`]).
//!
//! The launch arguments are a list: `{game}` is replaced by the game's path
//! as exactly one argument. Nothing goes through a shell and the entry adds
//! nothing to the environment.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The one sentence a custom emulator's card says about what EmuWiz cannot do.
pub const NOT_KNOWN_SENTENCE: &str = "EmuWiz doesn't know where this emulator keeps its saves, cheats or settings, so it can't back them up, restore them or update it.";

/// The placeholder that stands for the game's path in the arguments.
pub const GAME_PLACEHOLDER: &str = "{game}";

const FILE_NAME: &str = "custom_emulators.json";
const MOST_ENTRIES: usize = 64;

/// What is started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Program {
    Executable { path: PathBuf },
    Flatpak { app_id: String },
}

/// One registered emulator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEmulator {
    /// Stable id (a slug of the first name); the saved choice is `custom:<id>`.
    pub id: String,
    /// The player's name for it.
    pub name: String,
    /// The known emulator this is another copy of (it then joins that card);
    /// `None` for an emulator of its own.
    pub copy_of: Option<String>,
    pub program: Program,
    /// Platform ids it plays.
    pub systems: Vec<String>,
    /// File extensions it opens, lower case, without the dot.
    pub extensions: Vec<String>,
    /// Launch arguments; `{game}` appears exactly once.
    pub arguments: Vec<String>,
    /// Where it keeps its settings, if the player said (shown only).
    pub settings_folder: Option<PathBuf>,
    /// The player says it uses the same folders as `copy_of`. Default no: it
    /// then inherits none of that emulator's saves or settings handling.
    pub same_folders: bool,
}

/// The choice id the saved choice uses for a custom emulator.
#[must_use]
pub fn choice_id(id: &str) -> String {
    format!("custom:{id}")
}

impl CustomEmulator {
    /// "Executable" or "Flatpak", for the card's "Starts: ..." line.
    #[must_use]
    pub fn program_kind(&self) -> &'static str {
        match self.program {
            Program::Executable { .. } => "executable",
            Program::Flatpak { .. } => "Flatpak",
        }
    }

    /// The card grouping key: the known emulator it is a copy of, else itself.
    #[must_use]
    pub fn group_key(&self) -> &str {
        self.copy_of.as_deref().unwrap_or(&self.id)
    }

    /// The systems in the platform registry's own names, comma-separated.
    #[must_use]
    pub fn systems_text(&self) -> String {
        self.systems
            .iter()
            .map(|id| {
                crate::platform::platform_by_id(id)
                    .map_or_else(|| id.clone(), |platform| platform.display_name.to_owned())
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Whether it plays `platform_id` and (when it names file types) opens
    /// `extension`.
    #[must_use]
    pub fn offered_for(&self, platform_id: &str, extension: &str) -> bool {
        self.systems.iter().any(|system| system == platform_id)
            && (self.extensions.is_empty()
                || self
                    .extensions
                    .iter()
                    .any(|own| own.eq_ignore_ascii_case(extension)))
    }

    /// The program and arguments for `game`: `{game}` becomes exactly one
    /// argument. No shell; nothing else is added.
    #[must_use]
    pub fn command_for(&self, game: &Path) -> (String, Vec<std::ffi::OsString>) {
        let mut args: Vec<std::ffi::OsString> = Vec::new();
        let program = match &self.program {
            Program::Executable { path } => path.to_string_lossy().into_owned(),
            Program::Flatpak { app_id } => {
                args.push("run".into());
                args.push(app_id.into());
                "flatpak".to_owned()
            }
        };
        for argument in &self.arguments {
            if argument == GAME_PLACEHOLDER {
                args.push(game.as_os_str().to_owned());
            } else {
                args.push(argument.into());
            }
        }
        (program, args)
    }
}

/// What the player typed, as text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub name: String,
    pub copy_of: Option<String>,
    /// A program path, or a Flatpak application id (`org.example.App`).
    pub program: String,
    pub program_is_flatpak: bool,
    pub systems: Vec<String>,
    /// Comma- or space-separated.
    pub extensions: String,
    pub arguments: Vec<String>,
    pub settings_folder: Option<PathBuf>,
    pub same_folders: bool,
}

/// What validation may look at, injected so a test needs no real machine.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    /// EmuWiz's own folders: a program inside them is refused.
    pub own_folders: Vec<PathBuf>,
    /// Game folders: a program inside them is refused.
    pub game_folders: Vec<PathBuf>,
    /// Installed Flatpak ids.
    pub flatpaks: Vec<String>,
    /// Known emulator ids a custom copy may name as `copy_of`.
    pub known_emulators: Vec<String>,
}

impl Rules {
    /// EmuWiz's own folders from the settings; the rest from the caller.
    #[must_use]
    pub fn with_own_folders(mut self) -> Self {
        for folder in [crate::app_dirs::config_dir(), crate::app_dirs::data_dir()]
            .into_iter()
            .flatten()
        {
            self.own_folders.push(folder);
        }
        self
    }
}

/// One plain sentence per field the form shows under it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldErrors {
    pub name: Option<String>,
    pub program: Option<String>,
    pub systems: Option<String>,
    pub arguments: Option<String>,
}

impl FieldErrors {
    fn any(&self) -> bool {
        self.name.is_some()
            || self.program.is_some()
            || self.systems.is_some()
            || self.arguments.is_some()
    }
}

/// A checked entry, ready to be shown back in full and saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Valid(CustomEmulator);

impl Valid {
    #[must_use]
    pub fn emulator(&self) -> &CustomEmulator {
        &self.0
    }

    /// The plain lines "shown back in full before saving".
    #[must_use]
    pub fn summary(&self) -> Vec<String> {
        let emulator = &self.0;
        let mut lines = vec![format!("Name: {}", emulator.name)];
        match &emulator.program {
            Program::Executable { path } => lines.push(format!("Program: {}", path.display())),
            Program::Flatpak { app_id } => lines.push(format!("Flatpak: {app_id}")),
        }
        if let Some(known) = &emulator.copy_of {
            lines.push(format!("Another copy of: {known}"));
        }
        lines.push(format!("Systems: {}", emulator.systems_text()));
        lines.push(if emulator.extensions.is_empty() {
            "File types: any the systems use".to_owned()
        } else {
            format!("File types: {}", emulator.extensions.join(", "))
        });
        lines.push(format!("Arguments: {}", emulator.arguments.join(" ")));
        if let Some(folder) = &emulator.settings_folder {
            lines.push(format!("Settings folder: {}", folder.display()));
        }
        lines.push(NOT_KNOWN_SENTENCE.to_owned());
        lines
    }
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            out.push(character.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn inside(path: &Path, folder: &Path) -> bool {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    path.starts_with(folder)
}

/// Whether `path` is a regular file that can be run.
#[must_use]
pub fn is_runnable_program(path: &Path) -> bool {
    is_executable_file(path)
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn valid_app_id(id: &str) -> bool {
    id.split('.').count() >= 3
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// Checks `draft` against `rules` and `existing` (ids already used). Returns
/// the checked entry, or one plain sentence per field that is wrong.
///
/// # Errors
/// [`FieldErrors`] with a sentence for each field that needs changing.
pub fn validate(
    draft: &Draft,
    rules: &Rules,
    existing: &[CustomEmulator],
) -> Result<Valid, FieldErrors> {
    let mut errors = FieldErrors::default();
    let name = draft.name.trim();
    if name.is_empty() {
        errors.name = Some("Give it a name.".into());
    } else if slug(name).is_empty() {
        errors.name = Some("Use at least one letter or number in the name.".into());
    } else if existing.len() >= MOST_ENTRIES {
        errors.name = Some("That is as many emulators as EmuWiz keeps; remove one first.".into());
    }

    let program = if draft.program_is_flatpak {
        let id = draft.program.trim();
        if !valid_app_id(id) {
            errors.program =
                Some("A Flatpak id looks like org.example.App; check how it is written.".into());
        } else if !rules.flatpaks.iter().any(|installed| installed == id) {
            errors.program = Some(format!("{id} is not installed as a Flatpak here."));
        }
        Program::Flatpak {
            app_id: id.to_owned(),
        }
    } else {
        let path = PathBuf::from(draft.program.trim());
        if draft.program.trim().is_empty() {
            errors.program = Some("Choose the emulator's program.".into());
        } else if !path.is_absolute() {
            errors.program = Some("Give the whole path of the program.".into());
        } else if !is_executable_file(&path) {
            errors.program = Some(
                "That is not a program file you can run (it must exist, be a file and be runnable)."
                    .into(),
            );
        } else if rules.own_folders.iter().any(|own| inside(&path, own)) {
            errors.program = Some("A program inside EmuWiz's own folders can't be used.".into());
        } else if rules.game_folders.iter().any(|games| inside(&path, games)) {
            errors.program = Some("A program inside a game folder can't be used.".into());
        }
        Program::Executable { path }
    };

    if draft.systems.is_empty() {
        errors.systems = Some("Choose at least one system it plays.".into());
    } else if let Some(unknown) = draft
        .systems
        .iter()
        .find(|id| crate::platform::platform_by_id(id).is_none())
    {
        errors.systems = Some(format!("EmuWiz doesn't know the system \"{unknown}\"."));
    }

    let places = draft
        .arguments
        .iter()
        .filter(|argument| argument.as_str() == GAME_PLACEHOLDER)
        .count();
    let embedded = draft.arguments.iter().any(|argument| {
        argument.as_str() != GAME_PLACEHOLDER && argument.contains(GAME_PLACEHOLDER)
    });
    errors.arguments = match (places, embedded) {
        (_, true) => Some("Put {game} on its own, as one argument, not inside other text.".into()),
        (0, false) => Some("Add {game} once, where the game's file goes.".into()),
        (1, false) => None,
        _ => Some("{game} may appear only once.".into()),
    };
    if errors.name.is_none()
        && let Some(copy) = &draft.copy_of
        && !rules.known_emulators.iter().any(|known| known == copy)
    {
        errors.name = Some(format!(
            "EmuWiz doesn't know an emulator called \"{copy}\"."
        ));
    }
    if errors.any() {
        return Err(errors);
    }

    let mut id = slug(name);
    let base = id.clone();
    let mut number = 2;
    while existing.iter().any(|other| other.id == id) {
        id = format!("{base}-{number}");
        number += 1;
    }
    let mut extensions: Vec<String> = draft
        .extensions
        .split([',', ' ', ';'])
        .map(|part| part.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    extensions.dedup();
    Ok(Valid(CustomEmulator {
        id,
        name: name.to_owned(),
        copy_of: draft.copy_of.clone(),
        program,
        systems: draft.systems.clone(),
        extensions,
        arguments: draft.arguments.clone(),
        settings_folder: draft.settings_folder.clone(),
        same_folders: draft.same_folders && draft.copy_of.is_some(),
    }))
}

fn file() -> Option<PathBuf> {
    crate::app_dirs::config_path(FILE_NAME).ok()
}

fn read_at(file: &Path) -> Result<Vec<CustomEmulator>, String> {
    match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|_| "The list of your own emulators can't be read.".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err("The list of your own emulators can't be read.".to_owned()),
    }
}

/// Written whole, flushed, then renamed over the old file.
fn write_at(file: &Path, list: &[CustomEmulator]) -> std::io::Result<()> {
    use std::io::Write;
    let text = serde_json::to_string_pretty(list).map_err(std::io::Error::other)?;
    let part = file.with_extension("json.part");
    let mut out = std::fs::File::create(&part)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&part, file)
}

/// Every registered emulator. An unreadable list is an error the page says in
/// words (nothing is then shown as registered and nothing is written over it).
///
/// # Errors
/// When the file exists and cannot be read.
pub fn list() -> Result<Vec<CustomEmulator>, String> {
    match file() {
        Some(file) => read_at(&file),
        None => Err("EmuWiz could not find its settings folder.".to_owned()),
    }
}

/// Saves a checked entry.
///
/// # Errors
/// When the list cannot be read or written.
pub fn save(valid: &Valid) -> Result<(), String> {
    let file = file().ok_or("EmuWiz could not find its settings folder.")?;
    save_at(&file, valid)
}

fn save_at(file: &Path, valid: &Valid) -> Result<(), String> {
    let mut list = read_at(file)?;
    list.retain(|other| other.id != valid.0.id);
    list.push(valid.0.clone());
    write_at(file, &list).map_err(|_| "EmuWiz could not save your emulator.".to_owned())
}

/// Removes an entry and returns how many games had it as their saved choice
/// ([`choice_id`]): those games are held with the three ways until the player
/// chooses again; no other emulator takes their place.
///
/// # Errors
/// When the list cannot be read or written.
pub fn remove(id: &str, games_choosing_it: impl FnOnce(&str) -> usize) -> Result<usize, String> {
    let file = file().ok_or("EmuWiz could not find its settings folder.")?;
    remove_at(&file, id, games_choosing_it)
}

fn remove_at(
    file: &Path,
    id: &str,
    games_choosing_it: impl FnOnce(&str) -> usize,
) -> Result<usize, String> {
    let mut list = read_at(file)?;
    let before = list.len();
    list.retain(|other| other.id != id);
    if list.len() == before {
        return Ok(0);
    }
    let held = games_choosing_it(&choice_id(id));
    write_at(file, &list).map_err(|_| "EmuWiz could not remove your emulator.".to_owned())?;
    Ok(held)
}

/// How many games (and systems) have this registered emulator as their saved
/// choice: what removing it would leave held until the player chooses again.
/// An unreadable choices file counts as none; removal still leaves those games
/// held, never moved to another emulator.
#[must_use]
pub fn games_choosing(id: &str) -> usize {
    let Ok(path) = crate::launch::launch_choice::default_launch_preferences_path() else {
        return 0;
    };
    games_choosing_at(&path, id)
}

fn games_choosing_at(path: &Path, id: &str) -> usize {
    let wanted =
        crate::launch::launch_choice::launch_option_id(&crate::launch::LaunchTarget::Standalone {
            adapter_id: crate::launch::CUSTOM_STANDALONE_ADAPTER,
            profile_id: choice_id(id),
            profile_path: None,
        });
    crate::launch::launch_choice::load_launch_preferences_at(path)
        .map(|saved| saved.iter().filter(|p| p.option_id == wanted).count())
        .unwrap_or(0)
}

static NAMES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// The player's name for the registered emulator with this choice id, as last
/// read by [`profile_inputs_for`]. Never touches the disk.
#[must_use]
pub fn display_name(choice_id: &str) -> Option<String> {
    NAMES
        .lock()
        .ok()?
        .iter()
        .find(|(id, _)| id == choice_id)
        .map(|(_, name)| name.clone())
}

/// The registered emulators as candidates for the planner: one standalone
/// profile each, adapter `custom`, profile id `custom:<id>`. `present` says
/// whether the program is there (a gone one is a candidate the planner blocks,
/// which holds a game that chose it; no other emulator takes its place).
#[must_use]
pub fn profile_inputs_for(
    all: &[CustomEmulator],
    platform_id: &str,
    extension: &str,
    present: impl Fn(&CustomEmulator) -> bool,
) -> Vec<crate::launch::StandaloneProfileInput> {
    // The window shows the player's name for a candidate without reading the
    // disk: the background step that builds the inputs leaves the names here.
    if let Ok(mut names) = NAMES.lock() {
        *names = all
            .iter()
            .map(|e| (choice_id(&e.id), e.name.clone()))
            .collect();
    }
    candidates_for(all, platform_id, extension)
        .into_iter()
        .map(|emulator| crate::launch::StandaloneProfileInput {
            adapter_id: crate::launch::CUSTOM_STANDALONE_ADAPTER,
            profile_id: choice_id(&emulator.id),
            profile_path: match &emulator.program {
                Program::Executable { path } => Some(path.clone()),
                Program::Flatpak { .. } => None,
            },
            eligible: present(&emulator),
            firmware: crate::launch::FirmwareReadiness::NotRequired,
        })
        .collect()
}

/// The registered emulators that offer `platform_id` for a file of
/// `extension`: more candidates for the ordinary list, never the automatic one.
#[must_use]
pub fn candidates_for(
    all: &[CustomEmulator],
    platform_id: &str,
    extension: &str,
) -> Vec<CustomEmulator> {
    all.iter()
        .filter(|emulator| emulator.offered_for(platform_id, extension))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn program(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn draft(program: &Path) -> Draft {
        Draft {
            name: "My Build".into(),
            program: program.display().to_string(),
            systems: vec!["NES".into()],
            extensions: ".NES, nez".into(),
            arguments: vec!["--fullscreen".into(), GAME_PLACEHOLDER.into()],
            ..Draft::default()
        }
    }

    #[test]
    fn a_good_entry_is_shown_back_in_full_and_the_game_is_one_argument() {
        let dir = tempfile::tempdir().unwrap();
        let exe = program(dir.path(), "emu");
        let valid = validate(&draft(&exe), &Rules::default(), &[]).unwrap();
        let emulator = valid.emulator();
        assert_eq!(emulator.id, "my-build");
        assert_eq!(emulator.extensions, ["nes", "nez"]);
        assert!(valid.summary().iter().any(|line| line.contains("My Build")));
        assert!(valid.summary().last().unwrap().contains("doesn't know"));
        // A game path with spaces and quotes stays ONE argument; no shell.
        let game = Path::new("/g/Super Game; rm -rf x.nes");
        let (program, args) = emulator.command_for(game);
        assert_eq!(program, exe.display().to_string());
        assert_eq!(args.len(), 2);
        assert_eq!(args[1], game.as_os_str());
    }

    #[test]
    fn each_wrong_field_says_so_in_its_own_words() {
        let dir = tempfile::tempdir().unwrap();
        let exe = program(dir.path(), "emu");
        let mut bad = draft(&exe);
        bad.name = " ".into();
        bad.program = "relative/emu".into();
        bad.systems.clear();
        bad.arguments = vec!["a".into()];
        let errors = validate(&bad, &Rules::default(), &[]).unwrap_err();
        assert!(errors.name.is_some() && errors.program.is_some());
        assert!(errors.systems.is_some() && errors.arguments.is_some());
        // {game} twice, or inside other text, is refused.
        for arguments in [
            vec![GAME_PLACEHOLDER.to_owned(), GAME_PLACEHOLDER.to_owned()],
            vec!["--rom={game}".to_owned()],
        ] {
            let mut again = draft(&exe);
            again.arguments = arguments;
            assert!(
                validate(&again, &Rules::default(), &[])
                    .unwrap_err()
                    .arguments
                    .is_some()
            );
        }
        // Not runnable, and inside EmuWiz's or a game folder: refused.
        let plain = dir.path().join("notes.txt");
        std::fs::write(&plain, b"x").unwrap();
        let mut not_runnable = draft(&plain);
        not_runnable.program = plain.display().to_string();
        assert!(
            validate(&not_runnable, &Rules::default(), &[])
                .unwrap_err()
                .program
                .is_some()
        );
        let own = Rules {
            own_folders: vec![dir.path().to_path_buf()],
            ..Rules::default()
        };
        assert!(
            validate(&draft(&exe), &own, &[])
                .unwrap_err()
                .program
                .is_some()
        );
        let games = Rules {
            game_folders: vec![dir.path().to_path_buf()],
            ..Rules::default()
        };
        assert!(
            validate(&draft(&exe), &games, &[])
                .unwrap_err()
                .program
                .is_some()
        );
        // A Flatpak must be installed.
        let mut flatpak = draft(&exe);
        flatpak.program_is_flatpak = true;
        flatpak.program = "org.example.Emu".into();
        assert!(
            validate(&flatpak, &Rules::default(), &[])
                .unwrap_err()
                .program
                .is_some()
        );
        let installed = Rules {
            flatpaks: vec!["org.example.Emu".into()],
            ..Rules::default()
        };
        let valid = validate(&flatpak, &installed, &[]).unwrap();
        let (program, args) = valid.emulator().command_for(Path::new("/g/a.nes"));
        assert_eq!(program, "flatpak");
        assert_eq!(args[0], "run");
        assert_eq!(args[1], "org.example.Emu");
    }

    #[test]
    fn saved_whole_listed_removed_and_never_automatic_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let exe = program(dir.path(), "emu");
        let file = dir.path().join(FILE_NAME);
        assert_eq!(read_at(&file).unwrap(), Vec::new());
        let valid = validate(&draft(&exe), &Rules::default(), &[]).unwrap();
        save_at(&file, &valid).unwrap();
        let all = read_at(&file).unwrap();
        assert_eq!(all.len(), 1);
        // Two with one name get two ids; no duplicate entry.
        let second = validate(&draft(&exe), &Rules::default(), &all).unwrap();
        assert_eq!(second.emulator().id, "my-build-2");
        // It is offered for its system and file type only.
        assert_eq!(candidates_for(&all, "NES", "nes").len(), 1);
        assert!(candidates_for(&all, "NES", "sfc").is_empty());
        assert!(candidates_for(&all, "SNES", "nes").is_empty());
        // Removing it reports the games that had chosen it; nothing else moves.
        let held = remove_at(&file, "my-build", |choice| {
            assert_eq!(choice, "custom:my-build");
            3
        })
        .unwrap();
        assert_eq!(held, 3);
        assert!(read_at(&file).unwrap().is_empty());
        // Games whose saved choice is this emulator are counted (one per game
        // or system); another emulator's choice and an unreadable file are not.
        let prefs = dir.path().join("prefs.json");
        std::fs::write(
            &prefs,
            br#"{"version":1,"preferences":[
{"scope":"game","platform_id":"NES","game_key":"a","option_id":"standalone/custom/custom:my-build"},
{"scope":"system","platform_id":"SNES","option_id":"standalone/custom/custom:my-build"},
{"scope":"game","platform_id":"NES","game_key":"b","option_id":"standalone/custom/custom:my-build-2"}]}"#,
        )
        .unwrap();
        assert_eq!(games_choosing_at(&prefs, "my-build"), 2);
        assert_eq!(games_choosing_at(&prefs, "my-build-2"), 1);
        assert_eq!(
            games_choosing_at(&dir.path().join("none.json"), "my-build"),
            0
        );
        // An unreadable list is said, never written over.
        std::fs::write(&file, b"{ not json").unwrap();
        assert!(read_at(&file).is_err());
        assert!(save_at(&file, &valid).is_err());
    }
}
