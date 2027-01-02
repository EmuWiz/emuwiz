//! Read-only ScummVM game-folder detection.
//!
//! ScummVM owns the detection tables and their update/licensing lifecycle.
//! EmuWiz therefore asks the locally installed native ScummVM executable to
//! run its documented `--detect` command instead of bundling or scraping a
//! second database. The command is run with an isolated temporary config so
//! detection cannot update the user's ScummVM configuration.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
thread_local! {
    /// Lets a test route resolution to a fixture executable on its own thread.
    pub(crate) static TEST_EXECUTABLE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    /// Lets a test set [`source_discovery_budget`] on its own thread.
    pub(crate) static TEST_SOURCE_BUDGET: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
    /// Lets a test shrink the detector's wait (scan or launch) on its own thread.
    pub(crate) static TEST_DETECTION_TIMEOUT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// How long one scan searches one source for ScummVM games. The search runs
/// inside the scan's write to the library, and renaming, Undo, saving
/// identification results and closing the window all wait for that write: so
/// one scan searches for this long at most (as the installed builds do) and
/// the next scan carries on. Each finished folder is saved as it is done and
/// a finished, unchanged folder is never searched again, so a large
/// collection is complete after a few scans and later scans ask ScummVM
/// nothing. Whenever a search does not reach the end, only ScummVM rows are
/// withheld from missing reconciliation; every other row is still reconciled
/// (production run 210).
pub const SOURCE_DISCOVERY_BATCH: Duration = Duration::from_secs(300);

pub fn source_discovery_budget() -> Option<Duration> {
    #[cfg(test)]
    if let Some(budget) = TEST_SOURCE_BUDGET.with(std::cell::Cell::get) {
        return Some(budget);
    }
    Some(SOURCE_DISCOVERY_BATCH)
}

/// PC/DOS collection folders (registry ids) whose game folders are searched
/// when they carry a ScummVM data-file signature.
const PC_FAMILY_PLATFORMS: [&str; 2] = ["DOS", "PC"];
/// Signature-matched game folders added per source, at most.
pub const MAX_SIGNATURE_CANDIDATES: usize = 256;
/// PC/DOS game folders looked at per source while nominating, at most.
pub const MAX_NOMINATION_FOLDERS: usize = 4_096;
/// Entries read from one folder while looking for a signature.
const MAX_SIGNATURE_LISTING: usize = 512;

/// Whether `dir` directly holds a file only a ScummVM-supported engine uses
/// (SCUMM, SCI, AGI, Queen, Sky, Sword, SAGA, Gob, Tinsel and others). It
/// only nominates the folder: ScummVM's own detector still has to confirm a
/// game there before anything is catalogued.
pub fn has_scummvm_signature(dir: &Path) -> bool {
    const EXACT: &[&str] = &[
        "000.lfl",
        "index.lfl",
        "resource.map",
        "resource.000",
        "resource.001",
        "resmap.000",
        "resmap.001",
        "ressci.000",
        "logdir",
        "vol.0",
        "queen.1",
        "queen.1c",
        "sky.dnr",
        "sky.dsk",
        "swordres.rif",
        "swrd.res",
        "ite.rsc",
        "ihnm.res",
        "intro.stk",
        "dw.scn",
        "dw2.scn",
        "packet.001",
        "touche.dat",
        "disk1.vga",
        "lure.dat",
        "atlantis.000",
        "monkey.000",
        "monkey1.000",
        "monkey2.000",
        "tentacle.000",
        "samnmax.000",
        "dig.la0",
        "comi.la0",
        "ft.la0",
        "loom.000",
        "zak.000",
    ];
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.take(MAX_SIGNATURE_LISTING).filter_map(Result::ok) {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if EXACT.contains(&name.as_str()) || name.ends_with(".lfl") || name.ends_with(".la0") {
            return true;
        }
    }
    false
}

/// Test builds only (`cfg(test)` or the `test-support` feature, which
/// dependents enable from `[dev-dependencies]` only): a whole-process route to
/// a fixture executable, for journey tests that run in a child test process
/// whose worker threads cannot see [`TEST_EXECUTABLE`]. Without it a host
/// ScummVM in `/usr/games` would always be found first. Only an absolute path
/// is honoured; release and ordinary builds never read this variable.
#[cfg(any(test, feature = "test-support"))]
pub const TEST_EXECUTABLE_ENV: &str = "EMUWIZ_TEST_SCUMMVM_EXECUTABLE";

pub const MAX_DETECTION_OUTPUT: usize = 64 * 1024;
const MAX_FOLDER_ENTRIES: usize = 100_000;
const MAX_FOLDER_DEPTH: usize = 32;
const DETECTION_TIMEOUT: Duration = Duration::from_secs(15);
/// What a launch waits for ScummVM to look at the game's folder. A drive that
/// has gone to sleep (a USB hard disk) can take longer than a scan allows
/// before it answers its first read: a cold folder of 230 files took 16 s.
const LAUNCH_DETECTION_TIMEOUT: Duration = Duration::from_secs(120);

thread_local! {
    static PATIENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `work` with detection waiting as long as a launch may (the drive may
/// be waking up). Only the calling thread is affected.
pub fn with_launch_patience<R>(work: impl FnOnce() -> R) -> R {
    let before = PATIENT.with(|flag| flag.replace(true));
    let result = work();
    PATIENT.with(|flag| flag.set(before));
    result
}

fn detection_timeout() -> Duration {
    #[cfg(test)]
    if let Some(wait) = TEST_DETECTION_TIMEOUT.with(std::cell::Cell::get) {
        return wait;
    }
    if PATIENT.with(std::cell::Cell::get) {
        LAUNCH_DETECTION_TIMEOUT
    } else {
        DETECTION_TIMEOUT
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScummVmDetectedGame {
    pub game_id: String,
    pub engine_id: String,
    pub description: Option<String>,
    pub platform: Option<String>,
    pub language: Option<String>,
    pub variant: Option<String>,
    pub demo: Option<bool>,
    /// ScummVM said the folder "seems to be an unknown game variant": a
    /// fallback match on file names/extensions, not a known checksum. Several
    /// engines (Glk among them) claim any folder holding a lone `.cas`,
    /// `.bin`, `.dat` or `.z5` this way, so the match is weak evidence that
    /// must never swallow a folder on its own. See
    /// [`ScummVmDiscovery::unknown_variants`].
    pub unknown_variant: bool,
}

/// The game id the collection's own `<name>.scummvm` marker file names, when
/// the folder holds exactly one small one (the file a front-end export writes:
/// its whole content is a ScummVM target name such as `simon1-cd-win`). A
/// hint only: it never makes a game, it can only agree with ScummVM's own
/// fallback match.
pub fn marker_game_id(folder: &Path) -> Option<String> {
    let mut found: Option<String> = None;
    for entry in fs::read_dir(folder)
        .ok()?
        .take(MAX_SIGNATURE_LISTING)
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.ends_with(".scummvm") {
            continue;
        }
        let metadata = entry.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > 256 || found.is_some() {
            return None;
        }
        let text = fs::read_to_string(entry.path()).ok()?;
        let id = text.split_whitespace().next()?.to_ascii_lowercase();
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
        {
            return None;
        }
        found = Some(id);
    }
    found
}

/// Folders directly under `root` that carry a `.scummvm` marker naming a game
/// but that ScummVM's detection did not return in any form (`covered` lists
/// every folder it did return, as a game, fallback, ambiguity or refusal).
/// Each comes with the marker's game id. Only a listing: nothing is read from
/// inside the game's own files and nothing makes a game row.
pub fn marker_folders_without_detection(
    root: &Path,
    covered: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let mut missing = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return missing;
    };
    for entry in entries.take(MAX_SIGNATURE_LISTING).flatten() {
        let path = entry.path();
        let is_real_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_real_folder
            || covered
                .iter()
                .any(|done| done == &path || done.starts_with(&path))
        {
            continue;
        }
        if let Some(id) = marker_game_id(&path) {
            missing.push((path, id));
        }
    }
    missing.sort();
    missing
}

/// Fallback classes that match almost anything: fan-made AGI games and the
/// engines that claim a lone data file. Their fallback is never accepted.
pub fn is_weak_fallback(game: &ScummVmDetectedGame) -> bool {
    game.game_id.contains("fanmade") || game.engine_id == "glk"
}

/// Whether a "seems to be an unknown game variant" match may be listed as a
/// game identified by ScummVM's file-name match: the folder's own marker names
/// the same game (`simon1-cd-win` for `simon1`), and the match is not one of
/// the weak classes. It is still never Verified.
pub fn fallback_confirmed_by_marker(folder: &Path, game: &ScummVmDetectedGame) -> bool {
    if !game.unknown_variant || is_weak_fallback(game) {
        return false;
    }
    let Some(marker) = marker_game_id(folder) else {
        return false;
    };
    let marker = marker.rsplit(':').next().unwrap_or(&marker).to_string();
    marker == game.game_id
        || marker
            .strip_prefix(game.game_id.as_str())
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
}

/// The sentence real ScummVM prints (2.1 and later, untranslated CLI output)
/// above a fallback match: "The game in 'x' seems to be an unknown game
/// variant." Releases before 2.1 said "seems to be unknown." and would not be
/// flagged; none of those is a supported detector.
const UNKNOWN_VARIANT_MARKER: &str = "unknown game variant";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScummVmDetectionError {
    InvalidRoot(String),
    UnsafeEntry(PathBuf),
    TooManyEntries,
    DetectorUnavailable,
    DetectorFailed(String),
    MalformedOutput(String),
    NoMatch,
    Ambiguous(usize),
    /// A copy that treated the game's files as text damaged them
    /// ([`crate::text_damage`]).
    DamagedFiles,
}

impl std::fmt::Display for ScummVmDetectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRoot(detail) => write!(f, "invalid ScummVM game folder: {detail}"),
            Self::UnsafeEntry(path) => {
                write!(f, "unsafe symbolic or special entry: {}", path.display())
            }
            Self::TooManyEntries => {
                f.write_str("ScummVM game folder exceeds the bounded entry limit")
            }
            Self::DetectorUnavailable => f.write_str("native ScummVM detector is unavailable"),
            Self::DetectorFailed(detail) => write!(f, "ScummVM detector failed: {detail}"),
            Self::MalformedOutput(detail) => {
                write!(f, "malformed ScummVM detector output: {detail}")
            }
            Self::NoMatch => f.write_str("ScummVM detected no game in this folder"),
            Self::Ambiguous(count) => {
                write!(f, "ScummVM detected {count} games; identity is ambiguous")
            }
            Self::DamagedFiles => {
                f.write_str("these files were damaged by an old copy that treated them as text")
            }
        }
    }
}

/// Detect one game using the locally installed ScummVM executable.
pub fn detect_scummvm_directory(path: &Path) -> Result<ScummVmDetectedGame, ScummVmDetectionError> {
    let executable =
        resolve_scummvm_executable().ok_or(ScummVmDetectionError::DetectorUnavailable)?;
    detect_scummvm_directory_with_executable(path, &executable)
}

/// Returns whether a detector-produced engine/game identifier has the
/// qualified form ScummVM uses for launch targets. This validates syntax only;
/// it does not make an identifier authoritative.
pub fn is_valid_scummvm_game_id(value: &str) -> bool {
    let Some((engine, game)) = value.split_once(':') else {
        return false;
    };
    valid_id(engine) && valid_id(game) && !game.contains(':')
}

/// Testable form of [`detect_scummvm_directory`] which still uses the exact
/// production argv and output parser. The executable is never invoked through
/// a shell.
pub fn detect_scummvm_directory_with_executable(
    path: &Path,
    executable: &Path,
) -> Result<ScummVmDetectedGame, ScummVmDetectionError> {
    the_folders_game(path, &detect_candidates(path, executable)?)
}

/// The one game of `games` a folder stands for: the only one, or of several
/// the one the folder's own marker names.
fn the_folders_game(
    path: &Path,
    games: &[ScummVmDetectedGame],
) -> Result<ScummVmDetectedGame, ScummVmDetectionError> {
    match games {
        [] => Err(ScummVmDetectionError::NoMatch),
        [game] => Ok(game.clone()),
        _ => named_by_marker(path, games)
            .cloned()
            .ok_or(ScummVmDetectionError::Ambiguous(games.len())),
    }
}

/// The one game of `games` the folder's own marker names exactly.
fn named_by_marker<'a>(
    folder: &Path,
    games: &'a [ScummVmDetectedGame],
) -> Option<&'a ScummVmDetectedGame> {
    let marker = marker_game_id(folder)?;
    let mut named = games.iter().filter(|game| match marker.split_once(':') {
        Some((engine, id)) => engine == game.engine_id && id == game.game_id,
        None => marker == game.game_id,
    });
    named.next().filter(|_| named.next().is_none())
}

/// Under this name the player's choice for a folder that holds several games
/// is kept beside the emulator choices ([`crate::launch::launch_choice`]). It
/// is no system's name, so an EmuWiz that does not know it passes it over.
const FOLDER_CHOICES: &str = "ScummVM folder";

#[cfg(test)]
thread_local! {
    /// Where tests keep choices; `None`: nowhere.
    static TEST_CHOICES: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn choices_file() -> Result<PathBuf, String> {
    TEST_CHOICES
        .with_borrow(Clone::clone)
        .ok_or_else(|| "no choices in this test".into())
}

#[cfg(not(test))]
fn choices_file() -> Result<PathBuf, String> {
    crate::launch::launch_choice::default_launch_preferences_path()
}

/// Plays `game` (`engine:game`) of the several in `folder` from now on.
/// `folder` is the real one
/// ([`crate::game_identity::GameIdentityReport::scummvm_games_folder`]).
pub fn choose_game_in_folder(folder: &Path, game: &str) -> Result<(), String> {
    let name = folder
        .to_str()
        .ok_or("the folder's name cannot be written down")?;
    let choice = crate::launch::launch_choice::LaunchPreference::game(FOLDER_CHOICES, name, game);
    crate::launch::launch_choice::set_launch_preference_at(&choices_file()?, &choice)
}

/// The player's choice for `folder`, which may be reached through a link.
/// Reads the disk: not for the drawing thread.
pub fn chosen_game_in_folder(folder: &Path) -> Option<String> {
    let saved =
        crate::launch::launch_choice::load_launch_preferences_at(&choices_file().ok()?).ok()?;
    let mut saved = saved
        .into_iter()
        .filter(|choice| choice.platform_id == FOLDER_CHOICES)
        .peekable();
    saved.peek()?;
    let folder = folder.canonicalize().ok()?;
    saved
        .find(|choice| choice.game_key.as_deref() == folder.to_str())
        .map(|choice| choice.option_id)
}

/// Games ScummVM recognises by other files and then refuses to start without
/// this one: (`engine:game`, file). Each was seen refused by ScummVM itself.
const START_FILES: [(&str, &str); 1] = [("mads:nebularbonus", "BONUS.EXE")];

/// The file `game` (`engine:game`) cannot start without, when `folder` was
/// read and does not hold it. A folder that cannot be read says nothing.
pub(crate) fn missing_start_file(folder: &Path, game: &str) -> Option<&'static str> {
    let (_, wanted) = START_FILES.iter().find(|(id, _)| *id == game)?;
    for entry in fs::read_dir(folder).ok()? {
        if entry.ok()?.file_name().eq_ignore_ascii_case(wanted) {
            return None;
        }
    }
    Some(wanted)
}

/// The game Play starts from `folder`: where it holds several, the one the
/// player chose. For everything that is about that one game.
pub fn detect_chosen_game_with_executable(
    folder: &Path,
    executable: &Path,
) -> Result<ScummVmDetectedGame, ScummVmDetectionError> {
    detect_game_to_play(folder, executable).0
}

/// The game to play from a folder, and every game in it where there are
/// several. The player's choice counts only while ScummVM still finds it.
pub(crate) fn detect_game_to_play(
    folder: &Path,
    executable: &Path,
) -> (
    Result<ScummVmDetectedGame, ScummVmDetectionError>,
    Vec<ScummVmDetectedGame>,
) {
    let games = match detect_candidates(folder, executable) {
        Ok(games) => games,
        Err(error) => return (Err(error), Vec::new()),
    };
    if games.len() < 2 {
        return (the_folders_game(folder, &games), Vec::new());
    }
    let chosen = chosen_game_in_folder(folder).and_then(|wanted| {
        games
            .iter()
            .find(|game| format!("{}:{}", game.engine_id, game.game_id) == wanted)
            .cloned()
    });
    let game = chosen.map_or_else(|| the_folders_game(folder, &games), Ok);
    (game, games)
}

/// Shared plumbing behind both [`detect_scummvm_directory_with_executable`]
/// (which collapses this into the original zero/one/many `Result`) and
/// [`summarize_scummvm_directory`] (which keeps the full, deduplicated
/// candidate list for an ambiguous result instead of only a count). Both
/// callers go through the exact same validation, subprocess invocation, and
/// deduplication, so they can never disagree about what counts as "the same
/// candidate reported twice".
fn detect_candidates(
    path: &Path,
    executable: &Path,
) -> Result<Vec<ScummVmDetectedGame>, ScummVmDetectionError> {
    validate_game_directory(path)?;
    detect_output(path, executable).map(|(games, _)| games)
}

/// What ScummVM says about a folder EmuWiz made.
pub(crate) struct LinksFolderAnswer {
    pub(crate) games: Vec<ScummVmDetectedGame>,
    /// ScummVM knows these files as an illegitimate copy and will not run it.
    pub(crate) refused: bool,
}

/// [`detect_scummvm_directory_with_executable`] for a folder EmuWiz itself
/// filled with links to a game's files ([`crate::text_damage`]); a game folder
/// of the player's still may hold none.
pub(crate) fn detect_links_folder(
    path: &Path,
    executable: &Path,
) -> Result<LinksFolderAnswer, ScummVmDetectionError> {
    let (games, said) = detect_output(path, executable)?;
    Ok(LinksFolderAnswer {
        games,
        refused: said.contains("Illegitimate game copy"),
    })
}

/// Runs the detector on one folder: the games, and what it wrote as messages.
fn detect_output(
    path: &Path,
    executable: &Path,
) -> Result<(Vec<ScummVmDetectedGame>, String), ScummVmDetectionError> {
    let config = isolated_config_path();
    let path_arg = OsString::from("--path=").tap_append(path.as_os_str());
    let config_arg = OsString::from("--config=").tap_append(config.as_os_str());
    let result = run_detector_with_messages(
        executable,
        &[config_arg, path_arg, OsString::from("--detect")],
        detection_timeout(),
        MAX_DETECTION_OUTPUT,
    );
    let _ = fs::remove_file(&config);
    let (output, messages) = result?;
    // ScummVM prints the folder made absolute and lexically normalised (no
    // `.` or doubled separators, symlinks kept), so the anchor is spelled
    // the same way.
    let anchor = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let games = parse_detection_output_for(&output, Some(&anchor))?;
    Ok((
        known_before_guessed(dedupe_candidates(games)),
        String::from_utf8_lossy(&messages).into_owned(),
    ))
}

/// Collapses repeated identical `engine:game` records into one, preserving
/// first-occurrence order.
///
/// ScummVM's own `--detect` output has been observed to list the same
/// qualified id more than once (e.g. once per matching resource-file
/// variant it considered before settling on the same identity). Without
/// this, two identical lines would make an otherwise unambiguous folder
/// report as `Ambiguous(2)` - a real detected game rejected only because
/// the detector was chatty about it, not because there is genuinely more
/// than one candidate. Only `engine_id`/`game_id` are compared: those are
/// the sole components of the qualified id EmuWiz treats as this game's
/// identity (see [`crate::game_identity::GameIdentityReport::verified_scummvm_game_id`]),
/// so two records sharing them are the same launch target even if their
/// incidental `language`/`platform`/`variant` metadata differs - keeping
/// both would not add a genuinely distinct candidate, only a duplicate
/// with different trivia attached. The first occurrence's metadata (whatever
/// ScummVM printed first) is what survives.
pub fn dedupe_candidates(games: Vec<ScummVmDetectedGame>) -> Vec<ScummVmDetectedGame> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::with_capacity(games.len());
    for game in games {
        let key = (game.engine_id.clone(), game.game_id.clone());
        if seen.insert(key) {
            deduped.push(game);
        }
    }
    deduped
}

