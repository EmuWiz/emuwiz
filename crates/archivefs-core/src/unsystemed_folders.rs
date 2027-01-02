//! Folders holding games that have no system yet.
//!
//! The Detect Systems page used to list only folders whose NAME suggests a
//! system, so a folder of `.d64`/`.adf`/`.dsk` files (the very case it
//! describes), a mixed folder, or a folder whose system was only a guess from
//! the path never got a row, while Home sent the person there. This reads the
//! library once, read-only, and lists each such folder with what is in it and
//! which systems could take it, so the page can ask "Which system is this?".
//! Nothing is changed by listing. The person's choice is applied either by
//! [`crate::confirmed_folders::confirm`] (a whole folder, with its own Undo),
//! or by [`choose_system`] (one kind of file in a mixed folder).
//!
//! [`choose_system`] writes the library only. It does not read or hash any
//! game file, and does not also record the choice beside the library, because
//! hashing every file of a batch (up to 512 MB each) can take hours on a cloud
//! drive. What that costs: a choice made this way is not remembered by file
//! content, so if the library is rebuilt from scratch the choice must be made
//! again (a choice made for one game in its own panel is still remembered).
//! Games chosen together share one `assigned_at`, which is how
//! [`choice_batches`] lists them and [`undo_choice`] takes them back together,
//! also after a restart.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::confirmed_folders::{self as folders, Reach};
use crate::database::Database;
use crate::database::confirmed_folders::FolderGame;

/// The source of a system that was only guessed from a file or folder name.
pub const GUESS_SOURCE: &str = "heuristic-path-detector";

/// One kind of file in a folder (`.d64`), or games inside archives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kind {
    /// `".d64"`, or `None` for games inside archives (any system may fit).
    pub extension: Option<String>,
    pub games: usize,
    /// Where these games are, for a per-game choice.
    pub paths: Vec<PathBuf>,
    /// The systems (ids) that use this kind of file, best known first.
    pub systems: Vec<&'static str>,
}

/// A folder with games that have no system yet (or only a guess).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsystemedFolder {
    pub folder: PathBuf,
    /// Games with no system, plus games whose system was only a guess.
    pub games: usize,
    /// Of those, games whose system was only a guess from the path.
    pub guessed: usize,
    pub kinds: Vec<Kind>,
    /// Systems that use every kind of file here: the whole folder can be one
    /// system. Empty when the folder holds kinds no single system shares.
    pub together: Vec<&'static str>,
    /// The one system every guess agrees on, to offer first.
    pub suggested: Option<String>,
    /// What the disks themselves say they are for, read from their first bytes
    /// for the same folders whose reach is asked. Only a help for the choice.
    pub disks_say: Option<crate::disk_system_names::FolderSays>,
    /// The one system most of its files are in the format of.
    pub format_says: Option<FormatSays>,
    /// Whether the folder can be reached now. Asked only for the folders a
    /// page can show first (a network drive can be slow to answer); `None`
    /// for the rest, which the worker checks again when asked to act.
    pub reach: Option<Reach>,
}

/// A system recommended because of the files' own format. Never set by
/// itself: the person accepts it, and it is then a confirmed folder like any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatSays {
    pub system: &'static str,
    /// The formats only that system uses (`".wbfs"`), and their files here.
    pub formats: Vec<String>,
    pub games: usize,
    /// The game folders they are in: more than one when the folder asked about
    /// holds each game in a folder of its own.
    pub folders: usize,
    /// Files opened whose first bytes are right for their format. 0 when the
    /// format has no start to check, or none could be opened.
    pub checked: usize,
}

