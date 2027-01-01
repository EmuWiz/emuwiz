//! "It worked": the person's own word that a game played properly, kept
//! apart from play history.
//!
//! Play history can be cleared and drops its oldest sessions; these answers
//! stay until the person takes them back. They live in one owner-only file
//! beside the library database (no schema change), like the confirmed disc
//! orders ([`crate::media_set::player_confirmed`]), and a copy travels with
//! each library backup.
//!
//! An answer belongs to a library record: its id with its creation time, so
//! a later record can never inherit it. Renaming keeps the record. When a
//! proven move was combined into another record, the Combine Records receipt
//! names that record, and its key is added to the answer; the old key stays,
//! so an Undo finds the answer again. A name or a path alone never does.
//!
//! An answer is about one setup: the emulator, copy, core and version it was
//! given for. What was not recorded at the launch stays "not recorded".

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Database;
use crate::media_set::player_confirmed::StoreLock;
use crate::save_continuity::ran_with::{RanWith, Standing};
use crate::save_continuity::session::{SessionLaunch, SessionRecord};

/// The store's file name, beside the library database.
pub const STORE_FILE: &str = "confirmed-playback.json";
/// Appended to a database backup's file name. Never itself a database backup.
pub const BACKUP_SIDECAR_SUFFIX: &str = ".confirmed-playback.json";
const STORE_VERSION: u64 = 1;
const MAX_STORE_BYTES: u64 = 32 * 1024 * 1024;

/// What a game was played with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Setup {
    pub emulator: String,
    /// Which copy of it ("native", "flatpak").
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The exact build and core file. Unknown for answers from before EmuWiz
    /// noted it, and where it could not be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_with: Option<RanWith>,
}

impl Setup {
    /// How the emulator and core installed now compare with those it was
    /// confirmed with. Nothing on record: that cannot be told.
    pub fn standing(&self) -> Standing {
        self.ran_with
            .as_ref()
            .map_or(Standing::Unknown, RanWith::standing)
    }

    /// Another emulator, copy or core than `other`, of whatever version.
    /// Only a difference that is on record: what one of them does not say is
    /// no difference.
    pub fn differs_from(&self, other: &Self) -> bool {
        fn differ<T: PartialEq>(one: Option<T>, other: Option<T>) -> bool {
            matches!((one, other), (Some(one), Some(other)) if one != other)
        }
        fn said(text: &str) -> Option<&str> {
            (!text.is_empty()).then_some(text)
        }
        // Which emulator a script starts is not on record either.
        let program = |setup: &Self| {
            let ran = setup.ran_with.as_ref()?;
            (!ran.program.is_script()).then(|| ran.program.clone())
        };
        let core = |setup: &Self| {
            let core = setup.ran_with.as_ref()?.core.as_ref()?;
            Some(core.path.clone())
        };
        differ(said(&self.emulator), said(&other.emulator))
            || differ(said(&self.profile), said(&other.profile))
            || differ(self.core.as_ref(), other.core.as_ref())
            || differ(program(self), program(other))
            || differ(core(self), core(other))
    }
}

impl From<&SessionLaunch> for Setup {
    fn from(launch: &SessionLaunch) -> Self {
        Self {
            emulator: launch.emulator.clone(),
            profile: launch.profile.clone(),
            core: launch.core.clone(),
            version: launch.emulator_version.clone(),
            ran_with: launch.ran_with.clone(),
        }
    }
}

/// The person confirmed that the game worked with this setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confirmation {
    pub setup: Setup,
    pub confirmed_unix: i64,
}

/// One library record, as itself and not as whichever has its id later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RecordKey {
    id: i64,
    created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ConfirmedGame {
    /// The record it was given for, then those it was combined into.
    records: Vec<RecordKey>,
    /// For the person who reads the file; never used to find a game.
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    product_code: Option<String>,
    /// One per setup.
    confirmations: Vec<Confirmation>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    version: u64,
    games: Vec<ConfirmedGame>,
}