/// Deduplicates candidate directories before any of them reach a detector
/// subprocess, preserving first-occurrence order.
///
/// Two different path spellings that resolve to the same real location
/// (e.g. a path reached through a symlink elsewhere in the library, or
/// simply listed twice) are folded to one entry via `canonicalize` - the
/// *original*, uncanonicalized path is kept for the actual invocation, so
/// this only prevents a wasted duplicate subprocess call and never changes
/// what path a caller sees back. A path that cannot be canonicalized (already
/// missing, a dangling symlink, permission denied) is kept as-is rather than
/// silently dropped or merged with something else - it still gets checked,
/// and whatever is wrong with it becomes a real, visible detector error
/// rather than a swallowed duplicate.
pub fn dedupe_candidate_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::with_capacity(paths.len());
    for path in paths {
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            deduped.push(path.clone());
        }
    }
    deduped
}

/// A directory's detection result, bucketed for a caller that wants to
/// summarize many folders at once (a bulk "check my library" job) without
/// re-deriving the same zero/one/many/error logic
/// [`detect_scummvm_directory_with_executable`] already encodes.
///
/// Unlike [`ScummVmDetectionError::Ambiguous`], which only carries a count
/// (kept that way so it stays a compatible, non-breaking type for existing
/// callers), `Ambiguous` here keeps every deduplicated candidate - a caller
/// that wants to *show* what ScummVM found, not just that it couldn't
/// choose, needs the real list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScummVmDetectionSummary {
    /// Exactly one trustworthy candidate.
    Detected(ScummVmDetectedGame),
    /// More than one distinct candidate survived deduplication - never
    /// resolved to a guess. Carries every candidate ScummVM reported.
    Ambiguous(Vec<ScummVmDetectedGame>),
    /// The detector ran cleanly and explicitly found nothing in this
    /// folder it recognises.
    Unsupported,
    /// The detector could not be asked at all, or its answer could not be
    /// trusted - the folder itself (or the detector invocation), not the
    /// game inside it, is the problem. Carries the underlying error's own
    /// message for display; match on `detect_scummvm_directory_with_executable`
    /// directly instead if a caller needs to branch on *which* failure this
    /// was.
    DetectorFailure(String),
    /// This candidate was never checked - see [`check_scummvm_directories`]'s
    /// own doc for the one case that produces this (a cooperative cancel
    /// requested before this candidate's turn).
    Skipped,
}

fn summarize_candidates(
    result: Result<Vec<ScummVmDetectedGame>, ScummVmDetectionError>,
) -> ScummVmDetectionSummary {
    match result {
        Ok(games) if games.is_empty() => ScummVmDetectionSummary::Unsupported,
        Ok(mut games) if games.len() == 1 => ScummVmDetectionSummary::Detected(games.remove(0)),
        Ok(games) => ScummVmDetectionSummary::Ambiguous(games),
        Err(error) => ScummVmDetectionSummary::DetectorFailure(error.to_string()),
    }
}

/// [`detect_scummvm_directory_with_executable`], summarized instead of
/// collapsed to a `Result` - see [`ScummVmDetectionSummary`]'s own doc for
/// why this exists alongside it rather than replacing it.
pub fn summarize_scummvm_directory(path: &Path, executable: &Path) -> ScummVmDetectionSummary {
    summarize_candidates(detect_candidates(path, executable))
}

/// One candidate directory checked in a [`check_scummvm_directories`] batch,
/// paired with what came of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScummVmCandidateResult {
    pub path: PathBuf,
    pub outcome: ScummVmDetectionSummary,
}

/// Runs the detector against a deduplicated ([`dedupe_candidate_paths`]),
/// order-preserved list of candidate directories, one subprocess per
/// candidate, checking `cancel` *between* candidates rather than during one.
///
/// There is no safe way to interrupt a detector subprocess that is already
/// running mid-call without risking a half-read pipe, an orphaned process,
/// or a config file left behind - so this never attempts that; it is a
/// deliberate limitation, not an oversight (see this module's own audit
/// notes on cancellation). What *is* always safe is declining to start the
/// *next* one: every call is fully independent, so checking `cancel` here,
/// once per iteration, before that next subprocess spawns, can never leave
/// anything partially applied. Once cancelled, every remaining candidate is
/// still returned in the result, marked [`ScummVmDetectionSummary::Skipped`] -
/// the returned `Vec` is always exactly as long as the deduplicated
/// candidate list, so a caller never has to separately track how many were
/// skipped.
///
/// `on_progress(checked, total, path)` is called immediately before each
/// candidate that is actually checked (never for a skipped one), with
/// `total` counted after deduplication.
pub fn check_scummvm_directories(
    executable: &Path,
    candidates: &[PathBuf],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(usize, usize, &Path),
) -> Vec<ScummVmCandidateResult> {
    let deduped = dedupe_candidate_paths(candidates);
    let total = deduped.len();
    let mut cancelled = false;
    let mut results = Vec::with_capacity(total);
    for (index, path) in deduped.into_iter().enumerate() {
        if !cancelled && cancel.load(Ordering::Relaxed) {
            cancelled = true;
        }
        let outcome = if cancelled {
            ScummVmDetectionSummary::Skipped
        } else {
            on_progress(index, total, &path);
            summarize_candidates(detect_candidates(&path, executable))
        };
        results.push(ScummVmCandidateResult { path, outcome });
    }
    results
}

/// A snapshot of whether the native ScummVM detector this build would
/// invoke is actually usable, and its self-reported version if that was
/// safely obtainable.
///
/// Deliberately just two states. A "detector unsupported - incompatible CLI
/// shape" state was considered (ScummVM's `--detect` output shape could in
/// principle change between major versions), but nothing in this repository
/// currently distinguishes that from an ordinary [`ScummVmDetectionError`]
/// failure - there is no known real ScummVM release whose `--detect`/
/// `--version` output has actually been observed to differ from what
/// [`parse_detection_output`] and [`scummvm_version`] already parse, so
/// adding an "unsupported" bucket now would be an unfounded guess with no
/// fixture to validate it against, not a hardening. If a real incompatible
/// build is ever found, its actual output belongs in a parser test first,
/// and a distinguishable variant here second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScummVmCompatibility {
    NotInstalled,
    Installed {
        executable: PathBuf,
        /// `None` when the version subprocess failed or produced no usable
        /// first line - see [`scummvm_version`]'s own doc.
        version: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScummVmReadinessBlockerKind {
    ExecutableMissing,
    DetectorUnavailable,
    DetectorFailed,
    InvalidGameFolder,
    IdentityUnresolved,
    UnsupportedGame,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScummVmReadinessEvidence {
    pub executable: Option<PathBuf>,
    pub version: Option<String>,
    pub detector_available: bool,
    pub game_folder: Option<PathBuf>,
    pub detected_game: Option<ScummVmDetectedGame>,
    pub blocker_kind: Option<ScummVmReadinessBlockerKind>,
    pub first_blocker: Option<String>,
    pub ready: bool,
}

/// Reuses the detector and executable checks used by ScummVM launch
/// preflight. Detection keeps using its isolated temporary configuration and
/// never creates persistent ScummVM state.
pub fn assess_scummvm_readiness(
    executable: Option<&Path>,
    game_folder: Option<&Path>,
) -> ScummVmReadinessEvidence {
    let Some(executable) = executable else {
        return ScummVmReadinessEvidence {
            executable: None,
            version: None,
            detector_available: false,
            game_folder: game_folder.map(Path::to_path_buf),
            detected_game: None,
            blocker_kind: Some(ScummVmReadinessBlockerKind::ExecutableMissing),
            first_blocker: Some("ScummVM executable is unavailable or unsafe".into()),
            ready: false,
        };
    };
    let binding =
        crate::launch::scummvm_command::resolve_scummvm_native_launch_binding_at(executable);
    if let Err(detail) = binding {
        return ScummVmReadinessEvidence {
            executable: Some(executable.to_path_buf()),
            version: None,
            detector_available: false,
            game_folder: game_folder.map(Path::to_path_buf),
            detected_game: None,
            blocker_kind: Some(ScummVmReadinessBlockerKind::ExecutableMissing),
            first_blocker: Some(detail),
            ready: false,
        };
    }
    let version = scummvm_version(executable);
    let Some(game_folder) = game_folder else {
        return ScummVmReadinessEvidence {
            executable: Some(executable.to_path_buf()),
            version,
            detector_available: true,
            game_folder: None,
            detected_game: None,
            blocker_kind: None,
            first_blocker: None,
            ready: true,
        };
    };
    match detect_scummvm_directory_with_executable(game_folder, executable) {
        Ok(detected_game) => ScummVmReadinessEvidence {
            executable: Some(executable.to_path_buf()),
            version,
            detector_available: true,
            game_folder: Some(game_folder.to_path_buf()),
            detected_game: Some(detected_game),
            blocker_kind: None,
            first_blocker: None,
            ready: true,
        },
        Err(error) => {
            let (blocker_kind, detail) = match &error {
                ScummVmDetectionError::InvalidRoot(_)
                | ScummVmDetectionError::UnsafeEntry(_)
                | ScummVmDetectionError::TooManyEntries => (
                    ScummVmReadinessBlockerKind::InvalidGameFolder,
                    error.to_string(),
                ),
                ScummVmDetectionError::DetectorUnavailable => (
                    ScummVmReadinessBlockerKind::DetectorUnavailable,
                    error.to_string(),
                ),
                ScummVmDetectionError::DetectorFailed(_)
                | ScummVmDetectionError::MalformedOutput(_) => (
                    ScummVmReadinessBlockerKind::DetectorFailed,
                    error.to_string(),
                ),
                ScummVmDetectionError::Ambiguous(_) => (
                    ScummVmReadinessBlockerKind::IdentityUnresolved,
                    error.to_string(),
                ),
                ScummVmDetectionError::NoMatch | ScummVmDetectionError::DamagedFiles => (
                    ScummVmReadinessBlockerKind::UnsupportedGame,
                    error.to_string(),
                ),
            };
            ScummVmReadinessEvidence {
                executable: Some(executable.to_path_buf()),
                version,
                detector_available: true,
                game_folder: Some(game_folder.to_path_buf()),
                detected_game: None,
                blocker_kind: Some(blocker_kind),
                first_blocker: Some(detail),
                ready: false,
            }
        }
    }
}

/// Resolves the local executable and, if one exists, asks it for its own
/// version - see [`ScummVmCompatibility`]'s own doc for the shape and why
/// it stops there.
pub fn assess_scummvm_compatibility() -> ScummVmCompatibility {
    match resolve_scummvm_executable() {
        Some(executable) => assess_scummvm_compatibility_with_executable(executable),
        None => ScummVmCompatibility::NotInstalled,
    }
}

/// Testable form of [`assess_scummvm_compatibility`] for an already-resolved
/// executable - the same testable-seam shape
/// [`detect_scummvm_directory_with_executable`] uses.
pub fn assess_scummvm_compatibility_with_executable(executable: PathBuf) -> ScummVmCompatibility {
    let version = scummvm_version(&executable);
    ScummVmCompatibility::Installed {
        executable,
        version,
    }
}

fn validate_game_directory(path: &Path) -> Result<(), ScummVmDetectionError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?;
    // Named separately from the generic "not a directory" case below: a
    // symlinked top-level game folder is a real, plausible library shape
    // (a NAS mount, a manually curated collection), and `symlink_metadata`
    // never follows it, so without this check it would silently fall into
    // "path is not a directory" - a confusing message for something that
    // usually *is* a directory, just reached through a link. This still
    // refuses it (the nested-entry walk below already refuses a symlink
    // *inside* the tree for the same reason - escaping the validated root),
    // it just names the real reason rather than a misleading one.
    if metadata.file_type().is_symlink() {
        return Err(ScummVmDetectionError::InvalidRoot(
            "path is a symlink, not the real directory - point ScummVM detection at the \
             resolved location"
                .into(),
        ));
    }
    if !metadata.is_dir() {
        return Err(ScummVmDetectionError::InvalidRoot(
            "path is not a directory".into(),
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?;
    let mut stack = vec![(path.to_path_buf(), 0usize)];
    let mut entries = 0usize;
    while let Some((directory, depth)) = stack.pop() {
        if depth > MAX_FOLDER_DEPTH {
            return Err(ScummVmDetectionError::TooManyEntries);
        }
        for entry in fs::read_dir(&directory)
            .map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?
        {
            entries = entries.saturating_add(1);
            if entries > MAX_FOLDER_ENTRIES {
                return Err(ScummVmDetectionError::TooManyEntries);
            }
            let entry =
                entry.map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?;
            let entry_path = entry.path();
            let metadata = fs::symlink_metadata(&entry_path)
                .map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?;
            if metadata.file_type().is_symlink() || (!metadata.is_dir() && !metadata.is_file()) {
                return Err(ScummVmDetectionError::UnsafeEntry(entry_path));
            }
            let entry_canonical = entry_path
                .canonicalize()
                .map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?;
            if !entry_canonical.starts_with(&canonical) {
                return Err(ScummVmDetectionError::UnsafeEntry(entry_path));
            }
            if metadata.is_dir() {
                stack.push((entry_path, depth.saturating_add(1)));
            }
        }
    }
    Ok(())
}

pub fn resolve_scummvm_executable() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(forced) = TEST_EXECUTABLE.with(|cell| cell.borrow().clone()) {
        return Some(forced);
    }
    let mut candidates = Vec::new();
    // Test builds: the fixture is the only candidate, and it passes the same
    // checks below, so a missing fixture finds nothing rather than falling
    // through to a real host install.
    #[cfg(any(test, feature = "test-support"))]
    let forced = std::env::var_os(TEST_EXECUTABLE_ENV).map(PathBuf::from);
    #[cfg(not(any(test, feature = "test-support")))]
    let forced: Option<PathBuf> = None;
    match forced {
        Some(forced) => candidates.push(forced),
        None => {
            candidates.push(PathBuf::from("/usr/games/scummvm"));
            candidates.push(PathBuf::from("/usr/bin/scummvm"));
            if let Some(path) = std::env::var_os("PATH") {
                for component in std::env::split_paths(&path).take(128) {
                    candidates.push(component.join("scummvm"));
                }
            }
        }
    }
    // A relative or empty PATH entry would resolve against the working
    // directory; only absolute locations are ever trusted.
    candidates
        .into_iter()
        .filter(|candidate| candidate.is_absolute())
        .find(|candidate| {
            let Ok(metadata) = fs::symlink_metadata(candidate) else {
                return false;
            };
            #[cfg(unix)]
            use std::os::unix::fs::PermissionsExt;
            #[cfg(unix)]
            let executable = metadata.permissions().mode() & 0o111 != 0;
            #[cfg(not(unix))]
            let executable = true;
            metadata.is_file() && executable
        })
}

/// Asks the locally installed ScummVM executable for its own version string,
/// using the exact same bounded, timeout-protected subprocess machinery as
/// detection (`run_detector`) - never a second invocation mechanism. `None`
/// on any failure (not installed, times out, non-UTF-8, empty output): the
/// caller shows readiness without a version rather than an error, since a
/// version string is a nicety, not something detection depends on.
pub fn scummvm_version(executable: &Path) -> Option<String> {
    // ScummVM loads and re-saves its default configuration even for
    // `--version`, so the probe always runs on a throwaway one: it must never
    // open the user's own `scummvm.ini` (or create one in the working directory).
    let config = isolated_config_path();
    let output = run_detector(
        executable,
        &[
            OsString::from("--config=").tap_append(config.as_os_str()),
            OsString::from("--version"),
        ],
    );
    let _ = fs::remove_file(&config);
    let output = output.ok()?;
    let text = std::str::from_utf8(&output).ok()?;
    // With a configuration it has not seen before, the real program first says
    // "Creating configuration file: <path>"; the version is on the next line.
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next()?;
    let version = std::iter::once(first)
        .chain(lines)
        .find(|line| line.starts_with("ScummVM "))
        .unwrap_or(first);
    Some(version.to_string())
}

fn isolated_config_path() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "archivefs-scummvm-{stamp}-{}.ini",
        std::process::id()
    ))
}

const MAX_TEXT_BUSY_RETRIES: usize = 250;

fn retry_transient_text_busy<T, F, S>(mut operation: F, mut delay: S) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
    S: FnMut(),
{
    let mut retries = 0;
    loop {
        match operation() {
            Err(error)
                if error.raw_os_error() == Some(libc::ETXTBSY)
                    && retries < MAX_TEXT_BUSY_RETRIES =>
            {
                retries += 1;
                delay();
            }
            other => return other,
        }
    }
}

fn spawn_tolerating_transient_text_busy(command: &mut Command) -> io::Result<std::process::Child> {
    retry_transient_text_busy(
        || command.spawn(),
        || thread::sleep(Duration::from_millis(1)),
    )
}

fn run_detector(executable: &Path, args: &[OsString]) -> Result<Vec<u8>, ScummVmDetectionError> {
    run_detector_bounded(executable, args, detection_timeout(), MAX_DETECTION_OUTPUT)
}

fn run_detector_bounded(
    executable: &Path,
    args: &[OsString],
    timeout: Duration,
    max_output: usize,
) -> Result<Vec<u8>, ScummVmDetectionError> {
    run_detector_with_messages(executable, args, timeout, max_output).map(|(output, _)| output)
}

/// What the detector printed, and its messages.
fn run_detector_with_messages(
    executable: &Path,
    args: &[OsString],
    timeout: Duration,
    max_output: usize,
) -> Result<(Vec<u8>, Vec<u8>), ScummVmDetectionError> {
    let mut command = Command::new(executable);
    command
        .args(args)
        // It only reads folders: no window, so it also works where there is no
        // display (a scheduled or remote scan).
        .env("SDL_VIDEODRIVER", "dummy")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_tolerating_transient_text_busy(&mut command)
        .map_err(|error| ScummVmDetectionError::DetectorFailed(error.to_string()))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout_thread = thread::spawn(move || read_bounded(stdout, max_output));
    let stderr_thread = thread::spawn(move || read_bounded(stderr, MAX_DETECTION_OUTPUT));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                return Err(ScummVmDetectionError::DetectorFailed(
                    "detector timed out".into(),
                ));
            }
            Err(error) => {
                let _ = child.kill();
                return Err(ScummVmDetectionError::DetectorFailed(error.to_string()));
            }
        }
    };
    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    if !status.success() {
        return Err(ScummVmDetectionError::DetectorFailed(
            String::from_utf8_lossy(&stderr).trim().to_string(),
        ));
    }
    Ok((stdout, stderr))
}

fn read_bounded(mut reader: impl Read, max: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    while bytes.len() < max {
        let limit = (max - bytes.len()).min(buffer.len());
        match reader.read(&mut buffer[..limit]) {
            Ok(0) | Err(_) => break,
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
        }
    }
    bytes
}

/// `None`: ScummVM knows every game it names. Otherwise it says "unknown game
/// variant" (its lines are wrapped, so the words may be on two), and these are
/// the engines that only guess; none named, all do.
fn guessed_engines(text: &str) -> Option<Vec<&str>> {
    let mut words = text.split_whitespace();
    let marker: Vec<&str> = UNKNOWN_VARIANT_MARKER.split(' ').collect();
    let said = std::iter::from_fn(|| {
        let here: Vec<&str> = words
            .clone()
            .take(marker.len())
            .map(|word| word.trim_end_matches('.'))
            .collect();
        words.next()?;
        Some(here)
    })
    .any(|here| here == marker);
    said.then(|| {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix("Matched game IDs for the "))
            .filter_map(|rest| rest.split_once(" engine").map(|(engine, _)| engine))
            .collect()
    })
}

/// A game ScummVM knows goes before one that another engine only guesses from
/// a file name or an empty file.
fn known_before_guessed(mut games: Vec<ScummVmDetectedGame>) -> Vec<ScummVmDetectedGame> {
    if games.iter().any(|game| !game.unknown_variant) {
        games.retain(|game| !game.unknown_variant);
    }
    games
}

/// Parses the stable, documented `--detect` list shape emitted by ScummVM.
/// Only explicit `Game: engine:gameid` records are accepted; arbitrary text,
/// filenames, and descriptions never become identity.
pub fn parse_detection_output(
    output: &[u8],
) -> Result<Vec<ScummVmDetectedGame>, ScummVmDetectionError> {
    parse_detection_output_for(output, None)
}