/// The kinds of file among `games`.
fn kinds_of(games: &[Entry]) -> Vec<Kind> {
    let mut kinds: BTreeMap<Option<String>, Kind> = BTreeMap::new();
    for (path, direct, ..) in games {
        let extension = if *direct {
            crate::platform::extension_of(path)
        } else {
            None
        };
        let kind = kinds.entry(extension.clone()).or_insert_with(|| Kind {
            systems: match &extension {
                Some(extension) => systems_using(extension),
                None => crate::platform::canonical_ids(),
            },
            extension: extension.map(|extension| format!(".{extension}")),
            games: 0,
            paths: Vec::new(),
        });
        kind.games += 1;
        kind.paths.push(path.clone());
    }
    kinds.into_values().collect()
}

/// What the library knows below a folder that could be asked about instead of
/// the folders in it.
#[derive(Default)]
struct Below<'a> {
    /// A game that is no sign of the one system, or has another system.
    against: bool,
    system: Option<&'a str>,
    /// The folders directly in it with such games (`None`: its own files).
    parts: HashSet<Option<&'a std::ffi::OsStr>>,
}

/// Asks once for a folder that holds one system's games in folders of their
/// own (`Wii games/Some Game/game.wbfs`), instead of once for every game.
///
/// Only when nothing in the library speaks against it: every folder below
/// with an open question is in the format of the same one system, and every
/// other game below already has that system. The folder a scan starts from can
/// hold other systems later, so it is used only when its name says the system
/// or none of the folders in it is named for one.
fn ask_once_for_game_folders(
    by_folder: &mut BTreeMap<PathBuf, Vec<Entry>>,
    games: &[FolderGame],
    old: &HashSet<i64>,
    rules: &[folders::Rule],
) {
    let says: HashMap<PathBuf, &'static str> = by_folder
        .iter()
        .filter_map(|(folder, games)| {
            let now = std::time::Instant::now();
            let says = format_says(&kinds_of(games), false, now)?;
            Some((folder.clone(), says.system))
        })
        .collect();
    if says.is_empty() {
        return;
    }
    // Every folder from the one scanned down to these.
    let roots: HashSet<&Path> = games.iter().map(|g| g.source_root.as_path()).collect();
    let mut below: HashMap<&Path, Below> = HashMap::new();
    for folder in says.keys() {
        let Some(top) = folder.ancestors().filter(|f| roots.contains(f)).last() else {
            continue;
        };
        for above in folder.ancestors().take_while(|f| f.starts_with(top)) {
            below.entry(above).or_default();
        }
    }
    for game in games.iter().filter(|game| !old.contains(&game.archive_id)) {
        let Some(parent) = game.path.parent() else {
            continue;
        };
        let system = match &game.current {
            Some((system, _)) if !is_open(game) => Some(system.as_str()),
            _ => folders::nearest(rules, &game.path)
                .map(|rule| rule.platform.as_str())
                .or_else(|| says.get(parent).copied()),
        };
        for above in parent.ancestors() {
            let Some(known) = below.get_mut(above) else {
                continue;
            };
            match (system, known.system) {
                (Some(system), None) => known.system = Some(system),
                (Some(system), Some(seen)) if system == seen => {}
                _ => known.against = true,
            }
            let part = parent.strip_prefix(above).ok();
            known.parts.insert(part.and_then(|part| part.iter().next()));
        }
    }
    let fits = |folder: &Path| {
        let Some(known) = below.get(folder) else {
            return false;
        };
        let Some(system) = known.system.filter(|_| !known.against) else {
            return false;
        };
        if rules
            .iter()
            .any(|rule| rule.folder.starts_with(folder) && rule.platform != system)
        {
            return false;
        }
        let named = |name: &std::ffi::OsStr| system_a_name_starts_with(&name.to_string_lossy());
        let says_it = folder.file_name().and_then(named).as_deref() == Some(system);
        let names_systems = || {
            known
                .parts
                .iter()
                .flatten()
                .any(|part| named(part).is_some())
        };
        says_it || (known.parts.len() > 1 && !(roots.contains(folder) && names_systems()))
    };
    let moves: Vec<(PathBuf, PathBuf)> = says
        .keys()
        .filter_map(|folder| {
            let highest = folder.ancestors().filter(|above| fits(above)).last()?;
            (highest != folder).then(|| (folder.clone(), highest.to_path_buf()))
        })
        .collect();
    for (folder, into) in moves {
        if let Some(games) = by_folder.remove(&folder) {
            let together = by_folder.entry(into).or_default();
            together.extend(games);
            together.sort();
        }
    }
}