/// The confirmations of the library database at `database`. Every call opens
/// files: use it from a worker, never from the interface thread.
///
/// A file that is a link, damaged or written by a newer EmuWiz is never
/// replaced: confirmations are then unavailable, with the reason.
#[derive(Debug, Clone)]
pub struct ConfirmedPlayback {
    database: PathBuf,
    path: PathBuf,
}

impl ConfirmedPlayback {
    pub fn beside_database(database: &Path) -> Self {
        Self {
            database: database.to_path_buf(),
            path: database.with_file_name(STORE_FILE),
        }
    }

    /// Keeps that the game of `session` worked, as answered at `unix`; a
    /// later answer for the same setup replaces the date. `Ok(false)`: the
    /// session is of no game in the library, so there is nothing to keep it by.
    pub fn confirm(&self, session: &SessionRecord, unix: i64) -> Result<bool, String> {
        self.keep(&[(session, unix)]).map(|found| found == 1)
    }

    /// Copies answers that only the session records hold (given before this
    /// file existed). One already here is left as it is.
    pub fn take_over(&self, sessions: &[SessionRecord]) -> Result<usize, String> {
        let given: Vec<(&SessionRecord, i64)> = sessions
            .iter()
            .filter_map(|session| Some((session, session.confirmed_working_unix?)))
            .collect();
        self.keep(&given)
    }

    /// How many of `given` are of a game in the library, and so are kept now.
    fn keep(&self, given: &[(&SessionRecord, i64)]) -> Result<usize, String> {
        if given
            .iter()
            .all(|(session, _)| session.game.library_id.is_none())
        {
            return Ok(0);
        }
        let library = Library::read(&self.database)?;
        let of_library: Vec<(&SessionRecord, RecordKey, i64)> = given
            .iter()
            .filter_map(|(session, unix)| {
                let key = library.now(session.game.library_id?)?;
                Some((*session, key, *unix))
            })
            .collect();
        // Most often everything is there already: then nothing is locked.
        if library.add(&mut self.load()?, &of_library) {
            self.change(|games| library.add(games, &of_library))?;
        }
        Ok(of_library.len())
    }

    /// Takes back the answer for this game and setup. Other setups stay.
    pub fn withdraw(&self, library_id: i64, setup: &Setup) -> Result<bool, String> {
        let library = Library::read(&self.database)?;
        let Some(key) = library.now(library_id) else {
            return Ok(false);
        };
        self.change(|games| {
            let mut changed = false;
            for game in games
                .iter_mut()
                .filter(|game| library.current(game) == Some(&key))
            {
                let before = game.confirmations.len();
                game.confirmations.retain(|one| one.setup != *setup);
                changed |= game.confirmations.len() != before;
            }
            games.retain(|game| !game.confirmations.is_empty());
            changed
        })
    }

    /// The sessions among `sessions` that hold the same answer: their marks
    /// have to go with it, or [`Self::take_over`] would bring it back.
    pub fn sessions_with(
        &self,
        library_id: i64,
        setup: &Setup,
        sessions: &[SessionRecord],
    ) -> Result<Vec<String>, String> {
        let library = Library::read(&self.database)?;
        let game = library.now(library_id);
        Ok(sessions
            .iter()
            .filter(|session| {
                session.confirmed_working_unix.is_some()
                    && Setup::from(&session.launch) == *setup
                    && session.game.library_id.is_some_and(|id| {
                        id == library_id || (game.is_some() && library.now(id) == game)
                    })
            })
            .map(|session| session.session_id.clone())
            .collect())
    }

    /// The answers for each game now in the library, newest first. Where a
    /// confirmed record was combined into another one since, that is noted.
    pub fn by_game(&self) -> Result<HashMap<i64, Vec<Confirmation>>, String> {
        let mut games = self.load()?;
        if games.is_empty() {
            return Ok(HashMap::new());
        }
        let library = Library::read(&self.database)?;
        if games
            .iter()
            .any(|game| library.followed(&game.records).is_some())
        {
            self.change(|games| library.follow(games))?;
            games = self.load()?;
        }
        let mut found: HashMap<i64, Vec<Confirmation>> = HashMap::new();
        for game in games {
            if let Some(key) = library.current(&game) {
                found
                    .entry(key.id)
                    .or_default()
                    .extend(game.confirmations.iter().cloned());
            }
        }
        for given in found.values_mut() {
            given.sort_by_key(|one| std::cmp::Reverse(one.confirmed_unix));
            // Two confirmed records that became one can hold the same setup.
            let mut seen = HashSet::new();
            given.retain(|one| seen.insert(one.setup.clone()));
        }
        Ok(found)
    }