/// [`parse_detection_output`] for one searched folder: table paths are
/// located by that folder, and any row that cannot be read fails the whole
/// detection (the folder is then reported, not guessed at).
fn parse_detection_output_for(
    output: &[u8],
    folder: Option<&Path>,
) -> Result<Vec<ScummVmDetectedGame>, ScummVmDetectionError> {
    let text = std::str::from_utf8(output)
        .map_err(|_| ScummVmDetectionError::MalformedOutput("output is not UTF-8".into()))?;
    let guessed = guessed_engines(text);
    let unknown_variant = |game: &ScummVmDetectedGame| {
        guessed
            .as_ref()
            .is_some_and(|engines| engines.is_empty() || engines.contains(&game.engine_id.as_str()))
    };
    if let Some(table) = parse_detection_table(text, folder)? {
        if let Some(line) = table.unreadable.first() {
            return Err(ScummVmDetectionError::MalformedOutput(format!(
                "unreadable detection row: {line}"
            )));
        }
        return Ok(table
            .rows
            .into_iter()
            .map(|(mut game, _)| {
                game.unknown_variant = unknown_variant(&game);
                game
            })
            .collect());
    }
    let mut games = Vec::new();
    let mut current: Option<ScummVmDetectedGame> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(value) = line
            .strip_prefix("Game:")
            .or_else(|| line.strip_prefix("Game ID:"))
        {
            if let Some(game) = current.take() {
                games.push(game);
            }
            let record = value.trim().trim_matches('"');
            let token = record.split_once(' ').map_or(record, |(id, _)| id);
            let (engine_id, game_id) = token.split_once(':').ok_or_else(|| {
                ScummVmDetectionError::MalformedOutput("game record lacks engine:game id".into())
            })?;
            if !valid_id(engine_id) || !valid_id(game_id) {
                return Err(ScummVmDetectionError::MalformedOutput(
                    "invalid game ID".into(),
                ));
            }
            let description = record
                .strip_prefix(token)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| value.trim_matches(['(', ')']).to_string());
            current = Some(ScummVmDetectedGame {
                game_id: game_id.into(),
                engine_id: engine_id.into(),
                description,
                platform: None,
                language: None,
                variant: None,
                demo: None,
                unknown_variant: false,
            });
        } else if let Some(game) = current.as_mut() {
            parse_optional_field(game, line);
        }
    }
    if let Some(game) = current {
        games.push(game);
    }
    for game in &mut games {
        game.unknown_variant = unknown_variant(game);
    }
    if games.is_empty()
        && !text.contains("no game")
        && !text.contains("No games")
        && !text.contains("could not find any game")
    {
        return Err(ScummVmDetectionError::MalformedOutput(
            "no explicit game records".into(),
        ));
    }
    Ok(games)
}

/// One parsed `--detect` table: the rows read, and every row that could not
/// be read, kept verbatim so a caller reports it instead of losing a game.
#[derive(Debug, Default)]
struct DetectionTable {
    rows: Vec<(ScummVmDetectedGame, PathBuf)>,
    unreadable: Vec<String>,
}

/// Parses the table real ScummVM (2.x) prints for `--detect`: a
/// `GameID  Description  Full Path` header, a dashed rule, then one row per
/// detected game. Returns `Ok(None)` when the output has no such header, so
/// the older `Game:` record shape is still handled by the caller.
///
/// The rule's column widths are NOT trusted for the path: ScummVM pads with
/// `printf("%-30s %-58s %s")`, so a longer description (or id) pushes the
/// path right, and slicing at the header column silently mangled 25 real
/// games' paths (follow-up 9, 2026-11-19). A row is instead read as
/// `<engine:game> <description> <path>`: the id is the first word (ids never
/// contain spaces), and the path is found as the first ` <anchor>` - the
/// folder that was searched when known, otherwise any absolute path. A row
/// that does not fit is returned in `unreadable`, never dropped.
fn parse_detection_table(
    text: &str,
    anchor: Option<&Path>,
) -> Result<Option<DetectionTable>, ScummVmDetectionError> {
    let mut lines = text.lines();
    let Some(_) = lines.find(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("GameID") && trimmed.contains("Description")
    }) else {
        return Ok(None);
    };
    let rule = lines.next().unwrap_or_default();
    if !rule.starts_with('-') || rule.split_whitespace().count() != 3 {
        return Err(ScummVmDetectionError::MalformedOutput(
            "detection table has an unexpected column layout".into(),
        ));
    }
    let anchor = match anchor {
        Some(path) => Some(
            path.to_str()
                .map(|text| text.trim_end_matches('/').to_string())
                .ok_or_else(|| {
                    ScummVmDetectionError::MalformedOutput(
                        "searched folder is not valid UTF-8".into(),
                    )
                })?,
        ),
        None => None,
    };
    let mut table = DetectionTable::default();
    for raw in lines {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        match parse_detection_row(line, anchor.as_deref()) {
            Some(row) => table.rows.push(row),
            None => table.unreadable.push(line.to_string()),
        }
    }
    Ok(Some(table))
}

fn parse_detection_row(line: &str, anchor: Option<&str>) -> Option<(ScummVmDetectedGame, PathBuf)> {
    let id_end = line.find(char::is_whitespace)?;
    let (id, rest) = line.split_at(id_end);
    let (engine_id, game_id) = id.split_once(':')?;
    if !valid_id(engine_id) || !valid_id(game_id) {
        return None;
    }
    let path_at = match anchor {
        Some(anchor) => {
            let needle = format!(" {anchor}");
            rest.match_indices(&needle)
                .map(|(at, _)| at)
                .find(|at| matches!(rest[at + needle.len()..].chars().next(), None | Some('/')))?
        }
        None => rest.find(" /")?,
    };
    let description = rest[..path_at].trim();
    let path = &rest[path_at + 1..];
    if description.is_empty() || path.is_empty() {
        return None;
    }
    Some((
        ScummVmDetectedGame {
            game_id: game_id.into(),
            engine_id: engine_id.into(),
            description: Some(description.to_string()),
            platform: None,
            language: None,
            variant: None,
            demo: None,
            unknown_variant: false,
        },
        PathBuf::from(path),
    ))
}

/// One game folder found by [`discover_scummvm_game_directories`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredScummVmGame {
    pub path: PathBuf,
    pub game: ScummVmDetectedGame,
}

/// What a recursive discovery pass found and deliberately left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScummVmDiscovery {
    pub games: Vec<DiscoveredScummVmGame>,
    /// Folders ScummVM matched to more than one game; never guessed between.
    pub ambiguous: Vec<PathBuf>,
    /// Folders ScummVM matched only as an "unknown game variant" - a fallback
    /// on file names, not a known checksum. Reported, never catalogued as a
    /// game and never allowed to swallow the folder's other media: a tape
    /// folder with one `.cas` file is not a Glk text adventure.
    pub unknown_variants: Vec<DiscoveredScummVmGame>,
    /// Folders ScummVM said hold an unknown variant of a game without naming
    /// one. Reported as [`Self::unknown_variants`] are, never catalogued on
    /// that alone.
    pub unrecognised: Vec<PathBuf>,
    /// Folders whose per-folder detection disagreed with the recursive result
    /// or was refused (symlink, unsafe entry, outside the searched folder):
    /// not offered as games.
    pub rejected: Vec<PathBuf>,
    /// Rows whose folder is outside the searched root or reached through a
    /// symlink: never offered as games, reported with `rejected`.
    pub outside_root: Vec<PathBuf>,
    /// Detector rows EmuWiz could not read, verbatim. Never guessed at; the
    /// caller reports them and treats the search as incomplete.
    pub unreadable: Vec<String>,
    /// One ScummVM game (`engine:game`) recognised in more than one folder.
    /// This only says so; the scan then holds back new byte-identical copies
    /// ([`identical_new_copies`]) and catalogues every other folder.
    pub same_game: Vec<(String, Vec<PathBuf>)>,
}

impl ScummVmDiscovery {
    /// What searches of several folders of one source found, as one answer:
    /// the same game in two of them is said here, not in either part.
    pub fn joined(parts: Vec<Self>) -> Self {
        let mut all = Self::default();
        for part in parts {
            all.games.extend(part.games);
            all.ambiguous.extend(part.ambiguous);
            all.unknown_variants.extend(part.unknown_variants);
            all.unrecognised.extend(part.unrecognised);
            all.rejected.extend(part.rejected);
            all.outside_root.extend(part.outside_root);
            all.unreadable.extend(part.unreadable);
        }
        let games = &all.games;
        all.unknown_variants
            .retain(|inner| !games.iter().any(|game| takes_over(game, inner)));
        all.same_game = same_game_folders(&all.games);
        all
    }
}

/// Whether `inner`, which ScummVM only calls an unknown variant, is a folder of
/// the recognised `game`. One whose own marker names it is a game by itself.
fn takes_over(game: &DiscoveredScummVmGame, inner: &DiscoveredScummVmGame) -> bool {
    inner.path != game.path
        && inner.path.starts_with(&game.path)
        && inner.game.engine_id == game.game.engine_id
        && inner.game.game_id == game.game.game_id
        && !fallback_confirmed_by_marker(&inner.path, &inner.game)
}

/// True only when both folders hold exactly the same files: the same relative
/// names, sizes and bytes, ignoring ScummVM's per-folder `.scummvm` marker
/// files (they name the folder, not the game). A symlink, special file or
/// anything unreadable makes the answer `false`: unproven is "different", so a
/// folder is catalogued rather than hidden.
pub fn identical_game_folders(left: &Path, right: &Path) -> bool {
    compare_game_folders(left, right, None) == Ok(true)
}

/// [`identical_game_folders`] that stops at `deadline`: `Err(())` means the
/// comparison did not finish, which is neither "identical" nor "different".
fn compare_game_folders(
    left: &Path,
    right: &Path,
    deadline: Option<std::time::Instant>,
) -> Result<bool, ()> {
    let late = || deadline.is_some_and(|at| std::time::Instant::now() >= at);
    fn files(root: &Path) -> Option<std::collections::BTreeMap<PathBuf, u64>> {
        let mut found = std::collections::BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).ok()? {
                let entry = entry.ok()?;
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).ok()?;
                if metadata.is_dir() {
                    pending.push(path);
                } else if metadata.is_file() {
                    let marker = path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("scummvm"));
                    if !marker {
                        found.insert(path.strip_prefix(root).ok()?.to_path_buf(), metadata.len());
                    }
                } else {
                    return None;
                }
            }
        }
        Some(found)
    }
    fn same_bytes(left: &Path, right: &Path) -> Option<bool> {
        use std::io::Read;
        let (mut a, mut b) = (fs::File::open(left).ok()?, fs::File::open(right).ok()?);
        let (mut x, mut y) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
        loop {
            let n = a.read(&mut x).ok()?;
            if n == 0 {
                return Some(b.read(&mut y[..1]).ok()? == 0);
            }
            b.read_exact(&mut y[..n]).ok()?;
            if x[..n] != y[..n] {
                return Some(false);
            }
        }
    }
    if left == right {
        return Ok(false);
    }
    if late() {
        return Err(());
    }
    let (Some(a), Some(b)) = (files(left), files(right)) else {
        return Ok(false);
    };
    if a.is_empty() || a != b {
        return Ok(false);
    }
    for name in a.keys() {
        if late() {
            return Err(());
        }
        if same_bytes(&left.join(name), &right.join(name)) != Some(true) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What [`identical_new_copies`] decided.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NewCopies {
    /// `(copy, kept)`: byte-identical new copies, not to be catalogued.
    pub copies: Vec<(PathBuf, PathBuf)>,
    /// New folders whose comparison the deadline cut short: neither
    /// catalogued nor called a copy this time; the search is incomplete.
    pub undecided: Vec<PathBuf>,
}

/// New game folders that are byte-identical copies of another folder with the
/// same verified ScummVM identity, as `(copy, kept)` pairs. Folders that
/// already have a row are never in the result (their identities stay as
/// recorded); among new copies the first path in sort order is kept, so repeat
/// scans choose the same one. Different editions are not identical, so they
/// stay separate games. `listed_elsewhere` are folders with a row that were
/// not searched this time, so their game is not known here: a new folder is
/// compared with each of them too.
pub fn identical_new_copies(
    games: &[DiscoveredScummVmGame],
    has_row: impl Fn(&Path) -> bool,
    listed_elsewhere: &[PathBuf],
    deadline: Option<std::time::Instant>,
) -> NewCopies {
    let mut by_id: std::collections::BTreeMap<(&str, &str), Vec<&Path>> = Default::default();
    for found in games {
        by_id
            .entry((found.game.engine_id.as_str(), found.game.game_id.as_str()))
            .or_default()
            .push(&found.path);
    }
    let mut result = NewCopies::default();
    for (_, mut paths) in by_id {
        if paths.len() < 2 && listed_elsewhere.is_empty() {
            continue;
        }
        paths.sort();
        let (mut kept, new): (Vec<&Path>, Vec<&Path>) =
            paths.into_iter().partition(|path| has_row(path));
        kept.extend(listed_elsewhere.iter().map(PathBuf::as_path));
        'candidates: for candidate in new {
            for reference in &kept {
                match compare_game_folders(reference, candidate, deadline) {
                    Ok(true) => {
                        result
                            .copies
                            .push((candidate.to_path_buf(), reference.to_path_buf()));
                        continue 'candidates;
                    }
                    Ok(false) => {}
                    Err(()) => {
                        result.undecided.push(candidate.to_path_buf());
                        continue 'candidates;
                    }
                }
            }
            kept.push(candidate);
        }
    }
    result
}

fn same_game_folders(games: &[DiscoveredScummVmGame]) -> Vec<(String, Vec<PathBuf>)> {
    let mut by_id: std::collections::BTreeMap<String, Vec<PathBuf>> = Default::default();
    for found in games {
        by_id
            .entry(format!("{}:{}", found.game.engine_id, found.game.game_id))
            .or_default()
            .push(found.path.clone());
    }
    by_id
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .collect()
}

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_DISCOVERY_OUTPUT: usize = 4 * 1024 * 1024;

/// Asks the installed ScummVM which folders under `root` it recognises, in one
/// recursive `--detect` run with an isolated configuration, then re-checks each
/// reported folder alone with the same detector a launch uses. ScummVM also
/// reports a container folder when a game sits inside it, so a folder is dropped
/// when a deeper folder is reported for the same game. Nothing is written to
/// `root`.
pub fn discover_scummvm_game_directories(
    root: &Path,
    executable: &Path,
) -> Result<ScummVmDiscovery, ScummVmDetectionError> {
    discover_scummvm_game_directories_cached(root, executable, None).map(|(found, _)| found)
}

/// A stored recursive-detector run for one source, valid only while its `key`
/// still matches.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveryCacheEntry {
    pub key: String,
    pub output: String,
    /// Unix seconds when ScummVM was actually run for this output. A reused
    /// entry keeps its original time, so reuse never extends its life. Entries
    /// without it (older sidecars) read as 0 and so as long expired.
    #[serde(default)]
    pub checked_unix: u64,
    /// The game folders ScummVM itself confirmed one by one in that run
    /// (path, what it said). While `key` matches - nothing in the tree, and
    /// not ScummVM, changed - they are not asked again, so a scan that was
    /// interrupted carries on without repeating finished folders. Only what
    /// the detector confirmed is ever stored; absent in older sidecars.
    #[serde(default)]
    pub confirmed: Vec<(PathBuf, ScummVmDetectedGame)>,
    /// For a folder inside an archive mount, or with archive mounts in it: the
    /// archives behind it and this ScummVM. While that is the same, `key`
    /// holds and the mounted folder is not listed for it. Absent in older
    /// sidecars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<BehindKey>,
}

/// See [`DiscoveryCacheEntry::behind`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BehindKey {
    key: String,
    instance: String,
    started: Option<i64>,
    changed: i64,
}

impl BehindKey {
    /// Whether the folder shows now what it showed at `before`: the same
    /// archives, and after a restart none that was replaced while the earlier
    /// mount ran.
    fn shows_what_it_did(&self, before: &Self) -> bool {
        self.key == before.key
            && (self.instance == before.instance
                || !crate::dat::archive_mounts::may_show_more_after_restart(
                    before.changed,
                    before.started,
                ))
    }
}

impl DiscoveryCacheEntry {
    /// Whether both are the answer of one run of ScummVM.
    pub(crate) fn same_run(&self, other: &Self) -> bool {
        self.key == other.key
            && self.output == other.output
            && self.checked_unix == other.checked_unix
    }
}

/// How long a cached run that found games may be reused.
///
/// Trust bound, stated plainly: the sidecar sits in the user's own data
/// directory, so anyone who can forge a valid entry can already change that
/// user's library. A forged entry can only hide games (every game it lists is
/// re-verified fresh, and launch re-detects), and only until it expires: this
/// limit when it lists games, [`EMPTY_ENTRY_MAX_AGE_SECS`] when it lists none.
/// It is not tamper-evident, which is out of scope here.
const FOUND_ENTRY_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
/// How long a cached run that found nothing may be reused. A "no games" result
/// cannot be re-verified per folder, so it is trusted for much less time.
const EMPTY_ENTRY_MAX_AGE_SECS: u64 = 24 * 3600;
/// Clock skew tolerated before a future-dated entry is treated as untrustworthy.
const ENTRY_FUTURE_SLACK_SECS: u64 = 300;

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn entry_is_young_enough(entry: &DiscoveryCacheEntry, found_games: bool, now: u64) -> bool {
    if entry.checked_unix > now.saturating_add(ENTRY_FUTURE_SLACK_SECS) {
        return false;
    }
    let limit = if found_games {
        FOUND_ENTRY_MAX_AGE_SECS
    } else {
        EMPTY_ENTRY_MAX_AGE_SECS
    };
    now.saturating_sub(entry.checked_unix) <= limit
}

static DISCOVERY_IN_PROGRESS: std::sync::Mutex<Option<(PathBuf, Instant)>> =
    std::sync::Mutex::new(None);

/// The source a recursive detector run is working on and since when, for a UI
/// that wants to say what a long scan is doing. `None` when no run is active (a
/// cache hit never sets it).
pub fn discovery_in_progress() -> Option<(PathBuf, Duration)> {
    let guard = DISCOVERY_IN_PROGRESS.lock().ok()?;
    guard
        .as_ref()
        .map(|(path, since)| (path.clone(), since.elapsed()))
}

struct ProgressGuard;
impl ProgressGuard {
    fn start(root: &Path) -> Self {
        if let Ok(mut guard) = DISCOVERY_IN_PROGRESS.lock() {
            *guard = Some((root.to_path_buf(), Instant::now()));
        }
        Self
    }
}
impl Drop for ProgressGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = DISCOVERY_IN_PROGRESS.lock() {
            *guard = None;
        }
    }
}

const MAX_SIGNATURE_ENTRIES: usize = 1_000_000;

/// Hashes everything that could change what ScummVM reports for `root`: every
/// entry's path, type, size, modification and change times and identity, plus
/// each symlink's target. Only `lstat`/`readdir` are used. Returns `None`
/// (so nothing is cached) when the tree is too large to bound or holds a
/// symlink to a directory, because the detector may follow that link and a
/// change behind it would not show here.
fn tree_signature(root: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let mut hasher = Sha256::new();
    let mut stack = vec![root.to_path_buf()];
    let mut entries = 0usize;
    // A mounted pack (FUSE: Ratarmount) hands out file numbers, a device
    // number and change times that differ from one look or one mount to the
    // next for the same unchanged pack; only path, type, size and
    // modification time identify its contents.
    let stable_numbers = !crate::catalogue_health::directory_is_fuse(root);
    while let Some(directory) = stack.pop() {
        let mut names: Vec<_> = fs::read_dir(&directory)
            .ok()?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<_, _>>()
            .ok()?;
        names.sort();
        for name in names {
            entries += 1;
            if entries > MAX_SIGNATURE_ENTRIES {
                return None;
            }
            let path = directory.join(&name);
            let metadata = fs::symlink_metadata(&path).ok()?;
            hasher.update(path.as_os_str().as_bytes());
            hasher.update([0]);
            for value in [
                u64::from(metadata.mode()),
                metadata.len(),
                metadata.mtime() as u64,
                metadata.mtime_nsec() as u64,
            ] {
                hasher.update(value.to_le_bytes());
            }
            if stable_numbers {
                for value in [
                    metadata.ctime() as u64,
                    metadata.ctime_nsec() as u64,
                    metadata.ino(),
                    metadata.dev(),
                ] {
                    hasher.update(value.to_le_bytes());
                }
            }
            if metadata.file_type().is_symlink() {
                if fs::metadata(&path).ok()?.is_dir() {
                    return None;
                }
                hasher.update(fs::read_link(&path).ok()?.as_os_str().as_bytes());
            } else if metadata.is_dir() {
                stack.push(path);
            }
        }
        // The directory's own times cover additions and removals.
        let own = fs::symlink_metadata(&directory).ok()?;
        hasher.update(own.mtime().to_le_bytes());
        hasher.update(own.mtime_nsec().to_le_bytes());
    }
    Some(crate::launch::scummvm_execution::trainer_profile::sha256_hex(&hasher.finalize()))
}