/// The folders of `by_folder` whose recommended system would also cover a game
/// it does not fit. One answer reaches every game in the folder and below it,
/// now and later, so a game there that has another system, or an open one that
/// is no sign of this system, leaves the choice to the person.
fn recommended_for_too_much(
    by_folder: &BTreeMap<PathBuf, Vec<Entry>>,
    games: &[FolderGame],
    old: &HashSet<i64>,
    rules: &[folders::Rule],
) -> HashSet<PathBuf> {
    let now = std::time::Instant::now();
    let recommended: HashMap<&Path, &'static str> = by_folder
        .iter()
        .filter_map(|(folder, games)| {
            let says = format_says(&kinds_of(games), false, now)?;
            Some((folder.as_path(), says.system))
        })
        .collect();
    // The games a recommendation was made from, and the folder asked about.
    let asked: HashMap<&Path, &Path> = recommended
        .keys()
        .flat_map(|folder| by_folder[*folder].iter().map(|g| (g.0.as_path(), *folder)))
        .collect();
    let mut too_much = HashSet::new();
    if recommended.is_empty() {
        return too_much;
    }
    for game in games.iter().filter(|game| !old.contains(&game.archive_id)) {
        for folder in game.path.ancestors().skip(1) {
            let Some(system) = recommended.get(folder) else {
                continue;
            };
            let fits = match &game.current {
                Some((current, _)) if !is_open(game) => current == system,
                _ => {
                    asked.get(game.path.as_path()) == Some(&folder)
                        || folders::nearest(rules, &game.path)
                            .is_some_and(|rule| rule.platform == *system)
                        || (game.direct
                            && crate::platform::extension_of(&game.path)
                                .and_then(|e| crate::disk_system_names::only_system_of(&e))
                                == Some(*system))
                }
            };
            if !fits {
                too_much.insert(folder.to_path_buf());
            }
        }
    }
    too_much
}

/// The system to recommend for a folder: most of its files are in a format
/// only that system uses, and it uses every other kind of file there. Games
/// inside archives can be anything, so a folder with any is left to the
/// person, and one file that is not what its ending says withdraws it. Opens
/// files only when `look`, and stops at `until`.
fn format_says(kinds: &[Kind], look: bool, until: std::time::Instant) -> Option<FormatSays> {
    let total: usize = kinds.iter().map(|kind| kind.games).sum();
    let mut system = None;
    let mut own: Vec<&Kind> = Vec::new();
    for kind in kinds {
        let extension = kind.extension.as_deref()?.trim_start_matches('.');
        let Some(only) = crate::disk_system_names::only_system_of(extension) else {
            continue;
        };
        if system.is_some_and(|other| other != only) {
            return None;
        }
        system = Some(only);
        own.push(kind);
    }
    let system = system?;
    let games: usize = own.iter().map(|kind| kind.games).sum();
    if games * 2 <= total || !kinds.iter().all(|kind| kind.systems.contains(&system)) {
        return None;
    }
    let mut checked = 0;
    if look {
        for path in own
            .iter()
            .flat_map(|kind| &kind.paths)
            .take(crate::disk_system_names::READ_PER_FOLDER)
        {
            if std::time::Instant::now() >= until {
                break;
            }
            match crate::disk_system_names::starts_as_its_format(path) {
                Some(true) => checked += 1,
                Some(false) => return None,
                None => {}
            }
        }
    }
    let folders: HashSet<Option<&Path>> = own
        .iter()
        .flat_map(|kind| kind.paths.iter().map(|path| path.parent()))
        .collect();
    Some(FormatSays {
        system,
        folders: folders.len(),
        formats: own.iter().filter_map(|k| k.extension.clone()).collect(),
        games,
        checked,
    })
}

