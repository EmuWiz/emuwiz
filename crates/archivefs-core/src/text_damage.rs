//! Game files damaged by a copy that treated them as text.
//!
//! An old file transfer in text mode rewrites every line ending of the files
//! it takes for text, and it takes a file without an extension for text. In a
//! game's data files those bytes were numbers, so ScummVM no longer
//! recognises the game, or it stops at the start.
//!
//! One game is looked at, when ScummVM does not recognise it, when its page is
//! opened, or when it is played: the first 256 KiB of the files such a copy
//! changes. The answer is remembered until a file in the folder changes.
//! Nothing is ever written to a game folder. Where the game itself shows what
//! the bytes were, the small files are rebuilt in EmuWiz's own folder
//! ([`prepared`]) and ScummVM is asked whether it knows the result.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod agi;
mod agi_objects;
mod line_endings;
mod prepared;
mod twin;

pub use line_endings::{FolderCheck, Verdict, check_folder, judge};
pub use twin::healthy_copy;

use crate::scummvm_detection::{
    ScummVmDetectedGame, ScummVmDetectionError, detect_links_folder,
    detect_scummvm_directory_with_executable,
};

/// Changes when a remembered answer would be worked out differently.
const VERSION: u32 = 1;
/// Name of a remembered answer, before the game folder's hash.
const RECORD: &str = "check-";

/// One file rebuilt from the game's own structure.
struct Rebuilt {
    name: String,
    bytes: Vec<u8>,
    /// The file as it is leads to places that do not exist, and the rebuilt
    /// one does not.
    proven: bool,
    /// Only one reading fits, and everything in it resolves.
    certain: bool,
    /// Only one reading fits.
    unique: bool,
    /// The file whose checksum ScummVM publishes.
    main: bool,
}

/// How sure a rebuilt file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Grade {
    /// ScummVM's published checksum confirms the original.
    Exact,
    /// Fits the game everywhere it can be checked. Not proof of the original.
    Consistent,
    /// More than one reading fits.
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    /// No sign of this damage.
    NotDamaged,
    /// Too few line endings to say.
    CannotTell,
    /// A repaired copy is used automatically.
    Repaired,
    /// A repaired copy exists, but some of it is a guess: the player decides.
    CanTry,
    /// Repaired, it matches a copy ScummVM refuses to run.
    Illegitimate,
    /// It cannot be rebuilt.
    OnlyReplace,
}

/// What EmuWiz found out about one game folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assessment {
    pub outcome: Outcome,
    /// The damaged files, by name.
    pub damaged: Vec<String>,
    /// The rebuilt ones, with how sure each is.
    pub rebuilt: Vec<(String, Grade)>,
    /// ScummVM recognises the folder as it is.
    pub recognised: bool,
    /// `engine:game` and title ScummVM gives the repaired copy.
    pub game: Option<(String, String)>,
    /// The player chose to try an uncertain copy.
    pub allowed: bool,
}

impl Assessment {
    fn plain(outcome: Outcome) -> Self {
        Self {
            outcome,
            damaged: Vec::new(),
            rebuilt: Vec::new(),
            recognised: false,
            game: None,
            allowed: false,
        }
    }

    pub fn is_damaged(&self) -> bool {
        !matches!(self.outcome, Outcome::NotDamaged | Outcome::CannotTell)
    }

    /// Whether Play starts the repaired copy.
    pub fn plays_repaired(&self) -> bool {
        self.outcome == Outcome::Repaired || (self.outcome == Outcome::CanTry && self.allowed)
    }

    pub fn count(&self, grade: Grade) -> usize {
        self.rebuilt.iter().filter(|(_, g)| *g == grade).count()
    }
}

#[derive(Serialize, Deserialize)]
struct Remembered {
    version: u32,
    folder: PathBuf,
    stamp: String,
    assessment: Assessment,
}

/// One preparation at a time: two threads must not make the same folder.
static WORK: Mutex<()> = Mutex::new(());