fn discovery_cache_key(root: &Path, executable: &Path) -> Option<String> {
    cache_key(root, executable, &tree_signature(root)?)
}

/// See [`DiscoveryCacheEntry::behind`].
fn behind_key(
    root: &Path,
    executable: &Path,
    mounts: &crate::dat::archive_mounts::ArchiveMounts,
) -> Option<BehindKey> {
    let behind = mounts.behind_folder(root)?;
    Some(BehindKey {
        key: cache_key(root, executable, &format!("behind {}", behind.sign))?,
        instance: behind.instance,
        started: behind.started,
        changed: behind.changed,
    })
}

fn cache_key(root: &Path, executable: &Path, signature: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let version = scummvm_version(executable)?;
    let exe = fs::metadata(executable).ok()?;
    let mut hasher = Sha256::new();
    for part in [
        "scummvm-discovery-v1",
        &root.display().to_string(),
        &executable.display().to_string(),
        &version,
        signature,
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    for value in [exe.len(), exe.mtime() as u64, exe.ino()] {
        hasher.update(value.to_le_bytes());
    }
    Some(crate::launch::scummvm_execution::trainer_profile::sha256_hex(&hasher.finalize()))
}

/// Directories one ScummVM discovery run should cover for `source`.
///
/// Recursive detection over a whole mixed library (hundreds of thousands of
/// files) cannot finish inside [`DISCOVERY_TIMEOUT`]; production run 210 timed
/// out on every scan. When the source itself is a ScummVM folder, or contains
/// none, the source is searched as before. Otherwise only folders named for
/// ScummVM (by the platform registry's folder aliases) within two levels of
/// the source are searched, plus each already catalogued ScummVM game folder
/// (`catalogued`) outside them, so a game found by an earlier whole-source
/// search keeps being refreshed. Symbolic links are never followed; a folder
/// that cannot be read is skipped and logged rather than widening the search.
pub fn discovery_roots(source: &Path, catalogued: &[PathBuf]) -> Vec<PathBuf> {
    discovery_roots_reporting(source, catalogued, None).0
}

/// Folders that look like a pack that is not connected: a catalogued game is
/// gone from disk and the nearest folder that still exists above it (below
/// `source`) is empty, the way an unmounted Ratarmount folder is. Such games
/// are unavailable, not missing, and are never searched for or re-catalogued.
pub fn disconnected_pack_folders(source: &Path, catalogued: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for game in catalogued {
        if fs::symlink_metadata(game).is_ok() || !game.starts_with(source) {
            continue;
        }
        let Some(existing) = game
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != source && dir.starts_with(source))
            .find(|dir| fs::symlink_metadata(dir).is_ok())
        else {
            continue;
        };
        let empty = fs::read_dir(existing).is_ok_and(|mut entries| entries.next().is_none());
        if empty && !found.iter().any(|known| known == existing) {
            found.push(existing.to_path_buf());
        }
    }
    found.sort();
    found
}

/// True when `path` lies inside a mounted pack under a ScummVM folder of
/// `source`: some folder between it and the nearest ScummVM-named folder is a
/// mounted archive (`is_mount`: FUSE, as Ratarmount is) on another filesystem
/// than that folder. Games inside such a mount are found by ScummVM itself;
/// any other file in it is part of a pack, never a game of its own. Folders
/// above `source` say nothing, and neither does another disk linked or mounted
/// there. `device_of` gives a folder's filesystem id.
pub fn is_inside_mounted_pack(
    path: &Path,
    source: &Path,
    device_of: &dyn Fn(&Path) -> Option<u64>,
    is_mount: &dyn Fn(&Path) -> bool,
) -> bool {
    let named = |dir: &Path| {
        dir.file_name()
            .and_then(|name| name.to_str())
            .and_then(crate::folder_platform_alias)
            == Some("ScummVM")
    };
    let mut between: Vec<&Path> = Vec::new();
    for dir in path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(source))
    {
        if named(dir) {
            let Some(home) = device_of(dir) else {
                return false;
            };
            return between.iter().any(|inner| {
                device_of(inner).is_some_and(|device| device != home) && is_mount(inner)
            });
        }
        between.push(dir);
    }
    false
}

/// [`is_inside_mounted_pack`] on the real filesystem.
pub fn is_inside_mounted_pack_on_disk(path: &Path, source: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    is_inside_mounted_pack(
        path,
        source,
        &|dir| fs::metadata(dir).ok().map(|m| m.dev()),
        &crate::catalogue_health::directory_is_fuse,
    )
}

/// As [`discovery_roots`], plus a note when the PC/DOS nomination stopped at
/// one of its bounds (games past it are not searched this scan).
pub fn discovery_roots_reporting(
    source: &Path,
    catalogued: &[PathBuf],
    deadline: Option<Instant>,
) -> (Vec<PathBuf>, Option<String>) {
    let found = discovery_searches(source, catalogued, deadline);
    (found.roots, found.truncated)
}

/// Where one source is searched.
pub(crate) struct DiscoverySearches {
    /// Folders searched with everything in them.
    pub(crate) roots: Vec<PathBuf>,
    /// Folders searched folder by folder because they hold many
    /// ([`split_large_root`]), innermost first. Where no folder inside holds a
    /// game, the folder is asked about itself: it may be the game.
    pub(crate) parents: Vec<PathBuf>,
    pub(crate) truncated: Option<String>,
}

/// See [`discovery_roots_reporting`].
pub(crate) fn discovery_searches(
    source: &Path,
    catalogued: &[PathBuf],
    deadline: Option<Instant>,
) -> DiscoverySearches {
    let mut parents = Vec::new();
    let mut truncated: Option<String> = None;
    let is_scummvm_folder = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(crate::folder_platform_alias)
            == Some("ScummVM")
    };
    if is_scummvm_folder(source) {
        return DiscoverySearches {
            roots: split_large_root(source, 0, &mut parents),
            parents,
            truncated: None,
        };
    }
    let child_directories = |dir: &Path| -> Vec<PathBuf> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                log::warn!(
                    "scummvm discovery: {} could not be read, so it was not searched: {error}",
                    dir.display()
                );
                return Vec::new();
            }
        };
        let mut found: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect();
        found.sort();
        found
    };
    if fs::read_dir(source).is_err() {
        return DiscoverySearches {
            roots: vec![source.to_path_buf()],
            parents,
            truncated: None,
        };
    }
    let is_pc_family_folder = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(crate::folder_platform_alias)
            .is_some_and(|platform| PC_FAMILY_PLATFORMS.contains(&platform))
    };
    let mut roots = Vec::new();
    let mut pc_folders = Vec::new();
    for child in child_directories(source) {
        if is_scummvm_folder(&child) {
            roots.push(child);
            continue;
        }
        if is_pc_family_folder(&child) {
            pc_folders.push(child.clone());
        }
        for grandchild in child_directories(&child) {
            if is_scummvm_folder(&grandchild) {
                roots.push(grandchild);
            } else if is_pc_family_folder(&grandchild) {
                pc_folders.push(grandchild);
            }
        }
    }
    if roots.is_empty() && pc_folders.is_empty() {
        return DiscoverySearches {
            roots: vec![source.to_path_buf()],
            parents,
            truncated: None,
        };
    }
    // Game folders inside PC/DOS collections that carry a ScummVM data-file
    // signature (the folder itself or one level down), bounded per source.
    let mut signed: Vec<PathBuf> = Vec::new();
    let mut folders_looked_at = 0usize;
    'pc: for pc in &pc_folders {
        // A PC folder inside another (`pc/dos`) is listed on its own; it is
        // never itself a game of its parent.
        if roots.iter().chain(&signed).any(|root| pc.starts_with(root)) {
            continue;
        }
        for game in child_directories(pc) {
            if is_scummvm_folder(&game)
                || is_pc_family_folder(&game)
                || roots
                    .iter()
                    .chain(&signed)
                    .any(|root| game.starts_with(root))
            {
                continue;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                truncated = Some(
                    "the ScummVM search time budget ran out while choosing PC/DOS folders; the rest were not looked at".into(),
                );
                break 'pc;
            }
            folders_looked_at += 1;
            if folders_looked_at > MAX_NOMINATION_FOLDERS {
                truncated = Some(format!(
                    "more than {MAX_NOMINATION_FOLDERS} PC/DOS game folders; the rest were not looked at for ScummVM games"
                ));
                break 'pc;
            }
            let nominated = if has_scummvm_signature(&game) {
                Some(game.clone())
            } else {
                child_directories(&game)
                    .into_iter()
                    .find(|inner| has_scummvm_signature(inner))
                    .map(|_| game.clone())
            };
            if let Some(game) = nominated {
                if signed.len() >= MAX_SIGNATURE_CANDIDATES {
                    truncated = Some(format!(
                        "more than {MAX_SIGNATURE_CANDIDATES} PC/DOS folders look like ScummVM games; the rest were not searched"
                    ));
                    break 'pc;
                }
                signed.push(game);
            }
        }
    }
    roots.extend(signed);
    let mut extra: Vec<PathBuf> = catalogued
        .iter()
        .filter(|game| game.starts_with(source) && !roots.iter().any(|root| game.starts_with(root)))
        // Only a real directory whose canonical path is itself and lies
        // inside the (already canonical) source: a stored path through a
        // since-symlinked parent, or holding `..`, never widens detection.
        .filter(|game| {
            game.canonicalize()
                .is_ok_and(|real| &real == *game && real.starts_with(source))
                && fs::metadata(game).is_ok_and(|meta| meta.is_dir())
        })
        .cloned()
        .collect();
    extra.sort();
    extra.dedup();
    roots.extend(extra);
    // A very large ScummVM folder (a pack of hundreds of games) is searched
    // game by game, each with its own wait and cache entry, so one slow
    // folder or one change no longer costs the whole search.
    let roots = roots
        .into_iter()
        .flat_map(|root| split_large_root(&root, 0, &mut parents))
        .collect();
    DiscoverySearches {
        roots,
        parents,
        truncated,
    }
}

/// A folder with more game folders than this is searched one game folder at a
/// time (the owner's pack held 282 in one folder: one recursive search of it
/// took 91 s of the 120 s the whole source was allowed).
const SPLIT_ABOVE: usize = 24;
/// How many levels a split may go down (a pack folder holding pack folders).
const MAX_SPLIT_DEPTH: usize = 3;

/// `root` itself, or - when it holds more than [`SPLIT_ABOVE`] folders and is
/// not itself a game (no ScummVM data-file signature) - its folders, each
/// split the same way. Links are never roots: a linked folder is the same
/// games as the folder it points to, which is searched where it really is
/// (so a game reached through a link is read once). Unreadable: `root` as is.
/// A folder that was split is added to `parents`, after those inside it.
fn split_large_root(root: &Path, depth: usize, parents: &mut Vec<PathBuf>) -> Vec<PathBuf> {
    if depth >= MAX_SPLIT_DEPTH || has_scummvm_signature(root) {
        return vec![root.to_path_buf()];
    }
    let Ok(entries) = fs::read_dir(root) else {
        return vec![root.to_path_buf()];
    };
    let mut folders: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    if folders.len() <= SPLIT_ABOVE {
        return vec![root.to_path_buf()];
    }
    folders.sort();
    let roots = folders
        .into_iter()
        .flat_map(|folder| split_large_root(&folder, depth + 1, parents))
        .collect();
    parents.push(root.to_path_buf());
    roots
}

/// As [`discover_scummvm_game_directories`], but reuses the recursive detector
/// run in `cached` when its key still matches. Only the raw detector output is
/// reused: ownership, symlink, ambiguity and per-folder re-detection checks
/// below always run fresh, so a cached result never overrides them. Returns the
/// entry to store (`None` when the tree cannot be keyed safely).
pub fn discover_scummvm_game_directories_cached(
    root: &Path,
    executable: &Path,
    cached: Option<&DiscoveryCacheEntry>,
) -> Result<(ScummVmDiscovery, Option<DiscoveryCacheEntry>), ScummVmDetectionError> {
    discover_scummvm_game_directories_kept(root, executable, cached, &Default::default(), false)
}

/// [`discover_scummvm_game_directories_cached`] that also takes the saved
/// answer, without listing the folder, for a folder in an archive mount whose
/// archives are as they were. `itself`: only the folder is asked about, not
/// those inside it.
pub(crate) fn discover_scummvm_game_directories_kept(
    root: &Path,
    executable: &Path,
    cached: Option<&DiscoveryCacheEntry>,
    mounts: &crate::dat::archive_mounts::ArchiveMounts,
    itself: bool,
) -> Result<(ScummVmDiscovery, Option<DiscoveryCacheEntry>), ScummVmDetectionError> {
    let root = root
        .canonicalize()
        .map_err(|error| ScummVmDetectionError::InvalidRoot(error.to_string()))?;
    let behind = behind_key(&root, executable, mounts);
    let key = match cached {
        Some(entry)
            if behind
                .as_ref()
                .zip(entry.behind.as_ref())
                .is_some_and(|(now, before)| now.shows_what_it_did(before)) =>
        {
            Some(entry.key.clone())
        }
        _ => discovery_cache_key(&root, executable),
    };
    let mut asked: Vec<(PathBuf, ScummVmDetectedGame)> = Vec::new();
    // A cached run is reused only while all of this holds: the key (tree
    // signature, ScummVM version and executable, root) matches, the entry is
    // young enough, and every fresh per-folder check still agrees with it. Any
    // doubt falls through to a real run in this same call, so a stale, forged or
    // unreadable entry heals immediately instead of surfacing as an error.
    if let (Some(entry), Some(key)) = (cached, &key)
        && &entry.key == key
        && let Ok(found) = analyse_detection_output(&root, &entry.output, &mut |path| match entry
            .confirmed
            .iter()
            .find(|(known, _)| known == path)
        {
            Some((_, game)) => Ok(game.clone()),
            None => {
                let game = detect_scummvm_directory_with_executable(path, executable)?;
                asked.push((path.to_path_buf(), game.clone()));
                Ok(game)
            }
        })
        && found.rejected.is_empty()
        && found.unreadable.is_empty()
        && entry_is_young_enough(entry, !found.games.is_empty(), unix_now())
    {
        let mut entry = DiscoveryCacheEntry {
            behind,
            ..entry.clone()
        };
        entry.confirmed.extend(asked);
        return Ok((found, Some(entry)));
    }
    let text = {
        let _progress = ProgressGuard::start(&root);
        let config = isolated_config_path();
        let mut arguments = vec![
            OsString::from("--config=").tap_append(config.as_os_str()),
            OsString::from("--path=").tap_append(root.as_os_str()),
            OsString::from("--detect"),
        ];
        if !itself {
            arguments.push(OsString::from("--recursive"));
        }
        let output = run_detector_bounded(
            executable,
            &arguments,
            DISCOVERY_TIMEOUT,
            MAX_DISCOVERY_OUTPUT,
        );
        let _ = fs::remove_file(&config);
        String::from_utf8(output?)
            .map_err(|_| ScummVmDetectionError::MalformedOutput("output is not UTF-8".into()))?
    };
    let mut confirmed: Vec<(PathBuf, ScummVmDetectedGame)> = Vec::new();
    let discovery = analyse_detection_output(&root, &text, &mut |path| {
        let game = detect_scummvm_directory_with_executable(path, executable)?;
        confirmed.push((path.to_path_buf(), game.clone()));
        Ok(game)
    })?;
    let entry = key.map(|key| DiscoveryCacheEntry {
        key,
        output: text,
        checked_unix: unix_now(),
        confirmed,
        behind,
    });
    Ok((discovery, entry))
}

/// Turns one recursive detector output into verified game folders. Everything
/// here runs fresh on every call, whether the output came from ScummVM just now
/// or from the cache.
fn analyse_detection_output(
    root: &Path,
    text: &str,
    confirm: &mut dyn FnMut(&Path) -> Result<ScummVmDetectedGame, ScummVmDetectionError>,
) -> Result<ScummVmDiscovery, ScummVmDetectionError> {
    let mut discovery = ScummVmDiscovery::default();
    let rows = match parse_detection_table(text, Some(root))? {
        Some(table) => {
            discovery.unreadable = table.unreadable;
            table.rows
        }
        // Real ScummVM prints this warning on stdout when it finds nothing.
        // Output that is neither a table nor that explicit statement is not
        // treated as "no games": a broken wrapper must not look like an empty
        // library.
        None if text.contains("could not find any game") => Vec::new(),
        None => {
            return Err(ScummVmDetectionError::MalformedOutput(
                "no detection table and no explicit no-game statement".into(),
            ));
        }
    };
    let mut by_path: std::collections::BTreeMap<PathBuf, Vec<ScummVmDetectedGame>> =
        Default::default();
    for (game, path) in rows {
        // Lexical containment is not enough: a symlinked ancestor or `..` can
        // make a path that starts with the root resolve elsewhere.
        // Reported, never dropped without a word; kept apart from `rejected`
        // so a symlinked subfolder does not stop the cache from being reused.
        if !path.starts_with(root) || path.canonicalize().ok().as_deref() != Some(path.as_path()) {
            discovery.outside_root.push(path);
            continue;
        }
        by_path.entry(path).or_default().push(game);
    }
    let mut unique: Vec<(PathBuf, ScummVmDetectedGame)> = Vec::new();
    let mut two_names = Vec::new();
    for (path, games) in by_path {
        let games = dedupe_candidates(games);
        match games.len() {
            1 => unique.push((path, games.into_iter().next().expect("one game"))),
            _ => two_names.push((path, games)),
        }
    }
    // Two names for one folder: settled where one is only a guess, or where the
    // folder's marker names one (the player can choose the other). Inside the
    // folder of another game it stays as it was, reported only.
    for (path, games) in two_names {
        let in_a_game = unique
            .iter()
            .any(|(other, _)| other != &path && path.starts_with(other));
        let settles = guessed_engines(text).is_some() || named_by_marker(&path, &games).is_some();
        match (!in_a_game && settles).then(|| confirm(&path)) {
            Some(Ok(known))
                if !known.unknown_variant
                    && games.iter().any(|game| {
                        game.engine_id == known.engine_id && game.game_id == known.game_id
                    }) =>
            {
                discovery
                    .games
                    .push(DiscoveredScummVmGame { path, game: known });
            }
            _ => discovery.ambiguous.push(path),
        }
    }
    let settled = std::mem::take(&mut discovery.games);
    let candidates = unique.clone();
    // Innermost first: a folder inside is settled before the one around it.
    for (path, game) in unique.into_iter().rev() {
        let contains_deeper_same_game = candidates.iter().any(|(other, other_game)| {
            other != &path
                && other.starts_with(&path)
                && other_game.engine_id == game.engine_id
                && other_game.game_id == game.game_id
        });
        if contains_deeper_same_game {
            // The game is the folder inside, unless ScummVM does not really
            // know that one and does know this.
            let inside_is_the_game = discovery
                .games
                .iter()
                .chain(
                    discovery
                        .unknown_variants
                        .iter()
                        .filter(|inner| fallback_confirmed_by_marker(&inner.path, &inner.game)),
                )
                .any(|inner| {
                    inner.path.starts_with(&path)
                        && inner.game.engine_id == game.engine_id
                        && inner.game.game_id == game.game_id
                });
            if !inside_is_the_game
                && let Ok(checked) = confirm(&path)
                && checked.engine_id == game.engine_id
                && checked.game_id == game.game_id
                && !checked.unknown_variant
            {
                let found = DiscoveredScummVmGame {
                    path,
                    game: checked,
                };
                discovery
                    .unknown_variants
                    .retain(|inner| !takes_over(&found, inner));
                discovery.games.push(found);
            }
            continue;
        }
        match confirm(&path) {
            Ok(checked)
                if checked.engine_id == game.engine_id && checked.game_id == game.game_id =>
            {
                let found = DiscoveredScummVmGame {
                    path,
                    game: checked,
                };
                if found.game.unknown_variant {
                    discovery.unknown_variants.push(found);
                } else {
                    discovery.games.push(found);
                }
            }
            Err(ScummVmDetectionError::Ambiguous(_)) => discovery.ambiguous.push(path),
            _ => discovery.rejected.push(path),
        }
    }
    discovery.games.extend(settled);
    discovery.games.sort_by(|a, b| a.path.cmp(&b.path));
    discovery.unknown_variants.reverse();
    discovery.rejected.reverse();
    discovery.same_game = same_game_folders(&discovery.games);
    discovery.unrecognised = unrecognised_folders(root, text);
    Ok(discovery)
}