/// No more disks are looked into once this has passed, so a slow drive never
/// holds the page up for a hint.
const DISKS_TIME: std::time::Duration = std::time::Duration::from_secs(3);

/// Folders whose reach is asked; the rest are left unasked.
pub const REACH_ASKED: usize = 60;

impl UnsystemedFolder {
    /// Whether this is the question about the games in `folder`: that folder,
    /// or one above it that is asked about once for all its game folders.
    pub fn asks_about(&self, folder: &Path) -> bool {
        self.folder == folder
            || (folder.starts_with(&self.folder)
                && self
                    .kinds
                    .iter()
                    .flat_map(|kind| &kind.paths)
                    .any(|path| path.parent() == Some(folder)))
    }

    /// A folder that holds kinds of files no single system shares: each kind
    /// is chosen on its own.
    pub fn mixed(&self) -> bool {
        self.kinds.len() > 1 && self.together.is_empty()
    }
}

/// What was found, and how much was left off the list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsystemed {
    pub folders: Vec<UnsystemedFolder>,
    /// Games with no system anywhere, including the unlisted folders.
    pub total_games: usize,
}

/// One game in a folder: where it is, whether it is played from its own
/// file, whether its system was only a guess, and that guess.
type Entry = (PathBuf, bool, bool, Option<String>);

/// No system yet, or only a guess from the path.
fn is_open(game: &FolderGame) -> bool {
    game.current
        .as_ref()
        .is_none_or(|(_, source)| source == GUESS_SOURCE)
}

