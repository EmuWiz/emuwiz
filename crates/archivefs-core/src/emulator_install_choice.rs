//! The installation the player picked for each emulator in Emulator Setup.
//!
//! One small file (`emulator_installation_choices.json`) in the EmuWiz config
//! folder, keyed by the emulator's lifecycle id. It is the single source every
//! page and every launch adapter reads for "which installation of this
//! emulator is in use?", so Emulator Setup, the Save Centre and Play cannot
//! disagree. It records a program path or a Flatpak app id only; no emulator
//! setting, save or game file is touched by choosing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::emulator_lifecycle::ExactBinding;

const FILE_NAME: &str = "emulator_installation_choices.json";

/// A chosen copy installed beside with its OWN settings and saves is kept in
/// this second file, never in [`FILE_NAME`]: dev.10.6 acts on the old file
/// and does not know the separation, so going back to it must find only
/// choices it understands. Readers see both laid over each other.
const SEPARATE_FILE_NAME: &str = "emulator_separate_choices.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Choice {
    Path { path: PathBuf },
    Flatpak { app_id: String },
}

impl Choice {
    /// The choice that selects exactly this installation.
    #[must_use]
    pub fn for_binding(binding: &ExactBinding) -> Option<Self> {
        match binding {
            ExactBinding::NativeExecutable { path }
            | ExactBinding::PortableExecutable { path }
            | ExactBinding::UnknownExternal { path } => Some(Self::Path { path: path.clone() }),
            ExactBinding::ManagedInstall {
                executable_path, ..
            } => Some(Self::Path {
                path: executable_path.clone(),
            }),
            ExactBinding::FlatpakApp { app_id } => Some(Self::Flatpak {
                app_id: app_id.clone(),
            }),
        }
    }

    /// Whether this choice names that installation, however it was classified.
    #[must_use]
    pub fn selects(&self, binding: &ExactBinding) -> bool {
        Self::for_binding(binding).as_ref() == Some(self)
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path { path } => Some(path),
            Self::Flatpak { .. } => None,
        }
    }
}

/// The two layers of saved choices: the old file (what dev.10.6 acts on) and
/// the separate-copy file laid over it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layers {
    pub old: BTreeMap<String, Choice>,
    pub separate: BTreeMap<String, Choice>,
}

impl Layers {
    /// What readers see: the separate choice wins over the old one.
    #[must_use]
    pub fn overlaid(&self) -> BTreeMap<String, Choice> {
        let mut all = self.old.clone();
        all.extend(self.separate.clone());
        all
    }
}

/// Reads both files. A missing file is no choices; either one unreadable is
/// an error (Play guesses nothing).
pub fn load_layers_checked(old: &Path, separate: &Path) -> Result<Layers, UnreadableChoices> {
    Ok(Layers {
        old: load_checked(old)?,
        separate: load_checked(separate)?,
    })
}

/// Saves what changed between `before` and `after`: the OLD file first (and
/// only when its layer changed), then the separate file. A separate file that
/// never existed is not created for nothing.
pub fn save_layers_changed(
    old_file: &Path,
    separate_file: &Path,
    before: &Layers,
    after: &Layers,
) -> std::io::Result<()> {
    if before.old != after.old {
        save_at(old_file, &after.old)?;
    }
    if before.separate != after.separate && (!after.separate.is_empty() || separate_file.exists()) {
        save_at(separate_file, &after.separate)?;
    }
    Ok(())
}

static CACHE: Mutex<Option<Layers>> = Mutex::new(None);

/// The kept copy of each unreadable choices file: `[old file, separate file]`.
static KEPT: Mutex<[Option<PathBuf>; 2]> = Mutex::new([None, None]);