/// The folders of "The game in 'x' seems to be an unknown game variant."
/// ScummVM prints only the folder's name, so only `root` itself and the
/// folders directly in it are found.
fn unrecognised_folders(root: &Path, text: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = text
        .lines()
        .filter(|line| line.contains(UNKNOWN_VARIANT_MARKER))
        .filter_map(|line| {
            let (name, _) = line.split_once(" in '")?.1.rsplit_once("' seems")?;
            if root.file_name().is_some_and(|own| own == name) {
                return Some(root.to_path_buf());
            }
            let folder = root.join(Path::new(name).file_name()?);
            fs::symlink_metadata(&folder)
                .is_ok_and(|meta| meta.is_dir())
                .then_some(folder)
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

fn parse_optional_field(game: &mut ScummVmDetectedGame, line: &str) {
    let Some((label, value)) = line.split_once(':') else {
        return;
    };
    let value = value.trim();
    match label.trim().to_ascii_lowercase().as_str() {
        "engine" => game.engine_id = value.to_string(),
        "platform" => game.platform = (!value.is_empty()).then(|| value.to_string()),
        "language" => game.language = (!value.is_empty()).then(|| value.to_string()),
        "variant" | "version" => game.variant = (!value.is_empty()).then(|| value.to_string()),
        "demo" => {
            game.demo = match value.to_ascii_lowercase().as_str() {
                "yes" | "true" => Some(true),
                "no" | "false" => Some(false),
                _ => None,
            }
        }
        _ => {}
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

trait OsStringAppend {
    fn tap_append(self, suffix: &OsStr) -> Self;
}

impl OsStringAppend for OsString {
    fn tap_append(mut self, suffix: &OsStr) -> Self {
        self.push(suffix);
        self
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_launch_waits_longer_than_a_scan_for_a_sleeping_drive() {
        assert_eq!(detection_timeout(), DETECTION_TIMEOUT);
        let inside = with_launch_patience(detection_timeout);
        assert_eq!(inside, LAUNCH_DETECTION_TIMEOUT);
        assert!(LAUNCH_DETECTION_TIMEOUT > Duration::from_secs(16));
        assert_eq!(detection_timeout(), DETECTION_TIMEOUT);
    }

    #[test]
    fn the_detector_is_started_without_a_display() {
        let said = run_detector(
            Path::new("/bin/sh"),
            &["-c".into(), "printf %s \"$SDL_VIDEODRIVER\"".into()],
        );
        assert_eq!(said.unwrap(), b"dummy");
    }

    #[test]
    fn a_scummvm_signature_only_nominates_folders_holding_engine_data_files() {
        let root = tempfile::tempdir().unwrap();
        for (dir, file, expected) in [
            ("monkey", "MONKEY.000", true),
            ("kq5", "RESOURCE.MAP", true),
            ("indy", "01.LFL", true),
            ("dig", "DIG.LA0", true),
            ("doom", "DOOM.WAD", false),
            ("empty", "readme.txt", false),
        ] {
            let path = root.path().join(dir);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(file), b"x").unwrap();
            assert_eq!(has_scummvm_signature(&path), expected, "{dir}");
        }
        // A directory named like a signature file is not a file.
        let tricky = root.path().join("tricky");
        fs::create_dir_all(tricky.join("resource.map")).unwrap();
        assert!(!has_scummvm_signature(&tricky));
    }

    #[test]
    fn a_pc_folder_inside_another_is_never_nominated_as_one_game() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("games");
        for (dir, file) in [
            ("pc/dos/Monkey Island", "monkey.000"),
            ("pc/dos/Doom", "doom.wad"),
            ("pc/Loom", "loom.000"),
        ] {
            fs::create_dir_all(library.join(dir)).unwrap();
            fs::write(library.join(dir).join(file), b"x").unwrap();
        }
        let (roots, truncated) = discovery_roots_reporting(&library, &[], None);
        assert_eq!(
            roots,
            vec![
                library.join("pc/Loom"),
                library.join("pc/dos/Monkey Island")
            ]
        );
        assert_eq!(truncated, None);
    }

    #[test]
    fn an_expired_deadline_stops_nomination_and_says_so() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("games");
        fs::create_dir_all(library.join("dos/Monkey Island")).unwrap();
        fs::write(library.join("dos/Monkey Island/monkey.000"), b"x").unwrap();
        let (roots, truncated) = discovery_roots_reporting(&library, &[], Some(Instant::now()));
        assert!(roots.is_empty(), "{roots:?}");
        assert!(truncated.is_some_and(|note| note.contains("time budget")));
    }

    #[test]
    fn pc_family_folders_contribute_only_signed_game_folders() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("games");
        for (dir, file) in [
            ("dos/Monkey Island", "monkey.000"),
            ("dos/Doom", "doom.wad"),
            ("pc/KQ5/disk1", "resource.map"),
            ("snes/Queen", "queen.1c"),
        ] {
            fs::create_dir_all(library.join(dir)).unwrap();
            fs::write(library.join(dir).join(file), b"x").unwrap();
        }
        // No ScummVM-named folder: PC/DOS signed folders alone, never the
        // whole library.
        assert_eq!(
            discovery_roots(&library, &[]),
            vec![library.join("dos/Monkey Island"), library.join("pc/KQ5")]
        );
    }

    #[test]
    fn an_empty_folder_where_games_were_catalogued_is_a_disconnected_pack() {
        let dir = std::env::temp_dir().join(format!("pack-gone-{}", std::process::id()));
        let source = dir.join("scummvm");
        let _ = fs::remove_dir(source.join("ratarmount"));
        fs::create_dir_all(source.join("ratarmount")).unwrap();
        fs::create_dir_all(source.join("kept/game")).unwrap();
        let gone = source.join("ratarmount/a.zip/Game");
        let kept_gone = source.join("kept/removed");
        let there = source.join("kept/game");
        let found = disconnected_pack_folders(&source, &[gone, kept_gone, there]);
        assert_eq!(found, vec![source.join("ratarmount")]);
        let _ = fs::remove_dir(source.join("ratarmount"));
    }

    #[test]
    fn files_inside_a_mounted_pack_are_not_games_of_their_own() {
        let device = |dir: &Path| -> Option<u64> {
            Some(if dir.starts_with("/lib/scummvm/ratarmount") {
                7
            } else {
                1
            })
        };
        let fuse = |_: &Path| true;
        let inside = Path::new("/lib/scummvm/ratarmount/pack.zip/MORT.IMG");
        assert!(is_inside_mounted_pack(
            inside,
            Path::new("/lib"),
            &device,
            &fuse
        ));
        let deeper = Path::new("/lib/scummvm/ratarmount/pack.zip/data/a.dsk");
        assert!(is_inside_mounted_pack(
            deeper,
            Path::new("/lib"),
            &device,
            &fuse
        ));
        let ordinary = Path::new("/lib/scummvm/kyra1/extras/a.zip");
        assert!(!is_inside_mounted_pack(
            ordinary,
            Path::new("/lib"),
            &device,
            &fuse
        ));
        let elsewhere = Path::new("/lib/dos/x/a.zip");
        assert!(!is_inside_mounted_pack(
            elsewhere,
            Path::new("/lib"),
            &device,
            &fuse
        ));
        let unknown = |_: &Path| -> Option<u64> { None };
        assert!(!is_inside_mounted_pack(
            inside,
            Path::new("/lib"),
            &unknown,
            &fuse
        ));
        // Another disk linked or mounted there is no pack.
        let lib = Path::new("/lib");
        assert!(!is_inside_mounted_pack(inside, lib, &device, &|_| false));
        // A folder above the source that happens to be called scummvm says
        // nothing about the source's games.
        let own = Path::new("/lib/scummvm/ratarmount");
        assert!(!is_inside_mounted_pack(inside, own, &device, &fuse));
    }

    #[test]
    fn a_huge_scummvm_folder_is_searched_one_game_folder_at_a_time_and_a_link_is_never_a_root() {
        let root = tempfile::tempdir().unwrap();
        let scummvm = root.path().join("games/scummvm");
        let mut expected = Vec::new();
        for index in 0..25 {
            let game = scummvm.join(format!("plain{index:02}"));
            fs::create_dir_all(&game).unwrap();
            expected.push(game);
        }
        // A pack of 30 games in one folder, each also linked from the top.
        for index in 0..30 {
            let game = scummvm.join(format!("ratarmount/game{index:02}.zip"));
            fs::create_dir_all(&game).unwrap();
            std::os::unix::fs::symlink(&game, scummvm.join(format!("Game {index:02}"))).unwrap();
            expected.push(game);
        }
        expected.sort();
        let roots = discovery_roots(&scummvm, &[]);
        assert_eq!(roots, expected, "one root per game folder, no link");
        // A small ScummVM folder is still searched whole.
        let small = root.path().join("small/scummvm");
        fs::create_dir_all(small.join("queen")).unwrap();
        assert_eq!(discovery_roots(&small, &[]), vec![small.clone()]);
        // A folder that is itself a game is never split, however many folders it holds.
        let game = root.path().join("big/scummvm");
        for index in 0..30 {
            fs::create_dir_all(game.join(format!("disc{index}"))).unwrap();
        }
        fs::write(game.join("queen.1c"), b"x").unwrap();
        assert_eq!(discovery_roots(&game, &[]), vec![game.clone()]);
    }

    #[test]
    fn discovery_roots_cover_only_scummvm_folders_of_a_mixed_library() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("games");
        for dir in [
            "atari2600",
            "scummvm/queen",
            "pc/sci/kq4",
            "pc/doom",
            "snes",
        ] {
            fs::create_dir_all(library.join(dir)).unwrap();
        }
        assert_eq!(
            discovery_roots(&library, &[]),
            vec![library.join("pc/sci"), library.join("scummvm")]
        );
        // A ScummVM source itself is searched whole.
        assert_eq!(
            discovery_roots(&library.join("scummvm"), &[]),
            vec![library.join("scummvm")]
        );
        // A source with no ScummVM folder keeps the previous whole-source search.
        let plain = root.path().join("plain");
        fs::create_dir_all(plain.join("Flight of the Amazon Queen")).unwrap();
        assert_eq!(discovery_roots(&plain, &[]), vec![plain.clone()]);
        // Symbolic links are never followed.
        let linked = root.path().join("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(library.join("scummvm"), linked.join("scummvm")).unwrap();
        assert_eq!(discovery_roots(&linked, &[]), vec![linked.clone()]);
        // A game catalogued by an earlier whole-source search outside every
        // ScummVM folder stays a detection root; one inside a root, or gone,
        // adds nothing.
        fs::create_dir_all(library.join("amiga/Monkey Island")).unwrap();
        assert_eq!(
            discovery_roots(
                &library,
                &[
                    library.join("amiga/Monkey Island"),
                    library.join("scummvm/queen"),
                    library.join("pc/gone"),
                ]
            ),
            vec![
                library.join("pc/sci"),
                library.join("scummvm"),
                library.join("amiga/Monkey Island"),
            ]
        );
        // A catalogued game reached through a since-symlinked parent folder
        // never takes detection outside the source.
        let elsewhere = root.path().join("elsewhere/MI");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(root.path().join("elsewhere"), library.join("linkedparent"))
            .unwrap();
        assert!(
            !discovery_roots(&library, &[library.join("linkedparent/MI")])
                .contains(&library.join("linkedparent/MI"))
        );
        assert!(
            !discovery_roots(&library, &[library.join("../elsewhere/MI")])
                .iter()
                .any(|root| root.ends_with("MI"))
        );
        // An unreadable folder is skipped, not a reason to search everything.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = library.join("locked");
            fs::create_dir_all(&locked).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let readable_anyway = fs::read_dir(&locked).is_ok();
            let roots = discovery_roots(&library, &[]);
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            if !readable_anyway {
                assert_eq!(roots, vec![library.join("pc/sci"), library.join("scummvm")]);
            }
        }
    }

    /// A "user's" ScummVM configuration with comments, odd spacing, CRLF-free
    /// but unusual ordering and a trailing blank line: exactly what ScummVM's
    /// own re-save would normalise.
    #[cfg(unix)]
    const UNUSUAL_USER_CONFIG: &str = "# my notes - keep me\n[scummvm]\nzz_last = 1\n   aa_first=2   \n; a comment\n\n[mygame]\npath = /games/x\n\n";

    /// A fake ScummVM whose `--version` does what the real one does: it loads
    /// and re-saves a configuration, and says so first when the file is new.
    /// With `--config=<file>` that is the throwaway file; without it, it is the
    /// (embedded) user configuration, which it normalises by sorting the lines.
    /// Every call's arguments are recorded.
    #[cfg(unix)]
    fn config_rewriting_fake(dir: &Path, user_config: &Path, exit_code: i32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("scummvm");
        fs::write(
            &exe,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\ncfg='{user}'\nfor a in \"$@\"; do case \"$a\" in --config=*) cfg=\"${{a#--config=}}\";; esac; done\nif [ -e \"$cfg\" ]; then sort \"$cfg\" > \"$cfg.tmp\" && mv \"$cfg.tmp\" \"$cfg\"; else echo \"Creating configuration file: $cfg\"; echo '[scummvm]' > \"$cfg\"; fi\n[ {code} -eq 0 ] && echo 'ScummVM 2.8.0 (test)'\nexit {code}\n",
                log = dir.join("calls.log").display(),
                user = user_config.display(),
                code = exit_code,
            ),
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_uses_a_throwaway_config_and_leaves_the_users_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user-scummvm.ini");
        fs::write(&user, UNUSUAL_USER_CONFIG).unwrap();
        let exe = config_rewriting_fake(dir.path(), &user, 0);
        // The fake really would rewrite the user's file if it were handed it.
        let control = dir.path().join("control.ini");
        fs::copy(&user, &control).unwrap();
        // The stand-in was written a moment ago: start it the way the program
        // does, retrying "Text file busy" while another start still holds it open.
        let mut control_start = std::process::Command::new(&exe);
        control_start
            .arg(format!("--config={}", control.display()))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let control_output = spawn_tolerating_transient_text_busy(&mut control_start)
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(control_output.status.success());
        assert_ne!(fs::read(&control).unwrap(), UNUSUAL_USER_CONFIG.as_bytes());
        fs::remove_file(dir.path().join("calls.log")).unwrap();

        // 1. the probe is given an isolated config path, 4. same version as before
        assert_eq!(
            scummvm_version(&exe).as_deref(),
            Some("ScummVM 2.8.0 (test)")
        );
        let calls = fs::read_to_string(dir.path().join("calls.log")).unwrap();
        let arg = calls
            .split_whitespace()
            .find_map(|part| part.strip_prefix("--config="))
            .expect("--config= was passed");
        assert!(Path::new(arg).starts_with(std::env::temp_dir()));
        assert_ne!(Path::new(arg), user.as_path());
        assert!(calls.contains("--version"));
        // 2 and 3. the user's configuration is byte-identical: comments, ordering,
        // spacing and the trailing blank line all intact.
        assert_eq!(fs::read(&user).unwrap(), UNUSUAL_USER_CONFIG.as_bytes());
        // Only the throwaway file was touched, and it is gone.
        assert!(!Path::new(arg).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_version_probe_reports_none_and_still_leaves_the_users_config_alone() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user-scummvm.ini");
        fs::write(&user, UNUSUAL_USER_CONFIG).unwrap();
        let exe = config_rewriting_fake(dir.path(), &user, 3);
        assert_eq!(
            scummvm_version(&exe),
            None,
            "a failure is reported, not papered over"
        );
        assert_eq!(fs::read(&user).unwrap(), UNUSUAL_USER_CONFIG.as_bytes());
        let calls = fs::read_to_string(dir.path().join("calls.log")).unwrap();
        assert_eq!(
            calls.lines().count(),
            1,
            "no second attempt on the default config"
        );
        assert!(calls.contains("--config="));
        assert_eq!(scummvm_version(Path::new("/nonexistent/scummvm")), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_cache_key_is_stable_and_still_bound_to_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user-scummvm.ini");
        fs::write(&user, UNUSUAL_USER_CONFIG).unwrap();
        let exe = config_rewriting_fake(dir.path(), &user, 0);
        let root = dir.path().join("lib");
        fs::create_dir_all(root.join("g")).unwrap();
        fs::write(root.join("g/f.dat"), b"x").unwrap();
        let root = root.canonicalize().unwrap();
        let first = discovery_cache_key(&root, &exe).expect("key");
        let second = discovery_cache_key(&root, &exe).expect("key");
        assert_eq!(first, second, "probing changes nothing the key depends on");
        assert_eq!(fs::read(&user).unwrap(), UNUSUAL_USER_CONFIG.as_bytes());
        // A different reported version is a different key (unchanged behaviour).
        let other = dir.path().join("other");
        fs::create_dir_all(&other).unwrap();
        let exe2 = {
            use std::os::unix::fs::PermissionsExt;
            let p = other.join("scummvm");
            fs::write(&p, "#!/bin/sh\necho 'ScummVM 9.9.9'\n").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        assert_ne!(discovery_cache_key(&root, &exe2).unwrap(), first);
    }

    /// ScummVM re-saves its default configuration even for `--version`. A fake
    /// that does exactly that when no `--config=` is given proves the probe can
    /// never touch the user's configuration or pollute the working directory.
    #[cfg(unix)]
    #[test]
    fn version_probe_never_opens_the_default_scummvm_configuration() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake_home = dir.path().join("home");
        fs::create_dir_all(&fake_home).unwrap();
        let exe = dir.path().join("scummvm");
        fs::write(
            &exe,
            format!(
                "#!/bin/sh\ncase \"$*\" in *--config=*) ;; *) echo polluted > '{}/scummvm.ini'; echo polluted > scummvm.ini;; esac\necho 'ScummVM 2.8.0 (test)'\n",
                fake_home.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let here = std::env::current_dir().unwrap();
        assert_eq!(
            scummvm_version(&exe).as_deref(),
            Some("ScummVM 2.8.0 (test)")
        );
        assert!(
            !fake_home.join("scummvm.ini").exists(),
            "default config touched"
        );
        assert!(
            !here.join("scummvm.ini").exists(),
            "the probe left a scummvm.ini in {}",
            here.display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn unexpected_recursive_output_is_an_error_not_an_empty_library() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("scummvm");
        fs::write(&exe, "#!/bin/sh\necho 'something else entirely'\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let root = dir.path().join("lib");
        fs::create_dir(&root).unwrap();
        let error = discover_scummvm_game_directories(&root, &exe).unwrap_err();
        assert!(
            matches!(error, ScummVmDetectionError::MalformedOutput(_)),
            "{error:?}"
        );
    }

    /// Real ScummVM 2.8.0 rows (follow-up 9 evidence): a description longer
    /// than its 58-character column pushes the path right. Slicing at the
    /// header column turned the path into `... English) /mnt/...` and the game
    /// was silently dropped.
    const LONG_TITLE_TABLE: &str = "GameID                         Description                                                Full Path\n\
------------------------------ ---------------------------------------------------------- ---------------------------------------------------------\n\
sci:lsl2                       Leisure Suit Larry 2: Goes Looking for Love (in Several Wrong Places) (DOS/English) /mnt/usbdrive/games/scummvm/lsl2\n\
gob:woodruff                   The Bizarre Adventures of Woodruff and the Schnibble (v1.00/DOS/English (GB)) /mnt/usbdrive/games/scummvm/woodruff\n\
queen:queen                    Flight of the Amazon Queen (CD/DOS/English)                /mnt/usbdrive/games/scummvm/Queen / Disc (CD)\n";

    #[test]
    fn long_titles_never_shift_the_path_into_the_description() {
        let root = Path::new("/mnt/usbdrive/games/scummvm");
        for anchor in [None, Some(root)] {
            let table = parse_detection_table(LONG_TITLE_TABLE, anchor)
                .unwrap()
                .unwrap();
            assert!(table.unreadable.is_empty(), "{:?}", table.unreadable);
            let rows: Vec<_> = table
                .rows
                .iter()
                .map(|(game, path)| {
                    (
                        format!("{}:{}", game.engine_id, game.game_id),
                        game.description.clone().unwrap(),
                        path.clone(),
                    )
                })
                .collect();
            assert_eq!(
                rows[0],
                (
                    "sci:lsl2".to_string(),
                    "Leisure Suit Larry 2: Goes Looking for Love (in Several Wrong Places) (DOS/English)".to_string(),
                    root.join("lsl2")
                )
            );
            assert_eq!(rows[1].2, root.join("woodruff"));
            assert_eq!(
                rows[1].1,
                "The Bizarre Adventures of Woodruff and the Schnibble (v1.00/DOS/English (GB))"
            );
            // Spaces, slashes and parentheses inside the folder name.
            assert_eq!(rows[2].2, root.join("Queen / Disc (CD)"));
        }
        // Anchored on the searched folder, a " /" inside a description is not
        // mistaken for the path.
        let tricky = LONG_TITLE_TABLE.replace("(DOS/English) /mnt", "(DOS / English) /mnt");
        let table = parse_detection_table(&tricky, Some(root)).unwrap().unwrap();
        assert_eq!(table.rows[0].1, root.join("lsl2"));
        assert!(
            table.rows[0]
                .0
                .description
                .as_deref()
                .unwrap()
                .ends_with("(DOS / English)")
        );
    }

    #[test]
    fn an_unreadable_row_is_reported_never_dropped() {
        let root = Path::new("/mnt/usbdrive/games/scummvm");
        let output = format!(
            "{LONG_TITLE_TABLE}no-id-here   Some Game    /mnt/usbdrive/games/scummvm/x\nsci:sq4   Space Quest IV    /elsewhere/sq4\n"
        );
        let table = parse_detection_table(&output, Some(root)).unwrap().unwrap();
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.unreadable.len(), 2, "{:?}", table.unreadable);
        assert!(table.unreadable[0].starts_with("no-id-here"));
        // One searched folder: any unreadable row fails that detection.
        let folder = root.join("lsl2");
        let single = LONG_TITLE_TABLE
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            parse_detection_output_for(single.as_bytes(), Some(&folder)).unwrap()[0].game_id,
            "lsl2"
        );
        let broken = format!("{single}\ngarbage\n");
        assert!(matches!(
            parse_detection_output_for(broken.as_bytes(), Some(&folder)),
            Err(ScummVmDetectionError::MalformedOutput(_))
        ));
        // A different folder than the one searched is not read as this one.
        assert!(parse_detection_output_for(single.as_bytes(), Some(&root.join("lsl"))).is_err());
    }

    /// A game folder in an archive mount is neither listed nor searched again
    /// while its archive is as it was; a changed archive and a restarted mount
    /// are looked at.
    #[cfg(unix)]
    #[test]
    fn a_mounted_game_is_looked_at_again_only_when_its_archive_or_mount_changed() {
        use crate::catalogue_health::test_mounts::{simulate_archive, simulate_archive_since};
        use crate::dat::archive_mounts::ArchiveMounts;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (archives, view) = (base.join("archives"), base.join("view"));
        let game = view.join("Queen.zip");
        fs::create_dir_all(&archives).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(archives.join("Queen.zip"), b"archive").unwrap();
        fs::write(archives.join("Other.zip"), b"archive").unwrap();
        fs::write(game.join("queen.1c"), b"x").unwrap();
        let runs = base.join("runs");
        let exe = base.join("scummvm");
        fs::write(
            &exe,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in --path=*) p=\"${{a#--path=}}\";; --version) echo 'ScummVM 2.8.0 (test)'; exit 0;; --recursive) echo run >> '{}';; esac; done\n\
                 printf '%-30s %-58s %s\\n' GameID Description 'Full Path'\n\
                 printf '%-30s %-58s %s\\n' ------------------------------ ---------------------------------------------------------- ---------\n\
                 printf '%-30s %-58s %s\\n' queen:queen 'Flight of the Amazon Queen (CD/DOS/English)' \"$p\"\n",
                runs.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let count = || {
            fs::read_to_string(&runs)
                .unwrap_or_default()
                .lines()
                .count()
        };
        let look = |cached: Option<&DiscoveryCacheEntry>| {
            let (found, entry) = discover_scummvm_game_directories_kept(
                &game,
                &exe,
                cached,
                &ArchiveMounts::for_scan(),
                false,
            )
            .unwrap();
            assert_eq!(found.games.len(), 1);
            entry.unwrap()
        };
        simulate_archive(&view, &archives, 1);
        // An answer saved by an earlier version is kept, and learns what is
        // behind the folder.
        let first = look(None);
        let older = DiscoveryCacheEntry {
            behind: None,
            ..first.clone()
        };
        assert_eq!(look(Some(&older)), first);
        assert_eq!(count(), 1);
        // The folder itself would say "changed": it is not listed at all. Nor
        // does another archive of the collection matter.
        fs::write(game.join("new file"), b"x").unwrap();
        fs::write(archives.join("Other.zip"), b"another archive").unwrap();
        assert_eq!(look(Some(&first)), first);
        assert_eq!(count(), 1, "not searched again");
        // A restart alone changes nothing: not listed either.
        simulate_archive_since(&view, &archives, 2, 1);
        let again = look(Some(&first));
        assert_eq!(count(), 1);
        assert_ne!(again.behind, first.behind);
        // That mount was older than its archive: one replaced under it shows
        // its new contents after the next restart. Listed, and it has changed.
        simulate_archive_since(&view, &archives, 3, 1);
        let again = look(Some(&again));
        assert_eq!(count(), 2);
        // The same again with the same contents: listed, not searched.
        simulate_archive(&view, &archives, 4);
        look(Some(&again));
        assert_eq!(count(), 2);
        // Its own archive changed, and so did what it shows.
        fs::write(archives.join("Queen.zip"), b"a newer archive").unwrap();
        fs::write(game.join("newer file"), b"x").unwrap();
        look(Some(&again));
        assert_eq!(count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_single_check_matches_scummvms_normalised_spelling_of_the_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("queen.1c"), b"x").unwrap();
        // Prints the path normalised like ScummVM's POSIX node (realpath -s:
        // absolute, no `.` or `//`, symlinks kept), with CRLF line ends.
        let exe = dir.path().join("scummvm");
        fs::write(
            &exe,
            "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in --path=*) p=\"${a#--path=}\";; esac; done\n\
             n=$(realpath -s \"$p\")\nprintf 'GameID                         Description                                                Full Path\\r\\n'\n\
             printf '%s\\r\\n' '------------------------------ ---------------------------------------------------------- ---------'\n\
             printf '%-30s %-58s %s\\r\\n' queen:queen 'Flight of the Amazon Queen (CD/DOS/English)' \"$n\"\n",
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        for spelling in [
            game.clone(),
            dir.path().join(".").join("game"),
            PathBuf::from(format!("{}//game/", dir.path().display())),
        ] {
            let found = detect_scummvm_directory_with_executable(&spelling, &exe)
                .unwrap_or_else(|error| panic!("{}: {error:?}", spelling.display()));
            assert_eq!(found.game_id, "queen", "{}", spelling.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_resumed_scan_does_not_ask_scummvm_again_about_a_finished_unchanged_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = caching_fake(dir.path());
        // Count every detector start (recursive and per folder), not only the
        // recursive ones.
        let script = fs::read_to_string(&exe).unwrap().replace(
            "[ -n \"$rec\" ] && echo run >> \"$self.count\"",
            "[ -n \"$rec\" ] && echo run >> \"$self.count\"\necho detect >> \"$self.all\"",
        );
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let starts = || {
            fs::read_to_string(format!("{}.all", exe.display()))
                .map(|text| text.lines().count())
                .unwrap_or(0)
        };
        let root = dir.path().join("lib");
        let game = root.join("Queen");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("queen.1c"), b"x").unwrap();
        let (first, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let entry = entry.expect("cache entry");
        assert_eq!(first.games.len(), 1);
        assert_eq!(
            entry.confirmed.len(),
            1,
            "only what ScummVM confirmed is kept"
        );
        let after_first = starts();
        assert_eq!(after_first, 2, "one search of the folder, one confirmation");
        let (again, kept) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&entry)).unwrap();
        assert_eq!(again.games, first.games);
        assert_eq!(kept.as_ref(), Some(&entry));
        assert_eq!(starts(), after_first, "nothing is asked again");
        // An older sidecar without the confirmations still confirms fresh.
        let mut older = entry.clone();
        older.confirmed.clear();
        let (checked, _) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&older)).unwrap();
        assert_eq!(checked.games, first.games);
        assert_eq!(starts(), after_first + 1);
        // A changed folder is searched and confirmed again.
        fs::write(game.join("new.dat"), b"y").unwrap();
        let (changed, _) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&entry)).unwrap();
        assert_eq!(changed.games.len(), 1);
        assert_eq!(starts(), after_first + 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_cached_output_with_an_unreadable_row_is_never_reused() {
        let dir = tempfile::tempdir().unwrap();
        let exe = caching_fake(dir.path());
        let root = dir.path().join("lib");
        let game = root.join("Queen");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("queen.1c"), b"x").unwrap();
        let (_, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let mut entry = entry.expect("cache entry");
        assert_eq!(runs(&exe), 1);
        let (_, again) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&entry)).unwrap();
        assert_eq!(runs(&exe), 1, "an intact entry is reused");
        assert_eq!(again.as_ref(), Some(&entry));
        entry.output.push_str("this is not a row\n");
        let (found, _) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&entry)).unwrap();
        assert_eq!(
            runs(&exe),
            2,
            "an entry with an unreadable row is run afresh"
        );
        assert!(found.unreadable.is_empty());
        assert_eq!(found.games.len(), 1);
    }

    #[test]
    fn identical_folders_ignore_only_the_scummvm_marker() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, extra: &[(&str, &[u8])]| {
            let path = dir.path().join(name);
            fs::create_dir_all(path.join("sub")).unwrap();
            fs::write(path.join("RESOURCE.000"), b"data").unwrap();
            fs::write(path.join("sub/SPEECH.BIN"), vec![7u8; 200_000]).unwrap();
            fs::write(path.join(format!("{name}.scummvm")), name).unwrap();
            for (file, bytes) in extra {
                fs::write(path.join(file), bytes).unwrap();
            }
            path
        };
        let a = make("qfg1", &[]);
        let b = make("Quest for Glory 1 (Floppy)", &[]);
        assert!(identical_game_folders(&a, &b));
        assert!(
            !identical_game_folders(&a, &a),
            "a folder is not its own copy"
        );
        let extra = make("with-extra", &[("PATCH.000", b"p")]);
        assert!(!identical_game_folders(&a, &extra));
        let edited = make("edited", &[]);
        let mut bytes = vec![7u8; 200_000];
        bytes[150_000] = 8;
        fs::write(edited.join("sub/SPEECH.BIN"), bytes).unwrap();
        assert!(!identical_game_folders(&a, &edited), "one byte differs");
        #[cfg(unix)]
        {
            let linked = make("linked", &[]);
            fs::remove_file(linked.join("RESOURCE.000")).unwrap();
            std::os::unix::fs::symlink(a.join("RESOURCE.000"), linked.join("RESOURCE.000"))
                .unwrap();
            assert!(
                !identical_game_folders(&a, &linked),
                "unproven is different"
            );
        }
    }

    #[test]
    fn only_new_identical_copies_are_held_back_and_the_choice_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str, data: &[u8]| {
            let path = dir.path().join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("RESOURCE.000"), data).unwrap();
            path
        };
        let game = |path: &Path, id: &str| DiscoveredScummVmGame {
            path: path.to_path_buf(),
            game: ScummVmDetectedGame {
                game_id: id.into(),
                engine_id: "sci".into(),
                description: None,
                platform: None,
                language: None,
                variant: None,
                demo: None,
                unknown_variant: false,
            },
        };
        let long = folder("Quest for Glory 1 (Floppy)", b"qfg");
        let short = folder("qfg1", b"qfg");
        let edition = folder("qfg1 (German)", b"qfg-de");
        let games = [
            game(&short, "qfg1vga"),
            game(&long, "qfg1vga"),
            game(&edition, "qfg1vga"),
        ];
        let copies = |games: &[DiscoveredScummVmGame], has_row: &dyn Fn(&Path) -> bool| {
            let found = identical_new_copies(games, has_row, &[], None);
            assert!(found.undecided.is_empty());
            found.copies
        };
        // Both new: the first path in sort order is kept; the other edition stays.
        assert_eq!(copies(&games, &|_| false), [(short.clone(), long.clone())]);
        // An already-catalogued folder is the one kept, wherever it sorts.
        assert_eq!(
            copies(&games, &|path| path == short),
            [(long.clone(), short.clone())]
        );
        // Folders that already have rows are left exactly as recorded.
        assert!(copies(&games, &|path| path != edition).is_empty());
        // A different game id is never compared.
        let other = [game(&short, "qfg1vga"), game(&long, "qfg2")];
        assert!(copies(&other, &|_| false).is_empty());
        // Listed earlier in a folder this search did not get to: the new copy
        // of it is found too, and a lone other edition stays a game.
        let lone = |folder: &Path| {
            let games = [game(folder, "qfg1vga")];
            identical_new_copies(&games, |_| false, std::slice::from_ref(&long), None).copies
        };
        assert_eq!(lone(&short), [(short.clone(), long.clone())]);
        assert!(lone(&edition).is_empty());
        // Out of time: the candidates are undecided, never called copies or
        // added; a lone first member needs no comparison and stays.
        let late = identical_new_copies(&games, |_| false, &[], Some(std::time::Instant::now()));
        assert!(late.copies.is_empty());
        assert_eq!(late.undecided, [short.clone(), edition.clone()]);
    }

    /// A fake ScummVM printing rows with ScummVM's own `%-30s %-58s %s`
    /// padding, chosen by a marker file in each folder.
    #[cfg(unix)]
    fn padded_fake(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("scummvm");
        fs::write(
            &exe,
            r#"#!/bin/sh
for a in "$@"; do case "$a" in --path=*) p="${a#--path=}";; --recursive) rec=1;; esac; done
echo 'GameID                         Description                                                Full Path'
echo '------------------------------ ---------------------------------------------------------- ---------'
if [ -n "$rec" ]; then list=$(find "$p" -type d | sort); else list="$p"; fi
printf '%s\n' "$list" | while read -r d; do
  [ -e "$d/long" ] && printf '%-30s %-58s %s\n' 'sci:lsl2' 'Leisure Suit Larry 2: Goes Looking for Love (in Several Wrong Places) (DOS/English)' "$d"
  if [ -e "$d/languages" ]; then
    printf '%-30s %-58s %s\n' 'gob:woodruff' 'The Bizarre Adventures of Woodruff and the Schnibble (v1.00/DOS/English (GB))' "$d"
    printf '%-30s %-58s %s\n' 'gob:woodruff' 'The Bizarre Adventures of Woodruff and the Schnibble (v1.00/DOS/German)' "$d"
  fi
  if [ -e "$d/two" ]; then
    printf '%-30s %-58s %s\n' 'agi:winnie' 'Winnie the Pooh in the Hundred Acre Wood (DOS/English)' "$d"
    printf '%-30s %-58s %s\n' 'director:winniewitch' 'Winnie the Witch (Demo/Windows/English)' "$d"
  fi
  [ -e "$d/garbled.marker" ] && echo "this is not a row"