    fn load(&self) -> Result<Vec<ConfirmedGame>, String> {
        let unavailable = |why: String| {
            format!(
                "The games you confirmed as working are unavailable: {} {why}. EmuWiz has not changed that file.",
                self.path.display()
            )
        };
        let bytes = match read_plain(&self.path) {
            Ok(None) => return Ok(Vec::new()),
            Ok(Some(bytes)) => bytes,
            Err(why) => return Err(unavailable(why)),
        };
        let damaged = || unavailable("is damaged and cannot be understood".into());
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
        match value.get("version").and_then(serde_json::Value::as_u64) {
            Some(STORE_VERSION) => {}
            Some(version) if version > STORE_VERSION => {
                return Err(unavailable(
                    "was written by a newer EmuWiz than this one".into(),
                ));
            }
            _ => return Err(damaged()),
        }
        serde_json::from_value::<StoreFile>(value)
            .map(|file| file.games)
            .map_err(|_| damaged())
    }

    /// Read, `edit`, write, under the store's lock. Written only when `edit`
    /// says it changed something.
    fn change(&self, edit: impl FnOnce(&mut Vec<ConfirmedGame>) -> bool) -> Result<bool, String> {
        let _lock = self.lock()?;
        let mut games = self.load()?;
        if !edit(&mut games) {
            return Ok(false);
        }
        let text = as_text(games)?;
        let written = if std::fs::symlink_metadata(&self.path).is_ok() {
            crate::atomic_write_text(&self.path, &text)
        } else {
            // First save: owner-only, never over anything.
            crate::atomic_text::create_new_private(&self.path, text.as_bytes())
        };
        written.map_err(|error| format!("your confirmation could not be saved ({error})"))?;
        Ok(true)
    }

    fn lock(&self) -> Result<StoreLock, String> {
        let folder = self
            .path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .ok_or("the games you confirmed have no folder to be saved in")?;
        StoreLock::acquire(
            &self.path.with_extension("lock"),
            folder,
            "the games you confirmed as working",
        )
    }
}

fn as_text(games: Vec<ConfirmedGame>) -> Result<String, String> {
    serde_json::to_string_pretty(&StoreFile {
        version: STORE_VERSION,
        games,
    })
    .map_err(|error| format!("your confirmations could not be written ({error})"))
}