/// Name, size and times of every entry, and the ScummVM that was asked.
fn stamp(folder: &Path, executable: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        entries.push((entry.file_name(), entry.metadata().ok()?));
        if entries.len() > 100_000 {
            return None;
        }
    }
    entries.push((
        executable.as_os_str().to_owned(),
        std::fs::metadata(executable).ok()?,
    ));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash = Sha256::new();
    for (name, meta) in entries {
        hash.update(name.as_bytes());
        for value in [
            0,
            meta.len() as i64,
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        ] {
            hash.update(value.to_le_bytes());
        }
    }
    Some(crate::launch::scummvm_execution::trainer_profile::sha256_hex(&hash.finalize()))
}

fn record(place: &Path, folder: &Path) -> PathBuf {
    place.join(format!("{RECORD}{}.json", prepared::hash_of(folder)))
}

fn remembered(place: &Path, folder: &Path, stamp: &str) -> Option<Assessment> {
    let bytes = std::fs::read(record(place, folder)).ok()?;
    let held: Remembered = serde_json::from_slice(&bytes).ok()?;
    (held.version == VERSION && held.folder == folder && held.stamp == stamp)
        .then_some(held.assessment)
}

fn remember(place: &Path, folder: &Path, stamp: &str, assessment: &Assessment) {
    let held = Remembered {
        version: VERSION,
        folder: folder.to_path_buf(),
        stamp: stamp.to_owned(),
        assessment: assessment.clone(),
    };
    let written = serde_json::to_vec(&held)
        .map_err(std::io::Error::other)
        .and_then(|bytes| {
            let mut file = tempfile::NamedTempFile::new_in(place)?;
            std::io::Write::write_all(&mut file, &bytes)?;
            file.persist(record(place, folder)).map_err(|e| e.error)?;
            Ok(())
        });
    if let Err(error) = written {
        // Only worked out again next time.
        log::debug!("a damaged-file check was not remembered: {error}");
    }
}

/// A game reached through a link is the same game, with the same answer.
fn real(folder: &Path) -> Result<PathBuf, String> {
    folder
        .canonicalize()
        .map_err(|error| format!("the game's folder could not be opened: {error}"))
}

/// Looks at one game folder (or recalls the answer). Reads files and runs
/// ScummVM's detector: never call it on the drawing thread.
pub fn assess(folder: &Path, executable: &Path) -> Result<Assessment, String> {
    assess_in(&prepared::play_folder()?, &real(folder)?, executable)
}

fn assess_in(place: &Path, folder: &Path, executable: &Path) -> Result<Assessment, String> {
    let _one = WORK.lock().unwrap_or_else(|held| held.into_inner());
    assess_locked(place, folder, executable).map(|(assessment, _)| assessment)
}

fn assess_locked(
    place: &Path,
    folder: &Path,
    executable: &Path,
) -> Result<(Assessment, Option<String>), String> {
    let stamp = stamp(folder, executable);
    if let Some(stamp) = &stamp
        && let Some(held) = remembered(place, folder, stamp)
    {
        return Ok((held, Some(stamp.clone())));
    }
    let assessment = examine(place, folder, executable)
        .map_err(|error| format!("the game's files could not be checked: {error}"))?;
    if let Some(stamp) = &stamp {
        remember(place, folder, stamp, &assessment);
    }
    Ok((assessment, stamp))
}