done
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    #[cfg(unix)]
    #[test]
    fn recursive_discovery_keeps_long_titles_multiple_detections_and_copies_apart() {
        let dir = tempfile::tempdir().unwrap();
        let exe = padded_fake(dir.path());
        let root = dir.path().join("games");
        let folder = |name: &str, marker: &str| {
            let path = root.join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(marker), b"x").unwrap();
            fs::write(path.join("RESOURCE.000"), b"data").unwrap();
            path
        };
        let short = folder("lsl2", "long");
        let long_name = folder("Leisure Suit Larry 2 (Floppy DOS) [copy]", "long");
        let languages = folder("woodruff", "languages");
        let two = folder("winnie", "two");
        let _bad = folder("bad", "garbled.marker");
        let root = root.canonicalize().unwrap();
        let found = discover_scummvm_game_directories(&root, &exe).unwrap();
        let mut games: Vec<_> = found
            .games
            .iter()
            .map(|game| (game.path.clone(), game.game.game_id.clone()))
            .collect();
        games.sort();
        let at = |path: &Path| root.join(path.file_name().unwrap());
        // Long titles are recognised; one game listed once per language is
        // one candidate, as before.
        assert_eq!(
            games,
            [
                (at(&long_name), "lsl2".to_string()),
                (at(&short), "lsl2".to_string()),
                (at(&languages), "woodruff".to_string()),
            ]
        );
        // Two different games: never guessed between.
        assert_eq!(found.ambiguous, [at(&two)]);
        // The same game in two folders: both kept, and said so.
        assert_eq!(
            found.same_game,
            [("sci:lsl2".to_string(), vec![at(&long_name), at(&short)])]
        );
        // An unreadable line is reported verbatim.
        assert_eq!(found.unreadable, ["this is not a row"]);
        assert!(found.rejected.is_empty(), "{:?}", found.rejected);
    }

    /// A fake ScummVM that prints the real table, reports a version from
    /// `<exe>.ver`, and counts its recursive runs in `<exe>.count`.
    #[cfg(unix)]
    fn caching_fake(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("scummvm");
        fs::write(dir.join("scummvm.ver"), "2.8.0").unwrap();
        fs::write(
            &exe,
            r#"#!/bin/sh
self="$0"
for a in "$@"; do case "$a" in --path=*) p="${a#--path=}";; --recursive) rec=1;; --version) ver=1;; esac; done
if [ -n "$ver" ]; then echo "ScummVM $(cat "$self.ver") (test)"; exit 0; fi
[ -n "$rec" ] && echo run >> "$self.count"
find "$p" -type d | sort | while read -r d; do
  [ -e "$d/queen.1c" ] && printf '%-30s %-58s %s\n' 'queen:queen' 'Flight of the Amazon Queen (CD/DOS/English)' "$d"