fn systems_using(extension: &str) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = crate::platform::PLATFORMS
        .iter()
        .filter(|platform| platform.accepts_extension(extension))
        .map(|platform| platform.id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Which of `games` are old records and not games: they came from a folder the
/// person removed, and their file is gone or known at its new place. The rule
/// is the one the shared count leaves records out by, never a second one.
/// `beside` is any file beside the library. Reads no game file; without a game
/// of a removed folder nothing more is read at all (a present game of a folder
/// still in use is never an old record).
pub(crate) fn old_records(
    database: &Database,
    beside: &Path,
    games: &[&FolderGame],
) -> crate::Result<HashSet<i64>> {
    if games.iter().all(|game| game.source_configured) {
        return Ok(HashSet::new());
    }
    let archives = database.load_archives_without_reports()?;
    crate::dat::reaudit::old_location_rows(database, beside, &archives)
        .map_err(crate::ArchiveFsError::Database)
}

/// The folders that hold games with no system (or only a guessed one),
/// outside any folder the person already confirmed. Read-only.
pub fn unsystemed_folders(
    database: &Database,
    store: &Path,
    prober: &crate::source_availability::SourceProber,
) -> crate::Result<Unsystemed> {
    let rules = folders::load(store)?.rules;
    let mut by_folder: BTreeMap<PathBuf, Vec<Entry>> = BTreeMap::new();
    let mut total = 0usize;
    let games = database.all_folder_games()?;
    let open: Vec<&FolderGame> = games.iter().filter(|game| is_open(game)).collect();
    let old = old_records(database, store, &open)?;
    for game in open {
        if old.contains(&game.archive_id) {
            continue;
        }
        let guess = game.current.as_ref().map(|(platform, _)| platform.clone());
        let guessed = guess.is_some();
        if folders::nearest(&rules, &game.path).is_some() {
            continue;
        }
        let Some(parent) = game.path.parent() else {
            continue;
        };
        total += 1;
        by_folder.entry(parent.to_path_buf()).or_default().push((
            game.path.clone(),
            game.direct,
            guessed,
            guess,
        ));
    }
    ask_once_for_game_folders(&mut by_folder, &games, &old, &rules);
    let too_much = recommended_for_too_much(&by_folder, &games, &old, &rules);
    let mut listed: Vec<(PathBuf, Vec<Entry>)> = by_folder.into_iter().collect();
    listed.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    let mut out = Vec::new();
    let mut disks_took = std::time::Duration::ZERO;
    for (position, (folder, games)) in listed.into_iter().enumerate() {
        let kinds = kinds_of(&games);
        let guessed = games.iter().filter(|(_, _, guess, _)| *guess).count();
        let mut guesses: Vec<String> = games.iter().filter_map(|g| g.3.clone()).collect();
        let mut together: Vec<&'static str> = kinds
            .first()
            .map(|kind| kind.systems.clone())
            .unwrap_or_default();
        for kind in kinds.iter().skip(1) {
            together.retain(|id| kind.systems.contains(id));
        }
        guesses.sort();
        guesses.dedup();
        let suggested = match guesses.as_slice() {
            [only] if together.contains(&only.as_str()) => Some(only.clone()),
            _ => None,
        }
        .or_else(|| {
            // A name that starts with a system's name but says more
            // (`commodore-cdtv-champion-collection`): never set by itself,
            // but the choice is filled in so one press is enough.
            let name = folder.file_name()?.to_string_lossy().into_owned();
            let id = system_a_name_starts_with(&name)?;
            if together.contains(&id.as_str()) {
                return Some(id);
            }
            // The name says the system and at least one kind of file in the
            // folder fits it (a collection with `.img` beside `.chd` and
            // `.iso`): it is offered, first. Only what fits is ever set
            // (the rest is shown as left out); nothing is confirmed by this.
            // A kind with no ending (inside archives) says nothing.
            let fits_a_kind = kinds
                .iter()
                .any(|kind| kind.extension.is_some() && kind.systems.contains(&id.as_str()));
            let known = crate::platform::PLATFORMS.iter().find(|p| p.id == id)?;
            fits_a_kind.then(|| {
                together.push(known.id);
                id
            })
        });
        let reach = (position < REACH_ASKED).then(|| folders::reach(prober, &folder));
        let began = std::time::Instant::now();
        let disks_say = (reach == Some(Reach::Reachable) && disks_took < DISKS_TIME)
            .then(|| {
                crate::disk_system_names::folder_says(
                    kinds
                        .iter()
                        .filter(|kind| matches!(kind.extension.as_deref(), Some(".ipf" | ".dsk")))
                        .flat_map(|kind| kind.paths.iter().map(PathBuf::as_path)),
                )
            })
            .flatten();
        let format_says = (!too_much.contains(&folder))
            .then(|| {
                format_says(
                    &kinds,
                    reach == Some(Reach::Reachable) && disks_took < DISKS_TIME,
                    began + DISKS_TIME.saturating_sub(disks_took),
                )
            })
            .flatten();
        disks_took += began.elapsed();
        out.push(UnsystemedFolder {
            disks_say,
            format_says,
            reach,
            folder,
            games: games.len(),
            guessed,
            kinds,
            together,
            suggested,
        });
    }
    Ok(Unsystemed {
        folders: out,
        total_games: total,
    })
}

/// The system whose name a folder name STARTS with at word boundaries, longest
/// name first (`commodore-cdtv-champion-collection` is the CDTV, not
/// Commodore 64). A name that only contains a system's name somewhere inside
/// gives nothing.
#[must_use]
pub fn system_a_name_starts_with(folder_name: &str) -> Option<String> {
    let words: Vec<String> = folder_name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    let (count, id) = (1..=words.len()).rev().find_map(|count| {
        crate::platform::detect::platform_for_folder_name(&words[..count].concat())
            .map(|platform| (count, platform.id))
    })?;
    // A name that goes on to name ANOTHER system (`amiga-cd32-cdtv-mix`) is
    // not clear about which one the folder is: no hint, the person decides.
    let names_another = (count..words.len()).any(|start| {
        (start + 1..=words.len().min(start + 3)).any(|end| {
            crate::platform::detect::platform_for_folder_name(&words[start..end].concat())
                .is_some_and(|other| other.id != id)
        })
    });
    (!names_another).then(|| id.to_string())
}

/// What confirming one folder for one system would do, counted with the same
/// decision confirming makes for each game (never a second rule).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmEffect {
    /// Games directly in the folder that would get the system.
    pub here: usize,
    /// Games in folders below it that would get the system.
    pub in_subfolders: usize,
    /// Of those, games whose system was only a guess (or another folder's
    /// confirmation) and would change.
    pub guessed: usize,
    /// Games that stay as they are: identified by content, a catalogue, or
    /// your own choice.
    pub kept: usize,
    /// Files this system does not use, left out.
    pub left_out: usize,
    /// Old records of a removed game folder that get the system too. No page
    /// counts them as games.
    pub old_records: usize,
}