/// The separate-choices file could not be read (the old one may be fine).
static SEPARATE_UNREADABLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Raised on every change to what the saved choices say (a choice saved,
/// forgotten, started afresh, or first read). A page that remembers an
/// answer worked out from a choice keys it on this number, so it never
/// reads the choices file or the chosen program to learn that the choice
/// changed.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The number of the saved choices as they stand now; see [`GENERATION`].
/// Read it BEFORE the choice it is to stand for: a choice saved in between is
/// then kept under the older number, which nobody asks for again.
#[cfg(not(any(test, feature = "test-support")))]
#[must_use]
pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Test builds: a test's choices are its own thread's, and so is their number.
/// A choice made by a test running beside it is no change here.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn generation() -> u64 {
    TEST_GENERATION.get()
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

fn choices_changed() {
    #[cfg(any(test, feature = "test-support"))]
    TEST_GENERATION.set(TEST_GENERATION.get() + 1);
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Puts `layers` in place and raises `number`, in that order and under the
/// lock `cache` is held by: whoever reads the new number finds the new choice.
fn put_in_place(cache: &mut Option<Layers>, layers: Layers, number: &std::sync::atomic::AtomicU64) {
    *cache = Some(layers);
    number.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[must_use]
/// The saved choices, or an empty map when there are none or the file cannot
/// be read. Prefer [`load_checked`], which tells the two apart.
pub fn load_at(file: &Path) -> BTreeMap<String, Choice> {
    load_checked(file).unwrap_or_default()
}

/// The choices file exists but cannot be read as choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableChoices;

/// The saved choices. A missing file is no choices; a file that exists but
/// cannot be read or parsed is an error, never silently "no choices".
pub fn load_checked(file: &Path) -> Result<BTreeMap<String, Choice>, UnreadableChoices> {
    match std::fs::read_to_string(file) {
        // Keys are matched in lower case everywhere; a file written or edited by
        // hand with `"Amiberry"` must not silently choose nothing.
        Ok(text) => serde_json::from_str::<BTreeMap<String, Choice>>(&text)
            .map(|choices| {
                choices
                    .into_iter()
                    .map(|(name, choice)| (name.to_ascii_lowercase(), choice))
                    .collect()
            })
            .map_err(|_| UnreadableChoices),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(_) => Err(UnreadableChoices),
    }
}

/// Copies an unreadable choices file aside, never over an earlier copy, and
/// returns where it went. The original stays where it is.
pub fn keep_unreadable_copy(file: &Path) -> Option<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let name = file.file_name()?.to_string_lossy().into_owned();
    let copy = file.with_file_name(format!("{name}.unreadable-{stamp}"));
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&copy)
        .ok()?;
    let mut source = std::fs::File::open(file).ok()?;
    std::io::copy(&mut source, &mut target).ok()?;
    target.sync_all().ok()?;
    Some(copy)
}

/// Writes the choices so a crash leaves either the old file or the new one:
/// the new text is flushed to disk before it replaces the old file.
pub fn save_at(file: &Path, choices: &BTreeMap<String, Choice>) -> std::io::Result<()> {
    use std::io::Write;
    let text = serde_json::to_string_pretty(choices).map_err(std::io::Error::other)?;
    let temporary = file.with_extension("json.part");
    let mut part = std::fs::File::create(&temporary)?;
    part.write_all(text.as_bytes())?;
    part.sync_all()?;
    drop(part);
    std::fs::rename(&temporary, file)?;
    if let Some(folder) = file.parent()
        && let Ok(folder) = std::fs::File::open(folder)
    {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// After the player has been told about an unreadable choices file and a
/// copy of it is kept, starts a new choices file from the choices made in
/// this run. Refused, with the reason in plain words, when no copy could be
/// kept, the settings folder cannot be found, or the new file cannot be
/// saved; the choices then stay unreadable, so Play still guesses nothing.
pub fn start_fresh_choices() -> Result<(), String> {
    if unreadable_choices_file().is_none() {
        return Ok(());
    }
    let (Ok(old_file), Ok(separate_file)) = (
        crate::app_dirs::config_path(FILE_NAME),
        crate::app_dirs::config_path(SEPARATE_FILE_NAME),
    ) else {
        return Err(
            "EmuWiz could not find its settings folder, so it cannot save your choices.".into(),
        );
    };
    let mut kept = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if kept.iter().all(Option::is_none) {
        return Err(
            "EmuWiz could not tell which choices file to start afresh, so it will not save over anything."
                .into(),
        );
    }
    // The choices made in this run, each layer into its own file (never the
    // laid-over map into the old one); no lock is held while they are saved.
    let layers = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .unwrap_or_default();
    // Each unreadable file needs its own kept copy first; a file whose copy
    // could not be made is never saved over, and one repaired file does not
    // clear the other's refusal.
    for (index, file, layer) in [
        (0, &old_file, &layers.old),
        (1, &separate_file, &layers.separate),
    ] {
        let Some(copy) = kept[index].clone() else {
            continue;
        };
        if &copy == file {
            return Err(
                "EmuWiz could not keep a copy of the old choices file, so it will not save over it."
                    .into(),
            );
        }
        save_at(file, layer)
            .map_err(|error| format!("EmuWiz could not save your choices: {error}."))?;
        kept[index] = None;
    }
    *UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = kept.iter().flatten().next().cloned();
    SEPARATE_UNREADABLE.store(kept[1].is_some(), std::sync::atomic::Ordering::Relaxed);
    drop(kept);
    choices_changed();
    Ok(())
}

/// Set when the choices file could not be read: the player is told, and no
/// save may replace it until they have dealt with it.
static UNREADABLE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// When the saved choices could not be read: where a copy of that file was
/// kept (or the file itself, if no copy could be made; an empty path when
/// EmuWiz's settings folder itself could not be found). EmuWiz never saves
/// over the file, and Play starts no copy whose choice it cannot read.
#[must_use]
pub fn unreadable_choices_file() -> Option<PathBuf> {
    UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The one sentence shown wherever Play or a page refuses because the
/// saved choices cannot be read: on cards, in launch blockers and on pages.
#[must_use]
pub fn choices_unreadable_sentence(display_name: &str, kept_copy: &Path) -> String {
    if kept_copy.as_os_str().is_empty() {
        format!(
            "EmuWiz could not find where your saved emulator choices are kept, so it will not guess which {display_name} to use. Open Emulator Setup."
        )
    } else {
        format!(
            "EmuWiz could not read your saved emulator choices (a copy is kept at {}), so it will not guess which {display_name} to use. Open Emulator Setup.",
            kept_copy.display()
        )
    }
}

/// [`unreadable_choices_file`] after the choices have been loaded once: the
/// one question every finder asks before trusting "nothing chosen".
#[must_use]
pub fn choices_unreadable() -> Option<PathBuf> {
    if let Some(in_memory) = in_memory_unreadable() {
        return in_memory;
    }
    let _ = all();
    unreadable_choices_file()
}

/// The words every card uses when the emulator copy the player chose cannot be
/// started, so one problem never gets two explanations (the launch card's
/// `CHOSEN_COPY_GONE` / `CHOSEN_COPY_NOT_READY` and the Amiga card).
pub const CHOSEN_COPY_GONE_TITLE: &str = "The emulator copy you chose can't be found";
pub const CHOSEN_COPY_NOT_READY_TITLE: &str = "The emulator copy you chose isn't ready to play yet";
pub const CHOSEN_COPY_AWAY_TITLE: &str =
    "The drive or folder with the emulator copy you chose isn't available";
pub const CHOSEN_COPY_AWAY_WHY: &str = "Your choice is kept for when it is back.";
pub const CHOSEN_COPY_WHY: &str = "EmuWiz will not start a different copy by itself, because it may keep other saves and settings. Your game file was found and is unchanged.";

fn key(emulator_id: &str) -> String {
    emulator_id.to_ascii_lowercase()
}

fn load_saved() -> Layers {
    choices_changed();
    // A settings folder that cannot be found is not "nothing chosen": the
    // player may have chosen a copy, so it is treated as unreadable (with
    // no copy kept) and Play guesses nothing.
    let (Ok(file), Ok(separate_file)) = (
        crate::app_dirs::config_path(FILE_NAME),
        crate::app_dirs::config_path(SEPARATE_FILE_NAME),
    ) else {
        *UNREADABLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(PathBuf::new());
        return Layers::default();
    };
    let mut layers = Layers::default();
    match load_checked(&file) {
        Ok(choices) => layers.old = choices,
        Err(UnreadableChoices) => {
            let kept = keep_unreadable_copy(&file).unwrap_or(file);
            KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner())[0] = Some(kept.clone());
            *UNREADABLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(kept);
        }
    }
    match load_checked(&separate_file) {
        Ok(choices) => layers.separate = choices,
        Err(UnreadableChoices) => {
            // The second file is unreadable: Play guesses nothing, and the
            // old file is not saved over either until this is dealt with.
            let kept = keep_unreadable_copy(&separate_file).unwrap_or(separate_file);
            SEPARATE_UNREADABLE.store(true, std::sync::atomic::Ordering::Relaxed);
            KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner())[1] = Some(kept.clone());
            let mut slot = UNREADABLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.is_none() {
                *slot = Some(kept);
            }
        }
    }
    layers
}

/// Every saved choice, keyed by lower-case emulator id.
#[must_use]
pub fn all() -> BTreeMap<String, Choice> {
    if let Some(choices) = in_memory_choices() {
        return choices;
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.get_or_insert_with(load_saved).overlaid()
}

/// The choice in the OLD layer only (what dev.10.6 would act on).
#[must_use]
pub fn old_layer_choice(emulator_id: &str) -> Option<Choice> {
    if let Some(old) = in_memory_old_layer() {
        return old.get(&key(emulator_id)).cloned();
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .get_or_insert_with(load_saved)
        .old
        .get(&key(emulator_id))
        .cloned()
}

/// The choice in the SEPARATE layer only: a copy installed beside with its
/// own settings and saves.
#[must_use]
pub fn separate_choice(emulator_id: &str) -> Option<Choice> {
    if let Some(separate) = in_memory_separate_layer() {
        return separate.get(&key(emulator_id)).cloned();
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .get_or_insert_with(load_saved)
        .separate
        .get(&key(emulator_id))
        .cloned()
}

#[must_use]
pub fn get(emulator_id: &str) -> Option<Choice> {
    all().remove(&key(emulator_id))
}

/// The program the player chose for this emulator (not a Flatpak).
#[must_use]
pub fn chosen_program(emulator_id: &str) -> Option<PathBuf> {
    get(emulator_id).and_then(|choice| choice.path().map(Path::to_path_buf))
}

/// The same, as the list an adapter's `explicit_executables` field takes. A
/// chosen link (an old name left beside a renamed AppImage) is the program it
/// leads to: finders and starters take real program files only.
#[must_use]
pub fn chosen_programs(emulator_id: &str) -> Vec<PathBuf> {
    chosen_program(emulator_id)
        .map(|path| link_target(&path).unwrap_or(path))
        .into_iter()
        .collect()
}

/// `explicit` with the chosen program, when it is a link, as the program it
/// leads to. Looks at the disk: for the finder on its worker, never where the
/// window only gathers what to ask.
#[must_use]
pub(crate) fn with_chosen_followed(emulator_id: &str, explicit: &[PathBuf]) -> Vec<PathBuf> {
    let chosen = chosen_program(emulator_id);
    explicit
        .iter()
        .map(|path| {
            (chosen.as_ref() == Some(path))
                .then(|| link_target(path))
                .flatten()
                .unwrap_or_else(|| path.clone())
        })
        .collect()
}

/// The program the link `path` leads to, when it is one and may be followed
/// ([`crate::path_alias::launcher_target`]).
fn link_target(path: &Path) -> Option<PathBuf> {
    crate::path_alias::launcher_target(path)
        .ok()
        .filter(|real| real != path)
}

/// Whether starting `found` starts what the player chose: the same program
/// ([`same_program`]), or the one the chosen link leads to now, as starting
/// the link itself would.
#[must_use]
pub fn starts_chosen(chosen: &Path, found: &Path) -> bool {
    same_program(chosen, found)
        || link_target(chosen).is_some_and(|real| same_program(&real, found))
}

/// Whether `path` is the program the player chose for `emulator_id`.
fn is_chosen_program(emulator_id: &str, path: &Path) -> bool {
    chosen_program(emulator_id).is_some_and(|chosen| starts_chosen(&chosen, path))
}

/// Whether `path`, one of an adapter's `explicit_executables`, was set by
/// hand outside the known places (an older program override, an
/// EmuWiz-managed copy, a test's exact path), which a finder types
/// `Explicit`. The program the player chose in Emulator Setup is not: the
/// choice only narrows which programs are offered ([`prefer_chosen`]) and
/// never changes a program's type. A chosen program keeps the type its
/// location gives it, and one found in no known place takes the type of the
/// emulator's ordinary settings folder, so it starts with the settings Play
/// would use without a choice. Typing it `Explicit` instead, which no
/// ordinary profile is, left a working copy unstartable once chosen.
#[must_use]
pub fn set_by_hand(emulator_id: &str, path: &Path, explicit: &[PathBuf]) -> bool {
    explicit.iter().any(|listed| listed == path) && !is_chosen_program(emulator_id, path)
}

/// The same rule for finders that list `(program, type)` pairs: the pairs
/// for `explicit` given what the finder already `found` at its known
/// places. A program set by hand is `by_hand`; the chosen program adds
/// nothing when it was found anyway (its found pair keeps its type) and is
/// `ordinary` (the type of the emulator's normal settings folder) when it
/// was found nowhere else.
#[must_use]
pub fn listed_programs<T: Copy>(
    emulator_id: &str,
    explicit: &[PathBuf],
    found: &[(PathBuf, T)],
    by_hand: T,
    ordinary: T,
) -> Vec<(PathBuf, T)> {
    explicit
        .iter()
        .filter_map(|path| {
            if !is_chosen_program(emulator_id, path) {
                Some((path.clone(), by_hand))
            } else if found.iter().any(|(other, _)| other == path) {
                None
            } else {
                Some((path.clone(), ordinary))
            }
        })
        .collect()
}

/// The emulators whose program finders keep only the chosen program through
/// [`prefer_chosen`], by the id each finder passes. Their finders, Play's
/// refusal and Emulator Setup's explanation all follow this one list; a
/// test checks that each finder named here really asks with its id.
pub const PROGRAM_CHOICE_EMULATORS: &[&str] = &[
    "Amiberry",
    "Atari800",
    "Azahar",
    "Caprice32",
    "DeSmuME",
    "FS-UAE",
    "Flycast",
    "Hatari",
    "Mesen",
    "mGBA",
    "openMSX",
    "RMG",
    "SameBoy",
    "shadPS4",
    "Snes9x",
    "Stella",
    "VICE",
    "Vita3K",
    "beebjit",
    "xemu",
];

/// How far EmuWiz can start one emulator's Flatpak yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlatpakStart {
    /// Play cannot start this Flatpak for any game yet.
    NotYet,
    /// Play starts it for floppy (ADF) games, not yet for WHDLoad games.
    FloppyGamesOnly,
}

/// The one table of program-only emulators whose Flatpak Emulator Setup can
/// show and choose but Play cannot (fully) start yet: `(emulator id,
/// Flatpak id, how far)`. Play's refusal, its "Use … instead" offer and
/// Emulator Setup's note beside each such Flatpak all read it, so they
/// cannot disagree. A saved Flatpak choice for one of these keeps no
/// program from its finder (Amiberry's floppy route starts the Flatpak by
/// itself).
pub const FLATPAK_NOT_STARTABLE: [(&str, &str, FlatpakStart); 5] = [
    (
        "Amiberry",
        "com.blitterstudio.amiberry",
        FlatpakStart::FloppyGamesOnly,
    ),
    ("Flycast", "org.flycast.Flycast", FlatpakStart::NotYet),
    ("mGBA", "io.mgba.mGBA", FlatpakStart::NotYet),
    ("RMG", "com.github.Rosalie241.RMG", FlatpakStart::NotYet),
    // Azahar's Play finds a program only (the chosen one, or `azahar` on
    // PATH); its settings are `~/.config/azahar`, never the Flatpak's.
    ("Azahar", "org.azahar_emu.Azahar", FlatpakStart::NotYet),
];

/// How far EmuWiz can start `emulator_id`'s Flatpak `app_id`: `None` when it
/// is not in [`FLATPAK_NOT_STARTABLE`] (Play starts it, or it is not known).
#[must_use]
pub fn flatpak_start(emulator_id: &str, app_id: &str) -> Option<FlatpakStart> {
    FLATPAK_NOT_STARTABLE
        .iter()
        .find(|(id, flatpak, _)| id.eq_ignore_ascii_case(emulator_id) && *flatpak == app_id)
        .map(|(_, _, start)| *start)
}

/// Whether `emulator_id`'s saved choice is a Flatpak its pages and finders
/// cannot use yet ([`FLATPAK_NOT_STARTABLE`]).
#[must_use]
pub fn chosen_flatpak_not_usable(emulator_id: &str) -> bool {
    matches!(
        get(emulator_id),
        Some(Choice::Flatpak { app_id }) if flatpak_start(emulator_id, &app_id).is_some()
    )
}

fn flatpak_not_startable(emulator_id: &str) -> bool {
    FLATPAK_NOT_STARTABLE
        .iter()
        .any(|(id, _, _)| id.eq_ignore_ascii_case(emulator_id))
}

/// Keeps only the program the player chose for this emulator. With no
/// choice saved every item is returned and the adapter's own selection rules
/// apply. A saved choice that is not among `items` (the program was removed,
/// moved, or is on a drive that is not connected), or choices that cannot be
/// read, return nothing: Play refuses and names the chosen copy instead of
/// silently starting a different one, which may keep other saves and
/// settings. The same rule as [`prefer_chosen_installation`].
///
/// For finders that never report a Flatpak; a saved Flatpak choice matches
/// none of their items, so it too starts nothing here.
#[must_use]
pub fn prefer_chosen<T>(emulator_id: &str, items: Vec<T>, path_of: impl Fn(&T) -> &Path) -> Vec<T> {
    let flatpak_startable = !flatpak_not_startable(emulator_id);
    keep_chosen(emulator_id, items, |chosen, item| match chosen {
        Choice::Path { path } => starts_chosen(path, path_of(item)),
        // A program that is the chosen Flatpak (its export, or a script that
        // only runs it) is that Flatpak; never for an emulator whose Flatpak
        // Play cannot start with its own settings yet.
        Choice::Flatpak { app_id } => {
            flatpak_startable
                && crate::launch::installation_known::flatpak_program_matches(path_of(item), app_id)
        }
    })
}

/// Whether a route that starts `emulator_id`'s Flatpak `app_id` by itself
/// (not through a finder) may do so: with no choice, or when that Flatpak is
/// the choice. Never when another copy is chosen or the choices cannot be
/// read.
#[must_use]
pub fn allows_flatpak(emulator_id: &str, app_id: &str) -> bool {
    if ignoring_choices() {
        return true;
    }
    if choices_unreadable().is_some() {
        return false;
    }
    match get(emulator_id) {
        None => true,
        Some(Choice::Flatpak { app_id: chosen }) => chosen == app_id,
        Some(Choice::Path { .. }) => false,
    }
}

/// The programs `emulator_id`'s Play finder finds, whatever is chosen, that
/// are not its Flatpak: the copies "Use … instead" may offer when the chosen
/// Flatpak cannot be started. Only for [`FLATPAK_NOT_STARTABLE`] emulators;
/// empty for any other. Reads the real installations, so tests never call it.
#[must_use]
pub fn other_programs(emulator_id: &str) -> Vec<PathBuf> {
    use crate::patch_manager::{
        AmigaEmulatorKind, AmigaProfileDiscoveryRoots, FlycastProfileDiscoveryRoots,
        MgbaProfileDiscoveryRoots, RmgProfileDiscoveryRoots, discover_amiga_profiles,
        discover_flycast_profiles, discover_mgba_profiles, discover_rmg_profiles,
    };
    let Some((_, app_id, _)) = FLATPAK_NOT_STARTABLE
        .iter()
        .find(|(id, _, _)| id.eq_ignore_ascii_case(emulator_id))
    else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = without_choice(|| match key(emulator_id).as_str() {
        "mgba" => MgbaProfileDiscoveryRoots::from_environment()
            .map(|roots| {
                discover_mgba_profiles(&roots)
                    .profiles
                    .into_iter()
                    .flat_map(|profile| profile.executable_candidates)
                    .map(|executable| executable.path)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        "flycast" => FlycastProfileDiscoveryRoots::from_environment()
            .map(|roots| {
                discover_flycast_profiles(&roots)
                    .profiles
                    .into_iter()
                    .flat_map(|profile| profile.executable_candidates)
                    .map(|executable| executable.path)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        "rmg" => discover_rmg_profiles(&RmgProfileDiscoveryRoots::from_environment())
            .profiles
            .into_iter()
            .flat_map(|profile| profile.executable_candidates)
            .map(|executable| executable.path)
            .collect::<Vec<_>>(),
        "azahar" => crate::patch_manager::discover_azahar_executables(
            &crate::patch_manager::AzaharDiscoveryRoots {
                explicit_executable: None,
                path: std::env::var_os("PATH"),
                config_root: None,
            },
        ),
        "amiberry" => AmigaProfileDiscoveryRoots::from_environment()
            .map(|roots| {
                discover_amiga_profiles(&roots)
                    .profiles
                    .into_iter()
                    .filter(|profile| profile.emulator == AmigaEmulatorKind::Amiberry)
                    .flat_map(|profile| profile.executable_candidates)
                    .map(|executable| executable.path)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    });
    found.retain(|path| !crate::launch::installation_known::flatpak_program_matches(path, app_id));
    found.sort();
    found.dedup();
    found
}

/// When the chosen program was an AppImage that has gone, the one other
/// AppImage of the same emulator in the same folder (an update that renamed
/// it: `RMG-v0.9.1.AppImage` -> `RMG-v0.9.2.AppImage`). `None` when the
/// chosen program is there, is not an AppImage, or there are none or several
/// such files. Reads one folder's names (at most 512 entries); never runs
/// anything.
#[must_use]
pub fn renamed_appimage(chosen: &Path) -> Option<PathBuf> {
    if chosen.exists() {
        return None;
    }
    let folder = chosen.parent()?;
    let siblings: Vec<PathBuf> = std::fs::read_dir(folder)
        .ok()?
        .take(512)
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    renamed_appimage_among(chosen, &siblings)
}

/// [`renamed_appimage`]'s choice among `siblings` (the files beside the
/// gone `chosen`): the single other `.AppImage` whose name begins with the
/// same emulator name (the chosen name up to its first `-`, `_`, `.` or
/// space, compared without case).
#[must_use]
pub fn renamed_appimage_among(chosen: &Path, siblings: &[PathBuf]) -> Option<PathBuf> {
    let is_appimage = |path: &Path| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("AppImage"))
    };
    if !is_appimage(chosen) {
        return None;
    }
    let stem = |path: &Path| -> Option<String> {
        let name = path.file_name()?.to_str()?;
        let end = name.find(['-', '_', '.', ' ']).unwrap_or(name.len());
        let stem = name[..end].to_ascii_lowercase();
        (!stem.is_empty()).then_some(stem)
    };
    let wanted = stem(chosen)?;
    let found: Vec<&PathBuf> = siblings
        .iter()
        .filter(|path| path.as_path() != chosen && path.parent() == chosen.parent())
        .filter(|path| is_appimage(path))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.to_ascii_lowercase().starts_with(&wanted))
        })
        .collect();
    match found.as_slice() {
        [one] => Some((*one).clone()),
        _ => None,
    }
}

/// The one rule behind [`prefer_chosen`] and [`prefer_chosen_installation`].
fn keep_chosen<T>(
    emulator_id: &str,
    items: Vec<T>,
    is_chosen: impl Fn(&Choice, &T) -> bool,
) -> Vec<T> {
    if ignoring_choices() {
        return items;
    }
    // Choices that cannot be read are never "nothing chosen": the player may
    // have chosen any of these, so none is started by a guess.
    if choices_unreadable().is_some() {
        return Vec::new();
    }
    let Some(chosen) = get(emulator_id) else {
        // No choice: the copy last played with is the one used, but only when
        // exactly one installed copy is that one. It is never recorded as the
        // player's choice, so Play once / Choose another stay available.
        return auto_pick(emulator_id, items, is_chosen);
    };
    items
        .into_iter()
        .filter(|item| is_chosen(&chosen, item))
        .collect()
}

/// With no saved choice: only the copy last started when exactly one of
/// `items` is it; otherwise every item, as before.
fn auto_pick<T>(
    emulator_id: &str,
    items: Vec<T>,
    is_chosen: impl Fn(&Choice, &T) -> bool,
) -> Vec<T> {
    if items.len() < 2 {
        return items;
    }
    let Some(last) = crate::emulator_last_started::last_started(emulator_id) else {
        return items;
    };
    let mut matching = items.iter().filter(|item| is_chosen(&last, item));
    if matching.next().is_some() && matching.next().is_none() {
        return items
            .into_iter()
            .filter(|item| is_chosen(&last, item))
            .collect();
    }
    items
}

/// Why Play uses this copy with no saved choice: the sentence a card shows,
/// or `None` when the copy is chosen by the player or there was nothing to
/// pick between. `started` is the copy Play starts.
#[must_use]
pub fn auto_pick_reason(emulator_id: &str, started: Found<'_>) -> Option<String> {
    if get(emulator_id).is_some() {
        return None;
    }
    let last = crate::emulator_last_started::last_started(emulator_id)?;
    last.is(started).then(|| {
        "Picked automatically: it is the one you last played with. You can change it.".into()
    })
}

/// How a finder identifies one installation it found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found<'a> {
    /// A program file: native, AppImage or portable.
    Program(&'a Path),
    /// A Flatpak, by its application id.
    Flatpak(&'a str),
}

impl Choice {
    fn is(&self, found: Found<'_>) -> bool {
        match (self, found) {
            (Self::Path { path }, Found::Program(program)) => starts_chosen(path, program),
            (Self::Flatpak { app_id }, Found::Flatpak(found)) => app_id == found,
            _ => false,
        }
    }
}

/// [`prefer_chosen`] for finders that report Flatpaks too: a saved Flatpak
/// choice keeps only that Flatpak, a saved program keeps only that program.
/// With no choice every item is returned and the adapter's own rules apply.
///
/// A saved choice that is not among `items` (the program was removed, or the
/// `flatpak` program is missing), or choices that cannot be read at all,
/// return nothing: Play refuses instead of
/// silently starting a different copy, which may keep different saves and
/// settings. Emulator Setup then says the chosen installation can no longer
/// be found and offers to choose again or forget the choice.
#[must_use]
pub fn prefer_chosen_installation<T>(
    emulator_id: &str,
    items: Vec<T>,
    found: impl Fn(&T) -> Found<'_>,
) -> Vec<T> {
    keep_chosen(emulator_id, items, |chosen, item| chosen.is(found(item)))
}

thread_local! {
    static IGNORE_CHOICES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn ignoring_choices() -> bool {
    IGNORE_CHOICES.with(std::cell::Cell::get)
}

/// [`get`], but nothing inside [`without_choice`]: the choice in force for
/// the decision being made now.
#[must_use]
pub fn get_in_force(emulator_id: &str) -> Option<Choice> {
    if ignoring_choices() {
        None
    } else {
        get(emulator_id)
    }
}

/// What the player has said about one program, from the two ways they can say
/// it: a program path set by hand (an executable override file) and the
/// installation chosen in Emulator Setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramAnswer {
    /// Neither was given: the finder's own rules apply.
    Nothing,
    /// Exactly this program is the player's choice ("Chosen by you"). A
    /// program that has gone is still the choice: the finder then refuses
    /// (Fix / Play once / Choose another); no other copy takes its place.
    Chosen(PathBuf),
    /// Both were given and name different programs, and nothing says which is
    /// newer (the saved choices carry no time): ask once, start neither.
    Conflict { by_hand: PathBuf, saved: PathBuf },
    /// Both were given with different text and the real files are still being
    /// compared in the background (window thread only): hold, repaint.
    Checking,
}

/// A program path set by hand IS the player's choice. Nothing is deleted or
/// rewritten: the answer is worked out, never stored. "The same program" is
/// the same real file (links resolved: [`same_program`]); this reads the
/// disk, so it belongs on a worker, never on the window thread (use
/// [`program_answer_without_waiting`] there).
#[must_use]
pub fn program_answer(emulator_id: &str, by_hand: Option<&Path>) -> ProgramAnswer {
    program_answer_with(emulator_id, by_hand, same_program)
}

fn program_answer_with(
    emulator_id: &str,
    by_hand: Option<&Path>,
    same: impl FnOnce(&Path, &Path) -> bool,
) -> ProgramAnswer {
    let saved = get_in_force(emulator_id).and_then(|choice| choice.path().map(Path::to_path_buf));
    match (by_hand, saved) {
        (None, None) => ProgramAnswer::Nothing,
        (Some(path), None) => ProgramAnswer::Chosen(path.to_path_buf()),
        (None, Some(path)) => ProgramAnswer::Chosen(path),
        (Some(hand), Some(saved)) if saved == hand || same(&saved, hand) => {
            ProgramAnswer::Chosen(hand.to_path_buf())
        }
        (Some(hand), Some(saved)) => ProgramAnswer::Conflict {
            by_hand: hand.to_path_buf(),
            saved,
        },
    }
}

static SAME_FILE_ANSWERS: Mutex<Vec<(PathBuf, PathBuf, bool)>> = Mutex::new(Vec::new());

/// [`program_answer`] for the window thread: it never touches the disk. Two
/// different texts are compared by their real files on a background thread;
/// until that answers, the result is [`ProgramAnswer::Checking`]. A player
/// who only set the path by hand (or only chose in Emulator Setup) never
/// reaches the comparison.
#[must_use]
pub fn program_answer_without_waiting(emulator_id: &str, by_hand: Option<&Path>) -> ProgramAnswer {
    let mut missing: Option<(PathBuf, PathBuf)> = None;
    let answer = program_answer_with(emulator_id, by_hand, |saved, hand| {
        let known = SAME_FILE_ANSWERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|(a, b, _)| a == saved && b == hand)
            .map(|(_, _, same)| *same);
        known.unwrap_or_else(|| {
            missing = Some((saved.to_path_buf(), hand.to_path_buf()));
            false
        })
    });
    let Some((saved, hand)) = missing else {
        return answer;
    };
    std::thread::spawn(move || {
        let same = same_program(&saved, &hand);
        let mut known = SAME_FILE_ANSWERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if known.len() >= 16 {
            known.remove(0);
        }
        known.push((saved, hand, same));
    });
    ProgramAnswer::Checking
}

/// [`choices_unreadable`], but nothing inside [`without_choice`].
#[must_use]
pub fn choices_unreadable_in_force() -> Option<PathBuf> {
    if ignoring_choices() {
        None
    } else {
        choices_unreadable()
    }
}

/// Runs `work` with every finder on this thread reporting all the
/// installations it finds, whatever the player chose. Emulator Setup checks
/// each copy this way, so a copy that is not the chosen one can still be
/// chosen instead (Play keeps using the choice).
pub fn without_choice<R>(work: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IGNORE_CHOICES.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(IGNORE_CHOICES.with(|flag| flag.replace(true)));
    work()
}

/// Whether `found` is the program the player chose: the same path, or the
/// same file reached another way (`/bin/x` and `/usr/bin/x` on a merged
/// system). A chosen path that has itself become a link is never matched
/// through that link, so a different program is never taken for it.
#[must_use]
pub fn same_program(chosen: &Path, found: &Path) -> bool {
    if chosen == found {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(own) = std::fs::symlink_metadata(chosen) else {
            return false;
        };
        if own.file_type().is_symlink() {
            return false;
        }
        match (std::fs::metadata(chosen), std::fs::metadata(found)) {
            (Ok(a), Ok(b)) => a.is_file() && a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Why the installation the player chose for an emulator cannot be used,
/// when Play has nothing it may start for that emulator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChosenCopyProblem {
    /// The chosen program or Flatpak is not there any more.
    Gone,
    /// The folder or drive holding the chosen program is not available (an
    /// unplugged drive): the choice is kept for when it returns.
    PlaceUnavailable { folder: PathBuf },
    /// The chosen copy is there, but Play cannot start it yet (a Flatpak
    /// that has never been opened has no settings folder, for example).
    NotReady,
    /// The saved choices could not be read, so which copy was chosen is not
    /// known; `kept_copy` is where the unreadable file was kept (empty when
    /// EmuWiz's settings folder itself could not be found).
    ChoicesUnreadable { kept_copy: PathBuf },
    /// The chosen copy is a Flatpak that is installed, but Play cannot start
    /// that Flatpak for this emulator yet ([`FLATPAK_NOT_STARTABLE`]).
    FlatpakNotStartable,
}

/// Why a program the player set (a saved choice, or an older program setting)
/// leaves Play nothing to start: gone, on an unplugged drive, or there but
/// not startable yet.
#[must_use]
pub fn program_problem(path: &Path) -> ChosenCopyProblem {
    if path.is_file() {
        return ChosenCopyProblem::NotReady;
    }
    match path.parent() {
        Some(folder) if !folder.is_dir() => ChosenCopyProblem::PlaceUnavailable {
            folder: folder.to_path_buf(),
        },
        _ => ChosenCopyProblem::Gone,
    }
}

/// Why `emulator_id`'s saved choice leaves Play nothing to start. Call it
/// only when no settings folder of that emulator can be started. `None`
/// when nothing is chosen.
#[must_use]
pub fn chosen_copy_problem(emulator_id: &str) -> Option<ChosenCopyProblem> {
    chosen_copy_problem_for(emulator_id, choices_unreadable(), get(emulator_id))
}

/// [`chosen_copy_problem`] for a choice and an "unreadable" answer the caller
/// already took from memory: a worker that looks at the disk is handed them
/// rather than asking again (a test's choices belong to its own thread).
#[must_use]
pub fn chosen_copy_problem_for(
    emulator_id: &str,
    unreadable: Option<PathBuf>,
    choice: Option<Choice>,
) -> Option<ChosenCopyProblem> {
    if let Some(kept_copy) = unreadable {
        return Some(ChosenCopyProblem::ChoicesUnreadable { kept_copy });
    }
    match choice? {
        Choice::Path { path } => Some(program_problem(&path)),
        Choice::Flatpak { app_id } => {
            let roots = crate::launch::installation_known::KnownInstallRoots::from_environment()?;
            Some(flatpak_problem(emulator_id, &app_id, &roots))
        }
    }
}

/// Why a chosen Flatpak leaves Play nothing to start, looked up in `roots`.
fn flatpak_problem(
    emulator_id: &str,
    app_id: &str,
    roots: &crate::launch::installation_known::KnownInstallRoots,
) -> ChosenCopyProblem {
    if flatpak_not_startable(emulator_id) {
        return if crate::launch::installation_known::flatpak_installed(app_id, roots) {
            ChosenCopyProblem::FlatpakNotStartable
        } else {
            ChosenCopyProblem::Gone
        };
    }
    // `resolve_flatpak_launch` only knows the emulators in its own table (xemu
    // is not one), so its "not installed" answer is not proof that the chosen
    // Flatpak is gone: when the Flatpak is installed, the copy is there but
    // Play cannot start it yet, which is never "can't be found".
    match crate::launch::installation_known::resolve_flatpak_launch(app_id, roots) {
        Ok(_) => ChosenCopyProblem::NotReady,
        Err(_) if crate::launch::installation_known::flatpak_installed(app_id, roots) => {
            ChosenCopyProblem::NotReady
        }
        Err(_) => ChosenCopyProblem::Gone,
    }
}

/// A finder's [`Found`] for an installation described by `launch`.
#[must_use]
pub fn found_by_launch<'a>(
    path: &'a Path,
    launch: &'a crate::launch::installation::LaunchInstallation,
) -> Found<'a> {
    match launch {
        crate::launch::installation::LaunchInstallation::Flatpak { app_id } => {
            Found::Flatpak(app_id)
        }
        _ => Found::Program(path),
    }
}

/// Saves (or, for `None`, clears) the choice for one emulator. A choice made
/// here is an ordinary one: it goes into the old file FIRST, and only then
/// does a separate-copy choice for the same emulator go (choosing another
/// version replaces it).
pub fn set(emulator_id: &str, choice: Option<Choice>) {
    let _ = set_checked(emulator_id, choice);
}

/// [`set`], saying whether the choice was written. `Err`: it holds for this
/// run only ([`CHOICE_NOT_SAVED_SENTENCE`]); never reported as saved.
pub fn set_checked(emulator_id: &str, choice: Option<Choice>) -> Result<(), ChoiceNotSaved> {
    let saved = change(emulator_id, |layers, id| {
        match choice {
            Some(choice) => layers.old.insert(id.to_string(), choice),
            None => layers.old.remove(id),
        };
        layers.separate.remove(id);
    });
    if saved { Ok(()) } else { Err(ChoiceNotSaved) }
}

/// Saves (or clears) a choice that is a copy installed beside with its OWN
/// settings and saves. It goes into the separate file only: the old file is
/// not touched (dev.10.6 would not know the separation).
/// Says whether the choice was written (as [`set_checked`]).
pub fn set_separate_checked(
    emulator_id: &str,
    choice: Option<Choice>,
) -> Result<(), ChoiceNotSaved> {
    let saved = change(emulator_id, |layers, id| match choice {
        Some(choice) => {
            layers.separate.insert(id.to_string(), choice);
        }
        None => {
            layers.separate.remove(id);
        }
    });
    if saved { Ok(()) } else { Err(ChoiceNotSaved) }
}

/// One emulator's choice in both layers: the old one and the separate one.
pub type LayerPair = (Option<Choice>, Option<Choice>);

/// Puts `new` in place of `seen`, both layers in one step, and only while they
/// still say what was seen (the Undo of a copy beside). `false`: a person
/// chose something meanwhile; their press stays and nothing was changed.
pub fn replace_layers_if_unchanged(emulator_id: &str, seen: &LayerPair, new: LayerPair) -> bool {
    let mut replaced = false;
    let _ = change(emulator_id, |layers, id| {
        if layers.old.get(id) != seen.0.as_ref() || layers.separate.get(id) != seen.1.as_ref() {
            return;
        }
        replaced = true;
        for (layer, choice) in [(&mut layers.old, new.0), (&mut layers.separate, new.1)] {
            match choice {
                Some(choice) => layer.insert(id.to_string(), choice),
                None => layer.remove(id),
            };
        }
    });
    replaced
}

/// One change to the layers, saved old file first, then the separate file.
fn change(emulator_id: &str, edit: impl FnOnce(&mut Layers, &str)) -> bool {
    let id = key(emulator_id);
    let edit = match change_in_memory(&id, edit) {
        Ok(()) => return !save_fails_for_test(),
        Err(edit) => edit,
    };
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut layers = cache.take().unwrap_or_else(load_saved);
    let before = layers.clone();
    edit(&mut layers, &id);
    // An unreadable file is never saved over: the choice holds for this run.
    let saved = unreadable_choices_file().is_none()
        && match (
            crate::app_dirs::config_path(FILE_NAME),
            crate::app_dirs::config_path(SEPARATE_FILE_NAME),
        ) {
            (Ok(old), Ok(separate)) => {
                save_layers_changed(&old, &separate, &before, &layers).is_ok()
            }
            _ => false,
        };
    put_in_place(&mut cache, layers, &GENERATION);
    saved
}

/// The choice was not written to the choices file: it holds only until
/// EmuWiz is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChoiceNotSaved;

/// What a page says when [`set_checked`] returns `Err`.
pub const CHOICE_NOT_SAVED_SENTENCE: &str =
    "This choice could not be saved. It holds only until you close EmuWiz.";

/// Forgets which copy of `emulator_id` the player chose: removes that one
/// entry from the choices files (the old file first, then the separate-copy
/// file), so Play follows its automatic rule again (and asks when there are
/// several copies). Touches only the choices files: never an emulator's
/// settings, saves, BIOS files, its program or its Flatpak, and never a choice
/// made for a single game or system. Each file is replaced whole and flushed
/// first ([`save_at`]); a file that can't be read is never written over: that
/// is refused with the reason.
pub fn forget(emulator_id: &str) -> Result<(), String> {
    if let Some(kept) = choices_unreadable() {
        return Err(choices_unreadable_sentence(emulator_id, &kept));
    }
    if forget_in_memory(&key(emulator_id)) {
        return Ok(());
    }
    if let Some(kept) = choices_unreadable() {
        return Err(choices_unreadable_sentence(emulator_id, &kept));
    }
    let (file, separate_file) = match (
        crate::app_dirs::config_path(FILE_NAME),
        crate::app_dirs::config_path(SEPARATE_FILE_NAME),
    ) {
        (Ok(file), Ok(separate)) => (file, separate),
        _ => {
            return Err(
                "EmuWiz could not find its settings folder, so it cannot change your choices."
                    .to_owned(),
            );
        }
    };
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let old = forget_at(&file, emulator_id, emulator_id)?;
    let mut separate = load_checked(&separate_file)
        .map_err(|UnreadableChoices| choices_unreadable_sentence(emulator_id, &separate_file))?;
    if separate.remove(&key(emulator_id)).is_some() {
        save_at(&separate_file, &separate)
            .map_err(|error| format!("EmuWiz could not save your choices: {error}."))?;
    }
    put_in_place(&mut cache, Layers { old, separate }, &GENERATION);
    Ok(())
}

/// [`forget`] on one choices file: the choices left. A missing file has
/// nothing to forget and is not created; an unreadable one is left exactly
/// as it is.
pub fn forget_at(
    file: &Path,
    emulator_id: &str,
    display_name: &str,
) -> Result<BTreeMap<String, Choice>, String> {
    let mut choices = load_checked(file)
        .map_err(|UnreadableChoices| choices_unreadable_sentence(display_name, file))?;
    if choices.remove(&key(emulator_id)).is_none() {
        return Ok(choices);
    }
    save_at(file, &choices)
        .map_err(|error| format!("EmuWiz could not save your choices: {error}."))?;
    Ok(choices)
}

/// Tests that set a choice share one process-wide store, so they take turns.
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: Mutex<()> = Mutex::new(());
    GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Test builds (this crate's own tests, and every other crate's tests through
// the `test-support` feature) never read or write the player's real choices
// file: a test sees only the choices it set in memory, and none otherwise.
// Release builds refuse `test-support` (see lib.rs), so Play always reads the
// real file.
#[cfg(any(test, feature = "test-support"))]
fn in_memory_choices() -> Option<BTreeMap<String, Choice>> {
    let mut all = TEST_CHOICES.with(|choices| choices.borrow().clone().unwrap_or_default());
    all.extend(TEST_SEPARATE.with(|choices| choices.borrow().clone()));
    Some(all)
}

#[cfg(not(any(test, feature = "test-support")))]
fn in_memory_choices() -> Option<BTreeMap<String, Choice>> {
    None
}

#[cfg(any(test, feature = "test-support"))]
fn in_memory_old_layer() -> Option<BTreeMap<String, Choice>> {
    in_memory_choices_old()
}

#[cfg(not(any(test, feature = "test-support")))]
fn in_memory_old_layer() -> Option<BTreeMap<String, Choice>> {
    None
}

#[cfg(any(test, feature = "test-support"))]
fn in_memory_separate_layer() -> Option<BTreeMap<String, Choice>> {
    Some(TEST_SEPARATE.with(|choices| choices.borrow().clone()))
}

#[cfg(not(any(test, feature = "test-support")))]
fn in_memory_separate_layer() -> Option<BTreeMap<String, Choice>> {
    None
}

#[cfg(any(test, feature = "test-support"))]
fn in_memory_choices_old() -> Option<BTreeMap<String, Choice>> {
    Some(TEST_CHOICES.with(|choices| choices.borrow().clone().unwrap_or_default()))
}

/// This thread's test choices, as two layers, edited and read back. Hands the
/// edit back when this build keeps its choices in the real files.
#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::unnecessary_wraps)]
fn change_in_memory<F: FnOnce(&mut Layers, &str)>(id: &str, edit: F) -> Result<(), F> {
    let mut layers = Layers {
        old: in_memory_choices_old().unwrap_or_default(),
        separate: TEST_SEPARATE.with(|choices| choices.borrow().clone()),
    };
    edit(&mut layers, id);
    choices_changed();
    TEST_CHOICES.with(|choices| *choices.borrow_mut() = Some(layers.old));
    TEST_SEPARATE.with(|choices| *choices.borrow_mut() = layers.separate);
    Ok(())
}

#[cfg(not(any(test, feature = "test-support")))]
fn change_in_memory<F: FnOnce(&mut Layers, &str)>(_id: &str, edit: F) -> Result<(), F> {
    Err(edit)
}

// A test's "the choices file cannot be written", on its own thread only.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_SAVE_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// From here on no choice of this test's thread can be written (or it can
/// again): for the tests of what a page then says.
#[cfg(any(test, feature = "test-support"))]
pub fn choices_cannot_be_saved_for_test(fails: bool) {
    TEST_SAVE_FAILS.with(|kept| kept.set(fails));
}

#[cfg(any(test, feature = "test-support"))]
fn save_fails_for_test() -> bool {
    TEST_SAVE_FAILS.with(std::cell::Cell::get)
}

#[cfg(not(any(test, feature = "test-support")))]
fn save_fails_for_test() -> bool {
    false
}

#[cfg(any(test, feature = "test-support"))]
fn forget_in_memory(id: &str) -> bool {
    change_in_memory(id, |layers, id| {
        layers.old.remove(id);
        layers.separate.remove(id);
    })
    .is_ok()
}

#[cfg(not(any(test, feature = "test-support")))]
fn forget_in_memory(_id: &str) -> bool {
    false
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_SEPARATE: std::cell::RefCell<BTreeMap<String, Choice>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::unnecessary_wraps)]
fn in_memory_unreadable() -> Option<Option<PathBuf>> {
    Some(TEST_UNREADABLE.with(|kept| kept.borrow().clone()))
}

#[cfg(not(any(test, feature = "test-support")))]
fn in_memory_unreadable() -> Option<Option<PathBuf>> {
    None
}

// A test's choices belong to its own thread: a choice one test sets (a gone
// program, say, which now hides every copy) never reaches a test running
// beside it.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_CHOICES: std::cell::RefCell<Option<BTreeMap<String, Choice>>> =
        const { std::cell::RefCell::new(None) };
}

// A test's "the choices file could not be read", on its own thread only.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_UNREADABLE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Makes this thread's choices unreadable (`Some(kept copy)`) or readable.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn set_unreadable_for_test(kept_copy: Option<PathBuf>) {
    choices_changed();
    TEST_UNREADABLE.with(|kept| *kept.borrow_mut() = kept_copy);
}

/// Sets (or clears) one choice for this thread's tests only.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn set_in_memory_for_test(emulator_id: &str, choice: Option<Choice>) {
    choices_changed();
    TEST_CHOICES.with(|choices| {
        let mut choices = choices.borrow_mut();
        let choices = choices.get_or_insert_with(BTreeMap::new);
        match choice {
            Some(choice) => choices.insert(key(emulator_id), choice),
            None => choices.remove(&key(emulator_id)),
        };
    });
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use crate::patch_manager::*;

    /// What the released program relies on, with the step it uses: a thread
    /// that reads the number and then the choice never gets a choice older
    /// than the number, however many are saved meanwhile.
    #[test]
    fn a_choice_is_never_older_than_the_number_read_before_it() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let nth = |n: u64| Layers {
            old: BTreeMap::from([(
                "x".to_string(),
                Choice::Path {
                    path: n.to_string().into(),
                },
            )]),
            separate: BTreeMap::new(),
        };
        let cache = Mutex::new(Some(nth(0)));
        let (number, done) = (AtomicU64::new(0), AtomicBool::new(false));
        std::thread::scope(|scope| {
            let readers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        let mut reads = 0_u64;
                        while !done.load(Ordering::Relaxed) || reads == 0 {
                            let seen = number.load(Ordering::Relaxed);
                            let layers = cache.lock().unwrap().clone().unwrap();
                            let Some(Choice::Path { path }) = layers.old.get("x") else {
                                panic!("the choice is gone");
                            };
                            let choice: u64 = path.to_str().unwrap().parse().unwrap();
                            assert!(choice >= seen, "choice {choice} under number {seen}");
                            reads += 1;
                        }
                    })
                })
                .collect();
            for n in 1..=20_000 {
                put_in_place(&mut cache.lock().unwrap(), nth(n), &number);
            }
            done.store(true, Ordering::Relaxed);
            for reader in readers {
                reader.join().unwrap();
            }
        });
    }

    /// Another test's choice, on its own thread, is no change for this one.
    #[test]
    fn a_choice_made_on_another_test_thread_is_no_change_here() {
        let before = generation();
        std::thread::spawn(|| {
            let own = generation();
            set_in_memory_for_test("Cemu", None);
            assert!(generation() > own);
        })
        .join()
        .unwrap();
        assert_eq!(generation(), before);
        set_in_memory_for_test("Cemu", None);
        assert!(generation() > before);
    }

    /// Every adapter below must hand the chosen program to its own discovery,
    /// so that the launch command is built for that program. The paths do not
    /// exist, so no other test is affected by them.
    #[test]
    fn each_wired_adapter_takes_the_chosen_program() {
        let _guard = test_guard();
        let ids = [
            "Cemu", "melonDS", "RMG", "SameBoy", "mGBA", "Flycast", "Stella", "Hatari", "Vita3K",
            "openMSX", "xemu", "Snes9x", "VICE", "Mesen", "Amiberry",
        ];
        for id in ids {
            set_in_memory_for_test(
                id,
                Some(Choice::Path {
                    path: format!("/nonexistent-emuwiz-choice/{id}").into(),
                }),
            );
        }
        let expect = |id: &str, got: &[PathBuf]| {
            assert_eq!(
                got,
                [PathBuf::from(format!("/nonexistent-emuwiz-choice/{id}"))],
                "{id} ignored the chosen program"
            );
        };
        expect(
            "Cemu",
            &CemuProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "melonDS",
            &MelonDsProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "RMG",
            &RmgProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "SameBoy",
            &SameBoyProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "mGBA",
            &MgbaProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Flycast",
            &FlycastProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Stella",
            &StellaProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "Hatari",
            &HatariProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Vita3K",
            &Vita3kProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "openMSX",
            &OpenMsxProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "xemu",
            &XemuProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Snes9x",
            &Snes9xProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "VICE",
            &ViceProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "Mesen",
            &MesenProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Amiberry",
            &AmigaProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables
                .iter()
                .map(|(_, path)| path.clone())
                .collect::<Vec<_>>(),
        );
        for id in ids {
            set_in_memory_for_test(id, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unreadable choices are never "nothing chosen": a finder keeps no
    /// copy, and the reason names the kept file. Listing every copy for
    /// Emulator Setup still works.
    #[test]
    fn unreadable_choices_keep_nothing_and_say_why() {
        let _guard = test_guard();
        let items = || {
            vec![
                Found::Program(Path::new("/usr/bin/pcsx2")),
                Found::Flatpak("net.pcsx2.PCSX2"),
            ]
        };
        set_in_memory_for_test("PCSX2", None);
        set_unreadable_for_test(Some(PathBuf::from("/cfg/choices.json.unreadable-1")));
        let kept = prefer_chosen_installation("PCSX2", items(), |found| *found);
        let listed =
            without_choice(|| prefer_chosen_installation("PCSX2", items(), |found| *found));
        let problem = chosen_copy_problem("PCSX2");
        set_unreadable_for_test(None);
        let readable = prefer_chosen_installation("PCSX2", items(), |found| *found);
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(listed.len(), 2);
        assert_eq!(
            problem,
            Some(ChosenCopyProblem::ChoicesUnreadable {
                kept_copy: PathBuf::from("/cfg/choices.json.unreadable-1")
            })
        );
        // Readable and nothing chosen: every copy, as before.
        assert_eq!(readable.len(), 2);
    }

    /// One rule for every program finder: a chosen copy that has gone is
    /// never replaced by another. With a choice that matches, only that copy;
    /// with a gone choice or unreadable choices, nothing; with no choice,
    /// every copy; and Emulator Setup still lists every copy.
    #[test]
    fn every_program_finder_keeps_only_the_chosen_copy_and_never_replaces_a_gone_one() {
        let _guard = test_guard();
        let items = || {
            vec![
                PathBuf::from("/nonexistent-emuwiz-choice/a/emu"),
                PathBuf::from("/nonexistent-emuwiz-choice/b/emu"),
            ]
        };
        let choose = |id: &str, path: &str| {
            set_in_memory_for_test(id, Some(Choice::Path { path: path.into() }));
        };
        for &id in PROGRAM_CHOICE_EMULATORS {
            set_in_memory_for_test(id, None);
            let unchosen = prefer_chosen(id, items(), PathBuf::as_path);
            choose(id, "/nonexistent-emuwiz-choice/b/emu");
            let chosen = prefer_chosen(id, items(), PathBuf::as_path);
            choose(id, "/nonexistent-emuwiz-choice/gone/emu");
            let gone = prefer_chosen(id, items(), PathBuf::as_path);
            let listed = without_choice(|| prefer_chosen(id, items(), PathBuf::as_path));
            set_in_memory_for_test(id, None);
            set_unreadable_for_test(Some(PathBuf::from("/cfg/choices.json.unreadable-1")));
            let unreadable = prefer_chosen(id, items(), PathBuf::as_path);
            set_unreadable_for_test(None);
            assert_eq!(unchosen, items(), "{id}: no choice keeps every copy");
            assert_eq!(
                chosen,
                [PathBuf::from("/nonexistent-emuwiz-choice/b/emu")],
                "{id}: only the chosen copy"
            );
            assert!(
                gone.is_empty(),
                "{id}: a gone choice was replaced: {gone:?}"
            );
            assert_eq!(listed, items(), "{id}: Emulator Setup lists every copy");
            assert!(
                unreadable.is_empty(),
                "{id}: unreadable choices: {unreadable:?}"
            );
        }
    }

    /// A chosen Flatpak for each program-only emulator whose Flatpak Setup
    /// can choose: installed, it starts nothing (Play says it can't start that
    /// Flatpak yet, never another copy); removed, it is gone; a native choice
    /// with the Flatpak beside it keeps only the native copy.
    #[test]
    fn a_chosen_flatpak_that_play_cannot_start_keeps_nothing_and_says_why() {
        use crate::launch::installation_known::{
            AMIBERRY, AZAHAR, FLYCAST, KnownInstallRoots, MGBA, RMG, flatpak_installed,
        };
        let _guard = test_guard();
        let folder = tempfile::TempDir::new().unwrap();
        let roots = KnownInstallRoots {
            home: folder.path().join("home"),
            user_data: folder.path().join("home/.local/share"),
            system_data: folder.path().join("var/lib"),
            path_dirs: Vec::new(),
        };
        let known = [&AMIBERRY, &FLYCAST, &MGBA, &RMG, &AZAHAR];
        for ((id, app_id, _), def) in FLATPAK_NOT_STARTABLE.iter().zip(known) {
            assert_eq!(def.id, *id);
            assert_eq!(def.flatpak_ids, [*app_id], "{id}");
            assert!(PROGRAM_CHOICE_EMULATORS.contains(id), "{id}");
            let native = folder.path().join("usr/bin").join(id);
            let export = roots.user_data.join("flatpak/exports/bin").join(app_id);
            let items = || vec![native.clone(), export.clone()];
            let metadata = roots
                .user_data
                .join("flatpak/app")
                .join(app_id)
                .join("current/active/metadata");
            std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
            std::fs::write(&metadata, "[Application]\n").unwrap();
            set_in_memory_for_test(
                id,
                Some(Choice::Flatpak {
                    app_id: (*app_id).into(),
                }),
            );
            let installed = prefer_chosen(id, items(), PathBuf::as_path);
            let installed_problem = flatpak_problem(id, app_id, &roots);
            std::fs::remove_file(&metadata).unwrap();
            let removed = prefer_chosen(id, items(), PathBuf::as_path);
            let removed_problem = flatpak_problem(id, app_id, &roots);
            set_in_memory_for_test(
                id,
                Some(Choice::Path {
                    path: native.clone(),
                }),
            );
            let native_chosen = prefer_chosen(id, items(), PathBuf::as_path);
            let flatpak_allowed = allows_flatpak(id, app_id);
            set_in_memory_for_test(id, None);
            assert!(installed.is_empty(), "{id}: {installed:?}");
            assert_eq!(
                installed_problem,
                ChosenCopyProblem::FlatpakNotStartable,
                "{id}"
            );
            assert!(!flatpak_installed(app_id, &roots));
            assert!(removed.is_empty(), "{id}: {removed:?}");
            assert_eq!(removed_problem, ChosenCopyProblem::Gone, "{id}");
            assert_eq!(native_chosen, std::slice::from_ref(&native), "{id}");
            assert!(
                !flatpak_allowed,
                "{id}: the Flatpak replaced the native choice"
            );
        }
    }

    /// An installed Flatpak of an emulator the Flatpak table does not list
    /// (xemu) is a copy that is there: Play cannot start it, but it is never
    /// "can't be found" (the owner's contradiction: "can't be found" beside
    /// the same installation shown as chosen).
    #[test]
    fn an_installed_flatpak_outside_the_table_is_not_called_gone() {
        use crate::launch::installation_known::KnownInstallRoots;
        let _guard = test_guard();
        let folder = tempfile::TempDir::new().unwrap();
        let roots = KnownInstallRoots {
            home: folder.path().join("home"),
            user_data: folder.path().join("home/.local/share"),
            system_data: folder.path().join("var/lib"),
            path_dirs: Vec::new(),
        };
        let metadata = roots
            .user_data
            .join("flatpak/app/app.xemu.xemu/current/active/metadata");
        assert_eq!(
            flatpak_problem("xemu", "app.xemu.xemu", &roots),
            ChosenCopyProblem::Gone
        );
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(&metadata, "[Application]\n").unwrap();
        assert_eq!(
            flatpak_problem("xemu", "app.xemu.xemu", &roots),
            ChosenCopyProblem::NotReady
        );
    }

    /// Where Play can start a chosen Flatpak as a program, its export or a
    /// script that only runs it is that Flatpak; a longer id is not.
    #[cfg(unix)]
    #[test]
    fn a_flatpak_choice_matches_its_export_or_its_own_wrapper_only() {
        use crate::launch::installation_known::flatpak_program_matches;
        let _guard = test_guard();
        let folder = tempfile::TempDir::new().unwrap();
        let export = folder.path().join("flatpak/exports/bin/org.example.Emu");
        let wrapper = folder.path().join("bin/emu");
        let other = folder.path().join("bin/emu2");
        std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        std::fs::write(
            &wrapper,
            "#!/bin/sh\nexec flatpak run org.example.Emu \"$@\"\n",
        )
        .unwrap();
        std::fs::write(
            &other,
            "#!/bin/sh\nexec flatpak run org.example.Emu2 \"$@\"\n",
        )
        .unwrap();
        assert!(flatpak_program_matches(&export, "org.example.Emu"));
        assert!(flatpak_program_matches(&wrapper, "org.example.Emu"));
        assert!(!flatpak_program_matches(&other, "org.example.Emu"));
        assert!(!flatpak_program_matches(&export, "org.example.Other"));
        // "Example" is not an emulator whose Flatpak Play cannot start, so
        // the chosen Flatpak keeps exactly its export and wrapper.
        set_in_memory_for_test(
            "Example",
            Some(Choice::Flatpak {
                app_id: "org.example.Emu".into(),
            }),
        );
        let native = folder.path().join("usr/bin/emu");
        let kept = prefer_chosen(
            "Example",
            vec![native.clone(), export.clone(), wrapper.clone(), other],
            PathBuf::as_path,
        );
        let allowed = allows_flatpak("Example", "org.example.Emu");
        set_in_memory_for_test("Example", None);
        let unchosen = allows_flatpak("Example", "org.example.Emu");
        set_unreadable_for_test(Some(PathBuf::from("/cfg/choices.json.unreadable-1")));
        let unreadable = allows_flatpak("Example", "org.example.Emu");
        set_unreadable_for_test(None);
        assert_eq!(kept, [export, wrapper]);
        assert!(allowed && unchosen && !unreadable);
    }

    /// Atari800 and Caprice32 (one finder, `discover_executables_choosing`):
    /// two installed copies and no choice offer both; the second chosen
    /// offers exactly it; a chosen copy that has gone offers none (never the
    /// other one).
    #[test]
    fn a_chosen_copy_of_the_shared_native_finder_is_the_only_one_offered() {
        use crate::launch::native_support::discover_executables_choosing;
        use std::os::unix::fs::PermissionsExt;
        let _guard = test_guard();
        for (id, name) in [("Atari800", "atari800"), ("Caprice32", "caprice32")] {
            let folder = tempfile::TempDir::new().unwrap();
            let make = |dir: &str| {
                let path = folder.path().join(dir).join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"#!/bin/sh\n").unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                path
            };
            let (first, second) = (make("a"), make("b"));
            let search =
                std::env::join_paths([first.parent().unwrap(), second.parent().unwrap()]).unwrap();
            let offered = |id: &str| {
                discover_executables_choosing(id, &[], Some(search.as_os_str()), &[name])
                    .executables
            };
            set_in_memory_for_test(id, None);
            assert_eq!(offered(id).len(), 2, "{id}: no choice offers both");
            set_in_memory_for_test(
                id,
                Some(Choice::Path {
                    path: second.clone(),
                }),
            );
            assert_eq!(
                offered(id),
                std::slice::from_ref(&second),
                "{id}: exactly the chosen one"
            );
            set_in_memory_for_test(
                id,
                Some(Choice::Path {
                    path: folder.path().join("gone").join(name),
                }),
            );
            assert!(
                offered(id).is_empty(),
                "{id}: a gone choice offers no other"
            );
            set_in_memory_for_test(id, None);
        }
    }

    /// A hand-set program path counts as the player's choice: alone it is
    /// chosen, beside the same saved program it is chosen, beside a different
    /// one it is a conflict (neither starts); nothing is written.
    #[test]
    fn a_hand_set_program_is_the_choice_and_two_different_ones_conflict() {
        let _guard = test_guard();
        let folder = tempfile::TempDir::new().unwrap();
        let (hand, saved) = (folder.path().join("hand"), folder.path().join("saved"));
        set_in_memory_for_test("mame", None);
        assert_eq!(program_answer("mame", None), ProgramAnswer::Nothing);
        assert_eq!(
            program_answer("mame", Some(&hand)),
            ProgramAnswer::Chosen(hand.clone())
        );
        set_in_memory_for_test(
            "mame",
            Some(Choice::Path {
                path: saved.clone(),
            }),
        );
        assert_eq!(
            program_answer("mame", None),
            ProgramAnswer::Chosen(saved.clone())
        );
        assert_eq!(
            program_answer("mame", Some(&saved)),
            ProgramAnswer::Chosen(saved.clone())
        );
        assert_eq!(
            program_answer("mame", Some(&hand)),
            ProgramAnswer::Conflict {
                by_hand: hand,
                saved
            }
        );
        set_in_memory_for_test("mame", None);
    }

    /// Two texts for one real file are the same program (a link); on the
    /// window thread the comparison happens in the background and the answer
    /// is `Checking` until it is known. A hand-set program that has gone never
    /// hands the choice to the saved one.
    #[test]
    fn the_same_real_file_is_one_program_and_a_gone_one_never_falls_back() {
        let _guard = test_guard();
        let folder = tempfile::TempDir::new().unwrap();
        let real = folder.path().join("mame");
        std::fs::write(&real, b"x").unwrap();
        let link = folder.path().join("link-to-mame");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        set_in_memory_for_test("mame", Some(Choice::Path { path: real.clone() }));
        // The hand-set path is a link to the saved real file: one program.
        assert_eq!(
            program_answer("mame", Some(&link)),
            ProgramAnswer::Chosen(link.clone())
        );
        // Window thread: never the disk; settles after the background look.
        let mut answer = program_answer_without_waiting("mame", Some(&link));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while answer == ProgramAnswer::Checking && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            answer = program_answer_without_waiting("mame", Some(&link));
        }
        assert_eq!(answer, ProgramAnswer::Chosen(link));
        // A hand-set program that has gone, beside a saved one: a conflict,
        // never the saved program.
        let gone = folder.path().join("gone").join("mame");
        assert!(matches!(
            program_answer("mame", Some(&gone)),
            ProgramAnswer::Conflict { .. }
        ));
        // Only ever set by hand: exactly that path, no comparison at all.
        set_in_memory_for_test("mame", None);
        assert_eq!(
            program_answer_without_waiting("mame", Some(&gone)),
            ProgramAnswer::Chosen(gone)
        );
    }

    /// Each emulator in [`PROGRAM_CHOICE_EMULATORS`] has a finder that asks
    /// [`prefer_chosen`] with exactly that id, so the list above is the one
    /// Play follows.
    #[test]
    fn each_listed_program_finder_asks_with_its_own_id() {
        let finders: &[(&str, &str)] = &[
            (
                "Amiberry",
                include_str!("patch_manager/amiga_whdload_local.rs"),
            ),
            ("Atari800", include_str!("launch/atari800.rs")),
            ("Azahar", include_str!("patch_manager/azahar_local.rs")),
            ("Caprice32", include_str!("launch/caprice32.rs")),
            ("DeSmuME", include_str!("launch/desmume_profile.rs")),
            (
                "FS-UAE",
                include_str!("patch_manager/amiga_whdload_local.rs"),
            ),
            ("Flycast", include_str!("patch_manager/flycast_local.rs")),
            ("Hatari", include_str!("patch_manager/hatari_local.rs")),
            ("Mesen", include_str!("patch_manager/mesen_local.rs")),
            ("mGBA", include_str!("patch_manager/mgba_local.rs")),
            ("openMSX", include_str!("patch_manager/openmsx_local.rs")),
            ("RMG", include_str!("patch_manager/rmg_local.rs")),
            ("SameBoy", include_str!("patch_manager/sameboy_local.rs")),
            (
                "shadPS4",
                include_str!("emulator_profile_resolver/shadps4.rs"),
            ),
            ("Snes9x", include_str!("patch_manager/snes9x_local.rs")),
            ("Stella", include_str!("patch_manager/stella_local.rs")),
            ("VICE", include_str!("patch_manager/vice_local.rs")),
            ("Vita3K", include_str!("patch_manager/vita3k_local.rs")),
            ("beebjit", include_str!("launch/beebjit.rs")),
            ("xemu", include_str!("patch_manager/xemu_local.rs")),
        ];
        let ids: Vec<&str> = finders.iter().map(|&(id, _)| id).collect();
        assert_eq!(ids, PROGRAM_CHOICE_EMULATORS);
        for &(id, source) in finders {
            let compact: String = source.split_whitespace().collect();
            assert!(
                compact.contains(&format!("emulator_install_choice::prefer_chosen(\"{id}\","))
                    || compact.contains(&format!("discover_executables_choosing(\"{id}\",")),
                "{id}'s finder does not keep only the chosen program"
            );
        }
    }

    /// An AppImage an update renamed in its folder is the one offered in
    /// place of the gone choice; never a different emulator, never one of
    /// two, and never for a program that is not an AppImage.
    #[test]
    fn a_renamed_appimage_beside_the_gone_choice_is_the_one_offered() {
        let gone = Path::new("/apps/RMG/RMG-Portable-Linux64-v0.9.1.AppImage");
        let update = PathBuf::from("/apps/RMG/RMG-Portable-Linux64-v0.9.2.AppImage");
        let other_emulator = PathBuf::from("/apps/RMG/mGBA.AppImage");
        let notes = PathBuf::from("/apps/RMG/RMG-readme.txt");
        assert_eq!(
            renamed_appimage_among(gone, &[update.clone(), other_emulator.clone(), notes]),
            Some(update.clone())
        );
        let second = PathBuf::from("/apps/RMG/rmg-nightly.AppImage");
        assert_eq!(
            renamed_appimage_among(gone, &[update.clone(), second]),
            None
        );
        assert_eq!(renamed_appimage_among(gone, &[other_emulator]), None);
        assert_eq!(
            renamed_appimage_among(Path::new("/apps/RMG/RMG"), std::slice::from_ref(&update)),
            None
        );
        // Only from the same folder.
        assert_eq!(
            renamed_appimage_among(gone, &[PathBuf::from("/elsewhere/RMG-v1.AppImage")]),
            None
        );
    }

    /// Forget removes only that emulator's entry, flushed whole; a file that
    /// can't be read is refused and left byte for byte; a missing file is not
    /// created.
    #[test]
    fn forget_removes_one_entry_and_never_writes_over_an_unreadable_file() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join(FILE_NAME);
        let mut choices = BTreeMap::new();
        choices.insert(
            "pcsx2".to_string(),
            Choice::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            },
        );
        choices.insert(
            "mgba".to_string(),
            Choice::Path {
                path: "/apps/mGBA/mGBA.AppImage".into(),
            },
        );
        save_at(&file, &choices).unwrap();
        let left = forget_at(&file, "PCSX2", "PCSX2").unwrap();
        assert_eq!(left.len(), 1);
        assert!(left.contains_key("mgba"));
        assert_eq!(load_checked(&file), Ok(left.clone()));
        // Forgetting what isn't chosen changes nothing.
        assert_eq!(forget_at(&file, "PCSX2", "PCSX2"), Ok(left));
        assert!(
            !folder
                .path()
                .join("emulator_installation_choices.json.part")
                .exists()
        );

        let broken = b"{\"mgba\": {\"kind\": \"pa";
        std::fs::write(&file, broken).unwrap();
        let refused = forget_at(&file, "mGBA", "mGBA").unwrap_err();
        assert!(
            refused.contains("could not read your saved emulator choices"),
            "{refused}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), broken);

        let missing = folder.path().join("missing.json");
        assert_eq!(forget_at(&missing, "mGBA", "mGBA"), Ok(BTreeMap::new()));
        assert!(!missing.exists());
    }

    /// In memory (tests never touch the real file): forget clears that one
    /// choice and refuses while the choices are unreadable.
    #[test]
    fn forget_in_memory_clears_one_choice_and_refuses_unreadable_choices() {
        let _guard = test_guard();
        set_in_memory_for_test(
            "DuckStation",
            Some(Choice::Path {
                path: "/apps/DuckStation.AppImage".into(),
            }),
        );
        set_in_memory_for_test(
            "PPSSPP",
            Some(Choice::Flatpak {
                app_id: "org.ppsspp.PPSSPP".into(),
            }),
        );
        set_unreadable_for_test(Some(PathBuf::from("/cfg/choices.json.unreadable-1")));
        let refused = forget("DuckStation");
        set_unreadable_for_test(None);
        let kept = get("DuckStation");
        let forgotten = forget("DuckStation");
        let after = get("DuckStation");
        let other = get("PPSSPP");
        set_in_memory_for_test("PPSSPP", None);
        assert!(refused.is_err(), "{refused:?}");
        assert!(kept.is_some());
        assert_eq!(forgotten, Ok(()));
        assert_eq!(after, None);
        assert!(other.is_some());
    }

    fn native(path: &str) -> ExactBinding {
        ExactBinding::NativeExecutable { path: path.into() }
    }

    #[test]
    fn a_choice_selects_the_same_program_however_it_was_classified() {
        let choice = Choice::for_binding(&native("/a/azahar")).unwrap();
        assert!(choice.selects(&ExactBinding::PortableExecutable {
            path: "/a/azahar".into()
        }));
        assert!(!choice.selects(&native("/b/azahar")));
        let flatpak = Choice::for_binding(&ExactBinding::FlatpakApp {
            app_id: "org.x.X".into(),
        })
        .unwrap();
        assert!(flatpak.path().is_none());
        assert!(!flatpak.selects(&native("/a/azahar")));
    }

    #[test]
    fn a_flatpak_choice_keeps_only_that_flatpak_and_a_missing_one_keeps_nothing() {
        let _guard = test_guard();
        let items = [
            Found::Program(Path::new("/usr/bin/pcsx2")),
            Found::Flatpak("net.pcsx2.PCSX2"),
            Found::Flatpak("org.other.Other"),
        ];
        set_in_memory_for_test(
            "PCSX2",
            Some(Choice::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            }),
        );
        let kept = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        set_in_memory_for_test(
            "PCSX2",
            Some(Choice::Flatpak {
                app_id: "net.pcsx2.Gone".into(),
            }),
        );
        let gone = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        set_in_memory_for_test("PCSX2", None);
        let unchosen = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        assert_eq!(kept, vec![Found::Flatpak("net.pcsx2.PCSX2")]);
        // A chosen copy that has gone never lets another copy start.
        assert!(gone.is_empty());
        // Emulator Setup sees every copy, whatever is chosen.
        set_in_memory_for_test(
            "PCSX2",
            Some(Choice::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            }),
        );
        let setup =
            without_choice(|| prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item));
        let after = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        set_in_memory_for_test("PCSX2", None);
        assert_eq!(setup, items.to_vec());
        assert_eq!(after, vec![Found::Flatpak("net.pcsx2.PCSX2")]);
        assert_eq!(unchosen, items.to_vec());
    }

    #[test]
    fn a_damaged_choices_file_is_an_error_kept_aside_not_an_empty_list() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join(FILE_NAME);
        let mut choices = BTreeMap::new();
        choices.insert(
            "pcsx2".to_string(),
            Choice::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            },
        );
        save_at(&file, &choices).unwrap();
        assert_eq!(load_checked(&file), Ok(choices));
        assert_eq!(
            load_checked(&folder.path().join("missing.json")),
            Ok(BTreeMap::new())
        );

        std::fs::write(
            &file,
            b"{\"pcsx2\": {\"kind\": \"flatpak\", \"app_id\": \"net.pc",
        )
        .unwrap();
        assert_eq!(load_checked(&file), Err(UnreadableChoices));
        let copy = keep_unreadable_copy(&file).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&file).unwrap());
        // A second copy never replaces the first.
        let again = keep_unreadable_copy(&file);
        assert_ne!(again.as_deref(), Some(copy.as_path()));
    }

    /// Entries saved with extra fields (a later version's `chosen_at`, `by`)
    /// still read as the same choice, so a rollback keeps every choice.
    #[test]
    fn extra_fields_in_an_entry_are_ignored_on_reading() {
        let text = r#"{"xemu": {"kind": "flatpak", "app_id": "app.xemu.xemu", "chosen_at": 1, "by": "player"},
                       "mame": {"kind": "path", "path": "/a/mame", "by": "player"}}"#;
        let choices: BTreeMap<String, Choice> = serde_json::from_str(text).unwrap();
        assert_eq!(
            choices.get("xemu"),
            Some(&Choice::Flatpak {
                app_id: "app.xemu.xemu".into()
            })
        );
        assert_eq!(
            choices.get("mame").and_then(Choice::path),
            Some(Path::new("/a/mame"))
        );
    }

    #[test]
    fn choices_round_trip_through_the_file() {
        let directory = std::env::temp_dir().join(format!(
            "emuwiz-install-choice-{}-{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join(FILE_NAME);
        let mut choices = BTreeMap::new();
        choices.insert(
            "azahar".to_string(),
            Choice::for_binding(&native("/a/azahar")).unwrap(),
        );
        choices.insert(
            "xemu".to_string(),
            Choice::Flatpak {
                app_id: "app.xemu.xemu".into(),
            },
        );
        save_at(&file, &choices).unwrap();
        assert_eq!(load_at(&file), choices);
        assert!(load_at(&directory.join("missing.json")).is_empty());
    }
    /// The copy last played with is used only with no saved choice and only
    /// when exactly one installed copy is it.
    #[test]
    fn the_copy_last_played_with_is_picked_only_when_nothing_is_chosen_and_it_is_the_one() {
        use crate::emulator_last_started::{forget_for_test, note_started};
        let a = PathBuf::from("/apps/a/Emu.AppImage");
        let b = PathBuf::from("/apps/b/Emu.AppImage");
        let items = || vec![a.clone(), b.clone()];
        let id = "autopick-emulator";
        set_in_memory_for_test(id, None);
        forget_for_test();
        // Two copies and nothing last started: both, as before.
        assert_eq!(prefer_chosen(id, items(), PathBuf::as_path), items());
        assert_eq!(auto_pick_reason(id, Found::Program(&b)), None);
        // Two copies and one last started: that one, with a reason.
        note_started(id, Choice::Path { path: b.clone() });
        assert_eq!(
            prefer_chosen(id, items(), PathBuf::as_path),
            vec![b.clone()]
        );
        assert!(
            auto_pick_reason(id, Found::Program(&b))
                .unwrap()
                .contains("last played")
        );
        note_started(
            "autopick-flatpak",
            Choice::Flatpak {
                app_id: "org.example.Emu".into(),
            },
        );
        assert!(auto_pick_reason("autopick-flatpak", Found::Flatpak("org.example.Emu")).is_some());
        assert_eq!(
            auto_pick_reason("autopick-flatpak", Found::Flatpak("org.other.Emu")),
            None
        );
        assert_eq!(auto_pick_reason(id, Found::Program(&a)), None);
        // It is never shown as the player's choice.
        assert_eq!(get(id), None);
        // The last copy is gone: both again, as before.
        assert_eq!(
            prefer_chosen(
                id,
                vec![a.clone(), PathBuf::from("/apps/c/Emu.AppImage")],
                PathBuf::as_path
            )
            .len(),
            2
        );
        // An explicit choice always wins over it.
        set_in_memory_for_test(id, Some(Choice::Path { path: a.clone() }));
        assert_eq!(
            prefer_chosen(id, items(), PathBuf::as_path),
            vec![a.clone()]
        );
        assert_eq!(auto_pick_reason(id, Found::Program(&a)), None);
        set_in_memory_for_test(id, None);
        forget_for_test();
    }
}

#[cfg(all(test, unix))]
mod same_program_tests {
    use super::same_program;

    #[test]
    fn the_same_file_by_another_path_matches_but_a_link_never_stands_in() {
        let folder = tempfile::TempDir::new().unwrap();
        let real = folder.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let program = real.join("emu");
        std::fs::write(&program, b"x").unwrap();
        let other = real.join("other");
        std::fs::write(&other, b"y").unwrap();
        // A merged /bin -> /usr/bin: a folder link, same file.
        let merged = folder.path().join("merged");
        std::os::unix::fs::symlink(&real, &merged).unwrap();
        assert!(same_program(&merged.join("emu"), &program));
        // A chosen file that has become a link to another program.
        let chosen = folder.path().join("chosen");
        std::os::unix::fs::symlink(&other, &chosen).unwrap();
        assert!(!same_program(&chosen, &other));
        assert!(!same_program(&program, &other));
        // A working choice today: a stable link to a versioned AppImage,
        // reported by the finder as that link, still matches.
        let versioned = real.join("Emu-1.2.3-x86_64.AppImage");
        std::fs::write(&versioned, b"z").unwrap();
        let stable = folder.path().join("Emu.AppImage");
        std::os::unix::fs::symlink(&versioned, &stable).unwrap();
        assert!(same_program(&stable, &stable));
    }
}

#[cfg(test)]
mod layer_tests {
    use super::*;

    fn path_choice(p: &str) -> Choice {
        Choice::Path { path: p.into() }
    }

    /// The old file is what dev.10.6 acts on: a separate-copy choice never
    /// reaches it, whatever is chosen afterwards.
    #[test]
    fn a_separate_choice_never_reaches_the_old_file() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join(FILE_NAME);
        let sep = d.path().join(SEPARATE_FILE_NAME);

        // 1. Nothing saved yet; choosing a separate copy: the old file is still
        // absent, the new one exists.
        let before = load_layers_checked(&old, &sep).unwrap();
        let mut after = before.clone();
        after
            .separate
            .insert("cemu".into(), path_choice("/beside/cemu"));
        save_layers_changed(&old, &sep, &before, &after).unwrap();
        assert!(!old.exists());
        assert!(sep.exists());

        // 2. An old file with an ordinary choice; choosing a separate copy for
        // ANOTHER emulator leaves it byte for byte.
        let mut ordinary = Layers::default();
        ordinary
            .old
            .insert("mgba".into(), path_choice("/usr/bin/mgba"));
        save_layers_changed(&old, &sep, &Layers::default(), &ordinary).unwrap();
        let bytes = std::fs::read(&old).unwrap();
        let before = load_layers_checked(&old, &sep).unwrap();
        let mut after = before.clone();
        after
            .separate
            .insert("ppsspp".into(), path_choice("/beside/ppsspp"));
        save_layers_changed(&old, &sep, &before, &after).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), bytes);

        // 3. Restart: both layers come back, laid over each other.
        let again = load_layers_checked(&old, &sep).unwrap();
        assert_eq!(again.separate.len(), 2);
        assert_eq!(again.old.len(), 1);
        assert_eq!(again.overlaid().len(), 3);

        // 4. Choosing for ANOTHER emulator (an ordinary choice) changes only
        // that entry of the old file; the separate entries stay in their file
        // and do not leak into the old one.
        let separate_bytes = std::fs::read(&sep).unwrap();
        let mut after = again.clone();
        after
            .old
            .insert("snes9x".into(), path_choice("/usr/bin/snes9x"));
        save_layers_changed(&old, &sep, &again, &after).unwrap();
        let old_now = load_checked(&old).unwrap();
        assert_eq!(
            old_now.keys().map(String::as_str).collect::<Vec<_>>(),
            ["mgba", "snes9x"]
        );
        assert_eq!(std::fs::read(&sep).unwrap(), separate_bytes);

        // 5. Choosing an ordinary version for an emulator that had a separate
        // choice: the old file is saved first, then the separate entry goes.
        let mut after = load_layers_checked(&old, &sep).unwrap();
        let loaded = after.clone();
        after
            .old
            .insert("cemu".into(), path_choice("/usr/bin/cemu"));
        after.separate.remove("cemu");
        save_layers_changed(&old, &sep, &loaded, &after).unwrap();
        let end = load_layers_checked(&old, &sep).unwrap();
        assert_eq!(end.old.get("cemu"), Some(&path_choice("/usr/bin/cemu")));
        assert!(!end.separate.contains_key("cemu"));
        assert!(end.separate.contains_key("ppsspp"));
    }

    /// A second file that cannot be read is "unreadable choices": nothing is
    /// guessed, and the old file is not touched by loading it.
    #[test]
    fn an_unreadable_separate_file_is_unreadable_choices() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join(FILE_NAME);
        let sep = d.path().join(SEPARATE_FILE_NAME);
        std::fs::write(&old, r#"{"mgba":{"kind":"path","path":"/usr/bin/mgba"}}"#).unwrap();
        std::fs::write(&sep, "{ not json").unwrap();
        let bytes = std::fs::read(&old).unwrap();
        assert_eq!(load_layers_checked(&old, &sep), Err(UnreadableChoices));
        assert_eq!(std::fs::read(&old).unwrap(), bytes);
    }
}