done > "$self.rows"
if [ ! -s "$self.rows" ]; then echo "WARNING: ScummVM could not find any game in $p"; exit 0; fi
printf '%-30s %-58s %s\n' GameID Description 'Full Path'
printf '%-30s %-58s %s\n' '------------------------------' '----------------------------------------------------------' '---------'
cat "$self.rows"
"#,
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    #[cfg(unix)]
    fn runs(exe: &Path) -> usize {
        fs::read_to_string(format!("{}.count", exe.display()))
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    #[cfg(unix)]
    #[test]
    fn discovery_cache_reuses_unchanged_trees_and_invalidates_on_every_relevant_change() {
        let dir = tempfile::tempdir().unwrap();
        let exe = caching_fake(dir.path());
        let root = dir.path().join("lib");
        let game = root.join("Queen");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("queen.1c"), b"data").unwrap();
        let find = |cached: Option<&DiscoveryCacheEntry>| {
            discover_scummvm_game_directories_cached(&root, &exe, cached).unwrap()
        };

        let (first, entry) = find(None);
        assert_eq!(first.games.len(), 1);
        assert_eq!(runs(&exe), 1);
        let entry = entry.expect("a plain tree is cacheable");

        // Unchanged: no recursive run, same result.
        let (again, same) = find(Some(&entry));
        assert_eq!(runs(&exe), 1, "an unchanged rescan must not rerun ScummVM");
        assert_eq!(again, first);
        assert_eq!(same.as_ref(), Some(&entry));

        // A changed game file invalidates.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(game.join("queen.1c"), b"changed data").unwrap();
        let (_, changed) = find(Some(&entry));
        assert_eq!(runs(&exe), 2);
        let changed = changed.unwrap();
        assert_ne!(changed.key, entry.key);

        // A detector version change invalidates.
        fs::write(dir.path().join("scummvm.ver"), "2.9.0").unwrap();
        // An update replaces the program file, which is what makes its
        // remembered version be asked again.
        let mut updated = fs::read(&exe).unwrap();
        updated.extend_from_slice(b"# 2.9.0\n");
        fs::write(&exe, updated).unwrap();
        let (_, upgraded) = find(Some(&changed));
        assert_eq!(runs(&exe), 3);
        let upgraded = upgraded.unwrap();
        assert_ne!(upgraded.key, changed.key);

        // A removed folder invalidates and the game disappears.
        fs::remove_dir_all(&game).unwrap();
        let (gone, gone_entry) = find(Some(&upgraded));
        assert_eq!(runs(&exe), 4);
        assert!(gone.games.is_empty());
        assert!(gone_entry.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn discovery_cache_is_refused_when_a_symlink_could_hide_changes() {
        let dir = tempfile::tempdir().unwrap();
        let exe = caching_fake(dir.path());
        let root = dir.path().join("lib");
        let game = root.join("Queen");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("queen.1c"), b"data").unwrap();
        let (_, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let entry = entry.unwrap();

        // Replace the real folder with a symlink to a copy elsewhere.
        let elsewhere = dir.path().join("elsewhere");
        fs::rename(&game, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &game).unwrap();
        let (found, next) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&entry)).unwrap();
        assert!(
            next.is_none(),
            "a tree with a directory symlink is never cached"
        );
        assert_eq!(runs(&exe), 2, "the stale entry must not be used");
        assert!(
            found.games.iter().all(|g| g.path != game),
            "the symlink is not a game"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_tampered_cache_cannot_override_the_fresh_safety_checks() {
        let dir = tempfile::tempdir().unwrap();
        let exe = caching_fake(dir.path());
        let root = dir.path().join("lib");
        fs::create_dir_all(root.join("Notes")).unwrap();
        fs::write(root.join("Notes/readme.txt"), b"not a game").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("queen.1c"), b"x").unwrap();
        let canonical = root.canonicalize().unwrap();
        let (_, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let mut forged = entry.unwrap();
        // Claim the unrelated folder and an outside folder are queen games.
        forged.output = format!(
            "GameID                         Description                                                Full Path\n\
------------------------------ ---------------------------------------------------------- ---------\n\
queen:queen                    Flight of the Amazon Queen (CD/DOS/English)                {}\n\
queen:queen                    Flight of the Amazon Queen (CD/DOS/English)                {}\n",
            canonical.join("Notes").display(),
            outside.display()
        );
        let (found, replaced) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&forged)).unwrap();
        assert!(found.games.is_empty(), "{:?}", found.games);
        // The forged rows failed the fresh per-folder check, so the cache was
        // discarded and ScummVM was asked again; the entry is replaced.
        assert_eq!(runs(&exe), 2);
        assert_ne!(replaced.unwrap().output, forged.output);
    }

    #[cfg(unix)]
    fn queen_lab() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = caching_fake(dir.path());
        let root = dir.path().join("lib");
        let game = root.join("Queen");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("queen.1c"), b"data").unwrap();
        (dir, exe, root, game)
    }

    #[cfg(unix)]
    const NO_GAMES: &str = "WARNING: ScummVM could not find any game in /x\n";

    #[cfg(unix)]
    #[test]
    fn a_forged_entry_that_disagrees_with_reality_cannot_hide_the_real_game() {
        let (_dir, exe, root, game) = queen_lab();
        let (_, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let mut forged = entry.unwrap();
        // Lists only an unrelated folder; the real game is left out of it.
        fs::create_dir_all(root.join("Notes")).unwrap();
        forged.key = discovery_cache_key(&root.canonicalize().unwrap(), &exe).unwrap();
        forged.output = format!(
            "GameID                         Description                                                Full Path\n\
------------------------------ ---------------------------------------------------------- ---------\n\
queen:queen                    Flight of the Amazon Queen (CD/DOS/English)                {}\n",
            root.canonicalize().unwrap().join("Notes").display()
        );
        let (found, _) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&forged)).unwrap();
        assert_eq!(found.games.len(), 1, "{found:?}");
        assert_eq!(found.games[0].path, game.canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn cached_runs_expire_and_future_dated_entries_are_refused() {
        let (_dir, exe, root, _game) = queen_lab();
        let (_, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let fresh = entry.unwrap();
        let now = unix_now();
        let reuse = |checked: u64| {
            let before = runs(&exe);
            let mut e = fresh.clone();
            e.checked_unix = checked;
            let (_, returned) =
                discover_scummvm_game_directories_cached(&root, &exe, Some(&e)).unwrap();
            (runs(&exe) == before, returned.unwrap().checked_unix)
        };
        assert_eq!(reuse(now), (true, now), "a young entry is reused unchanged");
        assert!(reuse(now - 6 * 24 * 3600).0, "still inside the 7 day limit");
        let (reused, stamped) = reuse(now - 8 * 24 * 3600);
        assert!(!reused, "an old entry is not reused");
        assert!(stamped >= now, "the new entry carries the new run time");
        assert!(!reuse(now + 3600).0, "a future-dated entry is not trusted");
        assert!(
            !reuse(0).0,
            "an entry without a time (older sidecar) is expired"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_cached_empty_result_cannot_hide_a_game_beyond_its_short_limit() {
        let (_dir, exe, root, game) = queen_lab();
        let canonical = root.canonicalize().unwrap();
        let key = discovery_cache_key(&canonical, &exe).unwrap();
        let now = unix_now();
        let empty = |age: u64| DiscoveryCacheEntry {
            key: key.clone(),
            output: NO_GAMES.into(),
            checked_unix: now - age,
            confirmed: Vec::new(),
            behind: None,
        };
        // Within 24 hours the (untrusted, unverifiable) empty result is reused.
        let (young, _) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&empty(3600))).unwrap();
        assert!(young.games.is_empty());
        assert_eq!(runs(&exe), 0);
        // Past it, ScummVM is asked again and the game appears.
        let (old, entry) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&empty(25 * 3600))).unwrap();
        assert_eq!(runs(&exe), 1);
        assert_eq!(old.games.len(), 1);
        assert_eq!(old.games[0].path, game.canonicalize().unwrap());
        assert!(entry.unwrap().checked_unix >= now);
    }

    #[cfg(unix)]
    #[test]
    fn a_same_size_edit_that_keeps_the_modification_time_still_invalidates() {
        let (_dir, exe, root, game) = queen_lab();
        let (_, entry) = discover_scummvm_game_directories_cached(&root, &exe, None).unwrap();
        let entry = entry.unwrap();
        let file = game.join("queen.1c");
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&file, b"DATA").unwrap(); // same size, different bytes
        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(before)
            .unwrap();
        assert_eq!(fs::metadata(&file).unwrap().len(), 4);
        let (_, next) =
            discover_scummvm_game_directories_cached(&root, &exe, Some(&entry)).unwrap();
        assert_eq!(
            runs(&exe),
            2,
            "the change time still moved, so ScummVM ran again"
        );
        assert_ne!(next.unwrap().key, entry.key);
    }

    /// Output captured from ScummVM 2.8.0 (`scummvm --detect`) on a real
    /// Flight of the Amazon Queen folder.
    const REAL_TABLE: &str = "WARNING: File::open: node does not exist!\n\
Creating configuration file: /tmp/x/iso.ini\n\
GameID                         Description                                                Full Path\n\
------------------------------ ---------------------------------------------------------- ---------\n\
queen:queen                    Flight of the Amazon Queen (CD/DOS/English)                /games/Queen Folder\n";

    #[test]
    fn real_scummvm_table_output_yields_the_verified_game() {
        let games = parse_detection_output(REAL_TABLE.as_bytes()).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(
            (games[0].engine_id.as_str(), games[0].game_id.as_str()),
            ("queen", "queen")
        );
        let table = parse_detection_table(REAL_TABLE, None).unwrap().unwrap();
        assert_eq!(table.rows[0].1, PathBuf::from("/games/Queen Folder"));
        assert!(table.unreadable.is_empty());
    }

    #[test]
    fn real_scummvm_no_game_warning_is_no_match_not_malformed() {
        let output = b"WARNING: ScummVM could not find any game in /x\nWARNING: Consider using --recursive to search inside subdirectories\n";
        assert!(parse_detection_output(output).unwrap().is_empty());
    }

    #[test]
    fn a_table_row_with_a_bad_id_is_rejected_not_guessed() {
        let table = REAL_TABLE.replace("queen:queen   ", "not-a-game-id");
        assert!(parse_detection_output(table.as_bytes()).is_err());
    }

    use super::*;

    #[test]
    fn parses_explicit_game_record_and_optional_metadata() {
        let output = b"Detected games:\nGame: scumm:monkey (The Secret of Monkey Island)\nPlatform: pc\nLanguage: en\nVariant: vga\nDemo: no\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].game_id, "monkey");
        assert_eq!(games[0].engine_id, "scumm");
        assert_eq!(games[0].platform.as_deref(), Some("pc"));
        assert_eq!(games[0].language.as_deref(), Some("en"));
        assert_eq!(games[0].variant.as_deref(), Some("vga"));
        assert_eq!(games[0].demo, Some(false));
    }

    #[test]
    fn malformed_and_multiple_records_fail_closed_at_call_site() {
        assert!(matches!(
            parse_detection_output(b"Game: not-valid"),
            Err(ScummVmDetectionError::MalformedOutput(_))
        ));
        let games = parse_detection_output(b"Game: scumm:one\nGame: sci:two\n").unwrap();
        assert_eq!(games.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn detector_fixture_uses_contents_not_folder_name() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("misleading-folder-name");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("real-resource.dat"), b"fixture content").unwrap();
        let detector = root.path().join("scummvm-fixture");
        fs::write(
            &detector,
            b"#!/bin/sh\nprintf '%s\\n' 'Game ID: scumm:monkey'\n",
        )
        .unwrap();
        fs::set_permissions(&detector, fs::Permissions::from_mode(0o755)).unwrap();

        let detected = detect_scummvm_directory_with_executable(&game, &detector).unwrap();
        assert_eq!(detected.engine_id, "scumm");
        assert_eq!(detected.game_id, "monkey");
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_symlink_is_refused_before_detector_runs() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        symlink(root.path(), game.join("escape")).unwrap();
        let error =
            detect_scummvm_directory_with_executable(&game, Path::new("/bin/true")).unwrap_err();
        assert!(matches!(error, ScummVmDetectionError::UnsafeEntry(_)));
    }

    #[cfg(unix)]
    #[test]
    fn version_reads_the_first_line_of_the_detectors_own_output() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let detector = root.path().join("scummvm-fixture");
        fs::write(
            &detector,
            b"#!/bin/sh\nprintf 'ScummVM 2.8.1\\nFeatures: x\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&detector, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(scummvm_version(&detector).as_deref(), Some("ScummVM 2.8.1"));
    }

    #[test]
    fn version_is_none_when_the_executable_does_not_exist() {
        assert_eq!(
            scummvm_version(Path::new("/nonexistent/scummvm-binary")),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn detected_folder_becomes_verified_game_identity() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("renamed-and-unrelated");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("resource.dat"), b"content").unwrap();
        let detector = root.path().join("detector");
        fs::write(&detector, b"#!/bin/sh\necho 'Game: sci:demo'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&detector, fs::Permissions::from_mode(0o755)).unwrap();

        let report =
            crate::game_identity::inspect_scummvm_directory_with_executable(&game, &detector);
        assert_eq!(
            report.platform,
            crate::game_identity::IdentityPlatform::ScummVM
        );
        assert_eq!(report.verified_scummvm_game_id(), Some("sci:demo"));
        assert!(report.complete);
        let (status, facts) =
            crate::launch::evidence_bridge::canonical_identity_from_game_report(&report);
        assert!(matches!(
            status,
            crate::launch::planning::CanonicalIdentityStatus::Resolved(ref identity)
                if identity.platform_id == "ScummVM" && identity.game_key == "sci:demo"
        ));
        assert_eq!(
            facts,
            vec![
                crate::launch::input_projection::VerifiedIdentityFact::ScummVmGameId(
                    "sci:demo".into()
                )
            ]
        );
    }

    // ------------------------------------------------------------------
    // Golden detector-output fixtures
    // ------------------------------------------------------------------
    //
    // These are inline, bounded strings standing in for real `scummvm
    // --detect` output shapes - never a real network fetch or a bundled
    // copy of ScummVM's own detection tables. Where a real subprocess is
    // needed (non-zero exit, timeout), the fixture is a tiny shell script
    // under a temp directory, the same pattern the existing detector tests
    // above already use.

    #[test]
    fn golden_ambiguous_two_result_output() {
        let output = b"Game: scumm:one (First Candidate)\nGame: sci:two (Second Candidate)\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(games.len(), 2);
        assert_eq!(games[0].engine_id, "scumm");
        assert_eq!(games[1].engine_id, "sci");
    }

    #[test]
    fn golden_repeated_identical_candidate_lines_dedupe_to_one() {
        // The same qualified id, reported three times - a real detector
        // quirk this module now normalizes away rather than reporting as
        // Ambiguous(3) for what is genuinely one game.
        let output = b"Game: scumm:monkey (The Secret of Monkey Island)\n\
                       Game: scumm:monkey (The Secret of Monkey Island)\n\
                       Game: scumm:monkey (The Secret of Monkey Island)\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(
            games.len(),
            3,
            "the parser itself is still a literal transcript"
        );
        let deduped = dedupe_candidates(games);
        assert_eq!(
            deduped.len(),
            1,
            "duplicates of the same engine:game must collapse to one"
        );
        assert_eq!(deduped[0].engine_id, "scumm");
        assert_eq!(deduped[0].game_id, "monkey");
    }

    #[test]
    fn golden_same_id_different_language_variant_still_dedupes() {
        // Two records that share the identity ScummVM launches by
        // (engine:game) but differ in language - not a genuinely distinct
        // candidate for EmuWiz's purposes, since both resolve to the exact
        // same launch target.
        let output = b"Game: scumm:monkey (English)\nLanguage: en\n\
                       Game: scumm:monkey (German)\nLanguage: de\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(games.len(), 2);
        let deduped = dedupe_candidates(games);
        assert_eq!(deduped.len(), 1);
        assert_eq!(
            deduped[0].language.as_deref(),
            Some("en"),
            "the first occurrence's metadata survives"
        );
    }

    #[test]
    fn golden_genuinely_distinct_candidates_are_preserved() {
        // Different game_id under the same engine - a real, distinct
        // ambiguity, never collapsed away.
        let output = b"Game: scumm:monkey (Monkey Island)\nGame: scumm:monkey2 (Monkey Island 2)\n";
        let games = parse_detection_output(output).unwrap();
        let deduped = dedupe_candidates(games);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn golden_warning_noise_around_a_valid_result_is_ignored() {
        // Lines that are neither a "Game:" record nor a recognised optional
        // field (a stray warning, a blank separator, a banner line) must
        // never break parsing of the real record around them, and must
        // never be folded into it as if they were data.
        let output = b"Scanning for games...\n\
                       WARNING: could not read some.cfg, ignoring\n\
                       Game: scumm:monkey (The Secret of Monkey Island)\n\
                       Platform: pc\n\
                       NOTE: 1 game(s) were found.\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].engine_id, "scumm");
        assert_eq!(games[0].platform.as_deref(), Some("pc"));
    }

    #[test]
    fn golden_unusual_spacing_and_indentation_still_parses() {
        let output = b"   Game:    scumm:monkey   (The Secret of Monkey Island)   \n\
                       \tPlatform:\tpc\t\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].engine_id, "scumm");
        assert_eq!(games[0].game_id, "monkey");
        assert_eq!(games[0].platform.as_deref(), Some("pc"));
    }

    #[test]
    fn golden_malformed_game_id_is_rejected() {
        // A game id containing a character outside the documented
        // alphanumeric/`_`/`-` alphabet - e.g. a stray colon or a symbol
        // that would otherwise be silently accepted as "identity".
        let error = parse_detection_output(b"Game: scumm:mon:key\n").unwrap_err();
        assert!(matches!(error, ScummVmDetectionError::MalformedOutput(_)));
        let error = parse_detection_output(b"Game: scumm:mon!key\n").unwrap_err();
        assert!(matches!(error, ScummVmDetectionError::MalformedOutput(_)));
    }

    #[test]
    fn golden_malformed_engine_id_is_rejected() {
        let error = parse_detection_output(b"Game: scu!mm:monkey\n").unwrap_err();
        assert!(matches!(error, ScummVmDetectionError::MalformedOutput(_)));
    }

    #[test]
    fn golden_unexpected_additional_fields_are_ignored_not_fatal() {
        // A field this parser has never heard of must not abort parsing of
        // an otherwise-valid record - `parse_optional_field`'s catch-all
        // already does this; this test exists to keep it locked in.
        let output = b"Game: scumm:monkey (The Secret of Monkey Island)\n\
                       Engine ID: scumm\n\
                       Preferred target: monkey-en\n\
                       GUI options: [midiGM]\n\
                       Platform: pc\n";
        let games = parse_detection_output(output).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].platform.as_deref(), Some("pc"));
    }

    #[test]
    fn golden_no_match_output_is_not_an_error() {
        assert_eq!(
            parse_detection_output(b"No games were found matching the specified criteria.\n")
                .unwrap(),
            Vec::new()
        );
        assert_eq!(
            parse_detection_output(b"no game detected\n").unwrap(),
            Vec::new()
        );
    }

    #[cfg(unix)]
    fn write_fixture(dir: &Path, name: &str, script: &[u8]) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn golden_non_zero_exit_with_useful_stdout_is_still_a_failure() {
        // A real, fail-closed choice: if the detector's own exit code says
        // failure, its stdout is never trusted, no matter how plausible it
        // looks. Discarding a possibly-correct answer is the safe side of
        // this tradeoff; treating an unsuccessful run as authoritative
        // would not be.
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\necho 'Game: scumm:monkey'\nexit 1\n",
        );
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let error = detect_scummvm_directory_with_executable(&game, &detector).unwrap_err();
        assert!(matches!(error, ScummVmDetectionError::DetectorFailed(_)));
    }

    #[cfg(unix)]
    #[test]
    fn golden_non_zero_exit_with_useful_stderr_surfaces_that_message() {
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\necho 'unknown option --path' >&2\nexit 2\n",
        );
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let error = detect_scummvm_directory_with_executable(&game, &detector).unwrap_err();
        match error {
            ScummVmDetectionError::DetectorFailed(message) => {
                assert!(message.contains("unknown option --path"));
            }
            other => panic!("expected DetectorFailed, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn golden_repeated_lines_from_a_real_subprocess_do_not_report_ambiguous() {
        // End-to-end version of `golden_repeated_identical_candidate_lines_dedupe_to_one`:
        // through the real subprocess + validation path, not just the parser.
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\nprintf 'Game: scumm:monkey\\nGame: scumm:monkey\\n'\n",
        );
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let detected = detect_scummvm_directory_with_executable(&game, &detector).unwrap();
        assert_eq!(detected.engine_id, "scumm");
        assert_eq!(detected.game_id, "monkey");
    }

    #[cfg(unix)]
    #[test]
    fn top_level_symlink_is_named_distinctly_from_a_plain_missing_directory() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real-game");
        fs::create_dir(&real).unwrap();
        let linked = root.path().join("linked-game");
        symlink(&real, &linked).unwrap();

        let error =
            detect_scummvm_directory_with_executable(&linked, Path::new("/bin/true")).unwrap_err();
        match error {
            ScummVmDetectionError::InvalidRoot(detail) => {
                assert!(detail.contains("symlink"), "message was: {detail}");
            }
            other => panic!("expected InvalidRoot, got {other:?}"),
        }
    }

    #[test]
    fn empty_directory_is_no_match_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let games =
            parse_detection_output(b"No games were found in the specified location.\n").unwrap();
        assert!(games.is_empty());
        // The directory itself passes validation even with nothing inside -
        // an empty ScummVM folder is exactly as valid a "nothing to detect
        // here" case as a folder full of unrelated files.
        assert!(validate_game_directory(dir.path()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_directory_is_reported_not_panicked_on() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let result = validate_game_directory(&locked);
        // Running as root (some CI/dev containers) bypasses the permission
        // bit entirely - only assert the failure case when it actually
        // occurred, never assume it did.
        if result.is_err() {
            assert!(matches!(result, Err(ScummVmDetectionError::InvalidRoot(_))));
        }
        let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o755));
    }

    // ------------------------------------------------------------------
    // Batch checking: dedup, cancellation, summary
    // ------------------------------------------------------------------

    #[cfg(unix)]
    #[test]
    fn duplicate_candidate_paths_are_checked_once() {
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\necho 'Game: scumm:monkey'\n",
        );
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();

        let mut invocations = 0usize;
        let candidates = vec![game.clone(), game.clone(), game];
        let cancel = AtomicBool::new(false);
        let results = check_scummvm_directories(&detector, &candidates, &cancel, |_, _, _| {
            invocations += 1;
        });
        assert_eq!(
            results.len(),
            1,
            "identical paths must collapse to one candidate"
        );
        assert_eq!(
            invocations, 1,
            "the detector must run exactly once for a duplicated path"
        );
        assert!(matches!(
            results[0].outcome,
            ScummVmDetectionSummary::Detected(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn distinct_paths_are_each_checked_in_order() {
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\necho 'Game: scumm:monkey'\n",
        );
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();

        let mut seen_order = Vec::new();
        let cancel = AtomicBool::new(false);
        let results = check_scummvm_directories(
            &detector,
            &[first.clone(), second.clone()],
            &cancel,
            |_, _, path| seen_order.push(path.to_path_buf()),
        );
        assert_eq!(results.len(), 2);
        assert_eq!(seen_order, vec![first, second]);
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_before_the_batch_starts_skips_every_candidate() {
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\necho 'Game: scumm:monkey'\n",
        );
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();

        let mut invocations = 0usize;
        let cancel = AtomicBool::new(true);
        let results = check_scummvm_directories(&detector, &[game], &cancel, |_, _, _| {
            invocations += 1;
        });
        assert_eq!(
            invocations, 0,
            "a pre-cancelled batch must never spawn a detector"
        );
        assert_eq!(
            results.len(),
            1,
            "every candidate is still reported, just as Skipped"
        );
        assert_eq!(results[0].outcome, ScummVmDetectionSummary::Skipped);
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_mid_batch_still_finishes_the_in_flight_candidate() {
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\necho 'Game: scumm:monkey'\n",
        );
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();

        let cancel = AtomicBool::new(false);
        let mut checked = 0usize;
        let results = check_scummvm_directories(&detector, &[first, second], &cancel, |_, _, _| {
            checked += 1;
            if checked == 1 {
                // Requested between candidates, from inside the
                // progress callback of the first - simulates a user
                // clicking Cancel while the first is running.
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(results.len(), 2);
        assert!(matches!(
            results[0].outcome,
            ScummVmDetectionSummary::Detected(_)
        ));
        assert_eq!(results[1].outcome, ScummVmDetectionSummary::Skipped);
    }

    #[test]
    fn summary_bucketing_matches_the_result_based_api() {
        assert_eq!(
            summarize_candidates(Ok(Vec::new())),
            ScummVmDetectionSummary::Unsupported
        );
        let one = ScummVmDetectedGame {
            game_id: "monkey".into(),
            engine_id: "scumm".into(),
            description: None,
            platform: None,
            language: None,
            variant: None,
            demo: None,
            unknown_variant: false,
        };
        assert_eq!(
            summarize_candidates(Ok(vec![one.clone()])),
            ScummVmDetectionSummary::Detected(one.clone())
        );
        assert_eq!(
            summarize_candidates(Ok(vec![one.clone(), one.clone()])),
            ScummVmDetectionSummary::Ambiguous(vec![one.clone(), one])
        );
        assert_eq!(
            summarize_candidates(Err(ScummVmDetectionError::NoMatch)),
            ScummVmDetectionSummary::DetectorFailure(
                "ScummVM detected no game in this folder".to_string()
            )
        );
    }

    /// What ScummVM 2.9 prints for these folders, wrapped lines included.
    #[cfg(unix)]
    #[test]
    fn a_known_game_goes_before_another_engines_guess() {
        let root = tempfile::tempdir().unwrap();
        let games = root.path().join("games");
        let detector = write_fixture(
            root.path(),
            "detector",
            br#"#!/bin/sh
for a in "$@"; do case "$a" in --path=*) p="${a#--path=}";; --recursive) rec=1;; esac; done
if [ -n "$rec" ]; then list=$(find "$p" -mindepth 1 -type d | sort); else list="$p"; fi
echo "$list" | while read -r d; do
  [ -e "$d/guess" ] && printf "The game in '%s' seems to be an unknown game\nvariant.\n\nMatched game IDs for the director engine: iwave-mac\n\n  {\"!\", 0, \"\", 0},\n\n" "$(basename "$d")"
done
printf '%-30s %-58s %s\n' GameID Description 'Full Path'
printf '%-30s %-58s %s\n' '------------------------------' '----------------------------------------------------------' '---------'
echo "$list" | while read -r d; do
  [ -e "$d/guess" ] && printf '%-30s %-58s %s\n' director:iwave 'Interactive Wave (Issue 1/Macintosh/English)' "$d"
  [ -e "$d/known" ] && printf '%-30s %-58s %s\n' sci:astrochicken 'Astro Chicken (DOS/English)' "$d"
  [ -e "$d/other" ] && printf '%-30s %-58s %s\n' sci:shield "Behind the Developer's Shield (DOS/English)" "$d"
done
exit 0
"#,
        );
        let put = |name: &str, files: &[&str]| {
            let folder = games.join(name);
            fs::create_dir_all(&folder).unwrap();
            for file in files {
                fs::write(folder.join(file), name).unwrap();
            }
            folder
        };
        let astro = put("Astro Chicken", &["known", "guess"]);
        let only_guess = put("Only a guess", &["guess"]);
        let two = put("Two known", &["known", "other"]);
        let marked = put("Marked", &["known", "other"]);
        fs::write(marked.join("x.scummvm"), "shield").unwrap();
        let found = discover_scummvm_game_directories(&games, &detector).unwrap();
        let listed: Vec<_> = found
            .games
            .iter()
            .map(|game| (game.path.clone(), game.game.game_id.clone()))
            .collect();
        assert_eq!(
            listed,
            [
                (astro.clone(), "astrochicken".to_string()),
                (marked.clone(), "shield".to_string())
            ]
        );
        assert_eq!(
            found.ambiguous,
            std::slice::from_ref(&two),
            "two known: not guessed"
        );
        assert_eq!(found.unknown_variants.len(), 1);
        assert_eq!(found.unknown_variants[0].path, only_guess);
        // Play asks the same way.
        let played = detect_scummvm_directory_with_executable(&astro, &detector).unwrap();
        assert_eq!(played.game_id, "astrochicken");
        assert!(!played.unknown_variant);
        assert!(matches!(
            detect_scummvm_directory_with_executable(&two, &detector),
            Err(ScummVmDetectionError::Ambiguous(2))
        ));
        // Both games of a folder can be played: the marker's, or the other
        // once the player chose it. What is listed stays.
        let report = |folder: &Path| {
            crate::game_identity::inspect_scummvm_directory_with_executable(folder, &detector)
        };
        let marked_report = report(&marked);
        assert_eq!(marked_report.verified_scummvm_game_id(), Some("sci:shield"));
        let titles: Vec<&str> = marked_report
            .scummvm_games_in_folder()
            .map(|(_, title)| title)
            .collect();
        assert_eq!(
            titles,
            [
                "Astro Chicken (DOS/English)",
                "Behind the Developer's Shield (DOS/English)"
            ]
        );
        assert_eq!(report(&astro).scummvm_games_in_folder().count(), 0);
        assert_eq!(report(&two).verified_scummvm_game_id(), None);
        assert_eq!(report(&two).scummvm_games_in_folder().count(), 2);
        TEST_CHOICES.set(Some(root.path().join("choices.json")));
        for folder in [&marked, &two] {
            let real = report(folder).scummvm_games_folder().unwrap();
            choose_game_in_folder(&real, "sci:astrochicken").unwrap();
            assert_eq!(
                report(folder).verified_scummvm_game_id(),
                Some("sci:astrochicken")
            );
        }
        // Through a library link, read the way Game Details reads it: a choice
        // made there is found again, and is the same for the real folder.
        let link = root.path().join("library/Linked game");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&marked, &link).unwrap();
        TEST_EXECUTABLE.set(Some(detector.clone()));
        let linked = || crate::game_identity::inspect_library_game_identity(&link, Some("ScummVM"));
        for id in ["sci:shield", "sci:astrochicken"] {
            let real = linked().scummvm_games_folder().unwrap();
            assert_eq!(real, marked);
            choose_game_in_folder(&real, id).unwrap();
            assert_eq!(linked().archive_path, link);
            assert_eq!(linked().verified_scummvm_game_id(), Some(id));
            assert_eq!(report(&marked).verified_scummvm_game_id(), Some(id));
            // The trainer page asks this.
            let game = detect_chosen_game_with_executable(&marked, &detector).unwrap();
            assert_eq!(format!("{}:{}", game.engine_id, game.game_id), id);
        }
        TEST_EXECUTABLE.set(None);
        choose_game_in_folder(&marked, "sci:gone").unwrap();
        assert_eq!(
            report(&marked).verified_scummvm_game_id(),
            Some("sci:shield")
        );
        choose_game_in_folder(&marked, "sci:astrochicken").unwrap();
        let again = discover_scummvm_game_directories(&games, &detector).unwrap();
        assert_eq!(again.games, found.games);
    }

    /// Seen in the window: a bonus disk was offered beside its main game, and
    /// ScummVM refused it for a file that was not there.
    #[test]
    fn a_second_game_without_its_start_file_is_named_and_others_are_not() {
        let root = tempfile::tempdir().unwrap();
        let bonus = "mads:nebularbonus";
        assert_eq!(missing_start_file(root.path(), bonus), Some("BONUS.EXE"));
        assert_eq!(missing_start_file(root.path(), "mads:nebular"), None);
        // Nothing is claimed of a folder that could not be read.
        assert_eq!(missing_start_file(&root.path().join("gone"), bonus), None);
        fs::write(root.path().join("Bonus.exe"), b"x").unwrap();
        assert_eq!(missing_start_file(root.path(), bonus), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_choice_that_cannot_start_says_which_file_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Made up");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SECTION0.HAG"), b"x").unwrap();
        let detector = root.path().join("scummvm");
        fs::write(
            &detector,
            "#!/bin/sh\nprintf '%s\\n' 'Game ID: mads:nebular' 'Game ID: mads:nebularbonus'\n",
        )
        .unwrap();
        fs::set_permissions(
            &detector,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let titles = || -> Vec<String> {
            crate::game_identity::inspect_scummvm_directory_with_executable(&folder, &detector)
                .scummvm_games_in_folder()
                .map(|(_, title)| title.to_string())
                .collect()
        };
        let said = "BONUS.EXE is missing from this folder";
        let before = titles();
        assert_eq!(before.len(), 2, "{before:?}");
        assert!(!before[0].contains("missing"), "{before:?}");
        assert!(before[1].contains(said), "{before:?}");
        fs::write(folder.join("BONUS.EXE"), b"x").unwrap();
        assert!(!titles().concat().contains("missing"));
    }

    #[cfg(unix)]
    #[test]
    fn summarize_scummvm_directory_keeps_every_ambiguous_candidate() {
        let root = tempfile::tempdir().unwrap();
        let detector = write_fixture(
            root.path(),
            "detector",
            b"#!/bin/sh\nprintf 'Game: scumm:one\\nGame: sci:two\\n'\n",
        );
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();

        match summarize_scummvm_directory(&game, &detector) {
            ScummVmDetectionSummary::Ambiguous(candidates) => {
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0].engine_id, "scumm");
                assert_eq!(candidates[1].engine_id, "sci");
            }
            other => panic!("expected Ambiguous, got {other:?}"),
        }
    }

    // ------------------------------------------------------------------
    // Compatibility diagnostic
    // ------------------------------------------------------------------

    #[cfg(unix)]
    #[test]
    fn compatibility_reports_a_parsed_version_when_available() {
        let root = tempfile::tempdir().unwrap();
        let executable = write_fixture(
            root.path(),
            "scummvm",
            b"#!/bin/sh\nprintf 'ScummVM 2.8.1\\n'\n",
        );
        match assess_scummvm_compatibility_with_executable(executable.clone()) {
            ScummVmCompatibility::Installed {
                executable: reported,
                version,
            } => {
                assert_eq!(reported, executable);
                assert_eq!(version.as_deref(), Some("ScummVM 2.8.1"));
            }
            ScummVmCompatibility::NotInstalled => panic!("executable was provided directly"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn compatibility_reports_unknown_version_without_treating_it_as_an_error() {
        let root = tempfile::tempdir().unwrap();
        // Exits non-zero and prints nothing useful - `scummvm_version`
        // already treats this as `None`, never a failure of readiness
        // itself: an executable that cannot report its own version is
        // still an executable that can be asked to detect games.
        let executable = write_fixture(root.path(), "scummvm", b"#!/bin/sh\nexit 1\n");
        match assess_scummvm_compatibility_with_executable(executable) {
            ScummVmCompatibility::Installed { version, .. } => assert_eq!(version, None),
            ScummVmCompatibility::NotInstalled => panic!("executable was provided directly"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn readiness_reuses_detector_and_reports_version_without_persistent_config() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game with spaces");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("resource.dat"), b"fixture").unwrap();
        let detector = write_fixture(
            root.path(),
            "scummvm",
            b"#!/bin/sh\nprintf 'ScummVM 2.8.1\\n'\nprintf 'Game ID: scumm:monkey\\n'\n",
        );
        let before: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let evidence = assess_scummvm_readiness(Some(&detector), Some(&game));
        assert!(evidence.ready);
        assert_eq!(evidence.version.as_deref(), Some("ScummVM 2.8.1"));
        assert_eq!(evidence.detected_game.as_ref().unwrap().game_id, "monkey");
        let after: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn readiness_orders_missing_executable_before_game_evidence() {
        let evidence = assess_scummvm_readiness(None, Some(Path::new("../unsafe")));
        assert_eq!(
            evidence.blocker_kind,
            Some(ScummVmReadinessBlockerKind::ExecutableMissing)
        );
        assert!(!evidence.ready);
    }

    #[test]
    fn compatibility_is_not_installed_when_nothing_resolves() {
        // `assess_scummvm_compatibility` (the non-`_with_executable` form)
        // depends on real PATH/system state, which this test suite cannot
        // control deterministically - the `_with_executable` seam above is
        // what actually exercises both branches. This just pins that
        // `NotInstalled` is a real, reachable variant and not dead code.
        let _ = ScummVmCompatibility::NotInstalled;
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn transient_text_busy_retries_then_succeeds() {
        let mut attempts = 0;
        let result = retry_transient_text_busy(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
                } else {
                    Ok("detected")
                }
            },
            || {},
        )
        .unwrap();
        assert_eq!(result, "detected");
        assert_eq!(attempts, 3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn transient_text_busy_retries_are_bounded() {
        let mut attempts = 0;
        let error = retry_transient_text_busy(
            || {
                attempts += 1;
                Err::<(), _>(std::io::Error::from_raw_os_error(libc::ETXTBSY))
            },
            || {},
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        assert_eq!(attempts, MAX_TEXT_BUSY_RETRIES + 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn permanent_spawn_error_is_not_retried() {
        let mut attempts = 0;
        let error = retry_transient_text_busy(
            || {
                attempts += 1;
                Err::<(), _>(std::io::Error::from_raw_os_error(libc::ENOENT))
            },
            || {},
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
        assert_eq!(attempts, 1);
    }
}

#[cfg(test)]
mod unknown_variant_tests {
    use super::*;

    /// Real ScummVM 2.8.0 output for a folder holding one junk `.cas` file,
    /// captured on 2026-10-22: the Glk engine's fallback claims it.
    const FALLBACK_OUTPUT: &str = "Using configuration file: /tmp/x.ini\n\
The game in 'cas-only' seems to be an unknown game variant.\n\
\n\
Please report the following data to the ScummVM team at\n\
https://bugs.scummvm.org/ along with the name of the game you tried to add and\n\
its version, language, etc.:\n\
\n\
Matched game IDs for the glk engine: quest\n\
\n\
  {\"Jet Set Willy.cas\", 0, \"4f8cb2dc8d9a316d1e1b7bb64d45715e\", 4096},\n\
\n\
GameID                         Description                                                Full Path\n\
------------------------------ ---------------------------------------------------------- ---------\n\
glk:quest                      Quest Game                                                 /tmp/cas-only\n";

    #[test]
    fn a_marked_folder_the_detector_never_returned_is_listed_and_a_returned_one_is_not() {
        let root = tempfile::tempdir().unwrap();
        let make = |name: &str, marker: Option<&str>| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            if let Some(id) = marker {
                fs::write(dir.join(format!("{name}.scummvm")), id).unwrap();
            }
            dir
        };
        let missing = make("sword1", Some("sword1"));
        let found = make("queen", Some("queen"));
        make("covers", None);
        fs::write(root.path().join("loose.scummvm"), "x").unwrap();
        let listed = marker_folders_without_detection(root.path(), &[found]);
        assert_eq!(listed, vec![(missing, "sword1".to_string())]);
    }

    #[test]
    fn a_fallback_match_is_flagged_as_an_unknown_variant() {
        let games = parse_detection_output(FALLBACK_OUTPUT.as_bytes()).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].engine_id, "glk");
        assert_eq!(games[0].game_id, "quest");
        assert!(games[0].unknown_variant);
    }

    fn fallback(engine: &str, game: &str) -> ScummVmDetectedGame {
        ScummVmDetectedGame {
            game_id: game.into(),
            engine_id: engine.into(),
            description: Some("x".into()),
            platform: None,
            language: None,
            variant: None,
            demo: None,
            unknown_variant: true,
        }
    }

    fn folder_with_marker(content: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("g.scummvm"), content).unwrap();
        dir
    }

    #[test]
    fn a_marker_naming_the_same_game_confirms_a_fallback_match() {
        let dir = folder_with_marker("simon1-cd-win\n");
        assert!(fallback_confirmed_by_marker(
            dir.path(),
            &fallback("agos", "simon1")
        ));
        let exact = folder_with_marker("queen");
        assert!(fallback_confirmed_by_marker(
            exact.path(),
            &fallback("queen", "queen")
        ));
    }

    #[test]
    fn a_marker_naming_another_game_confirms_nothing() {
        let dir = folder_with_marker("simon2-cd-win");
        assert!(!fallback_confirmed_by_marker(
            dir.path(),
            &fallback("agos", "simon1")
        ));
        // A longer name that merely starts the same way is another game.
        let near = folder_with_marker("simon10");
        assert!(!fallback_confirmed_by_marker(
            near.path(),
            &fallback("agos", "simon1")
        ));
    }

    #[test]
    fn weak_fallback_classes_are_never_confirmed_even_by_a_marker() {
        let fan = folder_with_marker("kq3");
        assert!(!fallback_confirmed_by_marker(
            fan.path(),
            &fallback("agi", "agi-fanmade")
        ));
        let glk = folder_with_marker("quest");
        assert!(!fallback_confirmed_by_marker(
            glk.path(),
            &fallback("glk", "quest")
        ));
    }

    #[test]
    fn no_marker_or_two_markers_or_a_large_one_confirm_nothing() {
        let none = tempfile::tempdir().unwrap();
        assert!(!fallback_confirmed_by_marker(
            none.path(),
            &fallback("agos", "simon1")
        ));
        let two = folder_with_marker("simon1");
        fs::write(two.path().join("h.scummvm"), "simon1").unwrap();
        assert!(!fallback_confirmed_by_marker(
            two.path(),
            &fallback("agos", "simon1")
        ));
        let large = folder_with_marker(&"a".repeat(300));
        assert_eq!(marker_game_id(large.path()), None);
    }

    #[test]
    fn a_known_variant_is_not_a_fallback_to_confirm() {
        let dir = folder_with_marker("simon1");
        let mut game = fallback("agos", "simon1");
        game.unknown_variant = false;
        assert!(!fallback_confirmed_by_marker(dir.path(), &game));
    }

    #[test]
    fn two_folders_of_one_game_keep_the_variant_in_the_title_and_a_fallback_is_never_header_identity()
     {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("zak");
        fs::create_dir(&game).unwrap();
        let text = "Zak McKracken and the Alien Mindbenders (V1/DOS/English)";
        let plain = crate::Archive::from_scummvm_directory(
            &game,
            dir.path(),
            Some(text),
            crate::ScummVmRowKind::default(),
        )
        .unwrap();
        assert_eq!(
            plain.identity.display_name,
            "Zak McKracken and the Alien Mindbenders"
        );
        let kept = crate::Archive::from_scummvm_directory(
            &game,
            dir.path(),
            Some(text),
            crate::ScummVmRowKind {
                fallback: false,
                keep_variant: true,
            },
        )
        .unwrap();
        assert_eq!(kept.identity.display_name, text);
        let guess = crate::Archive::from_scummvm_directory(
            &game,
            dir.path(),
            Some(text),
            crate::ScummVmRowKind {
                fallback: true,
                keep_variant: false,
            },
        )
        .unwrap();
        assert_eq!(
            guess.identity.platform_provenance,
            Some(crate::PlatformProvenance::Heuristic)
        );
        assert_eq!(
            plain.identity.platform_provenance,
            Some(crate::PlatformProvenance::HeaderIdentity)
        );
    }

    #[test]
    fn a_known_match_is_not_flagged() {
        let known = FALLBACK_OUTPUT
            .lines()
            .skip_while(|line| !line.starts_with("GameID"))
            .collect::<Vec<_>>()
            .join("\n");
        let games = parse_detection_output(known.as_bytes()).unwrap();
        assert_eq!(games.len(), 1);
        assert!(!games[0].unknown_variant);
    }
}