impl ConfirmEffect {
    pub fn changed(&self) -> usize {
        self.here + self.in_subfolders
    }
}

/// Counts what confirming `folder` as `platform` would change. Read-only.
pub fn confirm_effect(
    database: &Database,
    store: &Path,
    folder: &Path,
    platform: &str,
) -> crate::Result<ConfirmEffect> {
    let mut after = folders::load(store)?.rules;
    if !after
        .iter()
        .any(|rule| rule.folder == folder && rule.platform == platform)
    {
        after.push(folders::Rule {
            folder: folder.to_path_buf(),
            platform: platform.to_string(),
            binding: None,
            confirmed_at_unix: 0,
            by_name: false,
            contents: Vec::new(),
            archives: Vec::new(),
        });
    }
    let mut effect = ConfirmEffect::default();
    let games = database.all_folder_games()?;
    let inside: Vec<&FolderGame> = games
        .iter()
        .filter(|game| game.path != folder && game.path.starts_with(folder))
        .collect();
    let old = old_records(database, store, &inside)?;
    for game in inside {
        let fate = folders::fate(game, &after, folder, platform);
        if old.contains(&game.archive_id) {
            // Counted apart, so the numbers of games are the list's.
            if matches!(fate, folders::Fate::Change { .. }) {
                effect.old_records += 1;
            }
            continue;
        }
        match fate {
            folders::Fate::Change { guess } => {
                if game.path.parent() == Some(folder) {
                    effect.here += 1;
                } else {
                    effect.in_subfolders += 1;
                }
                if guess {
                    effect.guessed += 1;
                }
            }
            folders::Fate::Kept => effect.kept += 1,
            folders::Fate::LeftOut => effect.left_out += 1,
            _ => {}
        }
    }
    Ok(effect)
}

/// What a choice for some games did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub set: usize,
    /// Games left alone because, since the list was drawn, something
    /// identified them or the person chose for them.
    pub skipped: usize,
}

/// Sets `platform` as the person's own choice for `paths`, in one write that
/// reads no game file. Each game is checked again here: one that has since
/// been identified, or chosen for, is left as it is and counted. An old record
/// at the same place is no game of the list and is left as it is.
pub fn choose_system(
    database: &mut Database,
    store: &Path,
    paths: &[PathBuf],
    platform: &str,
) -> crate::Result<Chosen> {
    let wanted: HashSet<&PathBuf> = paths.iter().collect();
    let mut ids = Vec::new();
    let games = database.all_folder_games()?;
    let games: Vec<&FolderGame> = games
        .iter()
        .filter(|game| wanted.contains(&game.path))
        .collect();
    let old = old_records(database, store, &games)?;
    for game in games {
        if is_open(game)
            && !old.contains(&game.archive_id)
            && crate::database::confirmed_folders::format_fits(game.direct, &game.path, platform)
        {
            ids.push(game.archive_id);
        }
    }
    let skipped = paths.len().saturating_sub(ids.len());
    let result = database.set_manual_platform_for_archives(&ids, platform)?;
    Ok(Chosen {
        set: result.changed + result.unchanged,
        skipped,
    })
}

/// Games chosen together: the same time, the same system, the same folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceBatch {
    pub folder: PathBuf,
    pub platform: String,
    pub assigned_at: String,
    pub archive_ids: Vec<i64>,
}