/// The bytes of an ordinary file; `None` when there is none.
fn read_plain(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let could_not = |error: std::io::Error| format!("could not be read ({error})");
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(could_not(error)),
    };
    if !metadata.file_type().is_file() {
        return Err("is a link or not an ordinary file, so it is not read".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut bytes = Vec::new();
    options
        .open(path)
        .and_then(|file| file.take(MAX_STORE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(could_not)?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err("is larger than EmuWiz reads".into());
    }
    Ok(Some(bytes))
}

/// Which records the library has, and which were combined into which.
struct Library {
    created: HashMap<i64, String>,
    combined: std::sync::Arc<HashMap<i64, i64>>,
}

impl Library {
    fn read(database: &Path) -> Result<Self, String> {
        let created = Database::open_read_only(database)
            .and_then(|library| library.record_creation_times())
            .map_err(|error| format!("the library could not be read ({error})"))?;
        Ok(Self {
            created,
            combined: crate::database::combine_records::combined_into(database),
        })
    }

    fn has(&self, key: &RecordKey) -> bool {
        self.created.get(&key.id) == Some(&key.created_at)
    }

    /// The record a confirmed game is listed as: the first of its records
    /// that is there, so after an Undo the old one again.
    fn current<'a>(&self, game: &'a ConfirmedGame) -> Option<&'a RecordKey> {
        game.records.iter().find(|key| self.has(key))
    }

    /// Adds these answers; whether that changed anything.
    fn add(
        &self,
        games: &mut Vec<ConfirmedGame>,
        given: &[(&SessionRecord, RecordKey, i64)],
    ) -> bool {
        // Answers for records combined since go to where they are now.
        let mut changed = self.follow(games);
        for (session, key, unix) in given {
            let setup = Setup::from(&session.launch);
            let at = games
                .iter()
                .position(|game| self.current(game) == Some(key))
                .unwrap_or_else(|| {
                    games.push(ConfirmedGame {
                        records: vec![key.clone()],
                        title: session.game.title.clone(),
                        product_code: session.game.product_code.clone(),
                        confirmations: Vec::new(),
                    });
                    games.len() - 1
                });
            let confirmations = &mut games[at].confirmations;
            match confirmations.iter_mut().find(|one| one.setup == setup) {
                Some(own) if own.confirmed_unix >= *unix => continue,
                Some(own) => own.confirmed_unix = *unix,
                None => confirmations.push(Confirmation {
                    setup,
                    confirmed_unix: *unix,
                }),
            }
            changed = true;
        }
        changed
    }

    /// The record `id` is now: itself, or the one it was combined into.
    fn now(&self, mut id: i64) -> Option<RecordKey> {
        // A chain longer than the list of moves would be a circle.
        for _ in 0..=self.combined.len() {
            if let Some(created_at) = self.created.get(&id) {
                return Some(RecordKey {
                    id,
                    created_at: created_at.clone(),
                });
            }
            id = *self.combined.get(&id)?;
        }
        None
    }

    /// The record that took the place of `records`, when none of them is in
    /// the library any more. An id that now belongs to another record says
    /// nothing.
    fn followed(&self, records: &[RecordKey]) -> Option<RecordKey> {
        if records.iter().any(|key| self.has(key)) {
            return None;
        }
        records
            .iter()
            .rev()
            .filter(|key| !self.created.contains_key(&key.id))
            .find_map(|key| self.now(key.id))
    }

    /// Adds the records that took the place of confirmed ones.
    fn follow(&self, games: &mut [ConfirmedGame]) -> bool {
        let mut changed = false;
        for game in games.iter_mut() {
            if let Some(key) = self.followed(&game.records) {
                game.records.push(key);
                changed = true;
            }
        }
        changed
    }
}

/// Where the confirmations that go with the backup `backup` are kept.
fn sidecar_of(backup: &Path) -> PathBuf {
    let mut name = backup.as_os_str().to_os_string();
    name.push(BACKUP_SIDECAR_SUFFIX);
    PathBuf::from(name)
}

/// Copies the confirmations of `database` beside its finished backup,
/// owner-only and never over anything. The backup is complete without them.
pub fn back_up(database: &Path, backup: &Path) -> Result<Option<usize>, String> {
    let store = ConfirmedPlayback::beside_database(database);
    // Nothing kept: no lock file is made either.
    if store.load()?.is_empty() {
        return Ok(None);
    }
    let games = {
        let _lock = store.lock()?;
        store.load()?
    };
    let count = games.len();
    crate::atomic_text::create_new_private(&sidecar_of(backup), as_text(games)?.as_bytes())
        .map_err(|error| {
            format!("your confirmations could not be copied beside the backup ({error})")
        })?;
    Ok(Some(count))
}

/// After `backup` was restored over `database`: adds the games confirmed in
/// it that the current file does not have. The current file always wins, so
/// what was confirmed or taken back since is not changed for a game it has.
pub fn restore(database: &Path, backup: &Path) -> Result<usize, String> {
    let sidecar = ConfirmedPlayback {
        database: database.to_path_buf(),
        path: sidecar_of(backup),
    };
    let kept = sidecar.load()?;
    if kept.is_empty() {
        return Ok(0);
    }
    let mut added = 0;
    ConfirmedPlayback::beside_database(database).change(|games| {
        for game in kept {
            if !game
                .records
                .iter()
                .any(|key| games.iter().any(|own| own.records.contains(key)))
            {
                games.push(game);
                added += 1;
            }
        }
        added > 0
    })?;
    Ok(added)
}

#[cfg(test)]
#[path = "confirmed_playback_tests.rs"]
mod tests;