fn examine(place: &Path, folder: &Path, executable: &Path) -> std::io::Result<Assessment> {
    let check = check_folder(folder)?;
    let rebuilt = agi::rebuild(folder);
    let proven = rebuilt.iter().any(|file| file.proven);
    if check.damaged.is_empty() && !proven {
        return Ok(Assessment::plain(if check.cannot_tell.is_empty() {
            Outcome::NotDamaged
        } else {
            Outcome::CannotTell
        }));
    }
    let mut damaged = check.damaged;
    for file in &rebuilt {
        if !damaged
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&file.name))
        {
            damaged.push(file.name.clone());
        }
    }
    damaged.sort();
    let recognised = detect_scummvm_directory_with_executable(folder, executable)
        .is_ok_and(|game| !game.unknown_variant);
    let mut assessment = Assessment {
        damaged,
        recognised,
        ..Assessment::plain(Outcome::OnlyReplace)
    };
    // Rebuilding only some of the files would not make a working game.
    let all = assessment.damaged.iter().all(|name| {
        rebuilt
            .iter()
            .any(|file| file.name.eq_ignore_ascii_case(name))
    });
    if !all || rebuilt.is_empty() {
        return Ok(assessment);
    }
    let inside = prepared::prepare(place, folder, &rebuilt)?;
    let answer = detect_links_folder(&inside, executable);
    match answer {
        Ok(answer) if answer.refused => assessment.outcome = Outcome::Illegitimate,
        Ok(answer) => {
            if let [game] = answer.games.as_slice()
                && !game.unknown_variant
            {
                // ScummVM knows AGI games by their main index alone.
                assessment.rebuilt = rebuilt
                    .iter()
                    .map(|file| {
                        let grade = if file.main && file.unique {
                            Grade::Exact
                        } else if file.certain {
                            Grade::Consistent
                        } else {
                            Grade::Uncertain
                        };
                        (file.name.clone(), grade)
                    })
                    .collect();
                assessment.game = Some((
                    format!("{}:{}", game.engine_id, game.game_id),
                    game.description.clone().unwrap_or_default(),
                ));
                assessment.outcome = if assessment.count(Grade::Uncertain) == 0 {
                    Outcome::Repaired
                } else {
                    Outcome::CanTry
                };
            }
        }
        Err(error) => {
            return Err(std::io::Error::other(format!(
                "ScummVM did not answer: {error}"
            )));
        }
    }
    if assessment.game.is_none() {
        prepared::remove(place, folder);
    }
    Ok(assessment)
}

/// Remembers that the player wants to try (or no longer try) a repaired copy
/// that is partly a guess. It counts until a file of the game changes.
pub fn allow_uncertain(folder: &Path, executable: &Path, allowed: bool) -> Result<(), String> {
    allow_uncertain_in(
        &prepared::play_folder()?,
        &real(folder)?,
        executable,
        allowed,
    )
}

fn allow_uncertain_in(
    place: &Path,
    folder: &Path,
    executable: &Path,
    allowed: bool,
) -> Result<(), String> {
    let _one = WORK.lock().unwrap_or_else(|held| held.into_inner());
    let (mut assessment, stamp) = assess_locked(place, folder, executable)?;
    let stamp = stamp.ok_or("the game's files could not be read")?;
    assessment.allowed = allowed && assessment.outcome == Outcome::CanTry;
    remember(place, folder, &stamp, &assessment);
    (remembered(place, folder, &stamp).as_ref() == Some(&assessment))
        .then_some(())
        .ok_or_else(|| "your choice could not be saved in the cache folder".into())
}

/// The folder ScummVM is started on for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFolder {
    /// The game's own folder, or EmuWiz's repaired copy of it.
    pub folder: PathBuf,
    /// How sure the repaired copy is, by its least sure file. `None`: this is
    /// the game's own folder.
    pub repaired: Option<Grade>,
}

impl StartFolder {
    /// What to tell the player, when this is a repaired copy.
    pub fn line(&self) -> Option<&'static str> {
        self.repaired.map(|grade| match grade {
            Grade::Exact | Grade::Consistent => PLAYS_REPAIRED,
            Grade::Uncertain => PLAYS_GUESS,
        })
    }
}

pub const PLAYS_REPAIRED: &str = "Some of this game's files were damaged by an old copy that treated them as text. EmuWiz starts a copy it repaired; your own files are not changed, and your saves stay where ScummVM keeps them.";
pub const PLAYS_GUESS: &str = "Some of this game's files were damaged by an old copy that treated them as text. EmuWiz starts the repaired copy you chose to try, part of which is a guess; your own files are not changed, and your saves stay where ScummVM keeps them.";

/// Where ScummVM starts the game in `folder` (already resolved, see
/// [`crate::launch::linked_content::resolve_launch_content`]): the folder
/// itself, or the repaired copy of a damaged game, made again from the files
/// as they are now. Reads files and may run ScummVM's detector: never call it
/// on the drawing thread.
pub fn folder_to_start(folder: &Path, executable: &Path) -> Result<StartFolder, String> {
    let own = StartFolder {
        folder: folder.to_path_buf(),
        repaired: None,
    };
    // Without a cache folder nothing can be checked or repaired: the game
    // starts as it always did, never refused for want of the cache.
    let place = match prepared::play_folder() {
        Ok(place) => place,
        Err(_) => {
            // A fixed message: the error can carry paths from the settings.
            log::warn!(
                "the repair cache folder is unavailable; the game starts from its own folder"
            );
            return Ok(own);
        }
    };
    let mut start = folder_to_start_in(&place, &real(folder)?, executable)?;
    if start.repaired.is_none() {
        start.folder = folder.to_path_buf();
    }
    Ok(start)
}