/// The person's own system choices, newest first, grouped by the moment they
/// were made.
pub fn choice_batches(database: &Database) -> crate::Result<Vec<ChoiceBatch>> {
    let mut batches: Vec<ChoiceBatch> = Vec::new();
    for row in database.manual_choice_rows()? {
        let folder = row.path.parent().map(Path::to_path_buf).unwrap_or_default();
        match batches.iter_mut().rev().find(|batch| {
            batch.assigned_at == row.assigned_at
                && batch.platform == row.platform
                && batch.folder == folder
        }) {
            Some(batch) => batch.archive_ids.push(row.archive_id),
            None => batches.push(ChoiceBatch {
                folder,
                platform: row.platform,
                assigned_at: row.assigned_at,
                archive_ids: vec![row.archive_id],
            }),
        }
    }
    Ok(batches)
}

/// Takes back one batch. A game whose choice was changed since (by hand, or
/// by a later batch) is not touched. Returns how many were taken back.
///
/// A choice made in a game's own panel (or by the older bulk action) is also
/// saved by content beside the library, and a scan restores such a choice.
/// So the saved record of each game taken back is removed too, reading only
/// files whose size matches a saved record.
pub fn undo_choice(
    database: &mut Database,
    store: &Path,
    archive_ids: &[i64],
    assigned_at: &str,
) -> crate::Result<Undone> {
    let still = database.archive_ids_still_chosen_at(archive_ids, assigned_at)?;
    let paths: Vec<PathBuf> = database
        .manual_choice_rows()?
        .into_iter()
        .filter(|row| still.contains(&row.archive_id))
        .map(|row| row.path)
        .collect();
    let changed = database.clear_manual_platform_for_archives(&still)?.changed;
    let (unchecked, record_kept) =
        match crate::manual_platform_choices::forget_saved_for(store, &paths) {
            Ok(unchecked) => (unchecked, false),
            Err(error) => {
                log::warn!("saved system choices were not cleared: {error}");
                (0, true)
            }
        };
    Ok(Undone {
        taken: changed,
        unchecked,
        record_kept,
    })
}

/// What taking a batch back did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undone {
    pub taken: usize,
    /// Games whose file could not be read now (a drive not connected, a file
    /// gone): a record saved for one of them by content stays, and the choice
    /// can return at the next scan.
    pub unchecked: usize,
    /// The saved records could not be cleared at all.
    pub record_kept: bool,
}

#[cfg(test)]
#[path = "unsystemed_folders_tests.rs"]
mod tests;

#[cfg(test)]
mod prefix_tests {
    use super::system_a_name_starts_with as starts;

    #[test]
    fn a_name_starting_with_a_system_name_suggests_it_longest_first() {
        assert_eq!(
            starts("commodore-cdtv-champion-collection").as_deref(),
            Some("Commodore CDTV")
        );
        assert_eq!(starts("msx-turbo").as_deref(), Some("MSX turboR"));
        assert_eq!(starts("msx-collection").as_deref(), Some("MSX"));
    }

    #[test]
    fn a_name_that_only_contains_a_system_name_inside_suggests_nothing() {
        assert_eq!(starts("my-snes-backup"), None);
        assert_eq!(starts("roms"), None);
        // Not at a word boundary: "msxy" is not "msx".
        assert_eq!(starts("msxy-things"), None);
    }

    #[test]
    fn a_name_that_goes_on_to_name_another_system_suggests_nothing() {
        assert_eq!(starts("amiga-cd32-cdtv-mix"), None);
        assert_eq!(starts("pc-88-pc-98-collection"), None);
        // One system named twice is still clear.
        assert_eq!(starts("msx-msx-games").as_deref(), Some("MSX"));
        // The MSX and the turbo R are two systems.
        assert_eq!(starts("msx-msx-turbo"), None);
        assert_eq!(starts("cdtv-games").as_deref(), Some("Commodore CDTV"));
    }
}