fn folder_to_start_in(
    place: &Path,
    folder: &Path,
    executable: &Path,
) -> Result<StartFolder, String> {
    let _one = WORK.lock().unwrap_or_else(|held| held.into_inner());
    let own = StartFolder {
        folder: folder.to_path_buf(),
        repaired: None,
    };
    let assessment = match assess_locked(place, folder, executable) {
        Ok((assessment, _)) => assessment,
        Err(error) => {
            // Nothing is known to be wrong: the game starts as it always did.
            log::warn!("{}: {error}", folder.display());
            return Ok(own);
        }
    };
    if !assessment.plays_repaired() {
        return Ok(own);
    }
    let rebuilt = agi::rebuild(folder);
    if rebuilt.len() != assessment.rebuilt.len() {
        return Err("the game's files changed while EmuWiz was reading them; try again".into());
    }
    prepared::prepare(place, folder, &rebuilt)
        .map(|made| StartFolder {
            folder: made,
            repaired: assessment.rebuilt.iter().map(|(_, grade)| *grade).max(),
        })
        .map_err(|error| format!("the repaired copy could not be made: {error}"))
}

/// [`detect_scummvm_directory_with_executable`], which for a folder ScummVM
/// does not know also answers for its repaired copy.
pub fn detect_game(
    folder: &Path,
    executable: &Path,
) -> Result<ScummVmDetectedGame, ScummVmDetectionError> {
    detect_games(folder, executable).0
}

/// [`detect_game`], and every game of a folder that holds several.
pub(crate) fn detect_games(
    folder: &Path,
    executable: &Path,
) -> (
    Result<ScummVmDetectedGame, ScummVmDetectionError>,
    Vec<ScummVmDetectedGame>,
) {
    let (answer, games) = crate::scummvm_detection::detect_game_to_play(folder, executable);
    (or_repaired(folder, executable, answer), games)
}

fn or_repaired(
    folder: &Path,
    executable: &Path,
    answer: Result<ScummVmDetectedGame, ScummVmDetectionError>,
) -> Result<ScummVmDetectedGame, ScummVmDetectionError> {
    let unknown = match &answer {
        Ok(game) => game.unknown_variant,
        Err(error) => *error == ScummVmDetectionError::NoMatch,
    };
    if !unknown {
        return answer;
    }
    let Ok(assessment) = assess(folder, executable) else {
        return answer;
    };
    if !assessment.is_damaged() {
        return answer;
    }
    let start = match folder_to_start(folder, executable) {
        Ok(start) if start.repaired.is_some() => start.folder,
        _ => return Err(ScummVmDetectionError::DamagedFiles),
    };
    match detect_links_folder(&start, executable)?.games {
        mut games if games.len() == 1 && !games[0].unknown_variant => Ok(games.remove(0)),
        _ => Err(ScummVmDetectionError::DamagedFiles),
    }
}

/// What a scan learns about folders ScummVM did not recognise.
#[derive(Default)]
pub(crate) struct DamagedGames {
    /// Each damaged game with the title to list it under (`None`: the
    /// folder's own name), so that the player can open it and read what is
    /// wrong.
    pub(crate) games: Vec<(PathBuf, Option<String>)>,
    /// Folders there was no time for, or that could not be read.
    pub(crate) undecided: Vec<PathBuf>,
}

pub(crate) fn damaged_games(
    folders: std::collections::BTreeSet<PathBuf>,
    executable: &Path,
    out_of_time: &dyn Fn() -> bool,
) -> DamagedGames {
    let mut found = DamagedGames::default();
    for folder in folders {
        match (!out_of_time()).then(|| assess(&folder, executable)) {
            Some(Ok(answer)) if answer.is_damaged() => {
                found
                    .games
                    .push((folder, answer.game.map(|(_, title)| title)));
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => found.undecided.push(folder),
        }
    }
    found
}

#[cfg(test)]
mod tests;
